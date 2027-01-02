//! Ticket service: the index of project keys, serialized writes, listing and reload by size and mtime, and the
//! `ticket.updated` event (plans/102-tickets.md).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, UNIX_EPOCH};

use nx_base::time::local_strftime;
use nx_store::Store;
use nx_types::{CancellationToken, CoreApi, CoreError, Publish};
use serde_json::{Map, Value, json};

use super::files::{self, Check, Decision, LogEntry, Problem, Ticket};
use crate::attention::Attention;
use crate::util::{Clock, lock, system_clock};

pub const TICK_SECONDS: f64 = 5.0;

type Result<T> = std::result::Result<T, CoreError>;

/// When an answer clears Needs you: never, always (a held turn), or only if the same question is still pending.
pub(super) enum QuestionClear {
    Never,
    Always,
    IfAsked(Option<f64>),
}

#[derive(Clone, Debug)]
struct KeyEntry {
    key: String,
    next: u64,
}

#[derive(Clone, Debug)]
struct Index {
    projects: BTreeMap<String, KeyEntry>,
    global: KeyEntry,
    /// The To do tickets in the order the user dragged them into; others stand above, newest first.
    order: Vec<String>,
}

/// What one change by the user replaced, so that it can be taken back while nothing else has changed the ticket.
struct Undo {
    revision: String,
    text: String,
    order: Vec<String>,
    order_after: Vec<String>,
}

impl Default for Index {
    fn default() -> Self {
        Self { projects: BTreeMap::new(), global: KeyEntry { key: "GEN".into(), next: 1 }, order: Vec::new() }
    }
}

#[derive(Default)]
struct Discovery {
    stamps: Option<Vec<(PathBuf, u128, u64)>>,
    found: files::Found,
    known: HashMap<String, (String, String)>,
}

struct Inner {
    core: Arc<dyn CoreApi>,
    store: Store,
    root: Option<PathBuf>,
    clock: Clock,
    attention: Option<Arc<Attention>>,
    discovery: Mutex<Discovery>,
    write: Mutex<()>,
    /// The last change by the user of each ticket, until Core restarts.
    undo: Mutex<HashMap<String, Undo>>,
    ticket_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    session_state: Mutex<HashMap<String, Value>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    cancel: Mutex<CancellationToken>,
    tick_seconds: f64,
}

pub struct Options {
    /// `<home>/tickets` when None.
    pub root: Option<PathBuf>,
    pub clock: Clock,
    pub attention: Option<Arc<Attention>>,
    pub tick_seconds: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self { root: None, clock: system_clock(), attention: None, tick_seconds: TICK_SECONDS }
    }
}

/// Clones share one service.
#[derive(Clone)]
pub struct TicketService(Arc<Inner>);

fn markdown(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !name.starts_with('.') && name.ends_with(".md")
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

fn stamps(root: &Path) -> Vec<(PathBuf, u128, u64)> {
    let mut out = Vec::new();
    for path in markdown(root) {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        out.push((path, modified.map_or(0, |d| d.as_nanos()), meta.len()));
    }
    out
}

fn project_from_text(text: &str) -> Option<Option<String>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let rest = normalized.strip_prefix("---\n")?;
    for line in rest.lines() {
        if line.trim_end() == "---" {
            break;
        }
        let Some(value) = line.strip_prefix("project:") else { continue };
        let value = value.trim();
        if value.is_empty() || matches!(value, "null" | "Null" | "NULL" | "~") {
            return Some(None);
        }
        let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
        let value = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')).unwrap_or(value);
        return Some((!value.is_empty()).then(|| value.to_owned()));
    }
    None
}

fn project_from_index(index: &Index, id: &str) -> Option<String> {
    let (key, _) = files::parse_id(id)?;
    if key == "GEN" || key == index.global.key {
        return None;
    }
    index.projects.iter().find(|(_, entry)| entry.key == key).map(|(pid, _)| pid.clone())
}

fn load(root: &Path, known: &HashMap<String, (String, String)>) -> files::Found {
    let mut found = files::Found::default();
    let index = TicketService::load_index(root);
    for path in markdown(root) {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        match files::parse_file(&path, &stem) {
            Ok(ticket) => {
                found.tickets.insert(ticket.id.clone(), ticket);
            }
            Err(error) => {
                let error = error.lines().next().unwrap_or("error").to_owned();
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let project =
                    project_from_text(&text).unwrap_or_else(|| project_from_index(&index, &stem));
                let (title, status) =
                    known.get(&stem).cloned().unwrap_or_else(|| (stem.clone(), "todo".into()));
                found.problems.insert(
                    stem.clone(),
                    Problem {
                        id: stem,
                        title,
                        project,
                        status,
                        path: path.to_string_lossy().into_owned(),
                        error,
                        revision: files::revision_of(&text),
                    },
                );
            }
        }
    }
    found
}

/// The goal's first paragraph on one line, for a card.
fn about(goal: &str) -> String {
    let first = goal.trim_start().split("\n\n").next().unwrap_or_default();
    let line = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 400 { line.chars().take(399).chain(['…']).collect() } else { line }
}

fn user_entry(now: f64, text: &str) -> LogEntry {
    LogEntry { time: local_strftime("%Y-%m-%d %H:%M", now), by: "user".into(), text: text.into(), images: Vec::new() }
}

fn atomic_write(path: &Path, text: &str) -> Result<()> {
    let io = |e: std::io::Error| CoreError::Internal(format!("{e}: {}", path.display()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(io)
}

pub(super) fn parse_done_when(value: &Value) -> std::result::Result<Vec<Check>, String> {
    let items = value.as_array().ok_or("done_when must be a list")?;
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::String(text) => out.push(Check { text: text.clone(), done: false }),
            Value::Object(map) => {
                let text = map.get("text").and_then(Value::as_str).ok_or("a done_when item needs text")?.to_owned();
                let done = match map.get("done") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(done)) => *done,
                    Some(_) => return Err("done_when done must be true or false".into()),
                };
                out.push(Check { text, done });
            }
            _ => return Err("done_when items must be strings or {text, done}".into()),
        }
    }
    files::validate_checks(&out)?;
    Ok(out)
}

