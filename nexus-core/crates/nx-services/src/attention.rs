//! Which sessions need the user, and why: one answer for every client, kept across restarts.
//!
//! A root session's attention is null or `{state, since, reason, session_id}`. Precedence:
//!
//! 1. `waiting`: an approval, question or blocked sub agent anywhere in its tree (runtime memory).
//! 2. `failed`: its latest turn failed, or stopped other than by the user's interrupt or a Core restart, and is unseen.
//! 3. `finished`: its latest turn completed after it was last seen and nothing in the tree runs.
//! 4. `review`: the root's folder is in a linked worktree that is dirty or ahead of the main checkout's branch and not
//!    merged.
//!
//! A tree includes sub agents carried across a handoff, and belongs to the newest continuation.
//!
//! Reading a value is a memory lookup. Bus events only note that something changed; a task then reads the database on
//! a reader thread, writes go to the writer thread and Git runs as subprocesses, so nothing here blocks the event loop
//! after the scan at startup. `session.attention` `{id, attention}` is published when a value changes.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use nx_base::time::now;
use nx_files::worktrees;
use nx_store::Store;
use nx_types::{Approval, CoreApi, CoreError, EventSink, Publish};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, Semaphore, watch};

use crate::db::{Sqlite, rows};
use crate::util::{head, lock, resolve};

pub const STATES: [&str; 4] = ["waiting", "failed", "finished", "review"];
/// States the auto-archive must not hide.
pub const HELD: [&str; 3] = ["waiting", "failed", "finished"];
pub const MAX_REASON: usize = 200;
pub const RECOVERY_REASON: &str = "the daemon restarted while the turn was running";
/// Interruptions that are not failures: the user's own, and a restart (the turn can be continued).
pub const NOT_FAILURES: [&str; 2] = ["interrupted by the user", RECOVERY_REASON];

fn clip(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= MAX_REASON {
        return text;
    }
    format!("{}…", head(&text, MAX_REASON - 1))
}

fn plural(n: i64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// A session row the attention logic reads.
#[derive(Clone, Debug)]
struct Row {
    id: String,
    project_id: String,
    directory: String,
    title: String,
    agent: String,
    parent_id: Option<String>,
    kind: String,
    archived: bool,
    continued_from: Option<String>,
    carried_to: Option<String>,
}

fn session_row(conn: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    conn.query_row(
        "select id, project_id, directory, title, agent, parent_id, kind, archived, continued_from, carried_to \
         from session where id = ?",
        [id],
        |r| {
            Ok(Row {
                id: r.get(0)?,
                project_id: r.get(1)?,
                directory: r.get(2)?,
                title: r.get(3)?,
                agent: r.get(4)?,
                parent_id: r.get(5)?,
                kind: r.get(6)?,
                archived: r.get::<_, i64>(7)? != 0,
                continued_from: r.get(8)?,
                carried_to: r.get(9)?,
            })
        },
    )
    .optional()
}

fn continuation_of(conn: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "select id from session where continued_from = ? order by created desc, rowid desc limit 1",
        [id],
        |r| r.get(0),
    )
    .optional()
}

/// `(key, session) -> (since, reason)`.
type Waits = HashMap<(String, String), (f64, String)>;
type ByRoot = HashMap<String, Vec<(f64, String, String)>>;

struct ReviewSlot {
    finished: watch::Receiver<bool>,
}

struct State {
    current: HashMap<String, Value>,
    /// Roots whose folder is in a linked worktree.
    review_dirs: HashMap<String, PathBuf>,
    waiting_since: HashMap<(String, String), f64>,
    /// Session ids (any depth) to recompute; `None` is every root.
    dirty: HashSet<String>,
    full: bool,
    /// Sessions whose turn ended: recheck the worktree.
    turned: HashSet<String>,
    turned_all: bool,
    /// Turns that ended in events that do not name their session.
    turns: HashSet<String>,
    flusher: bool,
    reviewing: HashMap<String, ReviewSlot>,
    review_again: HashSet<String>,
    writes: usize,
}

impl State {
    fn has_work(&self) -> bool {
        self.full || self.turned_all || !self.dirty.is_empty() || !self.turned.is_empty() || !self.turns.is_empty()
    }
}

struct Inner {
    core: Arc<dyn CoreApi>,
    events: Arc<dyn EventSink>,
    db: Sqlite,
    state: Mutex<State>,
    /// Woken when a write or flush round finishes.
    settled: Notify,
    git_slots: Arc<Semaphore>,
    /// The serving runtime: bus observers run on a thread of their own.
    handle: Mutex<Option<tokio::runtime::Handle>>,
}

