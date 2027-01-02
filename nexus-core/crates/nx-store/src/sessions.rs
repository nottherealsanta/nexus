//! Sessions, their trees and snapshots, artifacts' records, deletion, the Manager's tables and preferences.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nx_base::ids::new_id;
use nx_base::time::now;
use nx_types::{Project, Role, Session, StoredMessage};
use rusqlite::types::Value as Sql;
use rusqlite::{Row, params_from_iter};
use serde_json::{Map, Value, json};

use crate::db::{Db, lock, marks, parse, text};
use crate::error::{Error, Result};
use crate::list_snapshots::{ListSnapshot, parse_list_snapshot};
use crate::projects::resolve;

pub const DELETE_BUDGET_MS: f64 = 15.0;
/// Children before parents. Large-row tables take small sub-batches, with rows over the byte threshold deleted
/// one at a time. Artifact rows stay for the final cascade so blob hashes cannot be lost.
/// `(table, batch, large column and its byte threshold)`.
type DeleteTable = (&'static str, usize, Option<(&'static str, i64)>);
const DELETE_TABLES: [DeleteTable; 16] = [
    ("turn_attempt", 200, None),
    ("turn_tool", 100, None),
    ("turn_request", 100, None),
    ("turn", 100, None),
    ("message", 20, Some(("parts", 65536))),
    ("event", 50, Some(("data", 16384))),
    ("search_final_answer", 200, None),
    ("prompt_history", 200, None),
    ("search_index", 5, None),
    ("session_snapshot", 1, None),
    ("wait_record", 200, None),
    ("bash_job", 200, None),
    ("session_diagnostics", 200, None),
    ("session_compaction", 200, None),
    ("session_usage", 200, None),
    ("manager_handle", 200, None),
];
const SNAPSHOT_PARSED_MAX: usize = 20000;

pub(crate) const LAST_USER_MESSAGE_AT: &str = "(select max(m.created) from message m where m.session_id = session.id and m.role = 'user' and m.notices is null) as last_user_message_at";
pub(crate) const RUN_STARTED_AT: &str = "(select max(t.started) from turn t where t.session_id = session.id and coalesce(json_extract(t.data, '$.notice'), 0) = 0 and coalesce((select m.notices from message m  where m.session_id = t.session_id and m.seq > t.start_seq and m.role = 'user'  order by m.seq limit 1), '') = '') as run_started_at";

/// The stored columns in the order `session_row` reads them: by position, since a lookup by name for every column
/// of every row is slow on a long list.
const SESSION_COLUMNS: &str = "session.id, session.project_id, session.directory, session.title, session.model, \
    session.permission, session.created, session.updated, session.effort, session.agent, \
    session.parent_id, session.parent_call_id, session.launched_by, session.disabled_tools, \
    session.archived, session.revision, session.continued_from, session.kind, session.topic, \
    session.topic_seq, session.fork, session.report_to, session.report_pending, session.carried_to, \
    session.resume_marker";

fn session_sql(rest: &str) -> String {
    format!("select {SESSION_COLUMNS}, {LAST_USER_MESSAGE_AT}, {RUN_STARTED_AT} from session{rest}")
}

fn session_row(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        project_id: row.get(1)?,
        directory: row.get(2)?,
        title: row.get(3)?,
        model: row.get(4)?,
        permission: row.get(5)?,
        created: row.get(6)?,
        updated: row.get(7)?,
        effort: row.get(8)?,
        agent: row.get(9)?,
        parent_id: row.get(10)?,
        parent_call_id: row.get(11)?,
        launched_by: row.get(12)?,
        disabled_tools: row.get(13)?,
        archived: row.get(14)?,
        revision: row.get(15)?,
        continued_from: row.get(16)?,
        kind: row.get(17)?,
        topic: row.get(18)?,
        topic_seq: row.get(19)?,
        fork: row.get(20)?,
        report_to: row.get(21)?,
        report_pending: row.get(22)?,
        carried_to: row.get(23)?,
        resume_marker: row.get(24)?,
        last_user_message_at: row.get(25)?,
        run_started_at: row.get(26)?,
    })
}

