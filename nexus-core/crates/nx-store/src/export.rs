//! Read-only export of one session, or one session and its descendants (`export.py`).
//!
//! **One boundary.** [`ExportView`] opens its own read-only connection and one read transaction, so the export
//! is a coherent database view even while turns keep writing. **Large exports** read events in pages and emit
//! output in pieces. Only the stored snapshot is exported. `redact_headers` applies to wire request and response
//! headers only.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use base64::Engine;
use nx_base::json::{PyOptions, py_dumps};
use nx_base::time::{now, utc_compact, utc_seconds};
use nx_types::redact_headers;
use nx_types::snapshot::RECONSTRUCTED_NOTE;
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::{Map, Value, json};

use crate::artifacts;
use crate::db::{Db, Shared, marks, parse};
use crate::error::{Error, Result};
use crate::events::event_columns;
use crate::turns::{Columns, field, str_of};

pub const FORMAT_NAME: &str = "nexus.session-export";
pub const FORMAT_VERSION: i64 = 1;
pub const FORMATS: [&str; 2] = ["markdown", "json"];
pub const SCOPES: [&str; 2] = ["session", "tree"];
pub const EVENT_PAGE: usize = 1000;
/// One export holds a read transaction while it streams, so the events are bounded; past either limit the rest
/// of the log is omitted and the export says so. Messages and snapshots are never clipped.
pub const MAX_EVENT_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_HOLD_SECONDS: f64 = 300.0;
const NOTICE_PREFIXES: [&str; 4] = ["[Nexus notice:", "[Nexus recovery:", "[Notification:", "→ Background Shell Done:"];

pub fn media_type(format: &str) -> &'static str {
    if format == "markdown" { "text/markdown; charset=utf-8" } else { "application/json; charset=utf-8" }
}

fn shown(value: Option<&str>) -> String {
    value.map_or_else(|| "None".into(), nx_base::compat::py_repr)
}

/// Returns `(format, scope)`; the error is Python's `ExportOptions`.
pub fn check_options(format: Option<&str>, scope: Option<&str>) -> Result<(&'static str, &'static str)> {
    let found = FORMATS
        .iter()
        .find(|f| Some(**f) == format)
        .ok_or_else(|| Error::value(format!("format must be 'markdown' or 'json' (got {})", shown(format))))?;
    let scope = scope.filter(|s| !s.is_empty()).unwrap_or("session");
    let scope = SCOPES
        .iter()
        .find(|s| **s == scope)
        .ok_or_else(|| Error::value(format!("scope must be 'session' or 'tree' (got {})", shown(Some(scope)))))?;
    Ok((found, scope))
}

pub fn filename(root_id: &str, scope: &str, format: &str, generated: f64) -> String {
    let extension = if format == "markdown" { "md" } else { "json" };
    format!("nexus-{root_id}-{scope}-{}.{extension}", utc_compact(generated))
}

#[derive(Clone, Debug, Default)]
pub struct Boundary {
    pub generated: f64,
    pub generation: String,
    pub event_id: i64,
    pub seq: i64,
    pub session_updated: f64,
    pub counts: Map<String, Value>,
    pub floor: i64,
    pub history_truncated: bool,
    pub expired_payloads: i64,
    pub wire_payload_bytes: i64,
}

/// Where the output goes; an error (the client left) stops the export.
pub type Sink<'a> = dyn FnMut(&str) -> std::io::Result<()> + 'a;

/// A coherent, read-only view of one session or session tree. Blocks: use it off the async threads.
pub struct ExportView {
    db: Db,
    pub root_id: String,
    pub scope: String,
    pub sessions: Vec<Columns>,
    pub boundary: Boundary,
    pub running_sessions: Vec<String>,
    /// Serialized event data emitted so far, across every session of this export.
    event_bytes: usize,
    opened: Instant,
    clipped: HashMap<String, Value>,
    /// The event budget and how long the read snapshot may be held: [`MAX_EVENT_BYTES`], [`MAX_HOLD_SECONDS`].
    pub max_event_bytes: usize,
    pub max_hold_seconds: f64,
}