/// Which sessions need the user.
pub struct Attention(Arc<Inner>);

struct Live {
    causes: Vec<(String, String, String)>,
    turns: Vec<String>,
}

impl Attention {
    pub fn new(core: Arc<dyn CoreApi>, store: Store, events: Arc<dyn EventSink>) -> Result<Arc<Self>, CoreError> {
        let db = Sqlite::open_raw(store.path())?;
        db.with(|db| {
            let fresh = db
                .query_row("select 1 from sqlite_master where name = 'session_seen'", [], |_| Ok(()))
                .optional()?
                .is_none();
            let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(
                "create table if not exists session_seen (session_id text primary key references session(id) \
                   on delete cascade, seen_at real not null, seen_turn text);
                 create table if not exists session_review (session_id text primary key references session(id) \
                   on delete cascade, since real, reason text, merged_head text);",
            )?;
            if fresh {
                // The upgrade: everything that already ended counts as seen.
                tx.execute(
                    "insert into session_seen select id, ?, (select id from turn where turn.session_id = session.id \
                     and finished is not null order by started desc limit 1) from session",
                    [now()],
                )?;
            }
            tx.commit()
        })?;
        let attention = Arc::new(Self(Arc::new(Inner {
            core,
            events: events.clone(),
            db,
            state: Mutex::new(State {
                current: HashMap::new(),
                review_dirs: HashMap::new(),
                waiting_since: HashMap::new(),
                dirty: HashSet::new(),
                full: false,
                turned: HashSet::new(),
                turned_all: false,
                turns: HashSet::new(),
                flusher: false,
                reviewing: HashMap::new(),
                review_again: HashSet::new(),
                writes: 0,
            }),
            settled: Notify::new(),
            git_slots: Arc::new(Semaphore::new(4)),
            handle: Mutex::new(tokio::runtime::Handle::try_current().ok()),
        })));
        let weak = Arc::downgrade(&attention.0);
        events.observe(Arc::new(move |kind, data| {
            if kind == "session.attention" {
                return;
            }
            let Some(inner) = weak.upgrade() else { return };
            let this = Attention(inner);
            // Attention must never break event delivery.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| this.note(kind, data))).is_err() {
                tracing::error!("attention update failed for {kind}");
            }
        }));
        attention.load()?;
        Ok(attention)
    }

    fn handle(&self) -> Option<tokio::runtime::Handle> {
        let mut stored = lock(&self.0.handle);
        if let Ok(current) = tokio::runtime::Handle::try_current() {
            *stored = Some(current);
        }
        stored.clone()
    }

    fn weak(&self) -> Weak<Inner> {
        Arc::downgrade(&self.0)
    }

    // -- reading -----------------------------------------------------------------------------------------------------

    /// Compute every tree once, without events (startup); later changes are incremental.
    pub fn load(&self) -> Result<(), CoreError> {
        let live = self.live_raw();
        let (waiting, running_roots) = self.waiting(&live)?;
        let db_result = self.0.db.with(|db| {
            let latest: HashMap<String, Map<String, Value>> = rows(
                db,
                "select session_id, id, status, finished, error, max(started) from turn \
                 where coalesce(json_extract(data, '$.ticket_notice'), 0) = 0 group by session_id",
                [],
            )?
            .into_iter()
            .filter_map(|mut r| Some((r.remove("session_id").map(|v| string(&v))?, r)))
            .collect();
            let by = |sql: &str| -> rusqlite::Result<HashMap<String, Map<String, Value>>> {
                Ok(rows(db, sql, [])?
                    .into_iter()
                    .filter_map(|mut r| Some((r.remove("session_id").map(|v| string(&v))?, r)))
                    .collect())
            };
            let seen = by("select * from session_seen")?;
            let review = by("select * from session_review")?;
            let roots = rows(
                db,
                "select id, directory, archived from session where parent_id is null and kind = 'user' \
                 and id not in (select continued_from from session where continued_from is not null)",
                [],
            )?;
            Ok((latest, seen, review, roots))
        })?;
        let (latest, seen, review, roots) = db_result;
        let mut state = lock(&self.0.state);
        state.current.clear();
        state.review_dirs.clear();
        state.dirty.clear();
        state.turned.clear();
        state.turns.clear();
        state.full = false;
        state.turned_all = false;
        for row in roots {
            let sid = string(&row["id"]);
            let archived = row["archived"].as_i64().unwrap_or(0) != 0;
            let value = value(
                &sid,
                archived,
                waiting.get(&sid),
                running_roots.contains(&sid),
                latest.get(&sid),
                seen.get(&sid),
                review.get(&sid),
            );
            if let Some(value) = value {
                state.current.insert(sid.clone(), value);
            }
            if review.contains_key(&sid) {
                state.review_dirs.insert(sid, resolve(PathBuf::from(string(&row["directory"])).as_path()));
            }
        }
        Ok(())
    }

    /// On the serving loop: recheck the worktrees that may have changed while Core was stopped.
    pub fn start(&self) {
        self.handle();
        let roots: Vec<String> = lock(&self.0.state).review_dirs.keys().cloned().collect();
        for root in roots {
            self.schedule_review(&root, false);
        }
    }

    /// What only the runtime knows: waits and running sessions.
    fn live_raw(&self) -> Live {
        let core = &self.0.core;
        let mut causes = Vec::new();
        for Approval { id, session_id, request } in core.approvals() {
            let tool = request["tool"].as_str().filter(|t| !t.is_empty()).unwrap_or("tool");
            causes.push((id, format!("approval: {tool}"), session_id));
        }
        for question in core.pending_questions(None) {
            causes.push((string(&question["id"]), "question".into(), string(&question["session_id"])));
        }
        for (sid, blocks) in core.escalations() {
            if let Some(first) = blocks.first() {
                causes.push((format!("blocked:{sid}"), format!("blocked sub agent: {first}"), sid));
            }
        }
        Live { causes, turns: core.running_sessions() }
    }

    fn waiting(&self, live: &Live) -> Result<(ByRoot, HashSet<String>), CoreError> {
        let mut state = lock(&self.0.state);
        let mut waits = Waits::new();
        let mut since_now = HashMap::new();
        for (key, reason, sid) in &live.causes {
            let since = state.waiting_since.get(&(key.clone(), sid.clone())).copied().unwrap_or_else(now);
            since_now.insert((key.clone(), sid.clone()), since);
            waits.insert((key.clone(), sid.clone()), (since, clip(reason)));
        }
        state.waiting_since = since_now;
        drop(state);
        let mut waiting: ByRoot = HashMap::new();
        for ((_, sid), (since, reason)) in &waits {
            if let Some(root) = self.root_of(sid)? {
                waiting.entry(root).or_default().push((*since, reason.clone(), sid.clone()));
            }
        }
        let mut running = HashSet::new();
        for sid in &live.turns {
            if let Some(root) = self.root_of(sid)? {
                running.insert(root);
            }
        }
        Ok((waiting, running))
    }

    /// The root that answers for this session: up the tree (a carried child to its continuation), then forward along
    /// the handoff chain.
    fn root_of(&self, session_id: &str) -> Result<Option<String>, CoreError> {
        self.0.db.with(|db| {
            let mut visited = HashSet::new();
            let mut current = session_row(db, session_id)?;
            while let Some(session) = current {
                if !visited.insert(session.id.clone()) {
                    return Ok(None);
                }
                let up = session.carried_to.or(session.parent_id).or(continuation_of(db, &session.id)?);
                match up {
                    None => return Ok(Some(session.id)),
                    Some(up) => current = session_row(db, &up)?,
                }
            }
            Ok(None)
        })
    }

    /// The current value; a memory lookup, safe from any thread.
    pub fn peek(&self, session_id: &str) -> Option<Value> {
        lock(&self.0.state).current.get(session_id).cloned()
    }

    /// Reads titles from the database: call it off the async threads.
    pub async fn listing(&self) -> Result<Vec<Value>, CoreError> {
        let lookup: Vec<(String, Value)> =
            lock(&self.0.state).current.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let db = self.0.db.clone();
        tokio::task::spawn_blocking(move || {
            db.with(|conn| {
                let mut out = Vec::new();
                for (sid, attention) in &lookup {
                    let Some(session) = session_row(conn, sid)? else { continue };
                    out.push(json!({"session_id": sid, "project_id": session.project_id, "title": session.title,
                                    "agent": session.agent, "attention": attention}));
                }
                out.sort_by(|a, b| {
                    let rank =
                        |v: &Value| STATES.iter().position(|s| *s == string(&v["attention"]["state"])).unwrap_or(0);
                    let since = |v: &Value| {
                        let s = v["attention"]["since"].as_f64().unwrap_or(0.0);
                        if string(&v["attention"]["state"]) == "waiting" { s } else { -s }
                    };
                    let order = since(a).partial_cmp(&since(b)).unwrap_or(std::cmp::Ordering::Equal);
                    rank(a)
                        .cmp(&rank(b))
                        .then(order)
                        .then_with(|| string(&a["session_id"]).cmp(&string(&b["session_id"])))
                });
                Ok(out)
            })
        })
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))?
    }

    pub fn held(&self) -> HashSet<String> {
        lock(&self.0.state)
            .current
            .iter()
            .filter(|(_, v)| HELD.contains(&string(&v["state"]).as_str()))
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn finished(&self) -> HashSet<String> {
        lock(&self.0.state)
            .current
            .iter()
            .filter(|(_, v)| string(&v["state"]) == "finished")
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn unseen_ids(&self, ids: Option<&[String]>) -> Vec<String> {
        let wanted: Option<HashSet<&str>> = ids.map(|list| list.iter().map(String::as_str).collect());
        let mut out: Vec<String> = lock(&self.0.state)
            .current
            .iter()
            .filter(|(sid, v)| {
                matches!(string(&v["state"]).as_str(), "failed" | "finished")
                    && wanted.as_ref().is_none_or(|w| w.contains(sid.as_str()))
            })
            .map(|(sid, _)| sid.clone())
            .collect();
        out.sort();
        out
    }

    // -- seen --------------------------------------------------------------------------------------------------------

    /// Store that the user has seen these roots' results so far.
    pub fn seen(&self, roots: &[String]) {
        if roots.is_empty() {
            return;
        }
        let at = now();
        let named: Vec<String> = roots.to_vec();
        let sql_roots = named.clone();
        let job = move |conn: &Connection| -> rusqlite::Result<()> {
            for root in &sql_roots {
                conn.execute(
                    "insert into session_seen select ?, ?, (select id from turn where session_id = ? \
                     and finished is not null order by started desc limit 1) where exists \
                     (select 1 from session where id = ?) on conflict(session_id) \
                     do update set seen_at = excluded.seen_at, seen_turn = excluded.seen_turn",
                    params![root, at, root, root],
                )?;
            }
            Ok(())
        };
        let Some(handle) = self.handle() else {
            if let Err(error) = self.0.db.with(job) {
                tracing::error!("cannot record seen sessions: {error}");
            }
            let mut state = lock(&self.0.state);
            state.dirty.extend(named);
            return;
        };
        let weak = self.weak();
        lock(&self.0.state).writes += 1;
        handle.spawn(async move {
            let db = weak.upgrade().map(|this| this.db.clone());
            let result = match &db {
                Some(db) => {
                    let db = db.clone();
                    tokio::task::spawn_blocking(move || db.with(job)).await.map_err(|e| e.to_string())
                }
                None => Ok(Ok(())),
            };
            if let Err(error) = &result {
                tracing::error!("cannot record seen sessions: {error}");
            }
            if let Some(inner) = weak.upgrade() {
                let this = Attention(inner);
                {
                    let mut state = lock(&this.0.state);
                    state.writes -= 1;
                    state.dirty.extend(named);
                }
                this.start_flush();
                this.0.settled.notify_waiters();
            }
        });
    }

    // -- computing ---------------------------------------------------------------------------------------------------

    fn start_flush(&self) {
        let Some(handle) = self.handle() else { return };
        let weak = self.weak();
        {
            let mut state = lock(&self.0.state);
            if state.flusher || !state.has_work() {
                return;
            }
            state.flusher = true;
        }
        handle.spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else { return };
                let this = Attention(inner);
                let (dirty, full, turned, turned_all, turns, previous_current) = {
                    let mut state = lock(&this.0.state);
                    if !state.has_work() {
                        state.flusher = false;
                        drop(state);
                        this.0.settled.notify_waiters();
                        return;
                    }
                    let dirty = std::mem::take(&mut state.dirty);
                    let turned = std::mem::take(&mut state.turned);
                    let full = std::mem::replace(&mut state.full, false);
                    let turned_all = std::mem::replace(&mut state.turned_all, false);
                    let turns = std::mem::take(&mut state.turns);
                    (dirty, full, turned, turned_all, turns, state.current.keys().cloned().collect::<HashSet<_>>())
                };
                let live = this.live_raw();
                let evaluation = this.evaluate(dirty, turned, turns, full, turned_all, &previous_current, &live);
                let (values, ended) = match evaluation {
                    Ok(evaluation) => evaluation,
                    Err(error) => {
                        tracing::error!("attention update failed: {error}");
                        let mut state = lock(&this.0.state);
                        state.flusher = false;
                        drop(state);
                        this.0.settled.notify_waiters();
                        return;
                    }
                };
                for (root, value) in values {
                    {
                        let state = lock(&this.0.state);
                        if state.dirty.contains(&root) || state.full {
                            continue; // changed again while reading: the next round decides
                        }
                    }
                    let previous = lock(&this.0.state).current.get(&root).cloned();
                    if value == previous {
                        continue;
                    }
                    {
                        let mut state = lock(&this.0.state);
                        match &value {
                            None => state.current.remove(&root),
                            Some(value) => state.current.insert(root.clone(), value.clone()),
                        };
                    }
                    let data = json!({"id": root, "attention": value});
                    if let Err(error) =
                        this.0.events.apublish("session.attention", data, Publish::session(root.clone())).await
                    {
                        tracing::error!("cannot publish session.attention: {error}");
                    }
                }
                for root in ended {
                    this.schedule_review(&root, false);
                }
            }
        });
    }

    /// Reader thread: the values of the trees these sessions belong to.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn evaluate(
        &self,
        dirty: HashSet<String>,
        mut turned: HashSet<String>,
        turns: HashSet<String>,
        full: bool,
        turned_all: bool,
        current: &HashSet<String>,
        live: &Live,
    ) -> Result<(HashMap<String, Option<Value>>, HashSet<String>), CoreError> {
        let (waiting, running) = self.waiting(live)?;
        self.0.db.with(|db| {
            let mut roots: HashSet<String> = HashSet::new();
            let mut ended: HashSet<String> = HashSet::new();
            for turn in &turns {
                let sid: Option<String> =
                    db.query_row("select session_id from turn where id = ?", [turn], |r| r.get(0)).optional()?;
                turned.extend(sid);
            }
            // An id that names no session: the event meant something we cannot place, so look everywhere.
            let mut full = full;
            for sid in &dirty {
                full |= session_row(db, sid)?.is_none();
            }
            for sid in &turned {
                if let Some(root) = root_of(db, sid)? {
                    ended.insert(root);
                }
            }
            if full {
                let all = rows(
                    db,
                    "select id from session where parent_id is null and kind = 'user' and id not in \
                     (select continued_from from session where continued_from is not null)",
                    [],
                )?;
                for row in all {
                    let root = string(&row["id"]);
                    roots.insert(root.clone());
                    if turned_all {
                        ended.insert(root);
                    }
                }
            } else {
                let sids: HashSet<String> = dirty.union(&turned).cloned().collect();
                for sid in &sids {
                    let root = root_of(db, sid)?;
                    let Some(root) = root else { continue };
                    roots.insert(root.clone());
                    let mut previous = session_row(db, &root)?;
                    let mut chain = HashSet::from([root.clone()]);
                    while let Some(row) = previous {
                        let Some(from) = row.continued_from.clone() else { break };
                        if !chain.insert(from.clone()) {
                            break;
                        }
                        if current.contains(&from) {
                            roots.insert(from.clone());
                        }
                        previous = session_row(db, &from)?;
                    }
                }
            }
            let mut values = HashMap::new();
            for root in roots {
                values.insert(root.clone(), compute(db, &root, &waiting, &running)?);
            }
            Ok((values, ended))
        })
    }

    // -- events ------------------------------------------------------------------------------------------------------

    #[cfg(test)]
    pub(crate) fn note_direct(&self, kind: &str, data: Value) {
        self.note(kind, &data);
    }

    fn note(&self, kind: &str, data: &Value) {
        // This runs on the bus observer: memory only, and it must never publish.
        if !data.is_object() && !data.is_null() {
            return;
        }
        if kind == "git.changed" || kind == "worktree.integrated" {
            self.note_git(kind, data);
            return;
        }
        if !kind.starts_with("session.") && !kind.starts_with("permission.") && !kind.starts_with("question.") {
            return;
        }
        if kind == "session.status" && data["ticket_notice"].as_bool() == Some(true) {
            return;
        }
        if kind == "session.deleted" {
            let gone = data["id"].as_str().or(data["session_id"].as_str()).unwrap_or_default();
            let mut state = lock(&self.0.state);
            state.current.remove(gone);
            state.review_dirs.remove(gone);
            return;
        }
        // Observers see `data` only, not the event's `session_id`. Where the data does not name the session (the `id` of a
        // permission or question is its own), every root is recomputed.
        let sid = data["session_id"]
            .as_str()
            .or_else(|| data["root"].as_str())
            .or_else(|| data["id"].as_str().filter(|_| kind.starts_with("session.")))
            .map(str::to_owned);
        let ended = kind == "session.status"
            && !data["turn_id"].is_null()
            && data["turn_id"] != Value::Bool(false)
            && (data["status"] == "idle" || data["turn_finished"].as_bool() == Some(true));
        {
            let mut state = lock(&self.0.state);
            match &sid {
                Some(sid) => {
                    state.dirty.insert(sid.clone());
                    if ended {
                        state.turned.insert(sid.clone());
                    }
                }
                None => {
                    state.full = true;
                    if ended {
                        match data["turn_id"].as_str() {
                            Some(turn) => {
                                state.turns.insert(turn.to_owned());
                            }
                            None => state.turned_all = true,
                        }
                    }
                }
            }
        }
        self.start_flush();
    }

    fn note_git(&self, kind: &str, data: &Value) {
        let keys: &[&str] = if kind == "worktree.integrated" { &["worktree"] } else { &["workspace", "worktree"] };
        let roots: Vec<PathBuf> = keys.iter().filter_map(|k| data[*k].as_str()).map(|p| resolve(p.as_ref())).collect();
        let candidates: Vec<String> = {
            let state = lock(&self.0.state);
            state
                .review_dirs
                .iter()
                .filter(|(_, directory)| roots.iter().any(|root| directory.starts_with(root)))
                .map(|(sid, _)| sid.clone())
                .collect()
        };
        for sid in candidates {
            self.schedule_review(&sid, kind == "worktree.integrated");
        }
    }

    pub async fn settle(&self) {
        loop {
            let notified = self.0.settled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = lock(&self.0.state);
                if state.writes == 0 && !state.flusher && !state.has_work() {
                    return;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(10), notified).await;
        }
    }

    pub async fn settle_all(&self) {
        loop {
            self.settle().await;
            let running: Vec<watch::Receiver<bool>> = {
                let state = lock(&self.0.state);
                state
                    .reviewing
                    .values()
                    .filter(|slot| !*slot.finished.borrow())
                    .map(|slot| slot.finished.clone())
                    .collect()
            };
            if running.is_empty() {
                let quiet = {
                    let state = lock(&self.0.state);
                    state.review_again.is_empty() && !state.has_work()
                };
                if quiet {
                    return;
                }
                continue;
            }
            for mut finished in running {
                let _ = finished.wait_for(|done| *done).await;
            }
        }
    }

    // -- review ------------------------------------------------------------------------------------------------------

    pub fn schedule_review(&self, root: &str, merged: bool) {
        let Some(handle) = self.handle() else { return };
        let weak = self.weak();
        let root = root.to_owned();
        Self::schedule_review_on(&handle, &weak, root, merged);
    }

    fn schedule_review_on(handle: &tokio::runtime::Handle, weak: &Weak<Inner>, root: String, merged: bool) {
        let Some(inner) = weak.upgrade() else { return };
        let this = Attention(inner);
        let previous = {
            let mut state = lock(&this.0.state);
            if let Some(slot) = state.reviewing.get(&root)
                && !*slot.finished.borrow()
                && !merged
            {
                state.review_again.insert(root.clone());
                return;
            }
            let previous = state.reviewing.get(&root).map(|slot| slot.finished.clone());
            let (tx, rx) = watch::channel(false);
            state.reviewing.insert(root.clone(), ReviewSlot { finished: rx });
            (previous, tx)
        };
        let (previous, tx) = previous;
        let weak = weak.clone();
        handle.spawn(async move {
            if let Some(mut previous) = previous {
                let _ = previous.wait_for(|done| *done).await;
            }
            loop {
                let Some(inner) = weak.upgrade() else { break };
                let this = Attention(inner);
                lock(&this.0.state).review_again.remove(&root);
                let Ok(_permit) = this.0.git_slots.clone().acquire_owned().await else { break };
                if let Err(error) = this.check(&root, merged).await {
                    tracing::error!("review check failed for {root}: {error}");
                }
                // Under one lock, so a request arriving now either sees `finished` or is seen here.
                {
                    let state = lock(&this.0.state);
                    if !state.review_again.contains(&root) {
                        let _ = tx.send(true);
                        break;
                    }
                }
            }
            let _ = tx.send(true);
        });
    }

    async fn check(&self, root: &str, merged: bool) -> Result<(), CoreError> {
        let root_owned = root.to_owned();
        let db = self.0.db.clone();
        let candidate = tokio::task::spawn_blocking(move || {
            db.with(|db| {
                let merged_head = db
                    .query_row("select merged_head from session_review where session_id = ?", [&root_owned], |r| {
                        r.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten();
                Ok((session_row(db, &root_owned)?, merged_head))
            })
        })
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))??;
        let (session, merged_head) = candidate;
        let Some(session) = session else { return Ok(()) };
        if session.kind != "user" || session.parent_id.is_some() || session.archived {
            return Ok(());
        }
        let directory = PathBuf::from(&session.directory);
        let mut merged_head = merged_head;
        let outcome = self.probe(&directory, root, merged, &mut merged_head).await;
        let (linked, reason, head) = match outcome {
            Ok(Some(result)) => result,
            Ok(None) => return Ok(()),     // not read yet
            Err(_) => (false, None, None), // not a repository, or the worktree is gone
        };
        let job_root = root.to_owned();
        let reason_job = reason.clone();
        let head_job = if merged { head.clone() } else { None };
        let db = self.0.db.clone();
        tokio::task::spawn_blocking(move || {
            db.with(|db| {
                db.execute_batch("begin immediate")?;
                let out = if !linked {
                    db.execute("delete from session_review where session_id = ?", [&job_root])?;
                    Ok(())
                } else {
                    db.execute(
                        "insert into session_review select ?, ?, ?, ? where exists (select 1 from session where id = ?) \
                         on conflict(session_id) do update set since = case when session_review.reason is null then \
                         excluded.since else session_review.since end, reason = excluded.reason, merged_head = \
                         coalesce(excluded.merged_head, session_review.merged_head)",
                        params![job_root, now(), reason_job, head_job, job_root],
                    )?;
                    Ok(())
                };
                db.execute_batch("commit")?;
                out
            })
        })
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))??;
        {
            let mut state = lock(&self.0.state);
            if linked {
                state.review_dirs.insert(root.to_owned(), resolve(&directory));
            } else {
                state.review_dirs.remove(root);
            }
            state.dirty.insert(root.to_owned());
        }
        self.start_flush();
        Ok(())
    }

    /// `Some((linked, reason, head))`, or `None` when the status was not read yet.
    async fn probe(
        &self,
        directory: &std::path::Path,
        root: &str,
        merged: bool,
        merged_head: &mut Option<String>,
    ) -> Result<Option<(bool, Option<String>, Option<String>)>, ()> {
        let top = worktrees::git(&["rev-parse", "--show-toplevel"], directory).await.map_err(|_| ())?;
        let top = resolve(top.trim().as_ref());
        let entries = worktrees::raw_entries(directory).await.map_err(|_| ())?;
        let main = entries.first().ok_or(())?;
        let main_worktree = resolve(main.get("worktree").ok_or(())?.as_ref());
        let linked = top != main_worktree;
        if !linked {
            return Ok(Some((false, None, None)));
        }
        let head = worktrees::git(&["rev-parse", "HEAD"], &top).await.map_err(|_| ())?.trim().to_owned();
        let base = main.get("branch").or_else(|| main.get("HEAD")).ok_or(())?.clone();
        let count: i64 = worktrees::git(&["rev-list", "--count", &format!("{base}..HEAD")], &top)
            .await
            .map_err(|_| ())?
            .trim()
            .parse()
            .map_err(|_| ())?;
        // The listing's cache: a turn may have changed files without a watch, so ask for a new read.
        // A slow one is served as last known, and `notify` brings us back when it differs.
        worktrees::invalidate(std::slice::from_ref(&top));
        let handle = tokio::runtime::Handle::try_current().map_err(|_| ())?;
        let weak = self.weak();
        let root_owned = root.to_owned();
        let notify: worktrees::Notify = (
            format!("attention:{root}"),
            Arc::new(move || {
                Self::schedule_review_on(&handle, &weak, root_owned.clone(), false);
            }),
        );
        let statuses = worktrees::cached_statuses(std::slice::from_ref(&top), Some(&notify)).await;
        let (dirty, changes) = statuses.get(&top).copied().ok_or(())?;
        // A squash merge leaves the branch ahead: remember the head that was integrated.
        if merged {
            *merged_head = Some(head.clone());
        }
        let mut parts = Vec::new();
        if changes > 0 {
            parts.push(plural(changes as i64, "uncommitted change"));
        }
        if count != 0 && merged_head.as_deref() != Some(head.as_str()) {
            parts.push(format!("{} ahead", plural(count, "commit")));
        }
        let reason = if parts.is_empty() { None } else { Some(parts.join(", ")) };
        if dirty.is_none() && reason.is_none() {
            return Ok(None);
        }
        Ok(Some((true, reason, Some(head))))
    }

    pub async fn close(&self) {
        let mut running: Vec<watch::Receiver<bool>> = {
            let state = lock(&self.0.state);
            state.reviewing.values().map(|slot| slot.finished.clone()).collect()
        };
        for finished in &mut running {
            let _ = finished.wait_for(|done| *done).await;
        }
        self.settle().await;
    }
}