/// SQL for a session-list archive filter (`exclude`, `only` or `include`).
pub(crate) fn archive_clause(mode: &str) -> Result<&'static str> {
    match mode {
        "exclude" => Ok(" and archived = 0"),
        "only" => Ok(" and archived = 1"),
        "include" => Ok(""),
        _ => Err(Error::value("archived must be 'exclude', 'only' or 'include'")),
    }
}

fn time_ns() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

fn sorted_tools(tools: &[String]) -> String {
    let unique: BTreeSet<&String> = tools.iter().collect();
    text(&json!(unique))
}

/// The arguments of `create_session`.
#[derive(Clone, Debug)]
pub struct NewSession {
    pub title: String,
    pub agent: String,
    pub model: String,
    pub permission: String,
    pub effort: Option<String>,
    pub parent: Option<Session>,
    pub parent_call_id: Option<String>,
    pub launched_by: String,
    pub disabled_tools: Vec<String>,
    pub snapshot: Option<Value>,
    pub directory: Option<String>,
    pub continued_from: Option<String>,
    pub kind: String,
    pub fork: Option<Value>,
    /// A fork's copy of its parent's messages, stored as its first messages in the same transaction (original
    /// `created`, `delivery` and `origin` kept; not search-indexed again, the parent's copy is).
    pub inherit: Vec<StoredMessage>,
}

impl NewSession {
    pub fn new(title: impl Into<String>, agent: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            agent: agent.into(),
            model: String::new(),
            permission: "allow".into(),
            effort: None,
            parent: None,
            parent_call_id: None,
            launched_by: "user".into(),
            disabled_tools: Vec::new(),
            snapshot: None,
            directory: None,
            continued_from: None,
            kind: "user".into(),
            fork: None,
            inherit: Vec::new(),
        }
    }
}

/// The fields `update_session` may change; `None` leaves one alone, an empty `effort` clears it.
#[derive(Clone, Debug, Default)]
pub struct SessionUpdate {
    pub title: Option<String>,
    pub model: Option<String>,
    pub permission: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub directory: Option<String>,
    pub disabled_tools: Option<Vec<String>>,
    pub expected_revision: Option<i64>,
}