impl ExportView {
    pub fn open(path: &Path, root_id: &str, scope: &str, running: &HashSet<String>) -> Result<Self> {
        if !SCOPES.contains(&scope) {
            return Err(Error::value(format!("scope must be 'session' or 'tree' (got {})", shown(Some(scope)))));
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let db = Db::new(conn, path.to_path_buf(), String::new(), std::sync::Arc::new(Shared::default()));
        // The first read establishes the snapshot, so everything below sees one database view. The transaction
        // ends when the connection is dropped.
        db.drain("begin")?;
        if !db.exists("select 1 from session where id = ?", [root_id])? {
            return Err(Error::Key(format!("no session {root_id}")));
        }
        let mut view = Self {
            db,
            root_id: root_id.to_owned(),
            scope: scope.to_owned(),
            sessions: Vec::new(),
            boundary: Boundary::default(),
            running_sessions: Vec::new(),
            event_bytes: 0,
            opened: Instant::now(),
            clipped: HashMap::new(),
            max_event_bytes: MAX_EVENT_BYTES,
            max_hold_seconds: MAX_HOLD_SECONDS,
        };
        view.sessions = view.session_rows()?;
        view.boundary = view.read_boundary()?;
        view.running_sessions = view
            .sessions
            .iter()
            .map(|row| str_of(row, "id"))
            .filter(|id| running.contains(*id))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(view)
    }

    fn session_rows(&self) -> Result<Vec<Columns>> {
        if self.scope == "session" {
            let mut rows = self.db.maps("select * from session where id = ?", [&self.root_id])?;
            for row in &mut rows {
                row.insert("depth".into(), 0.into());
            }
            return Ok(rows);
        }
        // Walk the subtree parent-first (stable: created, id), so every child sits directly under its parent.
        let rows = self.db.maps(
            "with recursive tree(id) as ( select id from session where id = ? union all select s.id from session s join tree on s.parent_id = tree.id) select session.* from session join tree on session.id = tree.id",
            [&self.root_id],
        )?;
        let mut root = None;
        let mut by_parent: HashMap<String, Vec<Columns>> = HashMap::new();
        for row in rows {
            if str_of(&row, "id") == self.root_id {
                root = Some(row);
            } else {
                by_parent.entry(str_of(&row, "parent_id").to_owned()).or_default().push(row);
            }
        }
        for group in by_parent.values_mut() {
            group.sort_by(|a, b| {
                let created = |r: &Columns| field(r, "created").as_f64().unwrap_or(0.0);
                created(a).total_cmp(&created(b)).then_with(|| str_of(a, "id").cmp(str_of(b, "id")))
            });
        }
        let mut ordered = Vec::new();
        let mut stack: Vec<(Columns, i64)> = root.into_iter().map(|r| (r, 0)).collect();
        while let Some((mut row, depth)) = stack.pop() {
            row.insert("depth".into(), depth.into());
            if let Some(children) = by_parent.remove(str_of(&row, "id")) {
                stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
            }
            ordered.push(row);
        }
        Ok(ordered)
    }

    fn read_boundary(&self) -> Result<Boundary> {
        let (mut high, seq): (i64, i64) = (
            self.db.scalar("select coalesce(max(id), 0) from event", [])?,
            self.db.scalar("select coalesce(max(seq), 0) from event", [])?,
        );
        let log = self.db.map("select generation, floor, head_high from log where id = 1", [])?;
        let int = |row: &Option<Columns>, key: &str| row.as_ref().map_or(0, |r| field(r, key).as_i64().unwrap_or(0));
        let floor = int(&log, "floor");
        high = high.max(int(&log, "head_high"));
        let mut counts = Map::new();
        let mut updated = 0.0_f64;
        let mut ids = Vec::new();
        for row in &self.sessions {
            let id = str_of(row, "id");
            let count = |table: &str| {
                self.db.scalar::<i64>(&format!("select count(*) from {table} where session_id = ?"), [id])
            };
            counts.insert(id.to_owned(), json!({"messages": count("message")?, "events": count("event")?}));
            updated = updated.max(field(row, "updated").as_f64().unwrap_or(0.0));
            ids.push(id);
        }
        let marks = marks(ids.len());
        let expired = self.db.scalar(
            &format!("select count(*) from event where session_id in ({marks}) and payload_state = 'expired'"),
            params_from_iter(&ids),
        )?;
        let wire = self.db.scalar(
            &format!("select coalesce(sum(payload_bytes), 0) from event where session_id in ({marks}) and payload_state = 'full' and type in ('wire_request', 'wire_response', 'wire_event')"),
            params_from_iter(&ids),
        )?;
        Ok(Boundary {
            generated: now(),
            generation: log.as_ref().map(|r| str_of(r, "generation").to_owned()).unwrap_or_default(),
            event_id: high,
            seq,
            session_updated: updated,
            counts,
            floor,
            history_truncated: floor > 0,
            expired_payloads: expired,
            wire_payload_bytes: wire,
        })
    }

    pub fn session_record(&self, row: &Columns) -> Result<Value> {
        let get = |k| field(row, k);
        let disabled: Vec<String> = parse(str_of(row, "disabled_tools"))
            .ok()
            .and_then(|v| serde_json::from_value::<BTreeSet<String>>(v).ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        let fork = match str_of(row, "fork") {
            "" => Value::Null,
            text => parse(text)?,
        };
        let model = if str_of(row, "model").is_empty() { Value::Null } else { get("model") };
        Ok(json!({
            "id": get("id"), "project_id": get("project_id"), "directory": get("directory"), "title": get("title"),
            "model": model, // null = the agent's model or, for a subagent, the parent's applies
            "permission": get("permission"), "effort": get("effort"), "agent": get("agent"),
            "parent_id": get("parent_id"), "parent_call_id": get("parent_call_id"),
            "launched_by": get("launched_by"), "fork": fork, "disabled_tools": disabled,
            "archived": get("archived").as_i64().unwrap_or(0) != 0,
            "created": get("created"), "updated": get("updated"),
        }))
    }

    pub fn children_of(&self, session_id: &str) -> Result<Vec<String>> {
        self.db.rows("select id from session where parent_id = ? order by created, id", [session_id], |r| r.get(0))
    }

    /// The stored snapshot and when it was made.
    pub fn snapshot(&self, session_id: &str) -> Result<(Value, Value)> {
        let Some(row) = self.db.map("select data, created from session_snapshot where session_id = ?", [session_id])?
        else {
            return Ok((Value::Null, Value::Null));
        };
        let stored = field(&row, "created");
        let Ok(data) = parse(str_of(&row, "data")) else { return Ok((Value::Null, stored)) };
        // A rebuilt snapshot keeps the row's original `created`: use the snapshot's own when it has one.
        let created = if data["created"].is_number() { data["created"].clone() } else { stored };
        Ok((data, created))
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<Value>> {
        self.db
            .maps("select * from message where session_id = ? order by seq, id", [session_id])?
            .into_iter()
            .map(|row| {
                let parts = parse(str_of(&row, "parts"))?;
                let parts =
                    parts.as_array().into_iter().flatten().map(|p| self.with_bytes(p)).collect::<Result<Vec<_>>>()?;
                Ok(json!({"id": field(&row, "id"), "session_id": field(&row, "session_id"),
                          "seq": field(&row, "seq"), "created": field(&row, "created"),
                          "role": field(&row, "role"), "parts": parts}))
            })
            .collect()
    }

    /// A stored image (a reference) with its bytes inlined again, so an export stays self-contained.
    fn with_bytes(&self, part: &Value) -> Result<Value> {
        let inline = part["data_url"].as_str().is_some_and(|d| !d.is_empty());
        let Some(artifact) = part["artifact"].as_str().filter(|a| !a.is_empty()) else { return Ok(part.clone()) };
        if part["type"] != "image" || inline {
            return Ok(part.clone());
        }
        let row = self.db.map("select sha, mime from artifact where id = ?", [artifact])?;
        let Some((row, raw)) = row.and_then(|row| artifacts::read_blob(str_of(&row, "sha")).ok().map(|raw| (row, raw)))
        else {
            return Ok(part.clone());
        };
        let mime = part["mime"].as_str().filter(|m| !m.is_empty()).unwrap_or_else(|| str_of(&row, "mime"));
        let mut out = part.clone();
        out["data_url"] =
            format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(raw)).into();
        Ok(out)
    }

    /// Every stored event, paged by row id, within the export's budget.
    fn each_event(&mut self, session_id: &str, mut emit: impl FnMut(Value) -> Result<()>) -> Result<()> {
        let (mut after, mut emitted) = (0_i64, 0_usize);
        loop {
            let rows = self.db.rows(
                "select * from event where session_id = ? and id > ? order by id limit ?",
                (session_id, after, EVENT_PAGE as i64),
                |r| {
                    Ok((
                        event_columns(r)?,
                        r.get::<_, i64>("payload_bytes")?,
                        r.get::<_, i64>("seq")?,
                        r.get::<_, f64>("time")?,
                        r.get::<_, String>("type")?,
                        r.get::<_, Option<String>>("session_id")?,
                        r.get::<_, String>("data")?.len(),
                    ))
                },
            )?;
            let count = rows.len();
            for (columns, bytes, seq, time, kind, session, data_len) in rows {
                let reason = if self.event_bytes >= self.max_event_bytes {
                    Some(format!("the export reached its {} byte event budget", self.max_event_bytes))
                } else if self.opened.elapsed().as_secs_f64() > self.max_hold_seconds {
                    Some(format!("the export held its read snapshot for more than {} s", self.max_hold_seconds))
                } else {
                    None
                };
                if let Some(reason) = reason {
                    let stored = self.counts(session_id)["events"].clone();
                    self.clipped.insert(
                        session_id.to_owned(),
                        json!({"reason": reason, "events_emitted": emitted, "first_omitted_event_id": columns.id,
                               "events_stored": stored}),
                    );
                    return Ok(());
                }
                emitted += 1;
                after = columns.id;
                self.event_bytes += if bytes > 0 { bytes as usize } else { data_len };
                let data = redact_transport(&kind, self.db.event_data(&columns)?);
                let mut event = json!({"id": columns.id, "seq": seq, "time": time, "type": kind,
                                       "session_id": session, "data": data,
                                       "payload_state": columns.payload_state});
                if columns.payload_state == "expired" {
                    event["expired"] = true.into();
                    event["original_bytes"] = columns.payload_bytes.into();
                }
                emit(event)?;
            }
            if count < EVENT_PAGE {
                return Ok(());
            }
        }
    }

    pub fn counts(&self, session_id: &str) -> Value {
        self.boundary.counts.get(session_id).cloned().unwrap_or_else(|| json!({"messages": 0, "events": 0}))
    }

    pub fn state(&self) -> Value {
        let running = !self.running_sessions.is_empty();
        let note = if running {
            "At the export boundary one or more selected sessions were running a turn. This export is their durable stored state up to that boundary: later output is not included, and the turn was not interrupted or waited for."
        } else {
            "No selected session was running a turn at the export boundary. The export is the stored state captured there; it is not a claim that the work itself is finished."
        };
        json!({"running": running, "running_sessions": self.running_sessions, "durable_partial": running,
               "note": note})
    }

    pub fn meta(&self) -> Value {
        let b = &self.boundary;
        json!({
            "format": FORMAT_NAME, "format_version": FORMAT_VERSION, "generated": b.generated,
            "generated_at": utc_seconds(b.generated), "scope": self.scope, "root": self.root_id,
            "session_count": self.sessions.len(), "state": self.state(),
            "boundary": {
                "log_generation": b.generation, "event_id": b.event_id, "seq": b.seq, "floor": b.floor,
                "history_truncated": b.history_truncated, "expired_payloads": b.expired_payloads,
                "wire_payload_bytes": b.wire_payload_bytes, "session_updated": b.session_updated,
                "counts": b.counts,
                "note": "All records were read inside one SQLite read transaction. Writes after this boundary are not in this export. `seq` is the publishing daemon's counter; `event_id` is durable, and a resume cursor is `<log_generation>:<event_id>`. When `history_truncated` is true, diagnostic events at or below `floor` expired before this export; messages and snapshots remain complete. `expired_payloads` counts envelopes whose diagnostic wire body expired by payload retention; their ids and types remain with an explicit `$nexus_payload: expired` marker, and canonical messages/snapshots are unaffected.",
            },
        })
    }

    fn compaction(&self, session_id: &str) -> Result<Value> {
        Ok(self.db.compaction(session_id)?.map_or(Value::Null, Value::Object))
    }

    /// Write one export to `sink`.
    pub fn stream(&mut self, format: &str, sink: &mut Sink<'_>) -> Result<()> {
        if format == "markdown" { self.markdown(sink) } else { self.json(sink) }
    }

    fn json(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        let meta = dumps(&self.meta());
        sink(&format!("{},\"sessions\":[", &meta[..meta.len() - 1]))?;
        let selected: HashSet<String> = self.sessions.iter().map(|r| str_of(r, "id").to_owned()).collect();
        for (index, row) in self.sessions.clone().iter().enumerate() {
            if index > 0 {
                sink(",")?;
            }
            let id = str_of(row, "id");
            let children = self.children_of(id)?;
            let (snapshot, created) = self.snapshot(id)?;
            let origin = snapshot["origin"].clone();
            let parent = str_of(row, "parent_id");
            let running = self.running_sessions.iter().any(|r| r == id);
            let included: Vec<&String> = children.iter().filter(|c| selected.contains(*c)).collect();
            let header = dumps(&json!({
                "session": self.session_record(row)?,
                "tree": {"depth": field(row, "depth"), "in_export": true,
                         "parent_in_export": !parent.is_empty() && selected.contains(parent),
                         "children": children, "children_in_export": included},
                "snapshot": snapshot, "snapshot_origin": origin, "snapshot_created": created,
                "snapshot_notice": snapshot_notice(&origin, created.as_f64(), !snapshot.is_null()),
                "state": {"running": running, "durable_partial": running},
                "counts": self.counts(id), "events_compacted": self.compaction(id)?,
            }));
            // Reopen the object to stream messages and events.
            sink(&header[..header.len() - 1])?;
            sink(",\"messages\":[")?;
            for (i, message) in self.messages(id)?.iter().enumerate() {
                if i > 0 {
                    sink(",")?;
                }
                sink(&dumps(message))?;
            }
            sink("],\"events\":[")?;
            let mut first = true;
            self.each_event(id, |event| {
                if !std::mem::replace(&mut first, false) {
                    sink(",")?;
                }
                Ok(sink(&dumps(&event))?)
            })?;
            let clipped = self.clipped.get(id).cloned().unwrap_or(Value::Null);
            sink(&format!("],\"events_clipped\":{}}}", dumps(&clipped)))?;
        }
        Ok(sink("]}")?)
    }

    fn markdown(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        let meta = self.meta();
        let selected: HashSet<String> = self.sessions.iter().map(|r| str_of(r, "id").to_owned()).collect();
        let running: Vec<String> = self.running_sessions.iter().map(|id| format!("`{id}`")).collect();
        let b = self.boundary.clone();
        let mut out = String::from("# Nexus session export\n\n");
        out += &format!("- Format version: {FORMAT_VERSION}\n");
        out += &format!("- Exported: {}\n", meta["generated_at"].as_str().unwrap_or_default());
        out += &format!("- Scope: `{}` · root `{}` · sessions {}\n", self.scope, self.root_id, self.sessions.len());
        out += &format!("- Boundary: event id {} · bus seq {} · one SQLite read transaction\n", b.event_id, b.seq);
        if running.is_empty() {
            out += "- State: durable stored state at the boundary; no selected session was running\n";
        } else {
            out += &format!("- State: durable partial state; running at the boundary: {}\n", running.join(", "));
        }
        if b.history_truncated {
            out += &format!(
                "- Event retention: earlier diagnostic events expired at floor {}; the JSON event log starts after that boundary. Messages and snapshots are complete.\n",
                b.floor
            );
        }
        if b.expired_payloads > 0 {
            out += &format!(
                "- Wire payload retention: {} diagnostic event payload(s) expired; their event ids and types remain in the JSON log with an explicit expired marker. Messages and snapshots are complete.\n",
                b.expired_payloads
            );
        }
        out += "\nThe export is read-only. A sub agent's conversation is its own context and appears in its own section, never inside its parent's messages. Provider stream deltas live in the JSON export's event log; this transcript shows stored messages. No additional clipping is applied: existing clip notices are reproduced as stored.\n\n";
        out += "## Session tree\n\n";
        for row in &self.sessions {
            let depth = field(row, "depth").as_u64().unwrap_or(0) as usize;
            let parent = str_of(row, "parent_id");
            let role = match depth {
                0 if parent.is_empty() => "root of the export",
                0 => "selected session",
                _ => "descendant",
            };
            let title = Some(inline(&field(row, "title"))).filter(|t| !t.is_empty()).unwrap_or("(untitled)".into());
            out += &format!("{}- `{}` — {title} ({role})", "  ".repeat(depth), str_of(row, "id"));
            if !parent.is_empty() && depth > 0 {
                out += &format!(" — parent `{parent}`");
            }
            if !str_of(row, "parent_call_id").is_empty() {
                out += &format!(
                    " · launched by {} via `{}`",
                    inline(&field(row, "launched_by")),
                    str_of(row, "parent_call_id")
                );
            }
            out += "\n";
        }
        sink(&out)?;
        for row in self.sessions.clone() {
            self.markdown_session(&row, &selected, sink)?;
        }
        Ok(())
    }

    fn markdown_session(&self, row: &Columns, in_export: &HashSet<String>, sink: &mut Sink<'_>) -> Result<()> {
        let id = str_of(row, "id");
        let session = self.session_record(row)?;
        let counts = self.counts(id);
        let children = self.children_of(id)?;
        let (included, outside): (Vec<&String>, Vec<&String>) = children.iter().partition(|c| in_export.contains(*c));
        let (snapshot, created) = self.snapshot(id)?;
        let origin = snapshot["origin"].clone();
        let notice = snapshot_notice(&origin, created.as_f64(), !snapshot.is_null());
        let running = self.running_sessions.iter().any(|r| r == id);
        let text = |key: &str| session[key].as_str().filter(|s| !s.is_empty());
        let quoted = |ids: &[&String]| ids.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", ");

        let mut out = format!("\n---\n\n## Session `{id}`\n\n");
        let title = Some(inline(&session["title"])).filter(|t| !t.is_empty()).unwrap_or("(untitled)".into());
        out += &format!("- Title: {title}\n- Agent: `{}`\n", inline(&session["agent"]));
        out += &match text("model") {
            Some(_) => format!("- Model: `{}` (set on this session)\n", inline(&session["model"])),
            None => "- Model: not set on this session (the agent's or daemon's default applies)\n".into(),
        };
        out += &match text("effort") {
            Some(_) => format!("- Effort: {}\n", inline(&session["effort"])),
            None => "- Effort: not set on this session (the agent's or provider's default applies)\n".into(),
        };
        out += &format!("- Permission: `{}`\n", inline(&session["permission"]));
        out += &format!("- Directory: `{}`\n", inline(&session["directory"]));
        out += &match session["parent_id"].as_str() {
            None => "- Parent: none (root session)\n".into(),
            Some(parent) if in_export.contains(parent) => format!("- Parent: `{parent}` (included in this export)\n"),
            Some(parent) => format!(
                "- Parent: `{parent}` (not included in this session-only export; export from the root with the tree scope to include it)\n"
            ),
        };
        out += &format!("- Launched by: {}", inline(&session["launched_by"]));
        if text("parent_call_id").is_some() {
            out += &format!(" via call `{}`", inline(&session["parent_call_id"]));
        }
        out += "\n";
        if children.is_empty() {
            out += "- Children: none\n";
        } else {
            let listed = Some(quoted(&included)).filter(|t| !t.is_empty()).unwrap_or("none".into());
            out += &format!("- Children in this export: {listed}\n");
            if !outside.is_empty() {
                out += &format!(
                    "- Other children not in this export: {} (their conversations are separate contexts; use the tree scope)\n",
                    quoted(&outside)
                );
            }
        }
        out += &format!("- Archived: {}\n", if session["archived"] == true { "yes" } else { "no" });
        out += &format!("- Created: {} · Updated: {}\n", iso(&session["created"]), iso(&session["updated"]));
        if snapshot.is_null() {
            out += "- Snapshot: none stored\n";
        } else {
            let agent = &snapshot["agent"];
            let stored = created.as_f64().filter(|c| *c != 0.0).map_or("unknown".into(), utc_seconds);
            out += &format!(
                "- Snapshot: version {} · origin `{}` · stored {stored}\n",
                py_str(&snapshot["version"]),
                inline(&origin)
            );
            out += &format!("- Snapshot agent: `{}` · source `{}`", inline(&agent["name"]), inline(&agent["source"]));
            if agent["fingerprint"].as_str().is_some_and(|f| !f.is_empty()) {
                out += &format!(" · fingerprint `{}`", inline(&agent["fingerprint"]));
            }
            let instruction = &snapshot["instruction_file"];
            out += &format!(
                "\n- Instruction file: `{}` · status `{}`\n",
                inline(&instruction["path"]),
                inline(&instruction["status"])
            );
        }
        out += &format!("- Messages: {} · Events: {}\n", counts["messages"], counts["events"]);
        let compacted = self.compaction(id)?;
        if !compacted.is_null() {
            out += &format!(
                "- Events compacted: {} diagnostic events removed; messages, snapshots and turn summaries are retained.\n",
                compacted["removed"]
            );
        }
        out += if running {
            "- Status at the boundary: **running** — this is the durable partial state; the turn was not interrupted or waited for and later output is not included.\n"
        } else {
            "- Status at the boundary: not running\n"
        };
        out += &format!("\n**Snapshot note:** {notice}\n\n");
        if snapshot.is_object() {
            out += "### Stored snapshot instructions\n\nThis is the snapshot described above, not a reconstruction of earlier request prompts.\n\n";
            out += &match snapshot["system_prompt"].as_str() {
                Some(prompt) => fence(prompt, "text") + "\n\n",
                None => "No system prompt was stored in this snapshot.\n\n".into(),
            };
            let tools = snapshot.get("tool_definitions").cloned().unwrap_or_else(|| json!({}));
            out += &format!("### Stored snapshot tool definitions\n\n{}\n\n", fence(&indented(&tools), "json"));
        }
        if counts["messages"] == 0 {
            out += "No messages were stored for this session.\n";
            return Ok(sink(&out)?);
        }
        out += "### Stored context, in order\n\n";
        sink(&out)?;
        for message in self.messages(id)? {
            sink(&markdown_message(&message))?;
        }
        Ok(())
    }
}

/// Redact actual transport headers, preserving request bodies and tool data.
pub fn redact_transport(kind: &str, mut value: Value) -> Value {
    if matches!(kind, "wire_request" | "wire_response")
        && let Some(headers) = value.get_mut("headers").and_then(Value::as_object_mut)
    {
        for (name, header) in headers.iter_mut() {
            let text = header.as_str().unwrap_or_default();
            if let Some(redacted) = redact_headers([(name.as_str(), text)]).remove(name.as_str())
                && redacted != text
            {
                *header = redacted;
            }
        }
    }
    value
}

fn dumps(value: &Value) -> String {
    py_dumps(value, &PyOptions::default().unicode())
}

fn indented(value: &Value) -> String {
    py_dumps(value, &PyOptions::default().unicode().indented(2))
}

/// Python's `str()` of a JSON value.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => py_dumps(other, &PyOptions::default().unicode()),
    }
}