fn root_of(db: &Connection, session_id: &str) -> rusqlite::Result<Option<String>> {
    let mut visited = HashSet::new();
    let mut current = session_row(db, session_id)?;
    while let Some(session) = current {
        if !visited.insert(session.id.clone()) {
            return Ok(None);
        }
        let up = session.carried_to.or(session.parent_id).or(continuation_of(db, &session.id)?);
        match up {
            None => return Ok(Some(session.id)),
            Some(up) => current = session_row(db, &up)?,
        }
    }
    Ok(None)
}

fn result(state: &str, since: f64, reason: String, cause: &str) -> Value {
    json!({"state": state, "since": since, "reason": reason, "session_id": cause})
}

fn value(
    sid: &str,
    archived: bool,
    waits: Option<&Vec<(f64, String, String)>>,
    running: bool,
    turn: Option<&Map<String, Value>>,
    seen: Option<&Map<String, Value>>,
    review: Option<&Map<String, Value>>,
) -> Option<Value> {
    if let Some(waits) = waits
        && !waits.is_empty()
    {
        let (since, reason, cause) = waits.iter().min_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        })?;
        return Some(result("waiting", *since, reason.clone(), cause));
    }
    if let Some(turn) = turn
        && !turn["finished"].is_null()
    {
        let finished = turn["finished"].as_f64().unwrap_or_default();
        let unseen = match seen {
            None => true,
            Some(seen) => {
                finished > seen["seen_at"].as_f64().unwrap_or_default()
                    && turn["id"].as_str() != seen["seen_turn"].as_str().filter(|s| !s.is_empty())
            }
        };
        if unseen {
            let error: Value =
                turn["error"].as_str().and_then(|t| nx_base::json::loads(t).ok()).unwrap_or_else(|| json!({}));
            let message = error["message"].as_str().unwrap_or_default();
            let stopped = string(&turn["status"]) == "interrupted" && NOT_FAILURES.contains(&message);
            if string(&turn["status"]) != "completed" && !stopped {
                let reason = if message.is_empty() { "the turn failed" } else { message };
                return Some(result("failed", finished, clip(reason), sid));
            }
            if string(&turn["status"]) == "completed" && !running {
                return Some(result("finished", finished, "finished".into(), sid));
            }
        }
    }
    if !archived
        && !running
        && let Some(review) = review
        && let Some(reason) = review["reason"].as_str().filter(|r| !r.is_empty())
    {
        return Some(result("review", review["since"].as_f64().unwrap_or_default(), reason.to_owned(), sid));
    }
    None
}

fn compute(
    db: &Connection,
    root: &str,
    waiting: &ByRoot,
    running: &HashSet<String>,
) -> rusqlite::Result<Option<Value>> {
    let Some(session) = session_row(db, root)? else { return Ok(None) };
    if session.kind != "user" || session.parent_id.is_some() || continuation_of(db, root)?.is_some() {
        return Ok(None);
    }
    let turn = db
        .query_row(
            "select session_id, id, status, finished, error from turn where session_id = ? \
             and coalesce(json_extract(data, '$.ticket_notice'), 0) = 0 \
             order by started desc, rowid desc limit 1",
            [root],
            crate::db::row_map,
        )
        .optional()?;
    let seen =
        db.query_row("select * from session_seen where session_id = ?", [root], crate::db::row_map).optional()?;
    let review =
        db.query_row("select * from session_review where session_id = ?", [root], crate::db::row_map).optional()?;
    Ok(value(
        root,
        session.archived,
        waiting.get(root),
        running.contains(root),
        turn.as_ref(),
        seen.as_ref(),
        review.as_ref(),
    ))
}
