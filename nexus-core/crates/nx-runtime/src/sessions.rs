//! Sessions: their JSON, creation, forks, updates, notices, archive and deletion.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::ops::Index;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use nx_config::agents;
use nx_config::hooks::{HookRunner, config_hooks};
use nx_files::workspace as workspace_control;
use nx_store::{ListSnapshot, NewSession as StoreNewSession, SessionUpdate};
use nx_types::{CoreError, Image, Message, NewSession, Part, Project, Role, Session, Text, snapshot as snapshots};

use crate::Runtime;
use crate::common::{CoreResult, config_values, internal, invalid, message_json, now, resolved, strings};
use crate::preferences::check_provider;
use crate::registry::{check_tool_names, effective_tool_names, enabled_names, is_child, registry_specs};
use crate::snapshots::{Build, extras};

const WORKTREE_NOTICE: &str = "[Nexus notice: start in a worktree]";
const SKILL_PREFIX: &str = "skill:";
const MCP_PREFIX: &str = "mcp:";

/// The per-session lookups `sessions_json` reads once.
#[derive(Default)]
pub struct Batch {
    children: HashMap<String, Vec<String>>,
    continued: HashMap<String, String>,
    snapshots: HashMap<String, Arc<ListSnapshot>>,
    handoffs: HashMap<String, Map<String, Value>>,
    stopped: HashMap<String, Vec<Value>>,
    /// Each directory with its links resolved; many sessions share one.
    directories: HashMap<String, String>,
    /// Running background bash jobs in each session and its descendants.
    running_shells: HashMap<String, i64>,
}

/// A session's snapshot: the stored one, or the part of it lists keep.
enum Found<'a> {
    Stored(Value),
    Listed(&'a ListSnapshot),
}

impl Index<&str> for Found<'_> {
    type Output = Value;

    fn index(&self, key: &str) -> &Value {
        match self {
            Self::Stored(snapshot) => &snapshot[key],
            Self::Listed(snapshot) => &snapshot[key],
        }
    }
}

/// Everything about a new session that is decided before it is written.
struct Plan {
    fields: StoreNewSession,
    snapshot: Value,
}

struct Planned {
    model: Option<String>,
    permission: Option<String>,
    effort: Option<String>,
    agent: String,
    disabled_tools: Option<Vec<String>>,
    directory: String,
    snapshot: Value,
    parent: Option<Session>,
}

fn external(reference: &str) -> bool {
    matches!(reference.split('/').next(), Some("claude-code" | "agy"))
}

fn user_text(text: impl Into<String>) -> Message {
    Message::new(Role::User, vec![Part::Text(Text::new(text))])
}

fn plain_tools(names: &[String]) -> HashSet<&str> {
    names.iter().map(String::as_str).filter(|n| !n.starts_with(SKILL_PREFIX) && !n.starts_with(MCP_PREFIX)).collect()
}

/// The nudge a session started with the worktree switch gets before the user's first message.
pub fn worktree_notice(offer: &Value) -> String {
    let text = |key: &str| offer[key].as_str().unwrap_or_default();
    let base = match offer["branch"].as_str().filter(|b| !b.is_empty()) {
        Some(branch) => format!("{branch} at {}", text("head")),
        None => text("head").to_owned(),
    };
    format!(
        "{WORKTREE_NOTICE} The user asked for this session to work in a new Git worktree. Before you change \
         anything, create one for this task with the `worktree` tool (choose a short branch name that describes \
         the task; base it on {base}) and move into it with `change_session_directory`. Do all of the work \
         there.\nIf the checkout has uncommitted changes, first ask the user whether to commit the current \
         progress; once they agree, commit it and create the worktree from that commit.\nRepository: {}",
        text("repository")
    )
}

/// What the context header can switch: each skill and MCP server the session started with, and what it lacks.
///
/// `locked` means it was not on at the start, so only a new session can use it. A draft (`started` false) has not
/// started, so what its own switches turned off stays switchable; only an unavailable server is locked.
pub fn switches<S: for<'a> Index<&'a str, Output = Value>>(
    snapshot: &S,
    disabled: &HashSet<String>,
    started: bool,
) -> (Vec<Value>, Vec<Value>) {
    fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
        value.as_object().into_iter().flatten()
    }
    let book = &snapshot["skills"];
    let mut skills: Vec<Value> = entries(&book["items"])
        .map(|(n, r)| {
            let state = if disabled.contains(&format!("{SKILL_PREFIX}{n}")) { "off" } else { "on" };
            json!({"name": n, "description": r["description"], "scope": r["scope"], "locked": false, "state": state})
        })
        .collect();
    skills.extend(entries(&book["off"]).map(|(n, r)| {
        json!({"name": n, "description": r["description"], "scope": r["scope"], "locked": started, "state": "off"})
    }));
    let mcp = &snapshot["mcp"];
    let notes = |n: &str| mcp["warnings"].get(n).cloned().unwrap_or_else(|| json!([]));
    let mut servers: Vec<Value> = strings(&mcp["servers"])
        .into_iter()
        .map(|n| {
            let state = if disabled.contains(&format!("{MCP_PREFIX}{n}")) { "off" } else { "on" };
            json!({"server": n, "tools": mcp["tools"][n.as_str()], "locked": false, "error": null,
                   "scope": mcp["scopes"][n.as_str()], "warnings": notes(&n), "state": state})
        })
        .collect();
    servers.extend(entries(&mcp["unavailable"]).map(|(n, e)| {
        json!({"server": n, "tools": null, "locked": true, "error": e, "warnings": notes(n), "state": "unavailable"})
    }));
    servers.extend(strings(&mcp["off"]).into_iter().map(|n| {
        json!({"server": n, "tools": null, "locked": started, "error": null, "warnings": notes(&n), "state": "off"})
    }));
    (skills, servers)
}

fn tool_notice(snapshot: &Value, names: &[String], before: &HashSet<String>) -> String {
    let mut lines = vec![
        "[Nexus notice: tool availability changed]".to_owned(),
        "This is forward guidance for subsequent calls. The session's starting system prompt is frozen and is not \
         rewritten; where it describes tools that are now switched off, this notice is authoritative."
            .to_owned(),
    ];
    let gained: Vec<&String> = names.iter().filter(|n| !before.contains(*n)).collect();
    let mut lost: Vec<&String> = before.iter().filter(|n| !names.contains(n)).collect();
    lost.sort();
    let quoted = |names: &[&String]| names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ");
    if !gained.is_empty() {
        lines.push("Now available:".into());
        for name in gained {
            match snapshot["tool_definitions"][name.as_str()]["description"].as_str().filter(|d| !d.is_empty()) {
                Some(description) => lines.push(format!("- `{name}`: {description}")),
                None => lines.push(format!("- `{name}`")),
            }
        }
    }
    if !lost.is_empty() {
        lines.push(format!("No longer available, including inside `code`: {}.", quoted(&lost)));
    }
    let current = if names.is_empty() { "none".to_owned() } else { quoted(&names.iter().collect::<Vec<_>>()) };
    lines.push(format!("Current tools: {current}."));
    lines.join("\n")
}

/// Explain an agent change without rewriting earlier conversation history.
fn agent_notice(before: &str, after: &str) -> String {
    format!(
        "[Nexus notice: agent changed]\nThe session now runs agent `{after}` instead of `{before}`. Its starting \
         system prompt and tool definitions were replaced with the new agent's snapshot; earlier messages and the \
         loaded instructions file remain in the conversation."
    )
}

fn insert_session(
    db: &nx_store::Db,
    project: &Project,
    plan: Plan,
    start_in_worktree: Option<&Value>,
) -> nx_store::Result<Session> {
    let Plan { fields, mut snapshot } = plan;
    let session = db.create_session(project, fields)?;
    if let Some(offer) = start_in_worktree {
        let mut record = Map::new();
        for key in ["repository", "checkout", "branch", "head", "dirty", "changes"] {
            record.insert(key.into(), offer[key].clone());
        }
        record.insert("entered".into(), Value::Null);
        snapshot["start_in_worktree"] = record.into();
        db.set_snapshot(&session.id, &snapshot)?;
    }
    Ok(session)
}

impl Runtime {
    pub fn session(&self, session_id: &str) -> CoreResult<Session> {
        self.read_db(|db| db.session(session_id))?
            .ok_or_else(|| CoreError::NotFound(format!("no session {session_id}")))
    }

    /// Parent hops from `session` to its root; a fork counts as a level.
    pub(crate) fn depth(&self, session: &Session) -> CoreResult<usize> {
        let mut depth = 0;
        let mut parent = session.parent_id.clone();
        while let Some(id) = parent {
            parent = self.session(&id)?.parent_id;
            depth += 1;
        }
        Ok(depth)
    }

    pub(crate) fn worker_ref(&self, session: &Session) -> CoreResult<Option<String>> {
        if matches!(session.kind.as_str(), "manager" | "chat") {
            return Ok(None);
        }
        let snapshot = self.snapshot_for(session)?;
        let reference = self.resolve_model(session, &snapshot["agent"])?.0;
        Ok(external(&reference).then_some(reference))
    }

    pub(crate) fn guard_worker_model(reference: &str, child: bool) -> CoreResult<()> {
        if !external(reference) {
            return Ok(());
        }
        if !child {
            return Err(invalid(
                "External-worker models are subagent-only; root sessions and the Manager keep the normal provider \
                 backend",
            ));
        }
        if reference.starts_with("claude-code") {
            return Err(invalid(
                "PTY · Claude Code external workers are no longer available; existing history remains readable",
            ));
        }
        if !config_values()?["workers"]["antigravity"].as_bool().unwrap_or(false) {
            let label = nx_workers::registry::facts("agy")["label"].as_str().unwrap_or("agy").to_owned();
            return Err(invalid(format!(
                "{label} is disabled; enable workers.antigravity = true in user Settings first"
            )));
        }
        Ok(())
    }