impl Db {
    pub fn create_session(&self, project: &Project, new: NewSession) -> Result<Session> {
        let at = now();
        let directory = match new.directory.clone().filter(|d| !d.is_empty()) {
            Some(directory) => directory,
            None => match &new.parent {
                Some(parent) => parent.directory.clone(),
                None => project.path.clone(),
            },
        };
        if !matches!(new.kind.as_str(), "user" | "manager" | "btw" | "chat") {
            return Err(Error::value("kind must be 'user', 'manager', 'btw' or 'chat'"));
        }
        let last_user = new
            .inherit
            .iter()
            .filter(|m| m.message.role == Role::User && m.notices.is_empty())
            .map(|m| m.created)
            .reduce(f64::max);
        let session = Session {
            id: new_id("ses"),
            project_id: project.id.clone(),
            directory,
            title: new.title,
            model: new.model,
            permission: new.permission,
            created: at,
            updated: at,
            effort: new.effort,
            agent: new.agent,
            parent_id: new.parent.map(|p| p.id),
            parent_call_id: new.parent_call_id,
            launched_by: new.launched_by,
            disabled_tools: sorted_tools(&new.disabled_tools),
            archived: 0,
            revision: 1,
            continued_from: new.continued_from,
            kind: new.kind,
            topic: None,
            topic_seq: 0,
            fork: new.fork.as_ref().map(text),
            report_to: None,
            report_pending: 0,
            carried_to: None,
            resume_marker: None,
            last_user_message_at: last_user,
            run_started_at: None,
        };
        self.transaction(|| {
            let s = &session;
            self.exec(
                "insert into session (id, project_id, directory, title, model, permission, created, updated, effort, agent, parent_id, parent_call_id, launched_by, disabled_tools, continued_from, kind, fork) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                rusqlite::params![s.id, s.project_id, s.directory, s.title, s.model, s.permission, at, at, s.effort,
                    s.agent, s.parent_id, s.parent_call_id, s.launched_by, s.disabled_tools, s.continued_from, s.kind,
                    s.fork],
            )?;
            if let Some(snapshot) = &new.snapshot {
                self.exec(
                    "insert into session_snapshot (session_id, data, created, version) values (?, ?, ?, ?)",
                    (&s.id, text(snapshot), at, time_ns()),
                )?;
            }
            for (seq, item) in new.inherit.iter().enumerate() {
                let parts = item.message.to_json();
                let notices = (!item.notices.is_empty()).then(|| text(&json!(item.notices)));
                self.exec(
                    "insert into message (id, session_id, seq, role, parts, created, event_id, origin, delivery, notices) values (?, ?, ?, ?, ?, ?, null, ?, ?, ?)",
                    rusqlite::params![new_id("msg"), s.id, seq as i64 + 1, item.message.role.as_str(),
                        text(&parts["parts"]), item.created, item.origin, item.delivery, notices],
                )?;
            }
            self.exec("update project set updated = ? where id = ?", (at, &project.id))?;
            self.exec("insert into session_diagnostics (session_id, migrated) values (?, 1)", [&s.id])?;
            self.index_title(&s.id, &s.title)
        })?;
        if !matches!(session.kind.as_str(), "user" | "manager") {
            lock(&self.shared.hidden).insert(session.id.clone());
        }
        Ok(session)
    }

    pub fn snapshot(&self, session_id: &str) -> Result<Option<Value>> {
        let data: Option<String> =
            self.one("select data from session_snapshot where session_id = ?", [session_id], |r| r.get(0))?;
        data.map(|d| parse(&d)).transpose()
    }

    /// Parsed snapshots by session id (sessions without one are absent), for list views: without the prompts and
    /// tool definitions, which `snapshot` has. Unchanged snapshots are neither read nor parsed again.
    pub fn snapshots_shared(&self, session_ids: &[String]) -> Result<HashMap<String, Arc<ListSnapshot>>> {
        let mut out = HashMap::new();
        for chunk in session_ids.chunks(500) {
            let versions: Vec<(String, i64)> = self.rows(
                &format!(
                    "select session_id, version from session_snapshot where session_id in ({})",
                    marks(chunk.len())
                ),
                params_from_iter(chunk),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut stale = Vec::new();
            {
                let cache = lock(&self.shared.snapshots);
                for (id, version) in versions {
                    match cache.get(&id, version) {
                        Some(snapshot) => {
                            out.insert(id, snapshot);
                        }
                        None => stale.push(id),
                    }
                }
            }
            if stale.is_empty() {
                continue;
            }
            let mut statement = self.conn.prepare_cached(&format!(
                "select session_id, data, version from session_snapshot where session_id in ({})",
                marks(stale.len())
            ))?;
            let mut rows = statement.query(params_from_iter(&stale))?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let data: String = row.get(1)?;
                let version = row.get(2)?;
                // Unparsable is absent: the per-session path raises the error where it is handled.
                let Ok(parsed) = parse_list_snapshot(&data) else { continue };
                let kept = lock(&self.shared.snapshots).insert(id.clone(), version, parsed, SNAPSHOT_PARSED_MAX);
                out.insert(id, kept);
            }
        }
        Ok(out)
    }

    /// Every session's child ids (by `created`) and its newest continuation.
    #[allow(clippy::type_complexity)]
    pub fn session_links(&self) -> Result<(HashMap<String, Vec<String>>, HashMap<String, String>)> {
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        let mut continued = HashMap::new();
        let rows: Vec<(String, Option<String>, Option<String>)> =
            self.rows(
                "select id, parent_id, continued_from from session where parent_id is not null or continued_from is not null order by created, rowid",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
        for (id, parent, from) in rows {
            if let Some(parent) = parent {
                children.entry(parent).or_default().push(id.clone());
            }
            if let Some(from) = from {
                continued.insert(from, id);
            }
        }
        Ok((children, continued))
    }

    pub fn set_snapshot(&self, session_id: &str, snapshot: &Value) -> Result<()> {
        self.exec(
            "insert into session_snapshot (session_id, data, created, version) values (?, ?, ?, ?) on conflict(session_id) do update set data = excluded.data, version = excluded.version",
            (session_id, text(snapshot), now(), time_ns()),
        )?;
        Ok(())
    }

    /// Sessions of one project or all. `archived` is `include`, `exclude` or `only`; `kind` `None` means every
    /// kind.
    pub fn sessions(&self, project_id: Option<&str>, archived: &str, kind: Option<&str>) -> Result<Vec<Session>> {
        let mut clause = archive_clause(archived)?.to_owned();
        if let Some(kind) = kind {
            if !matches!(kind, "user" | "manager" | "detached" | "btw" | "chat") {
                return Err(Error::value("invalid session kind"));
            }
            clause.push_str(&format!(" and kind = '{kind}'"));
        }
        match project_id.filter(|p| !p.is_empty()) {
            Some(project) => self.rows(
                &session_sql(&format!(" where project_id = ?{clause} order by updated desc")),
                [project],
                session_row,
            ),
            None => self.rows(&session_sql(&format!(" where 1{clause} order by updated desc")), [], session_row),
        }
    }

    pub fn session(&self, session_id: &str) -> Result<Option<Session>> {
        self.one(&session_sql(" where id = ?"), [session_id], session_row)
    }

    pub fn children(&self, session_id: &str, archived: &str) -> Result<Vec<Session>> {
        let clause = archive_clause(archived)?;
        self.rows(&session_sql(&format!(" where parent_id = ?{clause} order by created")), [session_id], session_row)
    }

    /// The session and all of its descendants, root first.
    pub fn tree_ids(&self, session_id: &str) -> Result<Vec<String>> {
        self.rows(
            "with recursive tree(id, depth) as (select id, 0 from session where id = ? union all select s.id, tree.depth + 1 from session s join tree on s.parent_id = tree.id) select id from tree order by depth, id",
            [session_id],
            |r| r.get(0),
        )
    }

    /// Unarchived root ids whose whole tree last changed before `before`, oldest first.
    pub fn stale_root_sessions(&self, before: f64, limit: usize, exclude: &[String]) -> Result<Vec<String>> {
        // Stay below SQLite builds that cap host parameters at 999.
        let skip: Vec<&String> = exclude.iter().collect::<BTreeSet<_>>().into_iter().take(900).collect();
        let clause = if skip.is_empty() { String::new() } else { format!(" and id not in ({})", marks(skip.len())) };
        let mut values = vec![Sql::from(before)];
        values.extend(skip.into_iter().map(|s| Sql::from(s.clone())));
        values.push((limit as i64).into());
        values.push(before.into());
        self.rows(
            &format!(
                "with recursive candidates(id) as ( select id from session where parent_id is null and archived = 0 and kind in ('user', 'manager') and updated < ?{clause} order by updated limit ?), tree(root, id, updated) as ( select c.id, c.id, s.updated from candidates c join session s on s.id = c.id union all select tree.root, s.id, s.updated from session s join tree on s.parent_id = tree.id) select root from tree group by root having max(updated) < ? order by max(updated), root"
            ),
            params_from_iter(values),
            |r| r.get(0),
        )
    }

    /// `(id, parent_id)` for the session and its descendants.
    pub fn tree_members(&self, session_id: &str) -> Result<Vec<(String, Option<String>)>> {
        self.rows(
            "with recursive tree(id, parent_id) as (select id, parent_id from session where id = ? union all select s.id, s.parent_id from session s join tree on s.parent_id = tree.id) select id, parent_id from tree",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Atomically set archive state for a whole tree; returns `(tree ids, changed)`. Unarchiving counts as
    /// activity.
    pub fn set_tree_archived(&self, session_id: &str, archived: bool) -> Result<(Vec<String>, bool)> {
        let ids = self.tree_ids(session_id)?;
        if ids.is_empty() {
            return Ok((ids, false));
        }
        let marks = marks(ids.len());
        let changed = self.transaction(|| {
            let states: Vec<i64> = self.rows(
                &format!("select archived from session where id in ({marks})"),
                params_from_iter(&ids),
                |r| r.get(0),
            )?;
            let changed = states.iter().any(|a| (*a != 0) != archived);
            if changed && archived {
                self.exec(
                    &format!("update session set archived = 1, revision = revision + 1 where id in ({marks})"),
                    params_from_iter(&ids),
                )?;
            } else if changed {
                let mut values = vec![Sql::from(now())];
                values.extend(ids.iter().map(|i| Sql::from(i.clone())));
                self.exec(
                    &format!(
                        "update session set archived = 0, updated = ?, revision = revision + 1 where id in ({marks})"
                    ),
                    params_from_iter(values),
                )?;
            }
            Ok(changed)
        })?;
        Ok((ids, changed))
    }

    /// Ids from the parent up to the root.
    pub fn ancestors(&self, session_id: &str) -> Result<Vec<String>> {
        self.rows(
            "with recursive up(id, parent_id, depth) as ( select id, parent_id, 0 from session where id = ? union all select s.id, s.parent_id, up.depth + 1 from session s join up on s.id = up.parent_id) select id from up where depth > 0 order by depth",
            [session_id],
            |r| r.get(0),
        )
    }

    pub fn descendants(&self, session_id: &str) -> Result<Vec<Session>> {
        self.rows(
            &format!(
                "with recursive down(id) as (select id from session where parent_id = ? union all select s.id from session s join down on s.parent_id = down.id) select {SESSION_COLUMNS}, {LAST_USER_MESSAGE_AT}, {RUN_STARTED_AT} from session join down using (id) order by created"
            ),
            [session_id],
            session_row,
        )
    }

    /// Record (or clear, with `None`) a child's pending finished-report route.
    pub fn set_report_pending(&self, session_id: &str, parent_id: Option<&str>) -> Result<()> {
        self.exec(
            "update session set report_to = ?, report_pending = ? where id = ?",
            (parent_id, i64::from(parent_id.is_some()), session_id),
        )?;
        Ok(())
    }

    /// `(child_id, parent_id)` for undelivered finished reports.
    pub fn pending_reports(&self) -> Result<Vec<(String, String)>> {
        self.rows(
            "select id, report_to from session where report_pending = 1 and report_to is not null order by created, rowid",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    pub fn set_resume_marker(&self, session_id: &str, with_id: &str, report_to: Option<&str>) -> Result<()> {
        let marker = text(&json!({"with": with_id, "report_to": report_to}));
        self.exec("update session set resume_marker = ? where id = ?", (marker, session_id))?;
        Ok(())
    }

    pub fn clear_resume_marker(&self, session_id: &str) -> Result<()> {
        self.exec("update session set resume_marker = null where id = ?", [session_id])?;
        Ok(())
    }

    /// Clear resume markers on the session and its descendants.
    pub fn clear_resume_markers(&self, session_id: &str) -> Result<()> {
        self.exec(
            "with recursive tree(id) as (select id from session where id = ? union all select s.id from session s join tree on s.parent_id = tree.id) update session set resume_marker = null where id in (select id from tree)",
            [session_id],
        )?;
        Ok(())
    }

    pub fn update_session(&self, session_id: &str, update: SessionUpdate) -> Result<Option<Session>> {
        let mut sets: Vec<(&str, Sql)> = Vec::new();
        for (name, value) in [
            ("title", &update.title),
            ("model", &update.model),
            ("permission", &update.permission),
            ("agent", &update.agent),
        ] {
            if let Some(value) = value {
                sets.push((name, value.clone().into()));
            }
        }
        match update.effort.as_deref() {
            Some("") => sets.push(("effort", Sql::Null)), // "" clears it back to the default
            Some(effort) => sets.push(("effort", effort.to_owned().into())),
            None => {}
        }
        if let Some(directory) = &update.directory {
            sets.push(("directory", resolve(directory)?.to_string_lossy().into_owned().into()));
        }
        if let Some(tools) = &update.disabled_tools {
            sets.push(("disabled_tools", sorted_tools(tools).into()));
        }
        if !sets.is_empty() {
            let columns: Vec<String> = sets.iter().map(|(name, _)| format!("{name} = ?")).collect();
            let mut sql =
                format!("update session set {}, updated = ?, revision = revision + 1 where id = ?", columns.join(", "));
            let mut values: Vec<Sql> = sets.into_iter().map(|(_, value)| value).collect();
            values.push(now().into());
            values.push(session_id.to_owned().into());
            if let Some(revision) = update.expected_revision {
                sql.push_str(" and revision = ?");
                values.push(revision.into());
            }
            let changed = self.transaction(|| {
                if self.exec(&sql, params_from_iter(values))? == 0 {
                    return Ok(false);
                }
                if let Some(title) = &update.title {
                    self.index_title(session_id, title)?;
                }
                Ok(true)
            })?;
            if !changed {
                return Ok(None);
            }
        }
        self.session(session_id)
    }

    /// The running turn whose tool call this is.
    pub fn running_tool_turn(&self, session_id: &str, call_id: &str) -> Result<Option<String>> {
        self.rows(
            "select x.turn_id from turn_tool x join turn t on t.id = x.turn_id \
             where x.session_id = ? and x.call_id = ? and t.status = 'running' order by x.started desc limit 1",
            (session_id, call_id),
            |row| row.get(0),
        )
        .map(|rows| rows.into_iter().next())
    }

    /// A fork's facts, rewritten as its budget is used.
    pub fn set_fork_info(&self, session_id: &str, fork: &Value) -> Result<()> {
        let fork = nx_base::json::py_dumps(fork, &nx_base::json::PyOptions::default());
        self.exec("update session set fork = ? where id = ?", (fork, session_id))?;
        Ok(())
    }

    pub fn add_artifact(
        &self,
        session_id: &str,
        sha: &str,
        mime: &str,
        name: &str,
        size: i64,
        source: &str,
    ) -> Result<Value> {
        let (id, created) = (new_id("art"), now());
        self.exec(
            "insert into artifact (id, session_id, sha, mime, name, bytes, source, created) values (?, ?, ?, ?, ?, ?, ?, ?)",
            (&id, session_id, sha, mime, name, size, source, created),
        )?;
        Ok(json!({"id": id, "session_id": session_id, "sha": sha, "mime": mime, "name": name, "bytes": size,
                  "source": source, "created": created}))
    }

    pub fn artifact(&self, artifact_id: &str) -> Result<Option<Map<String, Value>>> {
        self.map("select * from artifact where id = ?", [artifact_id])
    }

    pub fn artifacts(&self, session_id: &str) -> Result<Vec<Map<String, Value>>> {
        self.maps("select * from artifact where session_id = ? order by created, rowid", [session_id])
    }

    /// Those of `shas` that no artifact record names any more.
    pub fn orphan_blobs(&self, shas: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for sha in shas.iter().collect::<BTreeSet<_>>() {
            if !self.exists("select 1 from artifact where sha = ? limit 1", [sha])? {
                out.push(sha.clone());
            }
        }
        Ok(out)
    }

    /// Delete per-session rows for one writer job, stopping after `budget_ms`; returns whether any are left.
    /// Progress is kept per session set and advances only after the transaction commits.
    pub fn delete_session_rows(&self, session_ids: &[String], budget_ms: f64) -> Result<bool> {
        if budget_ms < 0.0 {
            return Err(Error::value("budget_ms must not be negative"));
        }
        let ids: Vec<String> = session_ids.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect();
        if ids.is_empty() {
            return Ok(false);
        }
        // Keep checkpoints off the writer's back while a long delete is in progress.
        lock(&self.shared.checkpoint).quiet_until = Some(Instant::now() + Duration::from_secs(2));
        let (mut index, mut table_index, mut phase) =
            self.delete_progress.borrow().get(&ids).copied().unwrap_or((0, 0, 0));
        let deadline = Instant::now() + Duration::from_secs_f64((budget_ms / 1000.0).min(3600.0));
        let mut worked = false;
        self.transaction(|| {
            while index < ids.len() {
                if worked && Instant::now() >= deadline {
                    break;
                }
                let Some(&(table, batch, large)) = DELETE_TABLES.get(table_index) else {
                    (index, table_index, phase) = (index + 1, 0, 0);
                    continue;
                };
                let session = &ids[index];
                let pick =
                    format!("delete from {table} where rowid in (select rowid from {table} where session_id = ?");
                let deleted = if table == "search_index" {
                    self.delete_search_index("session_id = ?", &[session], Some(batch))?
                } else {
                    match large {
                        None => self.exec(&format!("{pick} limit ?)"), (session, batch as i64))?,
                        Some((column, threshold)) if phase == 0 => self.exec(
                            &format!("{pick} and length({column}) <= ? limit ?)"),
                            (session, threshold, batch as i64),
                        )?,
                        Some((column, threshold)) => {
                            self.exec(&format!("{pick} and length({column}) > ? limit 1)"), (session, threshold))?
                        }
                    }
                };
                worked = true;
                if table == "session_snapshot" {
                    table_index += 1;
                } else if large.is_some() {
                    if phase == 0 {
                        if deleted < batch {
                            phase = 1;
                        }
                    } else if deleted == 0 {
                        (table_index, phase) = (table_index + 1, 0);
                    }
                } else if deleted < batch {
                    table_index += 1;
                }
            }
            Ok(())
        })?;
        let left = index < ids.len();
        let mut progress = self.delete_progress.borrow_mut();
        if left {
            progress.insert(ids, (index, table_index, phase));
        } else {
            progress.remove(&ids);
        }
        Ok(left)
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool> {
        let deleted = self.transaction(|| {
            self.exec("update session set continued_from = null where continued_from = ?", [session_id])?;
            self.exec("update handoff set to_session_id = null where to_session_id = ?", [session_id])?;
            self.exec("delete from handoff where session_id = ?", [session_id])?;
            self.delete_search_index("session_id = ?", &[session_id], None)?;
            self.exec("delete from search_final_answer where session_id = ?", [session_id])?;
            Ok(self.exec("delete from session where id = ?", [session_id])? > 0)
        })?;
        lock(&self.shared.hidden).remove(session_id);
        Ok(deleted)
    }

    /// Store a session's one-sentence topic and index it; does not touch `updated`. False for an unknown
    /// session.
    pub fn set_topic(&self, session_id: &str, topic: &str, seq: i64) -> Result<bool> {
        let topic: String =
            topic.split(nx_base::compat::is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        self.transaction(|| {
            let stored = (!topic.is_empty()).then_some(&topic);
            if self.exec("update session set topic = ?, topic_seq = ? where id = ?", (stored, seq, session_id))? == 0 {
                return Ok(false);
            }
            self.delete_search_index("session_id = ? and kind = 'topic'", &[session_id], None)?;
            if !topic.is_empty() {
                self.insert_search_index(session_id, "topic", &topic, None)?;
            }
            Ok(true)
        })
    }

    pub fn last_message_seq(&self, session_id: &str) -> Result<i64> {
        self.scalar("select coalesce(max(seq), 0) from message where session_id = ?", [session_id])
    }

    pub fn has_messages(&self, session_id: &str) -> Result<bool> {
        self.exists("select 1 from message where session_id = ? limit 1", [session_id])
    }

    /// Persisted spoken handles, `{session_id: handle}`.
    pub fn handles(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .rows("select session_id, handle from manager_handle", [], |r| Ok((r.get(0)?, r.get(1)?)))?
            .into_iter()
            .collect())
    }

    pub fn save_handle(&self, session_id: &str, handle: &str) -> Result<()> {
        self.exec("insert or ignore into manager_handle (session_id, handle) values (?, ?)", (session_id, handle))?;
        Ok(())
    }

    /// One row for every Manager act (Nex's default for callers that predate named agents).
    #[allow(clippy::too_many_arguments)]
    pub fn add_audit(
        &self,
        tool: &str,
        target: Option<&str>,
        heard: Option<&str>,
        ok: bool,
        result: &str,
        episode_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> Result<i64> {
        self.add_audit_for("nex", tool, target, heard, ok, result, episode_id, turn_id)
    }

    /// One row for every Manager act, with the General agent that did it.
    #[allow(clippy::too_many_arguments)]
    pub fn add_audit_for(
        &self,
        agent: &str,
        tool: &str,
        target: Option<&str>,
        heard: Option<&str>,
        ok: bool,
        result: &str,
        episode_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> Result<i64> {
        self.add_audit_for_chain(agent, tool, target, heard, ok, result, episode_id, turn_id, None)
    }

    /// One row for every Manager act, with the agent that did it and the request path when asked.
    #[allow(clippy::too_many_arguments)]
    pub fn add_audit_for_chain(
        &self,
        agent: &str,
        tool: &str,
        target: Option<&str>,
        heard: Option<&str>,
        ok: bool,
        result: &str,
        episode_id: Option<&str>,
        turn_id: Option<&str>,
        chain: Option<&str>,
    ) -> Result<i64> {
        let result: String = result.chars().take(2000).collect();
        self.exec(
            "insert into manager_audit (time, episode_id, turn_id, agent, chain, tool, target, heard, ok, result) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (now(), episode_id, turn_id, agent, chain, tool, target, heard, i64::from(ok), result),
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn audit(&self, limit: usize, tool: Option<&str>) -> Result<Vec<Map<String, Value>>> {
        let mut sql = "select * from manager_audit".to_owned();
        let mut values: Vec<Sql> = Vec::new();
        if let Some(tool) = tool.filter(|t| !t.is_empty()) {
            sql.push_str(" where tool = ?");
            values.push(tool.to_owned().into());
        }
        sql.push_str(" order by id desc limit ?");
        values.push((limit as i64).into());
        let mut rows = self.maps(&sql, params_from_iter(values))?;
        for row in &mut rows {
            let ok = row.get("ok").and_then(Value::as_i64).unwrap_or(0) != 0;
            row.insert("ok".into(), ok.into());
            if row.get("agent").is_none_or(Value::is_null) {
                row.insert("agent".into(), json!("nex"));
            }
        }
        Ok(rows)
    }

    /// The newest session that started from this one's handoff.
    pub fn continuation_of(&self, session_id: &str) -> Result<Option<String>> {
        self.one(
            "select id from session where continued_from = ? order by created desc, rowid desc limit 1",
            [session_id],
            |r| r.get(0),
        )
    }

    /// A machine-wide value, or `None` when it was never set.
    pub fn preference(&self, name: &str) -> Result<Option<String>> {
        Ok(self.one("select value from preference where name = ?", [name], |r| r.get(0))?.flatten())
    }

    /// Every preference whose name starts with `prefix`, in insertion order.
    pub fn preferences_with_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        self.rows(
            "select name, value from preference where substr(name, 1, ?) = ? order by rowid",
            (prefix.len() as i64, prefix),
            |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())),
        )
    }

    /// Set a value, or remove it when `value` is `None`.
    pub fn set_preference(&self, name: &str, value: Option<&str>) -> Result<()> {
        match value {
            None => self.exec("delete from preference where name = ?", [name])?,
            Some(value) => self.exec(
                "insert into preference (name, value) values (?, ?) on conflict(name) do update set value = excluded.value",
                (name, value),
            )?,
        };
        Ok(())
    }
}