/// One-line display text for metadata.
fn inline(value: &Value) -> String {
    py_str(value).split(nx_base::compat::is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

fn iso(value: &Value) -> String {
    utc_seconds(value.as_f64().unwrap_or(0.0))
}

/// A fence longer than any backtick run in `text`, so the content cannot close it.
fn fence(text: &str, lang: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(3.max(longest + 1));
    format!("{ticks}{lang}\n{text}\n{ticks}")
}

fn snapshot_notice(origin: &Value, created: Option<f64>, present: bool) -> String {
    if !present {
        return "No stored snapshot exists for this session. Its original prompt is unknown; this export does not reconstruct one.".into();
    }
    let when = created.filter(|c| *c != 0.0).map(|c| format!(" at {}", utc_seconds(c))).unwrap_or_default();
    match origin.as_str() {
        Some("created") => format!(
            "Recorded when the session was created{when}. Its frozen agent prompt is the one this session started with; later explicit changes (tools, model, directory or agent) are recorded forward in the stored messages, and an agent switch replaces this snapshot."
        ),
        Some("agent-switch") => format!(
            "Rebuilt when the session's agent was switched{when}. This is the configuration after the switch, not the session's original historical prompt. Earlier requests used the earlier prompt, which is not retained in this snapshot. Historical wire_request events in the JSON export may retain those requests."
        ),
        Some("reconstructed") => RECONSTRUCTED_NOTE.into(),
        other => format!(
            "Snapshot origin {}{when}. The export reports the stored snapshot as it is; it is not presented as the original historical prompt.",
            shown(other)
        ),
    }
}

fn wire_line(part: &Value) -> String {
    let mut pieces = Vec::new();
    if part["origin"].as_str().is_some_and(|o| !o.is_empty()) {
        pieces.push(format!("origin `{}`", inline(&part["origin"])));
    }
    pieces.push(if part["raw"].is_null() { "raw wire item: none" } else { "raw wire item: present" }.into());
    pieces.join(" · ")
}

fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn markdown_part(part: &Value) -> String {
    let kind = part["type"].as_str().unwrap_or_default();
    let label = match kind {
        "text" => "Text".into(),
        "reasoning" => "Reasoning".into(),
        "tool_call" => "Tool call".into(),
        "tool_result" => "Tool result".into(),
        _ => format!("Unknown part ({})", py_str(&part["type"])),
    };
    let mut out = format!("##### {label}\n\n");
    let str_of = |key: &str| part[key].as_str().unwrap_or_default();
    match kind {
        "reasoning" => {
            let summary = str_of("summary");
            let encrypted = &part["raw"]["encrypted_content"];
            let encrypted = match encrypted {
                Value::Null => None,
                other => Some(py_str(other)).filter(|e| !e.is_empty()),
            };
            if !summary.is_empty() {
                out += &format!("Readable reasoning summary:\n\n{}\n\n", fence(summary, "text"));
            } else if encrypted.is_none() {
                out += "No readable reasoning text was stored.\n\n";
            }
            if let Some(encrypted) = encrypted {
                out += &format!(
                    "Encrypted reasoning: present ({} characters of encrypted state) and not readable. It is replayed unchanged to the same provider.\n\n",
                    grouped(encrypted.chars().count())
                );
            }
            out += &(wire_line(part) + "\n\n");
        }
        "tool_call" => {
            out += &format!("Name: `{}` · call id: `{}`\n\n", inline(&part["name"]), inline(&part["id"]));
            let arguments = str_of("arguments");
            match parse(arguments).ok().filter(|p| !p.is_null()) {
                Some(parsed) => {
                    out += "Arguments (formatted JSON; the stored JSON text is preserved in the JSON export):\n\n";
                    out += &(fence(&indented(&parsed), "json") + "\n\n");
                }
                None => {
                    out += "Arguments (not valid JSON; reproduced verbatim):\n\n";
                    out += &(fence(arguments, "text") + "\n\n");
                }
            }
            out += &(wire_line(part) + "\n\n");
        }
        "tool_result" => {
            let flag = if part["is_error"] == true { " (error)" } else { "" };
            out += &format!("Call id: `{}`{flag}\n\n{}\n\n", inline(&part["call_id"]), fence(str_of("output"), "text"));
        }
        "image" => {
            out += &format!("Image: {}\n\n![Image]({})\n\n", inline(&part["name"]), str_of("data_url"));
        }
        "text" => out += &format!("{}\n\n{}\n\n", fence(str_of("text"), "text"), wire_line(part)),
        _ => out += &(fence(&indented(part), "json") + "\n\n"),
    }
    out
}

fn markdown_message(message: &Value) -> String {
    let stamp = message["created"].as_f64().filter(|c| *c != 0.0).map_or("unknown time".into(), utc_seconds);
    let mut out = format!(
        "#### Message {} · {} · `{}`\n\n_{stamp} · stored in session order_\n\n",
        py_str(&message["seq"]),
        py_str(&message["role"]),
        py_str(&message["id"])
    );
    let parts = message["parts"].as_array().map(Vec::as_slice).unwrap_or_default();
    let notice = message["role"] == "user"
        && parts.iter().any(|p| {
            p["type"] == "text" && NOTICE_PREFIXES.iter().any(|n| p["text"].as_str().unwrap_or_default().starts_with(n))
        });
    if notice {
        out += "Kind: context notice stored as a user message for provider context; it may not yet have been sent.\n\n";
    }
    if parts.is_empty() {
        out += "No parts were stored for this message.\n\n";
    }
    for part in parts {
        out += &markdown_part(part);
    }
    out
}