    pub fn save_worker(&self, session_id: &str, worker: Value) -> CoreResult<()> {
        let session = self.session(session_id)?;
        let mut snapshot = self.snapshot_for(&session)?;
        let worker = nx_store::worker_labels::display_worker(worker);
        snapshot["worker"] = worker.clone();
        self.write_db(|db| db.set_snapshot(session_id, &snapshot))?;
        self.emit("session.worker", worker, Some(session_id))?;
        self.emit("session.updated", self.session_json(&session)?, Some(session_id))?;
        Ok(())
    }

    // -- session JSON --------------------------------------------------------

    /// Batch lookups, but keep only one decoded session alongside the response buffer.
    pub fn sessions_json_body(&self, sessions: &[Session]) -> CoreResult<Vec<u8>> {
        if sessions.is_empty() {
            return Ok(b"[]".to_vec());
        }
        let (children, continued) = self.read_db(|db| db.session_links())?;
        let ids: Vec<String> = sessions.iter().filter(|s| s.kind != "manager").map(|s| s.id.clone()).collect();
        let snapshots = self.read_db(|db| db.snapshots_shared(&ids))?;
        let (handoffs, stopped) = self.read_db(|db| db.handoffs_shared(&ids))?;
        let mut directories = HashMap::new();
        for session in sessions {
            if !directories.contains_key(&session.directory) {
                directories.insert(session.directory.clone(), resolved(&session.directory));
            }
        }
        let running_shells = self.running_shell_counts()?;
        let batch = Batch { children, continued, snapshots, handoffs, stopped, directories, running_shells };
        let manager_sessions: Vec<Session> = sessions.iter().filter(|s| s.kind == "manager").cloned().collect();
        let manager_rows: HashMap<String, Value> = if manager_sessions.is_empty() {
            HashMap::new()
        } else {
            let services = self.services.get().ok_or_else(|| internal("the Manager is not available"))?;
            manager_sessions
                .iter()
                .map(|session| session.id.clone())
                .zip(services.manager_session_jsons(&manager_sessions)?)
                .collect()
        };
        let render = |s: &Session| {
            if s.kind == "manager"
                && let Some(row) = manager_rows.get(&s.id)
            {
                return Ok(row.clone());
            }
            self.session_json_with(s, Some(&batch))
        };
        let mut out = String::from("[");
        for (i, session) in sessions.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            if !nx_base::json::append_orjson(&mut out, &render(session)?) {
                // A big integer changes the encoding of the entire array, including earlier floats.
                drop(out);
                let rows = sessions.iter().map(render).collect::<CoreResult<_>>()?;
                return Ok(nx_base::json::dumps_owned(Value::Array(rows)));
            }
        }
        out.push(']');
        Ok(out.into_bytes())
    }

    pub fn session_json(&self, session: &Session) -> CoreResult<Value> {
        self.session_json_with(session, None)
    }

    /// `model`/`effort` are what the next turn uses; `*_source` says where they came from.
    pub fn session_json_with(&self, s: &Session, batch: Option<&Batch>) -> CoreResult<Value> {
        let services = self.services.get();
        if s.kind == "manager" {
            return services.ok_or_else(|| internal("the Manager is not available"))?.manager_session_json(s);
        }
        let disabled: HashSet<String> = s.disabled().into_iter().collect();
        let filled = |v: &str| v.to_owned();
        let described = (|| -> CoreResult<(Found<'_>, String, &'static str)> {
            let snapshot = match batch.and_then(|b| b.snapshots.get(&s.id)) {
                Some(snapshot) => Found::Listed(snapshot),
                None => Found::Stored(self.snapshot_for(s)?),
            };
            let (model, source) = self.resolve_model(s, &snapshot["agent"])?;
            Ok((snapshot, model, source))
        })();
        let mut snapshot = None;
        let (model, model_source, effort, effort_source, tools, info, starting, state, skills, servers, request);
        match described {
            Ok((found, found_model, source)) => {
                (effort, effort_source) = Self::resolve_effort(s, &found, &found_model);
                (model, model_source) = (found_model, source);
                tools = effective_tool_names(&found, s, Some(&disabled));
                info = snapshots::summary(&found);
                starting = found["directory"].as_str().map_or_else(|| s.directory.clone(), filled);
                state = found["workspace"].clone();
                (skills, servers) = switches(&found, &disabled, true);
                request = self.worktree_request(s, &found)?;
                snapshot = Some(found);
            }
            Err(CoreError::Invalid(error)) => {
                info = json!({"error": error});
                tools = Vec::new();
                model = s.model.clone();
                model_source = if s.model.is_empty() { "none" } else { "session" };
                effort = s.effort.clone();
                effort_source = if s.effort.as_deref().is_some_and(|e| !e.is_empty()) { "session" } else { "provider" };
                starting = s.directory.clone();
                state = Value::Null;
                (skills, servers) = (Vec::new(), Vec::new());
                request = Value::Null;
            }
            Err(error) => return Err(error),
        }
        let pending = self.state().pending_directories.get(&s.id).cloned();
        let worker = snapshot
            .as_ref()
            .map(|snapshot| &snapshot["worker"])
            .filter(|w| w.as_object().is_some_and(|w| !w.is_empty()))
            .map(|w| nx_store::worker_labels::display_worker(w.clone()));
        let (tools, skills, servers) =
            if worker.is_some() { (Vec::new(), Vec::new(), Vec::new()) } else { (tools, skills, servers) };
        // Before the rows: the flag goes only after the handoff's row is final.
        let handing_off = self.state().handoffs.contains(&s.id);
        let (continued_to, active, stopped) = match batch {
            Some(batch) => (
                batch.continued.get(&s.id).cloned(),
                batch.handoffs.get(&s.id).cloned(),
                batch.stopped.get(&s.id).cloned().unwrap_or_default(),
            ),
            None => (
                self.read_db(|db| db.continuation_of(&s.id))?,
                self.read_db(|db| db.active_handoff(&s.id))?,
                self.read_db(|db| db.stopped_handoffs(&s.id))?.into_iter().map(Value::Object).collect(),
            ),
        };
        let children: Vec<String> = match batch {
            Some(batch) => batch.children.get(&s.id).cloned().unwrap_or_default(),
            None => self.read_db(|db| db.children(&s.id, "include"))?.into_iter().map(|c| c.id).collect(),
        };
        let mut sorted_disabled: Vec<&String> = disabled.iter().collect();
        sorted_disabled.sort();
        let tag = match services {
            Some(services) if s.launched_by == "automation" => services.automation_tag(&s.id)?,
            _ => None,
        };
        let change =
            pending.map(|p| json!({"from": p["from"], "to": p["to"], "status": "pending", "source": p["source"]}));
        let handoff = active.map(|h| {
            json!({"id": h.get("id"), "reason": h.get("reason"), "status": h.get("status"),
                   "started_at": h.get("started_at")})
        });
        let busy = self.busy_in(s, batch)?;
        let running_shells = match batch {
            Some(batch) => batch.running_shells.get(&s.id).copied().unwrap_or(0),
            None => self.running_shell_counts()?.get(&s.id).copied().unwrap_or(0),
        };
        let mut out = Map::with_capacity(48);
        let mut put = |key: &str, value: Value| {
            out.insert(key.to_owned(), value);
        };
        put("id", json!(s.id));
        put("project_id", json!(s.project_id));
        put("directory", json!(s.directory));
        put("title", json!(s.title));
        put("agent", json!(s.agent));
        put("kind", json!(s.kind));
        put("general_agent", if s.kind == "chat" { json!("knuth") } else { Value::Null });
        put("parent_id", json!(s.parent_id));
        put("parent_call_id", json!(s.parent_call_id));
        put("launched_by", json!(s.launched_by));
        put("automation", json!(tag));
        put("fork", json!(s.fork_info()));
        put("worker", json!(worker));
        put("children", Value::from(children));
        put("model", Value::String(model));
        put("model_source", json!(model_source));
        put("effort", json!(effort));
        put("effort_source", json!(effort_source));
        put("tools", Value::from(tools));
        put("disabled_tools", json!(sorted_disabled));
        put("snapshot", info);
        put("skills", Value::Array(skills));
        put("mcp", Value::Array(servers));
        let flag = |key: &str| state[key].as_bool().unwrap_or(false);
        put("workspace", json!({"entry": flag("entry"), "active": flag("activated")}));
        put("starting_directory", json!(starting));
        put("worktree_request", request);
        let current = match batch.and_then(|b| b.directories.get(&s.directory)) {
            Some(directory) => Cow::Borrowed(directory),
            None => Cow::Owned(resolved(&s.directory)),
        };
        put("directory_changed", json!(*current != starting));
        put("directory_change", json!(change));
        put("permission", json!(s.permission));
        put("status", json!(if busy { "busy" } else { "idle" }));
        put("running_shells", json!(running_shells));
        put("handing_off", json!(handing_off));
        put("handoff", json!(handoff));
        put("stopped_handoffs", Value::Array(stopped));
        put("archived", json!(s.archived != 0));
        put("revision", json!(s.revision));
        put("state", json!(continued_to.as_ref().map(|_| "handed_off")));
        put("continued_from", json!(s.continued_from));
        put("continued_to", json!(continued_to));
        put("carried_to", json!(s.carried_to));
        put("created", json!(s.created));
        put("updated", json!(s.updated));
        put("last_user_message_at", json!(s.last_user_message_at));
        put("run_started_at", json!(s.run_started_at));
        put("attention", json!(services.and_then(|services| services.attention_peek(&s.id))));
        let ticket = if s.kind == "chat" {
            Value::Null
        } else {
            json!(services.and_then(|services| services.ticket_for_session(&s.id)))
        };
        put("ticket", ticket);
        // A child's spend, for its card in the parent; no ledger query for root sessions.
        if s.parent_id.is_some() {
            let unknown = worker.as_ref().is_some_and(|w| w.get("usage").is_none_or(Value::is_null));
            put("tokens", if unknown { Value::Null } else { json!(self.tokens_spent(&s.id)?) });
        }
        drop(put);
        // Present only while a provider rate-limit hold is active.
        if let Some(hold) = self.state().rate_holds.get(&s.id) {
            out.insert("rate_hold".into(), crate::rate_hold::hold_json(hold));
        }
        Ok(Value::Object(out))
    }

    /// A session started with the worktree switch: `requested` until the model moves into a new worktree,
    /// `entered` after, `not_entered` once a turn has ended without the move.
    fn worktree_request<S: for<'a> Index<&'a str, Output = Value>>(
        &self,
        s: &Session,
        snapshot: &S,
    ) -> CoreResult<Value> {
        let Some(request) = Some(&snapshot["start_in_worktree"]).filter(|r| !r.is_null()) else {
            return Ok(Value::Null);
        };
        let mut out = Map::new();
        for key in ["repository", "branch", "head", "dirty"] {
            out.insert(key.into(), request[key].clone());
        }
        let entered = &request["entered"];
        if entered.as_object().is_some_and(|o| !o.is_empty()) {
            out.insert("state".into(), "entered".into());
            out.insert("path".into(), entered["path"].clone());
            out.insert("entered_branch".into(), entered["branch"].clone());
        } else {
            let ended = self.read_db(|db| db.turns_for_session(&s.id))?.iter().any(|t| t["status"] != "running");
            out.insert("state".into(), if ended { "not_entered" } else { "requested" }.into());
        }
        Ok(out.into())
    }

    fn running_shell_counts(&self) -> CoreResult<HashMap<String, i64>> {
        let mut counts = HashMap::new();
        for job in self.jobs.running() {
            let Some(session_id) = self.job_session(&job)? else { continue };
            let mut current = Some(session_id);
            let mut seen = HashSet::new();
            while let Some(id) = current.filter(|id| seen.insert(id.clone())) {
                *counts.entry(id.clone()).or_insert(0) += 1;
                current = self.parent_of(&id)?;
            }
        }
        Ok(counts)
    }

    fn busy_in(&self, session: &Session, batch: Option<&Batch>) -> CoreResult<bool> {
        if self.has_turn(&session.id) {
            return Ok(true);
        }
        let Some(batch) = batch else {
            let descendants = self.read_db(|db| db.descendants(&session.id))?;
            return Ok(descendants.iter().any(|c| self.has_turn(&c.id)));
        };
        if !batch.children.contains_key(&session.id) {
            return Ok(false);
        }
        let mut pending = vec![session.id.as_str()];
        let mut seen = HashSet::from([session.id.as_str()]);
        while let Some(next) = pending.pop() {
            for child in batch.children.get(next).into_iter().flatten() {
                if self.has_turn(child) {
                    return Ok(true);
                }
                if seen.insert(child) {
                    pending.push(child);
                }
            }
        }
        Ok(false)
    }

    /// Whether this session, or one of its children, is running a turn.
    pub fn session_busy(&self, session: &Session) -> CoreResult<bool> {
        self.busy_in(session, None)
    }

    pub(crate) fn tokens_spent(&self, session_id: &str) -> CoreResult<i64> {
        let usage = self.read_db(|db| db.session_usage(session_id))?;
        let models = usage["models"].as_object().into_iter().flat_map(|m| m.values());
        Ok(models.map(|m| m["input"].as_i64().unwrap_or(0) + m["output"].as_i64().unwrap_or(0)).sum())
    }

    // -- trees and forks -----------------------------------------------------

    pub fn parent_of(&self, session_id: &str) -> CoreResult<Option<String>> {
        if let Some(parent) = self.state().parents.get(session_id) {
            return Ok(parent.clone());
        }
        let parent = self.read_db(|db| db.session(session_id))?.and_then(|s| s.parent_id);
        self.state().parents.insert(session_id.to_owned(), parent.clone());
        Ok(parent)
    }

    /// Whether `session_id` is `root_id` or one of its descendants.
    pub fn in_tree(&self, session_id: Option<&str>, root_id: &str) -> CoreResult<bool> {
        let mut next = session_id.map(str::to_owned);
        while let Some(id) = next {
            if id == root_id {
                return Ok(true);
            }
            next = self.parent_of(&id)?;
        }
        Ok(false)
    }

    /// The whole tree containing `session_id`, from its root, as nested session JSON.
    pub fn tree(&self, session_id: &str) -> CoreResult<Value> {
        fn node(runtime: &Runtime, session: &Session) -> CoreResult<Value> {
            let mut out = runtime.session_json(session)?;
            let children = runtime.read_db(|db| db.children(&session.id, "include"))?;
            out["children"] = children.iter().map(|c| node(runtime, c)).collect::<CoreResult<Vec<_>>>()?.into();
            Ok(out)
        }
        let root = self.root(&self.session(session_id)?)?;
        node(self, &root)
    }

    /// Create an idle branch before a user message and return that message as an unsent draft.
    pub fn fork_message(&self, session_id: &str, message_id: &str) -> CoreResult<Value> {
        let source = self.session(session_id)?;
        if self.state().closing_projects.contains(&source.project_id) {
            return Err(CoreError::conflict("project is being deleted"));
        }
        if source.archived != 0 {
            return Err(CoreError::conflict("unarchive the session before forking a message"));
        }
        if source.kind != "user" || self.worker_ref(&source)?.is_some() {
            return Err(CoreError::conflict("this session type cannot be forked from a message"));
        }
        if source.fork.as_deref().is_some_and(|f| !f.is_empty()) {
            return Err(CoreError::conflict("a read-only fork cannot be forked"));
        }
        let turns = self.read_db(|db| db.turns_for_session(session_id))?;
        if self.has_turn(session_id) || turns.iter().any(|t| t["status"] == "running" || t["recovery"] == "pending") {
            return Err(CoreError::conflict("wait for the session to finish and reconcile before forking a message"));
        }
        let messages = self.read_db(|db| db.messages(session_id))?;
        let Some(boundary) = messages.iter().position(|m| m.id == message_id) else {
            return Err(CoreError::NotFound(format!("no message {message_id} in session {session_id}")));
        };
        let selected = &messages[boundary];
        if selected.message.role != Role::User || !selected.notices.is_empty() {
            return Err(invalid("message fork boundary must be a user message"));
        }
        let prefix = &messages[..boundary];
        let plain: Vec<Message> = prefix.iter().map(|m| m.message.clone()).collect();
        if nx_llm::oneshot::settled(&plain).len() != prefix.len() {
            return Err(CoreError::conflict("message fork boundary splits an unfinished tool interaction"));
        }
        let mut snapshot = self.snapshot_for(&source)?;
        snapshot["created"] = now().into();
        let model = self.resolve_model(&source, &snapshot["agent"])?.0;
        let effort = Self::resolve_effort(&source, &snapshot, &model).0;
        let project = self.project(&source.project_id)?;
        let mut disabled = source.disabled();
        disabled.sort();
        let title = if source.title.is_empty() { "Forked session" } else { &source.title };
        let fields = StoreNewSession {
            model,
            permission: source.permission.clone(),
            effort,
            disabled_tools: disabled,
            snapshot: Some(snapshot),
            directory: Some(source.directory.clone()),
            continued_from: Some(source.id.clone()),
            inherit: prefix.to_vec(),
            ..StoreNewSession::new(title, source.agent.clone())
        };
        let child = self.write_db(|db| db.create_session(&project, fields))?;
        self.emit("session.created", self.session_json(&child)?, Some(&child.id))?;
        for item in self.read_db(|db| db.messages(&child.id))? {
            self.publish_message(&child.id, &item)?;
        }
        let mut draft = message_json(selected);
        draft["compose"] = self.draft_compose(&selected.message)?;
        Ok(json!({"session": self.session_json(&child)?, "draft": draft}))
    }

    /// The message as a composer loads it: `text` with one marker per collapsed paste, the full `pastes`, and
    /// `images` carrying their bytes (`data_url`), the shapes `POST .../prompt` accepts. The `[Image A]` labels
    /// Core adds when it stores images are dropped; a resend adds them again.
    fn draft_compose(&self, message: &Message) -> CoreResult<Value> {
        let mut text = String::new();
        let mut pastes: Vec<(String, String)> = Vec::new();
        let mut images = Vec::new();
        for (index, part) in message.parts.iter().enumerate() {
            match part {
                Part::Image(Image { data_url, name, artifact, mime }) => {
                    let url = data_url.clone().filter(|u| !u.is_empty()).or_else(|| {
                        let id = artifact.as_deref()?;
                        let record = self.read_db(|db| db.artifact(id)).ok()??;
                        let mime = mime.as_deref().filter(|m| !m.is_empty()).or_else(|| record["mime"].as_str())?;
                        // An unreadable blob leaves the image out of the draft.
                        let bytes = nx_store::artifacts::read_blob(record["sha"].as_str()?).ok()?;
                        Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)))
                    });
                    if let Some(url) = url {
                        images.push(json!({"name": name, "data_url": url}));
                    }
                }
                Part::Text(part) => {
                    let label = part.text.strip_prefix("[Image ").and_then(|t| t.strip_suffix(']'));
                    let is_label = label.is_some_and(|l| l.len() == 1 && l.as_bytes()[0].is_ascii_uppercase());
                    if is_label && matches!(message.parts.get(index + 1), Some(Part::Image(_))) {
                        continue;
                    }
                    if !part.collapsed {
                        text.push_str(&part.text);
                        continue;
                    }
                    let mut marker = part
                        .label
                        .clone()
                        .filter(|l| !l.is_empty())
                        .unwrap_or_else(|| format!("[Pasted ~{} tokens]", (part.text.chars().count() / 4).max(1)));
                    while pastes.iter().any(|(m, _)| *m == marker) || text.contains(&marker) {
                        marker.pop();
                        marker = format!("{marker} #{}]", pastes.len() + 2);
                    }
                    text.push_str(&marker);
                    pastes.push((marker, part.text.clone()));
                }
                _ => {}
            }
        }
        let pastes: Vec<Value> = pastes.into_iter().map(|(m, t)| json!({"marker": m, "text": t})).collect();
        Ok(json!({"text": text, "pastes": pastes, "images": images}))
    }

    // -- creation ------------------------------------------------------------

    /// Every field a new session starts with, snapshot included; nothing is stored. `fields.worktree`: the
    /// session starts with the workspace tools active, so the worktree nudge can be acted on at once.
    fn plan(&self, project: &Project, fields: &NewSession, worktree: bool) -> CoreResult<Planned> {
        let mut permission = fields.permission.clone();
        if permission.as_deref().is_some_and(|p| !matches!(p, "ask" | "allow")) {
            return Err(invalid("permission must be 'ask' or 'allow'"));
        }
        if worktree && fields.parent.is_some() {
            return Err(invalid("worktree applies to root sessions only"));
        }
        // A caller may hold a `Session` read before it was archived.
        let parent = fields.parent.as_ref().map(|p| self.session(&p.id)).transpose()?;
        if let Some(parent) = parent.as_ref().filter(|p| p.archived != 0) {
            let root = self.root(parent)?;
            return Err(CoreError::conflict(format!(
                "session {} is archived; unarchive its root tree (session {}) before creating a sub agent",
                parent.id, root.id
            )));
        }
        let filled = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
        let mut agent = filled(&fields.agent);
        let mut model = filled(&fields.model);
        let mut effort = fields.effort.clone();
        let mut disabled = fields.disabled_tools.clone();
        let project_path = Some(project.path.as_str());
        let mut configured_effort = None;
        if parent.is_none() {
            let defaults = config_values()?;
            let settings = &defaults["defaults"];
            permission = permission.or_else(|| settings["permission"].as_str().map(str::to_owned));
            configured_effort = settings["effort"].as_str().map(str::to_owned);
            if disabled.is_none() {
                disabled = Some(self.default_disabled(project_path, &strings(&defaults["tools"]["disabled"]))?);
            }
            if fields.agent.is_none()
                && let Some(name) = settings["agent"].as_str().filter(|a| !a.is_empty())
                && self.agents(project_path)?.allowed(false).iter().any(|a| a.name == name)
            {
                agent = Some(name.to_owned());
            }
        }
        if let (None, Some(parent)) = (&disabled, &parent) {
            let mut inherited = parent.disabled();
            inherited.sort();
            disabled = Some(inherited);
        }
        if let Some(names) = &disabled {
            check_tool_names(names, &self.switchable(project_path, None)?)?;
        }
        if let Some(model) = &model {
            check_provider(model)?;
        }
        let found = self.agents(project_path)?;
        let child = parent.is_some();
        let agent = match agent {
            Some(agent) => agent,
            None => {
                // `build` unless the user's agent files make it child-only; then the first agent allowed here.
                let fitting: Vec<&str> = found.allowed(child).iter().map(|a| a.name.as_str()).collect();
                let Some(first) = fitting.first() else {
                    let place = if child { "a sub agent" } else { "a root session" };
                    let detail: Vec<String> =
                        found.problems.iter().map(|p| format!("{}: {}", p.path, p.error)).collect();
                    let detail = if detail.is_empty() { String::new() } else { format!(" ({})", detail.join("; ")) };
                    return Err(invalid(format!("no agent can run as {place}{detail}")));
                };
                let chosen = if fitting.contains(&agents::DEFAULT_AGENT) { agents::DEFAULT_AGENT } else { first };
                chosen.to_owned()
            }
        };
        let spec = found.get(&agent, Some(child)).map_err(|e| invalid(e.to_string()))?; // the mode must fit
        let spec_model = spec.model.clone().filter(|m| !m.is_empty());
        if !child && model.is_none() {
            // An explicit choice for this agent beats its configured model; the global choice does not.
            let (remembered, source) = self.remembered_model(Some(&agent))?;
            if source == "agent" || spec_model.is_none() {
                model = Some(remembered).filter(|m| !m.is_empty());
            }
        }
        if !child || model.is_some() {
            Self::guard_worker_model(model.as_deref().or(spec_model.as_deref()).unwrap_or(""), child)?;
        }
        if !child && effort.is_none() {
            let remembered = self.remembered_effort(Some(&agent), model.as_deref().or(spec_model.as_deref()))?;
            effort = remembered.or(configured_effort);
        }
        let directory = match &parent {
            Some(parent) => filled(&fields.directory).unwrap_or_else(|| parent.directory.clone()),
            None => filled(&fields.directory).unwrap_or_else(|| project.path.clone()),
        };
        self.check_removing_worktree(Path::new(&directory))?;
        let mut carry = None;
        if let Some(parent) = &parent {
            carry = Some(extras(&self.snapshot_for(parent)?));
        } else {
            // An enabled server that is not online cannot be listed: it stays off for this session.
            let off: HashSet<String> = disabled.iter().flatten().cloned().collect();
            let global = self.mcp_manager();
            let project_mcp = self.project_mcp(project);
            let project_names = project_mcp.names(&HashSet::new(), false);
            let down: Vec<String> = self
                .mcp_servers(&off, Some(project))
                .into_iter()
                .filter(|n| {
                    let connection = if project_names.contains(n) { project_mcp.manager.get(n) } else { global.get(n) };
                    connection.is_none_or(|c| c.state() != "connected")
                })
                .collect();
            if !down.is_empty() {
                disabled.get_or_insert_default().extend(down.iter().map(|n| format!("{MCP_PREFIX}{n}")));
            }
        }
        let depth = match &parent {
            Some(parent) => self.depth(parent)? + 1,
            None => 0,
        };
        let snapshot = self.build_snapshot(Build {
            disabled: disabled.iter().flatten().cloned().collect(),
            child,
            carry,
            workspace: worktree.then(|| json!({"entry": false, "activated": true})),
            depth: Some(depth),
            ..Build::new(project, &directory, spec, &found)
        })?;
        Ok(Planned { model, permission, effort, agent, disabled_tools: disabled, directory, snapshot, parent })
    }

    /// Every field a new session would start with, snapshot included; nothing is stored.
    pub fn plan_session(&self, project: &Project, fields: &NewSession) -> CoreResult<Value> {
        let plan = self.plan(project, fields, fields.worktree)?;
        Ok(json!({"model": plan.model, "permission": plan.permission, "effort": plan.effort, "agent": plan.agent,
                  "disabled_tools": plan.disabled_tools, "directory": plan.directory, "snapshot": plan.snapshot}))
    }

    fn plan_new_session(
        &self,
        project: &Project,
        fields: &NewSession,
        start_in_worktree: Option<&Value>,
        connected_providers: Option<HashSet<String>>,
    ) -> CoreResult<Plan> {
        if self.state().closing_projects.contains(&project.id) {
            return Err(CoreError::conflict("project is being deleted"));
        }
        if start_in_worktree.is_some_and(|offer| !offer["available"].as_bool().unwrap_or(false)) {
            return Err(invalid("a worktree needs a Git repository with at least one commit"));
        }
        let Planned { mut model, permission, effort, agent, disabled_tools, directory, mut snapshot, parent } =
            self.plan(project, fields, start_in_worktree.is_some())?;
        let agent_model =
            |snapshot: &Value| snapshot["agent"]["model"].as_str().filter(|m| !m.is_empty()).map(str::to_owned);
        if let Some(parent) = &parent
            && model.is_none()
        {
            let settings = config_values()?["agents"].clone();
            let pool = strings(&settings["models"][agent.as_str()]);
            let fallbacks = strings(&settings["fallbacks"][agent.as_str()]);
            let live: HashSet<String> = if pool.is_empty() && fallbacks.is_empty() {
                HashSet::new()
            } else {
                match connected_providers {
                    Some(live) => live,
                    None => connected_providers_now()?,
                }
            };
            let is_live = |reference: &str| {
                nx_llm::hub::split_ref(reference).map(|(p, _)| live.contains(&p)).map_err(|e| invalid(e.to_string()))
            };
            if !pool.is_empty() {
                // Only refs whose provider is connected can be picked; the others are recorded, never silently
                // dropped.
                let mut eligible = Vec::new();
                let mut skipped = Vec::new();
                for reference in &pool {
                    if is_live(reference)? { eligible.push(reference.clone()) } else { skipped.push(reference.clone()) }
                }
                model = pick(&eligible);
                let mut record = json!({"pool": pool, "eligible": eligible, "chosen": model, "skipped": skipped});
                if model.is_none() {
                    let used = if agent_model(&snapshot).is_some() {
                        "the agent file's model"
                    } else {
                        "the parent session's model"
                    };
                    record["note"] = format!("no pool entry's provider is connected; using {used}").into();
                }
                snapshot["model_pick"] = record;
            }
            if !fallbacks.is_empty() {
                let primary = match model.clone().or_else(|| agent_model(&snapshot)) {
                    Some(primary) => primary,
                    None => self.resolve_model(parent, &self.snapshot_for(parent)?["agent"])?.0,
                };
                let mut usable = Vec::new();
                for reference in fallbacks.iter().filter(|r| **r != primary) {
                    if is_live(reference)? && listed_in_catalog(reference) {
                        usable.push(reference.clone());
                    }
                }
                let skipped: Vec<&String> =
                    fallbacks.iter().filter(|r| **r != primary && !usable.contains(r)).collect();
                snapshot["model_fallbacks"] = json!({"primary": primary, "models": usable, "skipped": skipped});
            }
            let efforts = &settings["efforts"][agent.as_str()];
            let mut used: HashSet<String> = model.iter().cloned().collect();
            used.extend(strings(&snapshot["model_fallbacks"]["models"]));
            let frozen: Map<String, Value> = efforts
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(reference, _)| used.contains(*reference))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if !frozen.is_empty() {
                snapshot["model_efforts"] = frozen.into();
            }
        }
        let reference = match model.clone().or_else(|| agent_model(&snapshot)) {
            Some(reference) => reference,
            None => match &parent {
                Some(parent) => self.resolve_model(parent, &self.snapshot_for(parent)?["agent"])?.0,
                None => String::new(),
            },
        };
        Self::guard_worker_model(&reference, parent.is_some())?;
        if external(&reference) {
            let provider = reference.split('/').next().unwrap_or_default();
            snapshot["worker"] = nx_workers::registry::facts(provider);
            model = Some(reference.clone()); // freeze the backend even when its user setting changes later
            if let Some(out) = snapshot.as_object_mut() {
                out.retain(|key, _| key != "model_fallbacks");
            }
        } else if snapshot.get("model_fallbacks").is_some() {
            let record = &mut snapshot["model_fallbacks"];
            let (outside, kept): (Vec<String>, Vec<String>) =
                strings(&record["models"]).into_iter().partition(|r| external(r));
            let mut skipped = strings(&record["skipped"]);
            skipped.extend(outside);
            record["models"] = json!(kept);
            record["skipped"] = json!(skipped);
        }
        let fields = StoreNewSession {
            model: model.unwrap_or_default(),
            permission: permission.filter(|p| !p.is_empty()).unwrap_or_else(|| "allow".into()),
            effort: effort.filter(|e| !e.is_empty()),
            parent,
            parent_call_id: fields.parent_call_id.clone(),
            launched_by: fields.launched_by.clone().unwrap_or_else(|| "user".into()),
            disabled_tools: disabled_tools.unwrap_or_default(),
            snapshot: Some(snapshot.clone()),
            directory: Some(directory),
            continued_from: fields.continued_from.clone(),
            ..StoreNewSession::new(
                fields.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "New session".into()),
                agent,
            )
        };
        Ok(Plan { fields, snapshot })
    }

    /// `start_in_worktree`: a `worktrees::start_offer` result; the session gets the worktree nudge.
    pub fn create_session(
        &self,
        project: &Project,
        fields: &NewSession,
        start_in_worktree: Option<&Value>,
        connected_providers: Option<HashSet<String>>,
    ) -> CoreResult<Session> {
        let plan = self.plan_new_session(project, fields, start_in_worktree, connected_providers)?;
        let session = self.write_db(|db| insert_session(db, project, plan, start_in_worktree))?;
        self.emit("session.created", self.session_json(&session)?, Some(&session.id))?;
        if let Some(offer) = start_in_worktree {
            // Before the user's first message: what the model is asked to do comes first in its context.
            let message = user_text(worktree_notice(offer));
            let stored = self.write_db(|db| db.append_message(&session.id, &message, None, &[]))?;
            self.publish_message(&session.id, &stored)?;
        }
        Ok(session)
    }

    /// `create_session` after every enabled, switched-on MCP server is online (a failure does not block the
    /// session). `inline` writes on the calling task, for a caller that must add the first messages before
    /// anything else can run.
    pub async fn create_session_ready(
        &self,
        project: &Project,
        fields: NewSession,
        before_create: Option<nx_types::BeforeCreate>,
        inline: bool,
    ) -> CoreResult<Session> {
        let mut offer = None;
        if fields.worktree {
            if fields.parent.is_some() {
                return Err(invalid("worktree applies to root sessions only"));
            }
            let directory = fields.directory.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| project.path.clone());
            let found =
                nx_files::worktrees::start_offer(Path::new(&directory)).await.map_err(|e| invalid(e.to_string()))?;
            if !found["available"].as_bool().unwrap_or(false) {
                return Err(invalid(format!(
                    "{} is not a Git repository with a commit; start without a worktree",
                    project.path
                )));
            }
            offer = Some(found);
        }
        if fields.parent.is_none() {
            let disabled = match &fields.disabled_tools {
                Some(disabled) => disabled.clone(),
                None => strings(&config_values()?["tools"]["disabled"]),
            };
            self.connect_mcp(project, &disabled.into_iter().collect()).await;
        }
        let providers = if fields.parent.is_some() && fields.model.is_none() {
            Some(tokio::task::spawn_blocking(connected_providers_now).await.map_err(internal)??)
        } else {
            None
        };
        if let Some(before_create) = before_create {
            before_create()?;
        }
        if inline {
            return self.create_session(project, &fields, offer.as_ref(), providers);
        }
        let plan = self.plan_new_session(project, &fields, offer.as_ref(), providers)?;
        let runtime = self.shared();
        let project = project.clone();
        // Once started, the session is created and announced even if the caller is cancelled.
        tokio::spawn(async move {
            let (row, record) = (project.clone(), offer.clone());
            let session = runtime.store.w(move |db| insert_session(db, &row, plan, record.as_ref())).await?;
            let data = runtime.session_json(&session)?;
            let to = nx_types::Publish { session_id: Some(session.id.clone()), ..Default::default() };
            nx_types::EventSink::apublish(&runtime.bus, "session.created", data, to).await?;
            if let Some(offer) = offer {
                let (id, message) = (session.id.clone(), user_text(worktree_notice(&offer)));
                let stored = runtime.store.w(move |db| db.append_message(&id, &message, None, &[])).await?;
                runtime.apublish_message(&session.id, &stored).await?;
            }
            Ok(session)
        })
        .await
        .map_err(internal)?
    }

    /// Bring the global and this project's enabled servers online in parallel. Disabled project entries are not
    /// in `ProjectMcp::names`, so their commands are never spawned.
    pub async fn connect_mcp(&self, project: &Project, disabled: &HashSet<String>) {
        let global = self.mcp_manager();
        let project_mcp = self.project_mcp(project);
        let names = self.mcp_servers(disabled, None);
        let own = project_mcp.names(disabled, true);
        tokio::join!(global.connect_all(&names), project_mcp.connect_all(&own));
    }

    // -- updates and notices -------------------------------------------------

    /// One JSON notice per skill or MCP server the user switched. Only what the session started with can be
    /// switched: a switch-on of something that was not there at the start is refused (a new session has it).
    fn switch_notices(
        &self,
        session: &Session,
        before: &HashSet<String>,
        after: &HashSet<String>,
    ) -> CoreResult<Vec<String>> {
        let snapshot = self.snapshot_for(session)?;
        let skills_on = |name: &str| snapshot["skills"]["items"].get(name).is_some();
        let servers = strings(&snapshot["mcp"]["servers"]);
        let notice = |kind: &str, field: &str, name: &str| {
            nx_base::json::py_dumps(&json!({ kind: { field: name } }), &Default::default())
        };
        let mut out = Vec::new();
        let mut added: Vec<&String> = after.difference(before).collect();
        added.sort();
        for entry in added {
            if let Some(name) = entry.strip_prefix(SKILL_PREFIX).filter(|n| skills_on(n)) {
                out.push(notice("skill_unavailable", "name", name));
            } else if let Some(name) = entry.strip_prefix(MCP_PREFIX).filter(|n| servers.iter().any(|s| s == n)) {
                out.push(notice("mcp_unavailable", "server", name));
            }
        }
        let mut removed: Vec<&String> = before.difference(after).collect();
        removed.sort();
        for entry in removed {
            if let Some(name) = entry.strip_prefix(SKILL_PREFIX) {
                if !skills_on(name) {
                    return Err(invalid(format!(
                        "skill {} was not on when this session started; start a new session to use it",
                        nx_base::compat::py_repr(name)
                    )));
                }
                out.push(notice("skill_available", "name", name));
            } else if let Some(name) = entry.strip_prefix(MCP_PREFIX) {
                if !servers.iter().any(|s| s == name) {
                    return Err(invalid(format!(
                        "MCP server {} was not on when this session started; start a new session to use it",
                        nx_base::compat::py_repr(name)
                    )));
                }
                out.push(notice("mcp_available", "server", name));
            }
        }
        Ok(out)
    }

    pub fn update_session(&self, session_id: &str, mut fields: SessionUpdate) -> CoreResult<Session> {
        let current = self.session(session_id)?;
        if current.kind == "chat"
            && (fields.model.is_some()
                || fields.agent.is_some()
                || fields.directory.is_some()
                || fields.permission.is_some()
                || fields.effort.is_some()
                || fields.disabled_tools.is_some())
        {
            return Err(CoreError::conflict(
                "A WhatsApp chat session keeps its model, agent, directory and tools; only its title can change",
            ));
        }
        let filled = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
        if let Some(worker) = self.worker_ref(&current)? {
            let mut locked = current.disabled();
            locked.sort();
            let differs = |new: &Option<String>, old: &str| new.as_deref().is_some_and(|new| new != old);
            if differs(&fields.model, &worker)
                || differs(&fields.agent, &current.agent)
                || differs(&fields.directory, &current.directory)
                || differs(&fields.permission, &current.permission)
                || differs(&fields.effort, current.effort.as_deref().unwrap_or(""))
                || fields.disabled_tools.as_ref().is_some_and(|d| *d != locked)
            {
                return Err(CoreError::conflict(
                    "An external worker keeps its backend, model, agent, cwd and permission policy for resume; \
                     start a new sub agent to change them",
                ));
            }
        } else if fields.model.as_deref().is_some_and(external) {
            return Err(CoreError::conflict(
                "Cannot switch between Nexus and external-worker context; start a new sub agent instead",
            ));
        }
        let expected = fields.expected_revision;
        if fields.permission.as_deref().is_some_and(|p| !matches!(p, "ask" | "allow")) {
            return Err(invalid("permission must be 'ask' or 'allow'"));
        }
        if let Some(model) = filled(&fields.model) {
            check_provider(&model)?;
        }
        if let Some(names) = &fields.disabled_tools {
            let project = self.project(&current.project_id)?;
            check_tool_names(names, &self.switchable(Some(&project.path), Some(&project.id))?)?;
        }
        if fields.agent.as_deref() == Some("") {
            return Err(invalid("agent must not be empty"));
        }
        let stale = |latest: i64| {
            let expected = expected.map_or_else(|| "None".to_owned(), |r| r.to_string());
            CoreError::revision_conflict(
                format!("session {session_id} is at revision {latest}, not {expected}; read it again"),
                latest,
                session_id,
            )
        };
        if expected.is_some_and(|expected| expected != current.revision) {
            return Err(stale(current.revision));
        }
        let child = current.parent_id.is_some();
        let fork = current.fork.as_deref().is_some_and(|f| !f.is_empty());
        if fork && fields.agent.as_ref().is_some_and(|a| *a != current.agent) {
            return Err(invalid("a fork keeps the agent it was forked from; it cannot switch agents"));
        }
        let mut new_agent = None;
        let mut found = None;
        if let Some(name) = &fields.agent {
            let project = self.project(&current.project_id)?;
            let set = self.agents(Some(&project.path))?;
            let candidate = set.get(name, Some(child)).map_err(|e| invalid(e.to_string()))?.clone();
            let chosen = filled(&fields.model)
                .or_else(|| Some(current.model.clone()).filter(|m| !m.is_empty()))
                .or_else(|| candidate.model.clone())
                .unwrap_or_default();
            Self::guard_worker_model(&chosen, child)?;
            if candidate.model.as_deref().is_some_and(external) && current.model.is_empty() {
                return Err(CoreError::conflict(
                    "Cannot switch a Nexus session to an external-worker agent model; start a new sub agent",
                ));
            }
            if candidate.name != current.agent {
                new_agent = Some(candidate);
            }
            found = Some(set);
        }
        if fields.model.as_deref() == Some("") {
            let pinned = match &new_agent {
                Some(agent) => agent.model.clone(),
                None => self.snapshot_for(&current)?["agent"]["model"].as_str().map(str::to_owned),
            };
            if pinned.is_none_or(|m| m.is_empty()) {
                return Err(invalid("model must not be empty: the agent names none; choose a model"));
            }
        } else if new_agent.is_some() && current.model.is_empty() && filled(&fields.model).is_none() {
            // The agent's own model applied until now; a session keeps its model across an agent switch.
            let kept = self.resolve_model(&current, &self.snapshot_for(&current)?["agent"])?.0;
            if !kept.is_empty() {
                fields.model = Some(kept);
            }
        }
        let before_disabled: HashSet<String> = current.disabled().into_iter().collect();
        let new_disabled: Option<HashSet<String>> = fields.disabled_tools.as_ref().map(|d| d.iter().cloned().collect());
        let before_list: Vec<String> = current.disabled();
        let tools_changed =
            fields.disabled_tools.as_ref().is_some_and(|new| plain_tools(new) != plain_tools(&before_list));
        let switch_notices = match &new_disabled {
            Some(after) if *after != before_disabled => self.switch_notices(&current, &before_disabled, after)?,
            _ => Vec::new(),
        };
        let before_snapshot =
            if tools_changed && new_agent.is_none() { Some(self.snapshot_for(&current)?) } else { None };
        let before_enabled: HashSet<String> =
            before_snapshot.iter().flat_map(|s| effective_tool_names(s, &current, None)).collect();
        if let (Some(snapshot), Some(disabled)) = (&before_snapshot, &new_disabled) {
            let registry = registry_specs();
            let target = enabled_names(snapshot, disabled, is_child(&current));
            let unknown: Vec<&str> = target
                .iter()
                .map(String::as_str)
                .filter(|n| {
                    !registry.contains_key(*n)
                        && !agents::NEXUS_CONTROL_TOOLS.contains(n)
                        && !matches!(*n, "code" | "skill" | "mcp_tool_search" | "mcp_call")
                        && snapshot["extensions"].get(*n).is_none()
                })
                .collect();
            if !unknown.is_empty() {
                return Err(invalid(format!(
                    "session snapshot needs tools this Nexus build cannot execute: {}; start a new session or \
                     switch the agent",
                    unknown.join(", ")
                )));
            }
        }
        let mut rebuilt = None;
        if let (Some(agent), Some(found)) = (&new_agent, &found) {
            let previous = self.read_db(|db| db.snapshot(session_id))?;
            let project = self.project(&current.project_id)?;
            let kept = |key: &str| previous.as_ref().and_then(|p| p.get(key)).filter(|v| !v.is_null()).cloned();
            rebuilt = Some(self.build_snapshot(Build {
                disabled: new_disabled.clone().unwrap_or_else(|| before_disabled.clone()),
                child,
                origin: "agent-switch",
                instruction_file: kept("instruction_file"),
                current_instruction_file: kept("current_instruction_file"),
                // Workspace activation and directory moves are session state, not agent configuration. A session
                // without stored workspace state is old: do not silently add the entry point.
                workspace: Some(kept("workspace").unwrap_or_else(|| json!({"entry": false, "activated": false}))),
                directory_changes: kept("directory_changes"),
                automation: kept("automation"),
                ticket: Some(previous.as_ref().and_then(|p| p.get("ticket")).and_then(Value::as_bool).unwrap_or(false)),
                carry: previous.as_ref().map(extras),
                depth: Some(self.depth(&current)?),
                ..Build::new(&project, &current.directory, agent, found)
            })?);
        }
        let Some(session) = self.write_db(|db| db.update_session(session_id, fields))? else {
            return Err(stale(self.session(session_id)?.revision));
        };
        let mut notice = None;
        if let Some(rebuilt) = &rebuilt {
            self.write_db(|db| db.set_snapshot(session_id, rebuilt))?;
            // Nothing was sent yet: the new snapshot is the starting context, so there is nothing to announce.
            if self.read_db(|db| db.has_messages(session_id))? {
                notice = Some(agent_notice(&current.agent, &session.agent));
            }
        } else if tools_changed {
            let mut snapshot = match before_snapshot {
                Some(snapshot) => snapshot,
                None => self.snapshot_for(&session)?,
            };
            self.sync_tool_definitions(&mut snapshot, &session)?;
            self.write_db(|db| db.set_snapshot(session_id, &snapshot))?;
            let names = effective_tool_names(&snapshot, &session, None);
            notice = Some(tool_notice(&snapshot, &names, &before_enabled));
        }
        if let Some(notice) = notice {
            self.forward_notice(session_id, &notice)?;
        }
        for text in switch_notices {
            self.forward_notice(session_id, &text)?;
        }
        self.emit("session.updated", self.session_json(&session)?, Some(session_id))?;
        Ok(session)
    }

    /// Make `change_session_directory` and `worktree` available; idempotent per session.
    pub fn activate_workspace_tools(&self, session_id: &str, source: &str) -> CoreResult<String> {
        let session = self.session(session_id)?;
        if session.kind == "chat" {
            return Err(CoreError::conflict("A WhatsApp chat session has no workspace tools"));
        }
        let mut snapshot = self.snapshot_for(&session)?;
        let mut state = snapshot
            .get("workspace")
            .filter(|w| w.as_object().is_some_and(|w| !w.is_empty()))
            .cloned()
            .unwrap_or_else(|| json!({"entry": false, "activated": false}));
        if state["activated"].as_bool().unwrap_or(false) {
            let names = effective_tool_names(&snapshot, &session, None);
            return Ok(workspace_control::already_active_text(Some(&names)));
        }
        state["activated"] = true.into();
        let entry = state["entry"].as_bool().unwrap_or(false);
        snapshot["workspace"] = state;
        self.sync_tool_definitions(&mut snapshot, &session)?;
        self.write_db(|db| db.set_snapshot(session_id, &snapshot))?;
        let text = workspace_control::activation_text(Some(&effective_tool_names(&snapshot, &session, None)));
        self.emit(
            "session.workspace_tools",
            json!({"active": true, "entry": entry, "tools": workspace_control::WORKSPACE_TOOLS}),
            Some(session_id),
        )?;
        if source != "tool" {
            // A tool's own result is the forward guidance.
            self.forward_notice(session_id, &text)?;
        }
        self.emit("session.updated", self.session_json(&self.session(session_id)?)?, Some(session_id))?;
        Ok(text)
    }

    // -- deletion and archive ------------------------------------------------

    /// Sessions running a turn or waiting for an approval or an answer.
    pub(crate) fn active_sessions(&self) -> HashSet<String> {
        let state = self.state();
        let approvals = state.approvals.values().map(|a| a.session_id.clone());
        let questions = state.questions.values().map(|q| q.question.session_id.clone());
        state.turns.keys().cloned().chain(approvals).chain(questions).collect()
    }

    pub(crate) fn input_sessions(&self) -> CoreResult<HashSet<String>> {
        let inputs = self.inputs.list(None, None)?;
        Ok(inputs.iter().filter_map(|i| i["session_id"].as_str().map(str::to_owned)).collect())
    }

    fn tree_inputs(&self, ids: &HashSet<String>) -> CoreResult<Vec<Value>> {
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.inputs.list(Some(id), None)?);
        }
        Ok(out)
    }

    fn remove_inputs(&self, pending: &[Value]) -> CoreResult<()> {
        for item in pending {
            let session = item["session_id"].as_str().unwrap_or_default();
            let removed = self.inputs.remove(session, item["id"].as_str().unwrap_or_default())?;
            self.emit("input.removed", removed, Some(session))?;
        }
        Ok(())
    }

    fn tree_of(&self, session_id: &str) -> CoreResult<HashSet<String>> {
        let mut ids: HashSet<String> =
            self.read_db(|db| db.descendants(session_id))?.into_iter().map(|s| s.id).collect();
        ids.insert(session_id.to_owned());
        Ok(ids)
    }

    pub fn delete_session<'a>(
        &'a self,
        session_id: &'a str,
        drop_inputs: bool,
    ) -> Pin<Box<dyn Future<Output = CoreResult<()>> + Send + 'a>> {
        let runtime = self.shared();
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let closing;
            {
                if runtime.state().closing_sessions.contains(&session_id) {
                    return Err(CoreError::conflict("session tree is closing"));
                }
                closing = runtime.tree_of(&session_id)?;
                if !runtime.tree_inputs(&closing)?.is_empty() && !drop_inputs {
                    return Err(CoreError::conflict("session tree has pending inputs; remove them or set drop_inputs"));
                }
                runtime.state().closing_sessions.extend(closing.iter().cloned());
            }
            // A task, so the delete runs to the end and releases its closing set even if the caller is cancelled.
            tokio::spawn(async move {
                let mut closing = closing;
                let result = runtime.delete_session_work(&session_id, drop_inputs, &mut closing).await;
                runtime.state().closing_sessions.retain(|id| !closing.contains(id));
                result
            })
            .await
            .map_err(internal)?
        })
    }

    async fn delete_session_work(
        &self,
        session_id: &str,
        drop_inputs: bool,
        closing: &mut HashSet<String>,
    ) -> CoreResult<()> {
        for side in self.read_db(|db| db.sessions(None, "include", Some("btw")))? {
            let parent = side.fork_info().and_then(|f| f["parent_id"].as_str().map(str::to_owned));
            if parent.is_some_and(|p| closing.contains(&p)) {
                self.delete_session(&side.id, true).await?;
            }
        }
        self.interrupt(session_id, Some("the session was deleted")).await?; // also interrupts descendants
        let descendants = self.read_db(|db| db.descendants(session_id))?;
        let mut ids: HashSet<String> = descendants.iter().map(|s| s.id.clone()).collect();
        ids.insert(session_id.to_owned());
        self.kernels.drop_tree(session_id, &ids);
        let found: Vec<String> = ids.difference(closing).cloned().collect();
        if !found.is_empty() {
            closing.extend(found.iter().cloned());
            self.state().closing_sessions.extend(found);
        }
        let warmers: Vec<_> = {
            let mut state = self.state();
            ids.iter()
                .filter_map(|sid| {
                    state.cache_blocked.remove(sid);
                    state.warmers.remove(sid)
                })
                .collect()
        };
        for warmer in warmers {
            warmer.stop().await;
        }
        let pending = self.tree_inputs(&ids)?;
        if !pending.is_empty() && !drop_inputs {
            return Err(CoreError::conflict("session tree has pending inputs; remove them or set drop_inputs"));
        }
        self.remove_inputs(&pending)?;
        for id in &ids {
            if self.is_rate_held(id) {
                self.end_rate_hold(id)?;
            }
        }
        self.close_questions(Some(&ids), "the session was deleted");
        let root = self.session(session_id)?;
        if let Some(runner) = session_end_runner(&root)? {
            // Side effects only: the session's log is about to go.
            runner.fire("SessionEnd", None, None, None, reason("deleted")).await;
        }
        self.state().pending_directories.retain(|sid, _| !ids.contains(sid)); // must not apply to a deleted session
        let listed: Vec<String> = ids.iter().cloned().collect();
        if let Some(browser) = self.browser_service.get() {
            browser.release(&listed).await; // its tabs must not outlive it
        }
        // A background command must not outlive the session that started it.
        self.jobs.cancel_for(&ids, false).await;
        let mut shas = Vec::new();
        for sid in &ids {
            for artifact in self.read_db(|db| db.artifacts(sid))? {
                shas.extend(artifact.get("sha").and_then(Value::as_str).map(str::to_owned));
            }
        }
        shas.sort();
        shas.dedup();
        self.delete_rows_batched(&ids).await?;
        let id = session_id.to_owned();
        if !self.store.w(move |db| db.delete_session(&id)).await? {
            return Err(CoreError::NotFound(format!("no session {session_id}")));
        }
        for sha in self.read_db(|db| db.orphan_blobs(&shas))? {
            nx_store::artifacts::remove_blob(&sha)?; // the descendants went with it (on delete cascade)
        }
        self.publish_tombstones(&descendants, Some(session_id))
    }

    /// One minimal, global deletion record per deleted session. The rows and their event logs are already gone;
    /// the tombstones survive and are global so a filtered stream cannot miss them. The root goes first: a client
    /// filtering its tree can drop the whole subtree at once.
    pub(crate) fn publish_tombstones(&self, sessions: &[Session], root_id: Option<&str>) -> CoreResult<()> {
        let mut ordered: Vec<&Session> = sessions.iter().collect();
        ordered.sort_by(|a, b| a.created.total_cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        let ids = root_id.into_iter().chain(ordered.iter().map(|s| s.id.as_str()).filter(|id| Some(*id) != root_id));
        for id in ids {
            self.emit("session.deleted", json!({"id": id}), None)?;
        }
        Ok(())
    }

    /// Archive or unarchive one whole root tree, atomically and idempotently.
    ///
    /// Nothing is interrupted: a running turn (or a pending question or approval) anywhere in the tree refuses the
    /// operation. Data, directories, worktrees, snapshots and background jobs are untouched; live jobs refuse
    /// archive and idle owned kernels are released.
    pub fn archive_session(&self, session_id: &str, archived: bool, drop_inputs: bool) -> CoreResult<Session> {
        if self.state().closing_sessions.contains(session_id) {
            return Err(CoreError::conflict("session tree is closing"));
        }
        let session = self.session(session_id)?;
        if session.parent_id.is_some() {
            let root = self.root(&session)?;
            return Err(invalid(format!(
                "session {session_id} is a sub agent; archive and unarchive operate on a whole tree: use its root \
                 session {}",
                root.id
            )));
        }
        let ids = self.read_db(|db| db.tree_ids(session_id))?;
        let active = self.active_sessions();
        if let Some(busy) = ids.iter().find(|id| active.contains(*id)) {
            let verb = if archived { "archive" } else { "unarchive" };
            return Err(CoreError::conflict(format!(
                "cannot {verb} session tree {session_id}: session {busy} is running a turn or waiting for the user; \
                 interrupt it first"
            )));
        }
        let members: HashSet<String> = ids.iter().cloned().collect();
        if archived && self.jobs.list(None).iter().any(|j| members.contains(&j.root) && j.finished().is_none()) {
            return Err(CoreError::conflict(
                "cannot archive session tree: a background job is running; wait for it or stop it first",
            ));
        }
        if archived && self.kernels.owned_by_tree(session_id, &members).iter().any(|k| k.busy()) {
            return Err(CoreError::conflict(
                "cannot archive session tree: an owned kernel is busy; wait for its cell to finish",
            ));
        }
        let pending = if archived { self.tree_inputs(&members)? } else { Vec::new() };
        if !pending.is_empty() && !drop_inputs {
            return Err(CoreError::conflict("session tree has pending inputs; remove them or set drop_inputs"));
        }
        self.remove_inputs(&pending)?;
        if archived {
            for id in &ids {
                if self.is_rate_held(id) {
                    self.end_rate_hold(id)?;
                }
            }
        }
        let (ids, changed) = self.write_db(|db| db.set_tree_archived(session_id, archived))?;
        if archived && changed {
            self.release_browser(ids.clone());
        }
        if changed {
            // The transition bumps every tree member's revision; clients take the new revisions from the event so
            // their next If-Match write is not stale.
            let mut revisions = Map::new();
            for id in &ids {
                revisions.insert(id.clone(), self.session(id)?.revision.into());
            }
            let kind = if archived { "session.archived" } else { "session.unarchived" };
            let data = json!({"root": session_id, "sessions": ids, "archived": archived, "revisions": revisions});
            self.emit(kind, data, Some(session_id))?;
        }
        if archived && changed {
            if let Some(services) = self.services()
                && let Err(error) = services.ticket_archived(&ids)
            {
                tracing::warn!("ticket archive log for {session_id}: {error:?}");
            }
            self.fire_session_end(&self.session(session_id)?);
        }
        if archived {
            self.release_kernels(session_id, &ids.into_iter().collect())?;
        }
        self.session(session_id)
    }

    fn release_kernels(&self, root: &str, ids: &HashSet<String>) -> CoreResult<()> {
        for id in self.kernels.release_tree(root, ids)? {
            let data = json!({"id": id, "reason": "session tree archived; state discarded"});
            self.emit("kernel.deleted", data, Some(root))?;
        }
        Ok(())
    }

    /// The session whose id keys the shared store: up by a non-empty `carried_to`, else `parent_id`. A successor
    /// that was deleted is passed over, so the sessions it carried can still run code.
    pub(crate) fn shared_store_root(&self, session: &Session) -> CoreResult<Session> {
        let mut current = session.clone();
        let mut seen = HashSet::new();
        while seen.insert(current.id.clone()) {
            let mut up = None;
            for id in [&current.carried_to, &current.parent_id].into_iter().flatten().filter(|id| !id.is_empty()) {
                up = self.store.db().session(id)?;
                if up.is_some() {
                    break;
                }
            }
            let Some(next) = up else { return Ok(current) };
            current = next;
        }
        Err(internal(format!("session cycle finding the shared store root of {}", session.id)))
    }

    pub async fn shared_view(&self, session_id: &str) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let root = self.shared_store_root(&session)?;
        Ok(self.kernels.shared_payload(&root.id).await)
    }

    /// A synchronous caller outside a Tokio runtime has no live browser connections to release.
    fn release_browser(&self, ids: Vec<String>) {
        if let Some(browser) = self.browser_service.get().cloned()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let task = handle.spawn(async move { browser.release(&ids).await });
            self.keep_task(task);
        }
    }

    fn keep_task(&self, task: tokio::task::JoinHandle<()>) {
        let mut state = self.state();
        state.background.retain(|t| !t.is_finished());
        state.background.push(task);
    }

    /// Run `SessionEnd` hooks for an archived root, off the caller's path (side effects only): a hook is policy
    /// around the archive, never part of it, so its failure never undoes or delays it.
    fn fire_session_end(&self, root: &Session) {
        let runner = match session_end_runner(root) {
            Ok(Some(runner)) => runner,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!("SessionEnd hooks not loaded: {error:?}");
                return;
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                runner.fire("SessionEnd", None, None, None, reason("archived")).await;
            });
            self.keep_task(task);
        }
    }

    fn held(&self) -> HashSet<String> {
        self.services.get().map(|s| s.attention_held()).unwrap_or_default()
    }

    /// Sessions that are not idle: running, waiting, or running a background job.
    fn busy_for_sweep(&self) -> HashSet<String> {
        let mut busy = self.active_sessions();
        busy.extend(self.jobs.list(None).iter().filter(|j| j.finished().is_none()).map(|j| j.root.clone()));
        busy
    }

    /// Archive whole root trees idle strictly longer than `older_than` seconds.
    ///
    /// The transition is the one the API uses, so each archived tree gets one `session.archived` event and
    /// releases idle owned kernels without interrupting work or deleting history. A tree is skipped while any
    /// session in it is running, waiting, holding pending input or running a background job: those are activity,
    /// not idleness. `older_than` <= 0 disables the sweep. A tree with an unseen result stays.
    pub fn archive_stale_sessions(&self, older_than: f64, moment: Option<f64>) -> CoreResult<Vec<String>> {
        if older_than <= 0.0 {
            return Ok(Vec::new());
        }
        let before = moment.unwrap_or_else(now) - older_than;
        let mut busy = self.busy_for_sweep();
        busy.extend(self.input_sessions()?);
        let mut excluded = HashSet::new();
        for id in &busy {
            let ancestors = self.read_db(|db| db.ancestors(id))?;
            excluded.insert(ancestors.last().cloned().unwrap_or_else(|| id.clone()));
        }
        let excluded: Vec<String> = excluded.into_iter().collect();
        let held = self.held();
        let mut archived = Vec::new();
        for root in self.read_db(|db| db.stale_root_sessions(before, 500 + held.len(), &excluded))? {
            let ids = self.read_db(|db| db.tree_ids(&root))?;
            if ids.iter().any(|id| busy.contains(id)) || held.contains(&root) {
                continue;
            }
            match self.archive_session(&root, true, false) {
                Ok(_) => archived.push(root),
                // A race left it busy or already archived; the next sweep retries.
                Err(CoreError::Conflict { .. } | CoreError::Invalid(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(archived)
    }

    /// `archive_stale_sessions` without waiting for SQLite on an async worker.
    pub async fn archive_stale_sessions_async(&self, older_than: f64, moment: Option<f64>) -> CoreResult<Vec<String>> {
        if older_than <= 0.0 {
            return Ok(Vec::new());
        }
        let before = moment.unwrap_or_else(now) - older_than;
        let mut busy = self.busy_for_sweep();
        busy.extend(self.input_sessions()?);
        let held = self.held();
        let kept = held.clone();
        let roots = self
            .store
            .r(move |db| {
                let mut excluded = HashSet::new();
                for id in &busy {
                    let ancestors = db.ancestors(id)?;
                    excluded.insert(ancestors.last().cloned().unwrap_or_else(|| id.clone()));
                }
                let excluded: Vec<String> = excluded.into_iter().collect();
                let mut roots = Vec::new();
                for root in db.stale_root_sessions(before, 500 + kept.len(), &excluded)? {
                    if !kept.contains(&root) {
                        let ids = db.tree_ids(&root)?;
                        roots.push((root, ids));
                    }
                }
                Ok(roots)
            })
            .await?;
        let mut archived = Vec::new();
        for (root, ids) in roots {
            let members: HashSet<String> = ids.iter().cloned().collect();
            let busy = self.busy_for_sweep();
            if ids.is_empty()
                || members.iter().any(|id| busy.contains(id) || self.state().closing_sessions.contains(id))
                || self.kernels.owned_by_tree(&root, &members).iter().any(|k| k.busy())
            {
                continue;
            }
            self.state().closing_sessions.extend(members.iter().cloned());
            let runtime = self.shared();
            let id = root.clone();
            let done = tokio::spawn(async move {
                let result = runtime.archive_transition(&id, ids, before).await;
                runtime.state().closing_sessions.retain(|sid| !members.contains(sid));
                result
            })
            .await
            .map_err(internal)??;
            if done {
                archived.push(root);
            }
        }
        Ok(archived)
    }

    async fn archive_transition(&self, root: &str, ids: Vec<String>, before: f64) -> CoreResult<bool> {
        let id = root.to_owned();
        let committed = self
            .store
            .w(move |db| {
                if db.tree_ids(&id)? != ids {
                    return Ok(None);
                }
                let mut revisions = Map::new();
                for member in &ids {
                    let Some(row) = db.session(member)? else { return Ok(None) };
                    if row.archived != 0 || row.updated >= before {
                        return Ok(None);
                    }
                    if !nx_store::inputs::Inputs::list_on(db, Some(member), None)?.is_empty() {
                        return Ok(None);
                    }
                    revisions.insert(member.clone(), (row.revision + 1).into());
                }
                let Some(session) = db.session(&id)? else { return Ok(None) };
                let (actual, changed) = db.set_tree_archived(&id, true)?;
                Ok(changed.then_some((session, actual, revisions)))
            })
            .await?;
        let Some((session, actual, revisions)) = committed else {
            return Ok(false);
        };
        self.release_browser(actual.clone());
        let data = json!({"root": root, "sessions": actual, "archived": true, "revisions": revisions});
        let to = nx_types::Publish { session_id: Some(root.to_owned()), ..Default::default() };
        nx_types::EventSink::apublish(&self.bus, "session.archived", data, to).await?;
        if let Some(services) = self.services()
            && let Err(error) = services.ticket_archived(&actual)
        {
            tracing::warn!("ticket archive log for {root}: {error:?}");
        }
        self.fire_session_end(&session);
        self.release_kernels(root, &actual.into_iter().collect())?;
        Ok(true)
    }
}

fn reason(text: &str) -> Map<String, Value> {
    Map::from_iter([("reason".to_owned(), text.into())])
}

/// The hooks to run when a session ends, if any are configured for it.
fn session_end_runner(session: &Session) -> CoreResult<Option<HookRunner>> {
    let (hooks, _) = config_hooks().map_err(|e| invalid(e.to_string()))?;
    if hooks.is_empty() {
        return Ok(None);
    }
    let runner = HookRunner::new(hooks, &session.directory, Some(session.id.clone()));
    Ok(runner.has("SessionEnd").then_some(runner))
}

/// The providers a new sub agent can actually be run with.
fn connected_providers_now() -> CoreResult<HashSet<String>> {
    let mut external = Vec::new();
    if config_values()?["workers"]["antigravity"].as_bool().unwrap_or(false)
        && nx_workers::registry::find_cli("agy").is_some()
    {
        external.push("agy".to_owned());
    }
    Ok(nx_llm::hub::connected(&external).map_err(|e| invalid(e.to_string()))?.into_iter().collect())
}

/// Whether the cached catalog lists this model (a fallback the account cannot use is skipped). A provider whose
/// list is dynamic, or an unreadable cache, counts as listed: the check only drops what the catalog positively
/// does not know.
fn listed_in_catalog(reference: &str) -> bool {
    let Ok((provider, model)) = nx_llm::hub::split_ref(reference) else {
        return true;
    };
    let cached = nx_llm::catalog::cache_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
    let Some(cached) = cached else { return true };
    let models = nx_llm::catalog::models_for(&cached, &provider);
    models.is_empty() || models.iter().any(|m| m.id == model)
}

/// `secrets.choice`, or `None` from an empty pool.
fn pick(eligible: &[String]) -> Option<String> {
    let id = nx_base::ids::new_id("");
    let seed = id.bytes().fold(0u64, |acc, b| acc.wrapping_mul(131).wrapping_add(u64::from(b)));
    let len = u64::try_from(eligible.len()).ok().filter(|l| *l > 0)?;
    eligible.get(usize::try_from(seed % len).ok()?).cloned()
}