impl TicketService {
    pub fn new(core: Arc<dyn CoreApi>, store: Store, options: Options) -> Self {
        let inner = Arc::new(Inner {
            core,
            store,
            root: options.root,
            clock: options.clock,
            attention: options.attention,
            discovery: Mutex::default(),
            write: Mutex::default(),
            undo: Mutex::default(),
            ticket_locks: Mutex::default(),
            session_state: Mutex::default(),
            task: Mutex::default(),
            cancel: Mutex::default(),
            tick_seconds: options.tick_seconds.max(0.01),
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let events = inner.core.events();
        events.observe(Arc::new(move |kind, data| {
            if !(kind.starts_with("session.") || kind.starts_with("question.") || kind.starts_with("permission.")) {
                return;
            }
            let Some(inner) = weak.upgrade() else { return };
            let this = TicketService(inner);
            let sid = data["session_id"]
                .as_str()
                .or_else(|| data["root"].as_str())
                .or_else(|| data["id"].as_str().filter(|_| kind.starts_with("session.")))
                .or_else(|| data["session"].as_str());
            let Some(sid) = sid else { return };
            let tickets = this.tickets_for_session(sid);
            let ids = this.record_visible(&tickets);
            if !ids.is_empty() {
                this.publish_ids(ids);
            }
        }));
        Self(inner)
    }

    fn root(&self) -> Result<PathBuf> {
        match &self.0.root {
            Some(root) => Ok(root.clone()),
            None => files::tickets_dir().map_err(CoreError::Internal),
        }
    }

    fn now(&self) -> f64 {
        (self.0.clock)()
    }

    pub(super) fn core(&self) -> Arc<dyn CoreApi> {
        self.0.core.clone()
    }

    pub(super) fn ticket_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.0.ticket_locks);
        locks.entry(id.to_owned()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
    }

    fn publish_ids(&self, mut ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        ids.sort();
        ids.dedup();
        if let Err(error) = self.0.core.events().publish("ticket.updated", json!({"ids": ids}), Publish::default()) {
            tracing::error!("cannot publish ticket.updated: {error}");
        }
    }

    fn projects(&self) -> HashMap<String, String> {
        self.0
            .store
            .peek(|db| db.projects(false))
            .map(|list| list.into_iter().map(|p| (p.id, p.name)).collect())
            .unwrap_or_default()
    }

    /// What the board shows of a ticket's current session: title, busy, archived and the derived live question.
    fn session_visible(&self, ticket: &Ticket) -> Value {
        let Some(sid) = ticket.current_session() else { return Value::Null };
        let session = self.0.store.peek(|db| db.session(sid)).ok().flatten();
        let (title, archived) = match session {
            Some(s) => (s.title, s.archived != 0),
            None => (String::new(), true),
        };
        let live = if ticket.needs_you.is_none() {
            self.0
                .attention
                .as_ref()
                .and_then(|attention| attention.peek(sid))
                .filter(|value| value["state"] == "waiting")
                .map(|value| json!({"question": value["reason"], "asked": value["since"]}))
        } else {
            None
        };
        json!({
            "session": sid,
            "title": title,
            "busy": self.0.core.is_running(sid),
            "archived": archived,
            "live": live,
        })
    }

    fn tickets_for_session(&self, session_id: &str) -> Vec<Ticket> {
        let discovery = lock(&self.0.discovery);
        let matching: Vec<Ticket> =
            discovery.found.tickets.values().filter(|t| t.current_session() == Some(session_id)).cloned().collect();
        drop(discovery);
        if matching.is_empty() || !self.session_can_use_tickets(session_id) {
            Vec::new()
        } else {
            matching
        }
    }

    fn record_visible(&self, tickets: &[Ticket]) -> Vec<String> {
        let mut ids = Vec::new();
        for ticket in tickets {
            let visible = self.session_visible(ticket);
            let mut state = lock(&self.0.session_state);
            match state.get(&ticket.id) {
                Some(old) => {
                    if *old != visible {
                        state.insert(ticket.id.clone(), visible);
                        ids.push(ticket.id.clone());
                    }
                }
                None => {
                    state.insert(ticket.id.clone(), visible);
                }
            }
        }
        ids
    }

    pub fn session_turn_ended(&self, session_id: &str) {
        let tickets = self.tickets_for_session(session_id);
        let ids = self.record_visible(&tickets);
        if !ids.is_empty() {
            self.publish_ids(ids);
        }
    }

    fn check_current_sessions(&self) -> Vec<String> {
        let tickets: Vec<Ticket> = {
            let discovery = lock(&self.0.discovery);
            discovery
                .found
                .tickets
                .values()
                .filter(|ticket| ticket.current_session().is_some())
                .cloned()
                .collect()
        };
        self.record_visible(&tickets)
    }

    fn sync_session_state(&self, found: &files::Found) -> Vec<String> {
        let mut state = lock(&self.0.session_state);
        state.retain(|id, _| found.tickets.contains_key(id));
        let mut changed = Vec::new();
        for ticket in found.tickets.values() {
            if ticket.current_session().is_some() {
                let visible = self.session_visible(ticket);
                match state.get(&ticket.id) {
                    Some(old) => {
                        if *old != visible {
                            state.insert(ticket.id.clone(), visible);
                            changed.push(ticket.id.clone());
                        }
                    }
                    None => {
                        state.insert(ticket.id.clone(), visible);
                    }
                }
            } else {
                state.remove(&ticket.id);
            }
        }
        changed
    }

    /// Re-read ticket files now and then every tick, off the async executor's threads.
    pub fn start(&self) {
        if let Err(error) = self.reload(false) {
            tracing::error!("ticket startup reload failed: {error}");
        }
        let mut task = lock(&self.0.task);
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let cancel = lock(&self.0.cancel).clone();
        let this = self.clone();
        let every = self.0.tick_seconds;
        *task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs_f64(every)) => {}
                }
                let this = this.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let reloaded = this.reload(false);
                    let changed = this.check_current_sessions();
                    if !changed.is_empty() {
                        this.publish_ids(changed);
                    }
                    reloaded
                })
                .await;
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => tracing::error!("ticket reload failed: {error}"),
                    Err(error) => tracing::error!("ticket reload task failed: {error}"),
                }
            }
        }));
    }

    pub async fn stop(&self) {
        let cancel = std::mem::take(&mut *lock(&self.0.cancel));
        cancel.cancel();
        let task = lock(&self.0.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    // -- reading -----------------------------------------------------------------------------------------------------

    /// Re-read the ticket files when any changed (or always with `force`); true when they were read.
    pub fn reload(&self, force: bool) -> Result<bool> {
        let root = self.root()?;
        let stamps = stamps(&root);
        let mut discovery = lock(&self.0.discovery);
        if !force && discovery.stamps.as_ref() == Some(&stamps) {
            return Ok(false);
        }
        let first = discovery.stamps.is_none();
        let old = discovery.found.clone();
        for ticket in old.tickets.values() {
            discovery.known.insert(ticket.id.clone(), (ticket.title.clone(), ticket.status.clone()));
        }
        discovery.stamps = Some(stamps);
        let loaded = load(&root, &discovery.known);
        discovery.found = loaded;
        let new = discovery.found.clone();
        discovery
            .known
            .retain(|id, _| new.tickets.contains_key(id) || new.problems.contains_key(id));
        drop(discovery);
        let session_changed = self.sync_session_state(&new);
        if !first {
            let mut ids = HashSet::new();
            for id in old.tickets.keys().chain(old.problems.keys()) {
                let changed = match (old.tickets.get(id), new.tickets.get(id)) {
                    (Some(a), Some(b)) => a.revision != b.revision || files::render(a) != files::render(b),
                    (None, None) => {
                        old.problems.get(id).map(|p| &p.revision) != new.problems.get(id).map(|p| &p.revision)
                    }
                    _ => true,
                };
                if changed {
                    ids.insert(id.clone());
                }
            }
            for id in new.tickets.keys().chain(new.problems.keys()) {
                if !old.tickets.contains_key(id) && !old.problems.contains_key(id) {
                    ids.insert(id.clone());
                }
            }
            ids.extend(session_changed);
            self.publish_ids(ids.into_iter().collect());
        }
        Ok(true)
    }

    /// The files as last read.
    pub fn found(&self) -> files::Found {
        lock(&self.0.discovery).found.clone()
    }

    fn session_brief(&self, session_id: &str) -> Value {
        let session = self.0.store.peek(|db| db.session(session_id)).ok().flatten();
        let (title, archived, created) = match session {
            Some(s) => (s.title, s.archived != 0, s.created),
            None => (String::new(), true, 0.0),
        };
        json!({
            "id": session_id,
            "title": title,
            "busy": self.0.core.is_running(session_id),
            "archived": archived,
            "created": created,
        })
    }

    fn summary_value(&self, ticket: &Ticket) -> Value {
        let project_name = ticket.project.as_ref().and_then(|id| self.projects().get(id).cloned());
        let mut needs = ticket.asked_json();
        if ticket.needs_you.is_none()
            && let (Some(attention), Some(session)) = (&self.0.attention, ticket.current_session())
            && let Some(value) = attention.peek(session)
            && value["state"] == "waiting"
        {
            needs = json!({
                "kind": "session",
                "question": value["reason"],
                "options": [],
                "recommended": null,
                "images": [],
                "asked": value["since"],
            });
        }
        let session = ticket.current_session().map(|id| {
            let brief = self.session_brief(id);
            json!({"id": brief["id"], "title": brief["title"], "busy": brief["busy"], "archived": brief["archived"]})
        });
        json!({
            "id": ticket.id,
            "title": ticket.title,
            "project_id": ticket.project,
            "project_name": project_name,
            "status": ticket.status,
            "needs_you": needs,
            "now": ticket.now,
            "about": about(&ticket.goal),
            "checks": {"done": ticket.done_when.iter().filter(|c| c.done).count(), "total": ticket.done_when.len()},
            "session": session,
            "worktree": ticket.worktree,
            "branch": ticket.branch,
            "plan": ticket.plan,
            "agent": ticket.agent,
            "model": ticket.model,
            "effort": ticket.effort,
            "run_in": ticket.run_in,
            "created": ticket.created,
            "updated": ticket.updated,
            "done_at": ticket.done_at,
            "archived": ticket.archived,
            "position": null,
            "revision": ticket.revision,
            "error": null,
        })
    }

    fn problem_summary(&self, problem: &Problem) -> Value {
        let project_name = problem.project.as_ref().and_then(|id| self.projects().get(id).cloned());
        json!({
            "id": problem.id,
            "title": problem.title,
            "project_id": problem.project,
            "project_name": project_name,
            "status": problem.status,
            "needs_you": null,
            "now": "",
            "about": "",
            "checks": {"done": 0, "total": 0},
            "session": null,
            "worktree": null,
            "branch": null,
            "plan": null,
            "agent": null,
            "model": null,
            "effort": null,
            "run_in": files::DEFAULT_RUN_IN,
            "created": 0.0,
            "updated": 0.0,
            "done_at": null,
            "archived": null,
            "position": null,
            "revision": problem.revision,
            "error": problem.error,
        })
    }

    fn sort_listing(list: &mut [Value]) {
        let status_rank = |value: &Value| match value["status"].as_str() {
            Some("todo") => 0,
            Some("in_progress") => 1,
            Some("done") => 2,
            _ => 3,
        };
        let updated = |value: &Value| value["updated"].as_f64().unwrap_or(0.0);
        list.sort_by(|a, b| {
            status_rank(a).cmp(&status_rank(b)).then_with(|| {
                let rank = status_rank(a);
                if let (Some(x), Some(y)) = (a["position"].as_u64(), b["position"].as_u64()) {
                    return x.cmp(&y);
                }
                if rank == 1 {
                    let an = !a["needs_you"].is_null();
                    let bn = !b["needs_you"].is_null();
                    if an != bn {
                        return bn.cmp(&an);
                    }
                    if an && bn {
                        let asked = |v: &Value| v["needs_you"]["asked"].as_f64().unwrap_or(f64::INFINITY);
                        let order = asked(a).partial_cmp(&asked(b)).unwrap_or(std::cmp::Ordering::Equal);
                        if order != std::cmp::Ordering::Equal {
                            return order;
                        }
                    }
                    let ab = a["session"]["busy"].as_bool().unwrap_or(false);
                    let bb = b["session"]["busy"].as_bool().unwrap_or(false);
                    if ab != bb {
                        return bb.cmp(&ab);
                    }
                }
                updated(b)
                    .partial_cmp(&updated(a))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            })
        });
    }

    /// `project`: `Some("global")` for tickets of no project, `Some(id)` for one project, `None` for all.
    pub fn listing(&self, project: Option<&str>) -> Result<Vec<Value>> {
        self.reload(false)?;
        let found = self.found();
        let order = Self::todo_order(&found, &Self::load_index(&self.root()?).order);
        let mut out = Vec::new();
        for ticket in found.tickets.values() {
            let keep = match project {
                None => true,
                Some("global") => ticket.project.is_none(),
                Some(id) => ticket.project.as_deref() == Some(id),
            };
            if keep {
                let mut value = self.summary_value(ticket);
                value["position"] = json!(order.iter().position(|id| *id == ticket.id));
                out.push(value);
            }
        }
        for problem in found.problems.values() {
            let keep = match project {
                None => true,
                Some("global") => problem.project.is_none(),
                Some(id) => problem.project.as_deref() == Some(id),
            };
            if keep {
                out.push(self.problem_summary(problem));
            }
        }
        Self::sort_listing(&mut out);
        Ok(out)
    }

    pub fn detail(&self, id: &str) -> Result<Value> {
        self.reload(false)?;
        let discovery = lock(&self.0.discovery);
        let ticket = discovery.found.tickets.get(id).cloned();
        let problem = discovery.found.problems.get(id).cloned();
        drop(discovery);
        if let Some(ticket) = ticket {
            let mut out = self.summary_value(&ticket);
            let order = Self::todo_order(&self.found(), &Self::load_index(&self.root()?).order);
            out["position"] = json!(order.iter().position(|id| *id == ticket.id));
            let map = out.as_object_mut().expect("summary object");
            map.insert("goal".into(), json!(ticket.goal));
            map.insert(
                "done_when".into(),
                Value::Array(ticket.done_when.iter().map(|c| json!({"text": c.text, "done": c.done})).collect()),
            );
            map.insert(
                "decisions".into(),
                Value::Array(ticket.decisions.iter().map(|d| json!({"date": d.date, "text": d.text})).collect()),
            );
            map.insert(
                "log".into(),
                Value::Array(
                    ticket
                        .log
                        .iter()
                        .map(|e| json!({"time": e.time, "by": e.by, "text": e.text, "images": e.images}))
                        .collect(),
                ),
            );
            map.insert(
                "sessions".into(),
                Value::Array(ticket.sessions.iter().map(|sid| self.session_brief(sid)).collect()),
            );
            map.insert("path".into(), json!(ticket.path));
            map.insert("other".into(), json!(Self::other_markdown(&ticket)));
            return Ok(out);
        }
        if let Some(problem) = problem {
            let mut out = self.problem_summary(&problem);
            let map = out.as_object_mut().expect("summary object");
            map.insert("goal".into(), json!(""));
            map.insert("done_when".into(), json!([]));
            map.insert("decisions".into(), json!([]));
            map.insert("log".into(), json!([]));
            map.insert("sessions".into(), json!([]));
            map.insert("path".into(), json!(problem.path));
            map.insert("other".into(), json!(""));
            return Ok(out);
        }
        Err(CoreError::NotFound(format!("no ticket {id}")))
    }

    fn other_markdown(ticket: &Ticket) -> String {
        let mut out = String::new();
        for section in &ticket.other {
            if !out.is_empty() {
                out.push('\n');
            }
            if section.title.is_empty() {
                out.push_str(section.body.trim_end());
                out.push('\n');
            } else {
                out.push_str(&format!("## {}\n", section.title));
                if !section.body.trim().is_empty() {
                    out.push_str(section.body.trim_end());
                    out.push('\n');
                }
            }
        }
        out
    }

    // -- index -------------------------------------------------------------------------------------------------------

    fn index_path(root: &Path) -> PathBuf {
        root.join("index.json")
    }

    fn load_index(root: &Path) -> Index {
        let path = Self::index_path(root);
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text)
            && let Some(Value::Object(projects)) = map.get("projects")
            && let Some(Value::Object(global)) = map.get("global")
            && let (Some(gkey), Some(gnext)) =
                (global.get("key").and_then(Value::as_str), global.get("next").and_then(Value::as_u64))
        {
            let order = map.get("order").and_then(Value::as_array).into_iter().flatten();
            let mut index = Index {
                projects: BTreeMap::new(),
                global: KeyEntry { key: gkey.to_owned(), next: gnext.max(1) },
                order: order.filter_map(|id| id.as_str().map(str::to_owned)).collect(),
            };
            for (pid, entry) in projects {
                if let Value::Object(entry) = entry
                    && let (Some(key), Some(next)) =
                        (entry.get("key").and_then(Value::as_str), entry.get("next").and_then(Value::as_u64))
                {
                    index.projects.insert(pid.clone(), KeyEntry { key: key.to_owned(), next: next.max(1) });
                }
            }
            return index;
        }
        Self::rebuild_index(root)
    }

    fn rebuild_index(root: &Path) -> Index {
        let mut index = Index::default();
        for path in markdown(root) {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let Ok(ticket) = files::parse_file(&path, &stem) else { continue };
            let Some((key, number)) = files::parse_id(&ticket.id) else { continue };
            match &ticket.project {
                Some(pid) => {
                    let entry =
                        index.projects.entry(pid.clone()).or_insert_with(|| KeyEntry { key: key.clone(), next: 1 });
                    entry.key = key;
                    entry.next = entry.next.max(number + 1);
                }
                None => {
                    index.global.key = key;
                    index.global.next = index.global.next.max(number + 1);
                }
            }
        }
        index
    }

    fn bump_index(index: &mut Index, found: &files::Found) {
        for ticket in found.tickets.values() {
            let Some((key, number)) = files::parse_id(&ticket.id) else { continue };
            match &ticket.project {
                Some(pid) => {
                    let entry =
                        index.projects.entry(pid.clone()).or_insert_with(|| KeyEntry { key: key.clone(), next: 1 });
                    entry.next = entry.next.max(number + 1);
                }
                None => {
                    index.global.key = key;
                    index.global.next = index.global.next.max(number + 1);
                }
            }
        }
    }

    fn save_index(root: &Path, index: &Index) -> Result<()> {
        let projects: Map<String, Value> = index
            .projects
            .iter()
            .map(|(pid, entry)| (pid.clone(), json!({"key": entry.key, "next": entry.next})))
            .collect();
        let value = json!({
            "projects": Value::Object(projects),
            "global": {"key": index.global.key, "next": index.global.next},
            "order": index.order,
        });
        let text =
            format!("{}\n", serde_json::to_string_pretty(&value).map_err(|e| CoreError::Internal(e.to_string()))?);
        atomic_write(&Self::index_path(root), &text)
    }

    fn ensure_project(index: &mut Index, pid: &str, project_name: &str, found: &files::Found) -> KeyEntry {
        if let Some(entry) = index.projects.get(pid) {
            return entry.clone();
        }
        let mut used: HashSet<String> = index.projects.values().map(|e| e.key.clone()).collect();
        used.insert(index.global.key.clone());
        used.insert("GEN".into());
        for id in found.tickets.keys().chain(found.problems.keys()) {
            if let Some((key, _)) = files::parse_id(id) {
                used.insert(key);
            }
        }
        let key = files::derive_key(Some(project_name), &used);
        let entry = KeyEntry { key, next: 1 };
        index.projects.insert(pid.to_owned(), entry.clone());
        entry
    }

    // -- writing -----------------------------------------------------------------------------------------------------

    fn read_fresh(root: &Path, id: &str) -> Result<Ticket> {
        files::check_id(id).map_err(CoreError::Invalid)?;
        let path = root.join(format!("{id}.md"));
        if !path.is_file() {
            return Err(CoreError::NotFound(format!("no ticket {id}")));
        }
        files::parse_file(&path, id).map_err(|e| CoreError::Invalid(format!("ticket {id} has an error: {e}")))
    }

    fn write_ticket_locked(root: &Path, mut ticket: Ticket, now: f64) -> Result<()> {
        ticket.updated = now;
        files::validate_ticket(&ticket).map_err(CoreError::Invalid)?;
        let text = files::render(&ticket);
        atomic_write(&root.join(format!("{}.md", ticket.id)), &text)
    }

    /// Every To do ticket, top first: those the user never placed (newest first), then the placed ones in order.
    fn todo_order(found: &files::Found, placed: &[String]) -> Vec<String> {
        let mut todo: Vec<&Ticket> =
            found.tickets.values().filter(|t| t.status == "todo" && t.archived.is_none()).collect();
        let place = |t: &Ticket| placed.iter().position(|id| *id == t.id);
        todo.sort_by(|a, b| match (place(a), place(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (None, Some(_)) => std::cmp::Ordering::Less,
            (Some(_), None) => std::cmp::Ordering::Greater,
            (None, None) => b.created.total_cmp(&a.created).then_with(|| a.id.cmp(&b.id)),
        });
        todo.into_iter().map(|t| t.id.clone()).collect()
    }

    /// Put a To do ticket right before or after another one.
    fn place_locked(&self, root: &Path, id: &str, other: &str, after: bool) -> Result<()> {
        let mut index = Self::load_index(root);
        let mut order = Self::todo_order(&self.found(), &index.order);
        if !order.iter().any(|x| x == id) {
            return Err(CoreError::Invalid("only a To do ticket has a place in the list".into()));
        }
        if id == other {
            return Ok(());
        }
        order.retain(|x| x != id);
        let at = order
            .iter()
            .position(|x| x == other)
            .ok_or_else(|| CoreError::conflict(format!("ticket {other} is no longer in To do")))?;
        order.insert(at + usize::from(after), id.to_owned());
        index.order = order;
        Self::save_index(root, &index)
    }

    /// Take back the user's last move, archive or reorder of a ticket, as long as nothing has changed it since.
    pub fn undo(&self, id: &str, revision: &str) -> Result<Value> {
        files::check_id(id).map_err(CoreError::Invalid)?;
        {
            let _guard = lock(&self.0.write);
            let root = self.root()?;
            let gone = || CoreError::conflict(format!("ticket {id} changed; this can no longer be undone"));
            let current = Self::read_fresh(&root, id)?;
            let mut kept = lock(&self.0.undo);
            let entry = kept.get(id).ok_or_else(gone)?;
            if entry.revision != revision || current.revision != revision {
                return Err(gone());
            }
            if files::revision_of(&entry.text) != revision {
                atomic_write(&root.join(format!("{id}.md")), &entry.text)?;
            }
            let mut index = Self::load_index(&root);
            if index.order == entry.order_after && index.order != entry.order {
                index.order = entry.order.clone();
                Self::save_index(&root, &index)?;
            }
            kept.remove(id);
            drop(kept);
            self.reload(true)?;
        }
        self.publish_ids(vec![id.to_owned()]);
        self.detail(id)
    }

    fn update_ticket<F>(&self, id: &str, f: F) -> Result<()>
    where
        F: FnOnce(&mut Ticket, &Self, f64) -> Result<()>,
    {
        let _guard = lock(&self.0.write);
        self.update_ticket_locked(id, f)
    }

    fn update_ticket_locked<F>(&self, id: &str, f: F) -> Result<()>
    where
        F: FnOnce(&mut Ticket, &Self, f64) -> Result<()>,
    {
        let root = self.root()?;
        let path = root.join(format!("{id}.md"));
        let mut ticket = Self::read_fresh(&root, id)?;
        let now = self.now();
        f(&mut ticket, self, now)?;
        ticket.updated = now;
        files::validate_ticket(&ticket).map_err(CoreError::Invalid)?;
        let text = files::render(&ticket);
        atomic_write(&path, &text)?;
        self.reload(true)?;
        Ok(())
    }

    /// Validate and apply a ticket edit plus optional copied pictures in one write.
    ///
    /// Every ticket rule and picture type/size is checked before any file is copied. Newly copied pictures
    /// are removed again if the ticket write fails.
    pub(super) fn edit<F>(&self, id: &str, pictures: &[(String, Vec<u8>)], f: F) -> Result<()>
    where
        F: FnOnce(&mut Ticket, &Self, f64, &[String]) -> Result<()>,
    {
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        files::check_id(id).map_err(CoreError::Invalid)?;
        let path = root.join(format!("{id}.md"));
        let mut ticket = Self::read_fresh(&root, id)?;
        if pictures.len() > files::LIMIT_PICTURES {
            return Err(CoreError::Invalid(format!("a call has at most {} pictures", files::LIMIT_PICTURES)));
        }
        let mut named: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, bytes) in pictures {
            let name = files::picture_file_name(name, bytes).map_err(CoreError::Invalid)?;
            named.push((name, bytes.clone()));
        }
        let folder = files::files_dir(&root, id);
        let existed = folder.exists();
        let mut existing: HashSet<String> = HashSet::new();
        if let Ok(entries) = std::fs::read_dir(&folder) {
            for entry in entries.flatten() {
                existing.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
        let mut names = Vec::new();
        for (name, _) in &named {
            let unique = files::unique_name(&existing, name);
            existing.insert(unique.clone());
            names.push(unique);
        }
        let now = self.now();
        f(&mut ticket, self, now, &names)?;
        ticket.updated = now;
        files::validate_ticket(&ticket).map_err(CoreError::Invalid)?;
        let text = files::render(&ticket);
        let cleanup = |written: &[PathBuf]| {
            for file in written {
                let _ = std::fs::remove_file(file);
            }
            if !existed {
                let _ = std::fs::remove_dir(&folder);
            }
        };
        let mut written: Vec<PathBuf> = Vec::new();
        if !named.is_empty() {
            std::fs::create_dir_all(&folder).map_err(|e| CoreError::Internal(format!("{e}: {}", folder.display())))?;
            for ((_, bytes), unique) in named.iter().zip(names.iter()) {
                let target = folder.join(unique);
                if let Err(error) = file_io_write(&target, bytes) {
                    cleanup(&written);
                    return Err(error);
                }
                written.push(target);
            }
        }
        if let Err(error) = atomic_write(&path, &text) {
            cleanup(&written);
            return Err(error);
        }
        self.reload(true)?;
        Ok(())
    }

    pub fn create(&self, body: &Value) -> Result<Value> {
        let invalid = |m: String| CoreError::Invalid(m);
        let map = body.as_object().ok_or_else(|| invalid("body must be a JSON object".into()))?;
        let title = map
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| invalid("title is required".into()))?
            .to_owned();
        let goal = match map.get("goal") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => return Err(invalid("goal must be a string".into())),
        };
        let project = match map.get("project") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
            Some(Value::String(_)) => None,
            Some(_) => return Err(invalid("project must be a project id or null".into())),
        };
        let done_when = match map.get("done_when") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => parse_done_when(value).map_err(invalid)?,
        };
        let optional = |key: &str| -> Result<Option<String>> {
            match map.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(invalid(format!("{key} must be a string"))),
            }
        };
        let agent = optional("agent")?;
        let model = optional("model")?;
        let effort = optional("effort")?;
        let run_in = match map.get("run_in") {
            None | Some(Value::Null) => files::DEFAULT_RUN_IN.to_owned(),
            Some(Value::String(text)) if files::RUN_INS.contains(&text.as_str()) => text.clone(),
            Some(_) => return Err(invalid("run_in must be checkout or worktree".into())),
        };

        let _guard = lock(&self.0.write);
        let root = self.root()?;
        let project_name = match &project {
            Some(pid) => Some(self.0.core.project(pid)?.name),
            None => None,
        };
        let mut index = Self::load_index(&root);
        let found = load(&root, &HashMap::new());
        Self::bump_index(&mut index, &found);
        let mut entry = match &project {
            Some(pid) => Self::ensure_project(&mut index, pid, project_name.as_deref().unwrap_or(""), &found),
            None => {
                index.global.key = "GEN".into();
                index.global.clone()
            }
        };
        if entry.key.is_empty() {
            entry.key = "GEN".into();
        }
        let mut number = entry.next.max(1);
        let id = loop {
            let candidate = format!("{}-{number}", entry.key);
            if !root.join(format!("{candidate}.md")).exists() && !found.tickets.contains_key(&candidate) {
                break candidate;
            }
            number += 1;
        };
        if let Some(pid) = &project {
            if let Some(slot) = index.projects.get_mut(pid) {
                slot.next = number + 1;
            }
        } else {
            index.global.next = number + 1;
        }
        let now = self.now();
        let ticket = Ticket {
            id: id.clone(),
            title,
            project: project.clone(),
            status: "todo".into(),
            needs_you: None,
            asked: None,
            question: String::new(),
            options: Vec::new(),
            recommended: None,
            images: Vec::new(),
            agent,
            model,
            effort,
            run_in,
            plan: None,
            worktree: None,
            branch: None,
            sessions: Vec::new(),
            created: now,
            updated: now,
            done_at: None,
            archived: None,
            goal,
            done_when,
            now: String::new(),
            decisions: Vec::new(),
            log: Vec::new(),
            other: Vec::new(),
            meta: Map::new(),
            path: root.join(format!("{id}.md")).to_string_lossy().into_owned(),
            revision: String::new(),
        };
        files::validate_ticket(&ticket).map_err(CoreError::Invalid)?;
        Self::save_index(&root, &index)?;
        let text = files::render(&ticket);
        atomic_write(&root.join(format!("{id}.md")), &text)?;
        self.reload(true)?;
        drop(_guard);
        self.detail(&id)
    }

    pub fn patch(&self, id: &str, body: &Value) -> Result<Value> {
        let map = body.as_object().ok_or_else(|| CoreError::Invalid("body must be a JSON object".into()))?;
        let revision = map.get("revision").and_then(Value::as_str).map(str::to_owned);
        let neighbour = |key: &str| match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(other)) => Ok(Some(other.clone())),
            Some(_) => Err(CoreError::Invalid(format!("{key} must be a ticket id"))),
        };
        let place = match (neighbour("before")?, neighbour("after")?) {
            (Some(_), Some(_)) => return Err(CoreError::Invalid("give before or after, not both".into())),
            (Some(other), None) => Some((other, false)),
            (None, Some(other)) => Some((other, true)),
            (None, None) => None,
        };
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        let old = Self::read_fresh(&root, id)?;
        let old_text = std::fs::read_to_string(root.join(format!("{id}.md")))
            .map_err(|e| CoreError::Internal(format!("{e}: {id}.md")))?;
        let old_order = Self::load_index(&root).order;
        if let Some((other, _)) = &place {
            // Checked before anything is written, so that a refused place does not leave half a move.
            let status = map.get("status").and_then(Value::as_str).unwrap_or(&old.status);
            if status != "todo" {
                return Err(CoreError::Invalid("only a To do ticket has a place in the list".into()));
            }
            if other != id && !Self::todo_order(&self.found(), &old_order).contains(other) {
                return Err(CoreError::conflict(format!("ticket {other} is no longer in To do")));
            }
        }
        // A new place alone leaves the ticket's file as it is.
        let edits = map.keys().any(|key| !matches!(key.as_str(), "before" | "after" | "revision"));
        if !edits && revision.as_ref().is_some_and(|revision| *revision != old.revision) {
            return Err(CoreError::conflict(format!("ticket {id} changed")));
        }
        let change = |ticket: &mut Ticket, _service: &Self, now: f64| {
            if let Some(revision) = &revision
                && ticket.revision != *revision
            {
                return Err(CoreError::conflict(format!("ticket {id} changed; revision {revision} is stale")));
            }
            if let Some(value) = map.get("title") {
                let title = value
                    .as_str()
                    .filter(|t| !t.trim().is_empty())
                    .ok_or_else(|| CoreError::Invalid("title must be a non-empty string".into()))?;
                ticket.title = title.to_owned();
            }
            if let Some(value) = map.get("goal") {
                ticket.goal =
                    value.as_str().ok_or_else(|| CoreError::Invalid("goal must be a string".into()))?.to_owned();
            }
            if let Some(value) = map.get("now") {
                ticket.now =
                    value.as_str().ok_or_else(|| CoreError::Invalid("now must be a string".into()))?.to_owned();
            }
            if let Some(value) = map.get("done_when") {
                ticket.done_when = parse_done_when(value).map_err(CoreError::Invalid)?;
            }
            if let Some(value) = map.get("status") {
                let status = value
                    .as_str()
                    .filter(|s| files::STATUSES.contains(s))
                    .ok_or_else(|| CoreError::Invalid("status must be todo, in_progress or done".into()))?
                    .to_owned();
                let old_status = ticket.status.clone();
                let had_review = ticket.needs_you.as_deref() == Some("review");
                let had_needs = ticket.needs_you.is_some();
                let mut entry = None;
                if status == "done" {
                    if old_status != "done" || had_needs {
                        ticket.needs_you = None;
                        ticket.asked = None;
                        ticket.question.clear();
                        ticket.options.clear();
                        ticket.recommended = None;
                        ticket.images.clear();
                        entry = Some(if had_review { "Accepted" } else { "Moved to Done" });
                    }
                    if old_status != "done" || ticket.done_at.is_none() {
                        ticket.done_at = Some(now);
                    }
                } else {
                    ticket.done_at = None;
                    if old_status != status {
                        entry = Some(match status.as_str() {
                            "todo" => "Moved to To do",
                            "in_progress" => "Moved to In progress",
                            _ => "",
                        });
                    }
                }
                if let Some(text) = entry.filter(|text| !text.is_empty()) {
                    ticket.log.push(LogEntry {
                        time: local_strftime("%Y-%m-%d %H:%M", now),
                        by: "user".into(),
                        text: text.into(),
                        images: Vec::new(),
                    });
                }
                ticket.status = status;
            }
            if let Some(value) = map.get("project") {
                ticket.project = match value {
                    Value::Null => None,
                    Value::String(pid) if pid.is_empty() => None,
                    Value::String(pid) => {
                        _service.0.core.project(pid)?;
                        Some(pid.clone())
                    }
                    _ => return Err(CoreError::Invalid("project must be a project id or null".into())),
                };
            }
            for (key, field) in
                [("agent", &mut ticket.agent), ("model", &mut ticket.model), ("effort", &mut ticket.effort)]
            {
                if let Some(value) = map.get(key) {
                    *field = match value {
                        Value::Null => None,
                        Value::String(text) => Some(text.clone()),
                        _ => return Err(CoreError::Invalid(format!("{key} must be a string or null"))),
                    };
                }
            }
            if let Some(value) = map.get("run_in") {
                let run_in = value
                    .as_str()
                    .filter(|r| files::RUN_INS.contains(r))
                    .ok_or_else(|| CoreError::Invalid("run_in must be checkout or worktree".into()))?;
                ticket.run_in = run_in.to_owned();
            }
            match map.get("archived") {
                None => {
                    // A ticket moved to a column is back on the board.
                    if map.contains_key("status") {
                        ticket.archived = None;
                    }
                }
                Some(Value::Bool(true)) => {
                    if let Some(session) = ticket.current_session()
                        && self.0.core.is_running(session)
                    {
                        return Err(CoreError::conflict(format!("ticket {id} has a busy session")));
                    }
                    if ticket.archived.is_none() {
                        ticket.archived = Some(now);
                        ticket.log.push(user_entry(now, "Archived"));
                    }
                }
                Some(Value::Bool(false)) => {
                    // A done ticket is also archived by its age, so it gets a new day on the board.
                    if ticket.status == "done" {
                        ticket.done_at = Some(now);
                    }
                    ticket.archived = None;
                    ticket.log.push(user_entry(now, "Restored"));
                }
                Some(_) => return Err(CoreError::Invalid("archived must be true or false".into())),
            }
            Ok(())
        };
        if edits {
            self.update_ticket_locked(id, change)?;
        }
        if let Some((other, after)) = &place {
            self.place_locked(&root, id, other, *after)?;
        }
        if place.is_some() || map.contains_key("status") || map.contains_key("archived") {
            let entry = Undo {
                revision: Self::read_fresh(&root, id)?.revision,
                text: old_text,
                order: old_order,
                order_after: Self::load_index(&root).order,
            };
            lock(&self.0.undo).insert(id.to_owned(), entry);
        }
        drop(_guard);
        if place.is_some() {
            self.publish_ids(vec![id.to_owned()]);
        }
        self.detail(id)
    }

    pub fn comment(&self, id: &str, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            return Err(CoreError::Invalid("text is required".into()));
        }
        files::check_limit("a log entry", text, files::LIMIT_LOG).map_err(CoreError::Invalid)?;
        self.append_log(id, "user", text, &[])
    }

    pub fn append_log(&self, id: &str, by: &str, text: &str, images: &[String]) -> Result<Value> {
        files::check_limit("a log entry", text, files::LIMIT_LOG).map_err(CoreError::Invalid)?;
        if images.len() > files::LIMIT_PICTURES {
            return Err(CoreError::Invalid(format!("a call has at most {} pictures", files::LIMIT_PICTURES)));
        }
        for image in images {
            files::safe_picture_name(image).map_err(CoreError::Invalid)?;
        }
        if by.trim().is_empty() {
            return Err(CoreError::Invalid("a log author is required".into()));
        }
        self.update_ticket(id, |ticket, _service, now| {
            ticket.log.push(LogEntry {
                time: local_strftime("%Y-%m-%d %H:%M", now),
                by: by.to_owned(),
                text: text.to_owned(),
                images: images.to_vec(),
            });
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn set_now(&self, id: &str, text: &str) -> Result<Value> {
        files::check_limit("Now", text, files::LIMIT_NOW).map_err(CoreError::Invalid)?;
        self.update_ticket(id, |ticket, _service, _now| {
            ticket.now = text.to_owned();
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn set_done_when(&self, id: &str, items: Vec<Check>) -> Result<Value> {
        files::validate_checks(&items).map_err(CoreError::Invalid)?;
        self.update_ticket(id, |ticket, _service, _now| {
            ticket.done_when = items;
            Ok(())
        })?;
        self.detail(id)
    }

    /// Mark the listed 1-based checklist items done; other items keep their state.
    pub fn set_checks(&self, id: &str, numbers: &[usize]) -> Result<Value> {
        if numbers.is_empty() {
            return Err(CoreError::Invalid("at least one checklist item number is required".into()));
        }
        self.update_ticket(id, |ticket, _service, _now| {
            for &number in numbers {
                let item = ticket
                    .done_when
                    .get_mut(number.saturating_sub(1))
                    .filter(|_| number >= 1)
                    .ok_or_else(|| CoreError::Invalid(format!("no checklist item {number}")))?;
                item.done = true;
            }
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn add_decision(&self, id: &str, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            return Err(CoreError::Invalid("decision text is required".into()));
        }
        files::check_limit("a decision", text, files::LIMIT_DECISION).map_err(CoreError::Invalid)?;
        self.update_ticket(id, |ticket, _service, now| {
            ticket.decisions.push(Decision { date: local_strftime("%Y-%m-%d", now), text: text.to_owned() });
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn set_question(
        &self,
        id: &str,
        kind: &str,
        question: &str,
        options: &[String],
        recommended: Option<usize>,
        images: &[String],
    ) -> Result<Value> {
        if !files::NEEDS_KINDS.contains(&kind) {
            return Err(CoreError::Invalid("kind must be decision, review or blocked".into()));
        }
        files::check_limit("the question", question, files::LIMIT_QUESTION).map_err(CoreError::Invalid)?;
        files::validate_options(options).map_err(CoreError::Invalid)?;
        if let Some(number) = recommended
            && (number == 0 || number > options.len())
        {
            return Err(CoreError::Invalid("recommended must be one of the options".into()));
        }
        if images.len() > files::LIMIT_PICTURES {
            return Err(CoreError::Invalid(format!("a call has at most {} pictures", files::LIMIT_PICTURES)));
        }
        for image in images {
            files::safe_picture_name(image).map_err(CoreError::Invalid)?;
        }
        let kind = kind.to_owned();
        let question = question.to_owned();
        let options = options.to_vec();
        let images = images.to_vec();
        self.update_ticket(id, |ticket, _service, now| {
            ticket.needs_you = Some(kind.clone());
            ticket.archived = None;
            ticket.asked = Some(now);
            ticket.question = question.clone();
            ticket.options = options.clone();
            ticket.recommended = recommended;
            ticket.images = images.clone();
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn clear_question(&self, id: &str) -> Result<Value> {
        self.update_ticket(id, |ticket, _service, _now| {
            ticket.needs_you = None;
            ticket.asked = None;
            ticket.question.clear();
            ticket.options.clear();
            ticket.recommended = None;
            ticket.images.clear();
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn link_session(&self, id: &str, session_id: &str) -> Result<Value> {
        self.0.core.session(session_id)?;
        self.update_ticket(id, |ticket, _service, _now| {
            ticket.sessions.retain(|s| s != session_id);
            ticket.sessions.push(session_id.to_owned());
            Ok(())
        })?;
        self.detail(id)
    }

    fn session_eligible(&self, session_id: &str) -> Option<bool> {
        let session = self.0.store.peek(|db| db.session(session_id)).ok().flatten()?;
        Some(session.kind == "user" && session.parent_id.is_none())
    }

    pub(super) fn session_can_use_tickets(&self, session_id: &str) -> bool {
        self.session_eligible(session_id).unwrap_or(false)
    }

    /// A ticket link to an existing chat, Manager, or child session is never acted on.
    pub(super) fn linked_to_ineligible_session(&self, session_id: &str) -> bool {
        self.session_eligible(session_id) == Some(false)
    }

    pub fn set_plan(&self, id: &str, plan: Option<&str>) -> Result<Value> {
        let plan = plan.map(str::to_owned);
        self.update_ticket(id, |ticket, _service, _now| {
            ticket.plan = plan.clone();
            Ok(())
        })?;
        self.detail(id)
    }

    pub fn set_location(&self, id: &str, worktree: Option<&str>, branch: Option<&str>) -> Result<Value> {
        let worktree = worktree.map(str::to_owned);
        let branch = branch.map(str::to_owned);
        self.update_ticket(id, |ticket, _service, _now| {
            ticket.worktree = worktree.clone();
            ticket.branch = branch.clone();
            Ok(())
        })?;
        self.detail(id)
    }

    /// `{id, title}` of the ticket whose current session is `session_id`, if any.
    pub fn ticket_for_session(&self, session_id: &str) -> Option<Value> {
        let found = self.found();
        if !found.tickets.values().any(|t| t.current_session() == Some(session_id))
            || !self.session_can_use_tickets(session_id)
        {
            return None;
        }
        let mut best: Option<&Ticket> = None;
        for ticket in found.tickets.values().filter(|t| t.current_session() == Some(session_id)) {
            let better = match best {
                None => true,
                Some(old) => {
                    let rank = |t: &Ticket| t.status == "in_progress";
                    rank(ticket) && !rank(old) || rank(ticket) == rank(old) && ticket.updated > old.updated
                }
            };
            if better {
                best = Some(ticket);
            }
        }
        best.map(|ticket| json!({"id": ticket.id, "title": ticket.title}))
    }

    /// Record a start, continue or answer after its prompt was accepted: link the session, move the ticket to
    /// In progress, optionally clear Needs you or a gone worktree, and log the answer and the fact.
    pub(super) fn record_turn(
        &self,
        id: &str,
        session_id: &str,
        new_session: bool,
        answered: Option<&str>,
        clear_question: QuestionClear,
        clear_location: bool,
    ) -> Result<Value> {
        let session_id = session_id.to_owned();
        let answered = answered.map(|text| {
            let full = format!("Answered: {text}");
            if full.chars().count() > files::LIMIT_LOG {
                let mut short: String = full.chars().take(files::LIMIT_LOG - 1).collect();
                short.push('…');
                short
            } else {
                full
            }
        });
        self.update_ticket(id, move |ticket, _service, now| {
            let first = ticket.sessions.is_empty();
            if ticket.current_session() != Some(session_id.as_str()) {
                ticket.sessions.retain(|s| s != &session_id);
                ticket.sessions.push(session_id.clone());
            }
            ticket.status = "in_progress".into();
            ticket.done_at = None;
            ticket.archived = None;
            let clear = match clear_question {
                QuestionClear::Never => false,
                QuestionClear::Always => true,
                QuestionClear::IfAsked(asked) => ticket.asked == asked,
            };
            if clear {
                ticket.needs_you = None;
                ticket.asked = None;
                ticket.question.clear();
                ticket.options.clear();
                ticket.recommended = None;
                ticket.images.clear();
            }
            if clear_location {
                ticket.worktree = None;
                ticket.branch = None;
            }
            let time = local_strftime("%Y-%m-%d %H:%M", now);
            if let Some(text) = &answered {
                ticket.log.push(LogEntry {
                    time: time.clone(),
                    by: "user".into(),
                    text: text.clone(),
                    images: Vec::new(),
                });
            }
            let fact = if first {
                "Started"
            } else if new_session {
                "Continued in a new session"
            } else {
                "Continued"
            };
            ticket.log.push(LogEntry { time, by: "nexus".into(), text: fact.into(), images: Vec::new() });
            Ok(())
        })?;
        self.detail(id)
    }

    /// Link this session as the ticket's current session, move it to In progress and log Started.
    pub fn take(&self, id: &str, session_id: &str) -> Result<Value> {
        self.0.core.session(session_id)?;
        {
            let _guard = lock(&self.0.write);
            let root = self.root()?;
            let mut ticket = Self::read_fresh(&root, id)?;
            if let Some(current) = ticket.current_session()
                && current != session_id
                && self.0.core.is_running(current)
            {
                return Err(CoreError::conflict(format!("ticket {id} has a busy session {current}")));
            }
            let busy_other = self
                .found()
                .tickets
                .values()
                .find(|other| {
                    other.id != ticket.id
                        && other.current_session() == Some(session_id)
                        && other.status == "in_progress"
                })
                .map(|other| other.id.clone());
            if let Some(other) = busy_other {
                return Err(CoreError::conflict(format!(
                    "session {session_id} already has ticket {other} in progress"
                )));
            }
            if ticket.current_session() != Some(session_id)
                || ticket.status != "in_progress"
                || ticket.archived.is_some()
            {
                let now = self.now();
                ticket.sessions.retain(|s| s != session_id);
                ticket.sessions.push(session_id.to_owned());
                ticket.status = "in_progress".into();
                ticket.done_at = None;
                ticket.archived = None;
                ticket.log.push(LogEntry {
                    time: local_strftime("%Y-%m-%d %H:%M", now),
                    by: "nexus".into(),
                    text: "Started".into(),
                    images: Vec::new(),
                });
                Self::write_ticket_locked(&root, ticket, now)?;
                self.reload(true)?;
            }
        }
        self.detail(id)
    }

    /// A handoff moves the link from the old session to the new one and logs Handed off.
    pub fn handoff_link(&self, old_session_id: &str, new_session_id: &str) -> Result<()> {
        self.0.core.session(new_session_id)?;
        if !self.session_can_use_tickets(new_session_id) {
            return Ok(());
        }
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        let ids: Vec<String> = self
            .found()
            .tickets
            .values()
            .filter(|ticket| ticket.current_session() == Some(old_session_id))
            .map(|ticket| ticket.id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let now = self.now();
        for id in &ids {
            let mut ticket = Self::read_fresh(&root, id)?;
            if ticket.current_session() != Some(old_session_id) {
                continue;
            }
            ticket.sessions.retain(|s| s != new_session_id);
            ticket.sessions.push(new_session_id.to_owned());
            ticket.log.push(LogEntry {
                time: local_strftime("%Y-%m-%d %H:%M", now),
                by: "nexus".into(),
                text: "Handed off".into(),
                images: Vec::new(),
            });
            Self::write_ticket_locked(&root, ticket, now)?;
        }
        self.reload(true)?;
        Ok(())
    }

    /// Archiving the current session of a ticket logs Session archived by nexus.
    pub fn session_archived(&self, session_ids: &[String]) -> Result<()> {
        let ids: HashSet<&str> = session_ids.iter().map(String::as_str).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        let tickets: Vec<String> = self
            .found()
            .tickets
            .values()
            .filter(|ticket| {
                ticket
                    .current_session()
                    .is_some_and(|sid| ids.contains(sid) && self.session_can_use_tickets(sid))
            })
            .map(|ticket| ticket.id.clone())
            .collect();
        if tickets.is_empty() {
            return Ok(());
        }
        let now = self.now();
        for id in &tickets {
            let mut ticket = Self::read_fresh(&root, id)?;
            if !ticket.current_session().is_some_and(|sid| ids.contains(sid)) {
                continue;
            }
            ticket.log.push(LogEntry {
                time: local_strftime("%Y-%m-%d %H:%M", now),
                by: "nexus".into(),
                text: "Session archived".into(),
                images: Vec::new(),
            });
            Self::write_ticket_locked(&root, ticket, now)?;
        }
        self.reload(true)?;
        Ok(())
    }

    /// Keep worktree and branch facts in step with the current session's directory. A project checkout clears
    /// both; only a ticket whose current session is `session_id` changes.
    pub fn set_directory_fact(&self, session_id: &str, worktree: Option<&str>, branch: Option<&str>) -> Result<()> {
        let worktree = worktree.filter(|w| !w.is_empty());
        let branch = worktree.and(branch.filter(|b| !b.is_empty()));
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        let tickets: Vec<String> = self
            .found()
            .tickets
            .values()
            .filter(|ticket| ticket.current_session() == Some(session_id))
            .map(|ticket| ticket.id.clone())
            .collect();
        let now = self.now();
        let mut written = false;
        for id in tickets {
            let mut ticket = Self::read_fresh(&root, &id)?;
            if ticket.current_session() != Some(session_id) {
                continue;
            }
            if ticket.worktree.as_deref() == worktree && ticket.branch.as_deref() == branch {
                continue;
            }
            ticket.worktree = worktree.map(str::to_owned);
            ticket.branch = branch.map(str::to_owned);
            Self::write_ticket_locked(&root, ticket, now)?;
            written = true;
        }
        if written {
            self.reload(true)?;
        }
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        files::check_id(id).map_err(CoreError::Invalid)?;
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        let path = root.join(format!("{id}.md"));
        if !path.is_file() {
            return Err(CoreError::NotFound(format!("no ticket {id}")));
        }
        if let Ok(ticket) = files::parse_file(&path, id)
            && let Some(session) = ticket.current_session()
            && self.0.core.is_running(session)
        {
            return Err(CoreError::conflict(format!("ticket {id} has a busy session")));
        }
        std::fs::remove_file(&path).map_err(|e| CoreError::Internal(format!("{e}: {}", path.display())))?;
        let folder = files::files_dir(&root, id);
        if folder.exists() {
            std::fs::remove_dir_all(&folder).map_err(|e| CoreError::Internal(format!("{e}: {}", folder.display())))?;
        }
        self.reload(true)?;
        Ok(())
    }

    // -- pictures ----------------------------------------------------------------------------------------------------

    pub fn picture_path(&self, id: &str, name: &str) -> Result<PathBuf> {
        let root = self.root()?;
        let path = files::picture_path(&root, id, name).map_err(CoreError::Invalid)?;
        let folder = files::files_dir(&root, id);
        let real_folder =
            std::fs::canonicalize(&folder).map_err(|_| CoreError::NotFound(format!("no pictures for ticket {id}")))?;
        let real = std::fs::canonicalize(&path)
            .map_err(|_| CoreError::NotFound(format!("no picture {name} for ticket {id}")))?;
        if !real.starts_with(&real_folder) || !real.is_file() {
            return Err(CoreError::Invalid("picture is not inside the ticket's folder".into()));
        }
        Ok(real)
    }

    pub fn picture(&self, id: &str, name: &str) -> Result<(Vec<u8>, &'static str)> {
        let path = self.picture_path(id, name)?;
        let bytes = std::fs::read(&path).map_err(|e| CoreError::Internal(format!("{e}: {}", path.display())))?;
        files::check_picture_size(&bytes).map_err(CoreError::Invalid)?;
        Ok((bytes, files::picture_mime(name)))
    }

    fn import_locked(&self, root: &Path, id: &str, pictures: &[(String, Vec<u8>)]) -> Result<Vec<String>> {
        if pictures.len() > files::LIMIT_PICTURES {
            return Err(CoreError::Invalid(format!("a call has at most {} pictures", files::LIMIT_PICTURES)));
        }
        let mut named = Vec::new();
        for (name, bytes) in pictures {
            let name = files::picture_file_name(name, bytes).map_err(CoreError::Invalid)?;
            named.push((name, bytes));
        }
        let folder = files::files_dir(root, id);
        if !root.join(format!("{id}.md")).is_file() {
            return Err(CoreError::NotFound(format!("no ticket {id}")));
        }
        std::fs::create_dir_all(&folder).map_err(|e| CoreError::Internal(format!("{e}: {}", folder.display())))?;
        let mut existing: HashSet<String> = HashSet::new();
        if let Ok(entries) = std::fs::read_dir(&folder) {
            for entry in entries.flatten() {
                existing.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
        let mut out = Vec::new();
        for (name, bytes) in named {
            let unique = files::unique_name(&existing, &name);
            file_io_write(&folder.join(&unique), bytes)?;
            existing.insert(unique.clone());
            out.push(unique);
        }
        self.publish_ids(vec![id.to_owned()]);
        Ok(out)
    }

    pub fn import_picture(&self, id: &str, name: &str, bytes: &[u8]) -> Result<String> {
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        files::check_id(id).map_err(CoreError::Invalid)?;
        let names = self.import_locked(&root, id, &[(name.to_owned(), bytes.to_vec())])?;
        Ok(names.into_iter().next().unwrap_or_default())
    }

    pub fn import_pictures(&self, id: &str, pictures: Vec<(String, Vec<u8>)>) -> Result<Vec<String>> {
        let _guard = lock(&self.0.write);
        let root = self.root()?;
        files::check_id(id).map_err(CoreError::Invalid)?;
        self.import_locked(&root, id, &pictures)
    }

    pub fn import_picture_path(&self, id: &str, path: &Path) -> Result<String> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
        let bytes = std::fs::read(path).map_err(|e| CoreError::Internal(format!("{e}: {}", path.display())))?;
        self.import_picture(id, &name, &bytes)
    }
}

fn file_io_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let io = |e: std::io::Error| CoreError::Internal(format!("{e}: {}", path.display()));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).map_err(io)
}
