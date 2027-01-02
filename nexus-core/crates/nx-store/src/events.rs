//! The durable event log, lifecycle tables, messages, handoffs and the mutation journal.

use std::collections::HashMap;

use nx_base::ids::new_id;
use nx_base::time::now;
use nx_types::{Image, Message, Part, Role, StoredMessage};
use rusqlite::types::Value as Sql;
use rusqlite::{ErrorCode, Row, params_from_iter};
use serde_json::{Map, Value, json};

use crate::db::{Db, compact, marks, parse, text};
use crate::error::{Error, Result};
use crate::payloads::{self, PreparedBody};
use crate::{artifacts, search::prompt_text};

/// Retained response bytes; larger results replay as a bounded accepted record.
pub const MUTATION_BODY_MAX: usize = 64 * 1024;
const WEEK: f64 = 7.0 * 24.0 * 3600.0;
/// Rows one maintenance call looks through, so a scan that matches nothing still releases the lock soon.
const IMAGE_SCAN_WINDOW: i64 = 200;

/// One event to store.
pub struct NewEvent<'a> {
    pub session_id: Option<&'a str>,
    pub seq: i64,
    pub time: f64,
    pub kind: &'a str,
    pub data: &'a Value,
    /// Internal metadata letting retention schedule the payload lifetime.
    pub turn_id: Option<&'a str>,
    pub body: Body,
}

/// The payload, when the caller already encoded it off the lock.
#[derive(Default)]
pub enum Body {
    #[default]
    Unprepared,
    /// A wire event's split body.
    Wire(PreparedBody),
    /// Any other event's `data` as compact JSON text.
    Json(String),
}

/// A keyed request to journal in the same transaction as its effect.
#[derive(Clone, Debug, Default)]
pub struct NewMutation {
    pub key: String,
    pub fingerprint: String,
    pub operation: String,
    pub target: String,
    pub state: Option<String>,
    pub status: Option<i64>,
    pub body: Option<Value>,
    pub turn_id: Option<String>,
    pub resource: Option<String>,
    pub resolved: Option<f64>,
    pub expires: Option<f64>,
}

pub(crate) fn sql_value(value: &Value) -> Sql {
    match value {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Sql::Integer(i),
            None => n.as_f64().map_or_else(|| Sql::Text(n.to_string()), Sql::Real),
        },
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(compact(other)),
    }
}

pub(crate) fn json_of(value: Sql) -> Value {
    match value {
        Sql::Null => Value::Null,
        Sql::Integer(i) => i.into(),
        Sql::Real(f) => f.into(),
        Sql::Text(t) => t.into(),
        Sql::Blob(b) => String::from_utf8_lossy(&b).into_owned().into(),
    }
}

fn role(name: &str) -> Result<Role> {
    match name {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "tool" => Ok(Role::Tool),
        _ => Err(Error::value("unknown role")),
    }
}

/// The columns of a `message` row.
type MessageColumns = (String, String, i64, String, String, f64, Option<String>, Option<String>, Option<String>);

pub(crate) fn message_columns(r: &Row<'_>) -> rusqlite::Result<MessageColumns> {
    Ok((
        r.get("id")?,
        r.get("session_id")?,
        r.get("seq")?,
        r.get("role")?,
        r.get("parts")?,
        r.get("created")?,
        r.get("delivery")?,
        r.get("origin")?,
        r.get("notices")?,
    ))
}

pub(crate) fn stored_message(columns: MessageColumns) -> Result<StoredMessage> {
    let (id, session_id, seq, kind, parts, created, delivery, origin, notices) = columns;
    let message = Message::from_stored_parts(role(&kind)?, parse(&parts)?)?;
    let notices = match notices.filter(|n| !n.is_empty()) {
        Some(n) => match parse(&n)? {
            Value::Array(items) => items,
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    Ok(StoredMessage { id, session_id, seq, message, created, delivery, origin, notices })
}

/// A message row as the API shows it.
pub(crate) fn message_json(columns: MessageColumns) -> Result<Value> {
    let (id, session_id, seq, role, parts, created, delivery, origin, notices) = columns;
    let mut out = json!({"id": id, "session_id": session_id, "seq": seq, "created": created, "role": role});
    out["parts"] = parse(&parts)?;
    for (key, value) in [("delivery", delivery), ("origin", origin)] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            out[key] = value.into();
        }
    }
    if let Some(notices) = notices.filter(|n| !n.is_empty()) {
        out["notices"] = parse(&notices)?;
    }
    Ok(out)
}

/// The columns an event is rebuilt from.
pub(crate) struct EventColumns {
    pub id: i64,
    seq: i64,
    time: f64,
    kind: String,
    session_id: Option<String>,
    data: String,
    pub payload_bytes: i64,
    pub payload_state: String,
    body_sha: Option<String>,
}

pub(crate) fn event_columns(r: &Row<'_>) -> rusqlite::Result<EventColumns> {
    Ok(EventColumns {
        id: r.get("id")?,
        seq: r.get("seq")?,
        time: r.get("time")?,
        kind: r.get("type")?,
        session_id: r.get("session_id")?,
        data: r.get("data")?,
        payload_bytes: r.get("payload_bytes")?,
        payload_state: r.get("payload_state")?,
        body_sha: r.get("body_sha")?,
    })
}

fn constraint(error: &Error) -> bool {
    matches!(error, Error::Db(e) if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation))
}

impl Db {
    // -- events ----------------------------------------------------------------

    /// Commit one event and return its durable id, or `None` when it names a session that no longer exists.
    /// Any other storage failure is raised; the caller must not publish an event that was not stored.
    pub fn append_event(&self, event: NewEvent<'_>) -> Result<Option<i64>> {
        let wire = payloads::is_wire(event.kind);
        let (prepared, data, size) = if wire {
            let prepared = match event.body {
                Body::Wire(prepared) => prepared,
                _ => payloads::prepare_body(event.data, event.kind == "wire_request"),
            };
            let size = prepared.raw_bytes;
            (Some(prepared), String::new(), size)
        } else {
            let data = match event.body {
                Body::Json(data) => data,
                _ => compact(event.data),
            };
            let size = data.len();
            (None, data, size)
        };
        let mut pressure = None;
        let result = self.transaction(|| {
            let (mut body_sha, mut data, mut stored) = (None, data, size);
            if let Some(prepared) = &prepared {
                let sha = payloads::write_body(&self.conn, prepared)?;
                data = payloads::stored_marker(&sha);
                stored = data.len();
                body_sha = Some(sha);
            }
            self.exec(
                "insert into event (session_id, seq, time, type, data, payload_bytes, stored_bytes, payload_state, body_sha, turn_id, turn_link_checked) values (?, ?, ?, ?, ?, ?, ?, 'full', ?, ?, ?)",
                rusqlite::params![event.session_id, event.seq, event.time, event.kind, data, size as i64,
                    stored as i64, body_sha, event.turn_id, i64::from(event.turn_id.is_some())],
            )?;
            let id = self.conn.last_insert_rowid();
            self.record_lifecycle(event.session_id, event.kind, event.data, event.time)?;
            self.exec("update log set head_high = max(head_high, ?) where id = 1", [id])?;
            if let Some(limit) = self.pressure_bytes.get().filter(|_| body_sha.is_some()) {
                let wire: i64 = self.scalar("select wire_bytes from storage_metrics where id = 1", [])?;
                pressure = Some(wire > limit);
            }
            Ok(id)
        });
        match result {
            Ok(id) => {
                match pressure {
                    Some(true) => {
                        if !self.pressure_notified.replace(true) {
                            let callback = self.on_pressure.borrow().clone();
                            if let Some(callback) = callback {
                                callback();
                            }
                        }
                    }
                    Some(false) => self.pressure_notified.set(false),
                    None => {}
                }
                Ok(Some(id))
            }
            Err(error) => {
                if constraint(&error)
                    && let Some(session) = event.session_id
                    && !self.exists("select 1 from session where id = ?", [session])?
                {
                    return Ok(None);
                }
                Err(error)
            }
        }
    }

    /// Call `callback` once each time stored wire bytes rise above `bytes`.
    pub fn set_pressure(&self, bytes: Option<i64>, callback: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        self.pressure_bytes.set(bytes);
        *self.on_pressure.borrow_mut() = callback;
    }

    /// Decode one stored event's payload, including an explicit expiry marker.
    pub(crate) fn event_data(&self, row: &EventColumns) -> Result<Value> {
        if row.payload_state == payloads::EXPIRED {
            return Ok(payloads::expand_marker(parse(&row.data)?));
        }
        if let Some(sha) = row.body_sha.as_deref().filter(|s| !s.is_empty()) {
            return Ok(payloads::read_body(&self.conn, sha)?.unwrap_or_else(|| {
                payloads::unavailable_marker(
                    &row.kind,
                    row.payload_bytes,
                    row.time,
                    "a stored event body component is missing",
                )
            }));
        }
        parse(&row.data)
    }

    fn event_value(&self, row: EventColumns) -> Result<Value> {
        let data = self.event_data(&row)?;
        let mut event = json!({"id": row.id, "seq": row.seq, "time": row.time, "type": row.kind,
                               "session_id": row.session_id, "data": data, "payload_state": row.payload_state});
        if row.payload_state == payloads::EXPIRED {
            event["expired"] = true.into();
            event["original_bytes"] = row.payload_bytes.into();
        }
        Ok(event)
    }

    fn event_values(&self, rows: Vec<EventColumns>) -> Result<Vec<Value>> {
        rows.into_iter().map(|r| self.event_value(r)).collect()
    }

    /// Stored events with `after < id <= upto`, in order, at most `limit`.
    pub fn replay(&self, after: i64, upto: i64, limit: usize) -> Result<Vec<Value>> {
        let rows = self.rows(
            "select * from event where id > ? and id <= ? order by id limit ?",
            (after, upto, limit as i64),
            event_columns,
        )?;
        self.event_values(rows)
    }

    pub fn events(&self, session_id: &str, after: i64, limit: usize, types: Option<&[&str]>) -> Result<Vec<Value>> {
        let mut sql = "select * from event where session_id = ? and id > ?".to_owned();
        let mut params = vec![Sql::from(session_id.to_owned()), after.into()];
        if let Some(types) = types.filter(|t| !t.is_empty()) {
            sql.push_str(&format!(" and type in ({})", marks(types.len())));
            params.extend(types.iter().map(|t| Sql::from((*t).to_owned())));
        }
        sql.push_str(" order by id limit ?");
        params.push((limit as i64).into());
        let rows = self.rows(&sql, params_from_iter(params), event_columns)?;
        self.event_values(rows)
    }

    pub fn event_counts(&self, session_id: &str) -> Result<Map<String, Value>> {
        Ok(self
            .rows("select type, count(*) n from event where session_id = ? group by type", [session_id], |r| {
                Ok((r.get::<_, String>(0)?, Value::from(r.get::<_, i64>(1)?)))
            })?
            .into_iter()
            .collect())
    }

    pub fn log_generation(&self) -> &str {
        &self.generation
    }

    /// The highest durable event id ever committed, even after retention removed it.
    pub fn log_head(&self) -> Result<i64> {
        Ok(self
            .one("select max(head_high, (select coalesce(max(id), 0) from event)) from log where id = 1", [], |r| {
                r.get::<_, Option<i64>>(0)
            })?
            .flatten()
            .unwrap_or(0))
    }

    /// The last event id removed by retention; 0 means nothing was removed.
    pub fn log_floor(&self) -> Result<i64> {
        Ok(self.one("select floor from log where id = 1", [], |r| r.get(0))?.unwrap_or(0))
    }

    pub fn has_event(&self, kind: &str, fields: &Map<String, Value>, session_id: Option<&str>) -> Result<bool> {
        if let Some(session) = session_id
            && matches!(
                kind,
                "question.asked"
                    | "question.replied"
                    | "permission.asked"
                    | "permission.replied"
                    | "bash.started"
                    | "bash.finished"
            )
            && let Some((category, action)) = kind.split_once('.')
        {
            self.migrate_session_lifecycle(session)?;
            let rows: Vec<Option<String>> = if category == "bash" {
                self.rows(&format!("select {action} from bash_job where session_id = ?"), [session], |r| r.get(0))?
            } else {
                self.rows(
                    &format!("select {action} from wait_record where session_id = ? and kind = ?"),
                    [session, category],
                    |r| r.get(0),
                )?
            };
            return Ok(rows.into_iter().flatten().any(|data| {
                parse(&data).is_ok_and(|data| fields.iter().all(|(k, v)| data.get(k).unwrap_or(&Value::Null) == v))
            }));
        }
        let mut conditions = vec!["type = ?"];
        let mut params = vec![Sql::from(kind.to_owned())];
        if let Some(session) = session_id {
            conditions.push("session_id = ?");
            params.push(session.to_owned().into());
        }
        for (key, value) in fields {
            conditions.push("json_extract(data, ?) = ?");
            params.push(format!("$.{key}").into());
            params.push(sql_value(value));
        }
        self.exists(
            &format!("select 1 from event where {} limit 1", conditions.join(" and ")),
            params_from_iter(params),
        )
    }

    /// The `fields` values of a session's events of one type, read once.
    pub fn event_key_set(&self, session_id: &str, kind: &str, fields: &[&str]) -> Result<Vec<Vec<Value>>> {
        let columns: Vec<String> = fields.iter().map(|f| format!("json_extract(data, '$.{f}')")).collect();
        let rows = self.rows(
            &format!("select distinct {} from event where session_id = ? and type = ?", columns.join(", ")),
            [session_id, kind],
            |r| (0..fields.len()).map(|i| r.get::<_, Sql>(i).map(json_of)).collect(),
        )?;
        Ok(rows)
    }

    // -- lifecycle tables --------------------------------------------------------

    fn record_lifecycle(&self, session_id: Option<&str>, kind: &str, data: &Value, at: f64) -> Result<()> {
        let Some(session) = session_id else { return Ok(()) };
        if matches!(kind, "code.cell" | "code.call" | "kernel.deleted") {
            self.exec(
                "insert into session_diagnostics (session_id, code_used) values (?, 1) on conflict(session_id) do update set code_used = 1",
                [session],
            )?;
        }
        let ident = match data.get("id") {
            Some(Value::String(s)) if !s.is_empty() => Sql::Text(s.clone()),
            Some(n @ Value::Number(_)) if n.as_f64() != Some(0.0) => sql_value(n),
            _ => return Ok(()),
        };
        let Some((category, action)) = kind.split_once('.') else { return Ok(()) };
        if !matches!(action, "asked" | "replied" | "started" | "finished") {
            return Ok(());
        }
        let raw = compact(data);
        match (category, action) {
            ("question" | "permission", "asked" | "replied") => self.exec(
                &format!("insert into wait_record (session_id, kind, ident, {action}, {action}_at) values (?, ?, ?, ?, ?) on conflict(session_id, kind, ident) do update set {action} = excluded.{action}, {action}_at = excluded.{action}_at"),
                (session, category, ident, raw, at),
            )?,
            ("bash", "started" | "finished") => self.exec(
                &format!("insert into bash_job (session_id, ident, {action}) values (?, ?, ?) on conflict(session_id, ident) do update set {action} = excluded.{action}"),
                (session, ident, raw),
            )?,
            _ => 0,
        };
        Ok(())
    }

    /// Only a legacy session is scanned, once; later reads use the small state tables.
    pub(crate) fn migrate_session_lifecycle(&self, session_id: &str) -> Result<()> {
        let migrated: Option<i64> =
            self.one("select migrated from session_diagnostics where session_id = ?", [session_id], |r| r.get(0))?;
        if migrated.is_some_and(|m| m != 0) {
            return Ok(());
        }
        self.transaction(|| {
            let events: Vec<(String, String, f64)> = self.rows(
                "select type, data, time from event where session_id = ? and type in ('question.asked', 'question.replied', 'permission.asked', 'permission.replied', 'bash.started', 'bash.finished', 'code.cell', 'code.call', 'kernel.deleted') order by id",
                [session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            for (kind, data, at) in events {
                self.record_lifecycle(Some(session_id), &kind, &parse(&data)?, at)?;
            }
            self.exec(
                "insert into session_diagnostics (session_id, migrated) values (?, 1) on conflict(session_id) do update set migrated = 1",
                [session_id],
            )?;
            Ok(())
        })
    }

    pub fn unfinished_bash_jobs(&self, session_id: &str) -> Result<Vec<String>> {
        self.migrate_session_lifecycle(session_id)?;
        self.rows(
            "select ident from bash_job where session_id = ? and started is not null and finished is null order by rowid",
            [session_id],
            |r| r.get(0),
        )
    }

    pub fn open_bash_jobs(&self) -> Result<Vec<(String, String)>> {
        // Legacy adoption is one time; no cold-start scan of the global event log.
        let ids: Vec<String> = self.rows("select id from session", [], |r| r.get(0))?;
        for id in ids {
            self.migrate_session_lifecycle(&id)?;
        }
        self.rows("select session_id, ident from bash_job where started is not null and finished is null", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
    }

    pub fn wait_lifecycle(&self, session_id: &str, since: Option<f64>) -> Result<Value> {
        self.migrate_session_lifecycle(session_id)?;
        let mut out = json!({"questions_asked": [], "questions_replied": [], "approvals_asked": [],
                             "approvals_replied": []});
        for action in ["asked", "replied"] {
            let rows: Vec<(String, String)> = self.rows(
                &format!("select kind, {action} from wait_record where session_id = ?1 and {action} is not null and (?2 is null or {action}_at >= ?2) order by {action}_at, rowid"),
                (session_id, since),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            for (kind, data) in rows {
                let category = if kind == "question" { "questions" } else { "approvals" };
                let data = parse(&data)?;
                if let Some(list) = out[format!("{category}_{action}").as_str()].as_array_mut() {
                    list.push(data);
                }
            }
        }
        Ok(out)
    }

    pub fn keep_diagnostics(&self, session_id: &str, keep: bool) -> Result<()> {
        self.exec(
            "insert into session_diagnostics (session_id, keep) values (?, ?) on conflict(session_id) do update set keep = excluded.keep",
            (session_id, i64::from(keep)),
        )?;
        Ok(())
    }

    pub fn code_used(&self, session_id: &str) -> Result<bool> {
        self.migrate_session_lifecycle(session_id)?;
        let used: Option<i64> =
            self.one("select code_used from session_diagnostics where session_id = ?", [session_id], |r| r.get(0))?;
        Ok(used.is_some_and(|u| u != 0))
    }

    // -- messages ----------------------------------------------------------------

    pub(crate) fn insert_message(
        &self,
        session_id: &str,
        message: &Message,
        at: f64,
        origin: Option<&str>,
        notices: &[Value],
    ) -> Result<StoredMessage> {
        let seq: i64 =
            self.scalar("select coalesce(max(seq), 0) + 1 from message where session_id = ?", [session_id])?;
        let message = self.store_images(session_id, message, at)?;
        let id = new_id("msg");
        let parts = message.to_json();
        self.exec(
            "insert into message (id, session_id, seq, role, parts, created, event_id, origin, notices) values (?, ?, ?, ?, ?, ?, null, ?, ?)",
            rusqlite::params![id, session_id, seq, message.role.as_str(), text(&parts["parts"]), at, origin,
                (!notices.is_empty()).then(|| text(&json!(notices)))],
        )?;
        self.exec("update session set updated = ? where id = ?", (at, session_id))?;
        if message.role == Role::User {
            self.index_message(session_id, &id, &message)?;
        }
        Ok(StoredMessage {
            id,
            session_id: session_id.to_owned(),
            seq,
            message,
            created: at,
            delivery: None,
            origin: origin.map(str::to_owned),
            notices: notices.to_vec(),
        })
    }

    /// The message with each inline image moved to the artifact store, as a reference. Runs inside the caller's
    /// transaction. An image whose bytes cannot be stored stays inline rather than being lost.
    fn store_images(&self, session_id: &str, message: &Message, at: f64) -> Result<Message> {
        let mut message = message.clone();
        for part in &mut message.parts {
            let Part::Image(image) = part else { continue };
            let Some(data_url) = image.data_url.as_deref().filter(|d| !d.is_empty() && image.artifact.is_none()) else {
                continue;
            };
            let header = data_url.split(',').next().unwrap_or_default();
            let header = header.strip_prefix("data:").unwrap_or(header);
            let mime = artifacts::clean_mime(Some(header.strip_suffix(";base64").unwrap_or(header)));
            let Ok(raw) = artifacts::decode(data_url) else { continue };
            let Ok(sha) = artifacts::write_blob(&raw) else { continue };
            let artifact = new_id("art");
            let name: String = image.name.chars().take(120).collect();
            self.exec(
                "insert into artifact (id, session_id, sha, mime, name, bytes, source, created) values (?, ?, ?, ?, ?, ?, 'user', ?)",
                (&artifact, session_id, sha, &mime, name, raw.len() as i64, at),
            )?;
            *part = Part::Image(Image {
                data_url: None,
                name: image.name.clone(),
                artifact: Some(artifact),
                mime: Some(mime),
            });
        }
        Ok(message)
    }

    /// Move inline images of older stored user messages to the artifact store, a few messages per call. Returns
    /// the messages rewritten.
    pub fn externalize_message_images(&self, limit: usize, window: Option<i64>) -> Result<usize> {
        let window = window.unwrap_or(IMAGE_SCAN_WINDOW);
        let cursor: i64 =
            self.one("select image_cursor from storage_metrics where id = 1", [], |r| r.get(0))?.unwrap_or(0);
        let rows: Vec<(i64, String, String, f64)> = self.rows(
            "select rowid, session_id, parts, created from message where rowid > ? and role = 'user' and instr(parts, '\"data_url\": \"data:') > 0 and rowid <= ? order by rowid limit ?",
            (cursor, cursor + window, limit as i64),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let Some(last) = rows.last().map(|r| r.0) else {
            // New messages are stored by reference, so later passes start from the newest message.
            self.exec(
                "update storage_metrics set image_cursor = min(?, (select coalesce(max(rowid), 0) from message)) where id = 1",
                [cursor + window],
            )?;
            return Ok(0);
        };
        self.transaction(|| {
            let mut rewritten = 0;
            for (rowid, session, parts, created) in rows {
                let before = Message::from_json(&json!({"role": "user", "parts": parse(&parts)?}))?;
                let after = self.store_images(&session, &before, created)?;
                if after != before {
                    self.exec(
                        "update message set parts = ? where rowid = ?",
                        (text(&after.to_json()["parts"]), rowid),
                    )?;
                    rewritten += 1;
                }
            }
            self.exec("update storage_metrics set image_cursor = ? where id = 1", [last])?;
            Ok(rewritten)
        })
    }

    pub fn append_message(
        &self,
        session_id: &str,
        message: &Message,
        origin: Option<&str>,
        notices: &[Value],
    ) -> Result<StoredMessage> {
        self.transaction(|| self.insert_message(session_id, message, now(), origin, notices))
    }

    /// Append a message unless `key` was already recorded; the preference holds the stored message's id.
    pub fn append_message_once(
        &self,
        session_id: &str,
        message: &Message,
        origin: Option<&str>,
        key: &str,
    ) -> Result<Option<StoredMessage>> {
        self.transaction(|| {
            if self.exists("select 1 from preference where name = ?", [key])? {
                return Ok(None);
            }
            let stored = self.insert_message(session_id, message, now(), origin, &[])?;
            self.set_preference(key, Some(&stored.id))?;
            Ok(Some(stored))
        })
    }

    /// Add one part at the end of an already stored message and return the updated row.
    pub fn append_message_part(&self, message_id: &str, part: &Part) -> Result<StoredMessage> {
        self.transaction(|| {
            let Some(mut stored) = self.stored_messages("select * from message where id = ?", [message_id])?.into_iter().next() else {
                return Err(Error::NotFound(format!("no message {message_id}")));
            };
            stored.message.parts.push(part.clone());
            let parts = stored.message.to_json();
            self.exec("update message set parts = ? where id = ?", (text(&parts["parts"]), message_id))?;
            Ok(stored)
        })
    }

    /// The first message of a continued session: the summary, tagged `handoff`.
    pub fn append_handoff(&self, session_id: &str, message: &Message, notices: &[Value]) -> Result<StoredMessage> {
        let mut stored = self.transaction(|| {
            let stored = self.insert_message(session_id, message, now(), None, notices)?;
            self.exec("update message set delivery = 'handoff' where id = ?", [&stored.id])?;
            Ok(stored)
        })?;
        stored.delivery = Some("handoff".into());
        Ok(stored)
    }

    pub(crate) fn stored_messages(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<StoredMessage>> {
        self.decode_rows(sql, params, |row| stored_message(message_columns(row)?))
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<StoredMessage>> {
        self.stored_messages("select * from message where session_id = ? order by seq", [session_id])
    }

    /// Provider history needs neither row identity nor UI notices.
    pub fn context_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        self.decode_rows("select role, parts from message where session_id = ? order by seq", [session_id], |row| {
            let kind = role(&row.get::<_, String>(0)?)?;
            let parts = row.get_ref(1)?.as_str().map_err(|e| Error::value(e.to_string()))?;
            Ok(Message::from_stored_parts(kind, parse(parts)?)?)
        })
    }

    /// The `limit` messages just before sequence `before` (the newest when `None`), oldest first, as
    /// `{"messages", "more", "oldest_seq"}`.
    pub fn messages_page(&self, session_id: &str, before: Option<i64>, limit: usize) -> Result<Value> {
        let fetch = limit as i64 + 1;
        let mut rows = match before {
            Some(seq) => self.rows(
                "select * from message where session_id = ? and seq < ? order by seq desc limit ?",
                (session_id, seq, fetch),
                message_columns,
            )?,
            None => self.rows(
                "select * from message where session_id = ? order by seq desc limit ?",
                (session_id, fetch),
                message_columns,
            )?,
        };
        let more = rows.len() > limit;
        rows.truncate(limit);
        rows.reverse();
        let oldest = rows.first().map(|r| r.2);
        let messages = rows.into_iter().map(message_json).collect::<Result<Vec<_>>>()?;
        Ok(json!({"messages": messages, "more": more, "oldest_seq": oldest}))
    }

    /// Messages after a turn's starting sequence.
    pub fn messages_after_seq(&self, session_id: &str, seq: i64) -> Result<Vec<StoredMessage>> {
        self.stored_messages("select * from message where session_id = ? and seq > ? order by seq", (session_id, seq))
    }

    pub fn message_event_id(&self, message_id: &str) -> Result<Option<i64>> {
        Ok(self.one("select event_id from message where id = ?", [message_id], |r| r.get(0))?.flatten())
    }

    /// New messages whose `message.added` event was not linked before a crash (old history has `-1`).
    pub fn messages_missing_events(&self) -> Result<Vec<StoredMessage>> {
        self.stored_messages("select * from message where event_id is null order by created, session_id, seq", [])
    }

    pub fn link_message_event(&self, message_id: &str, event_id: i64) -> Result<()> {
        self.exec("update message set event_id = ? where id = ?", (event_id, message_id))?;
        Ok(())
    }

    /// Link many saved messages to their announced events in one transaction.
    pub fn link_message_events(&self, links: &[(String, i64)]) -> Result<()> {
        if links.is_empty() {
            return Ok(());
        }
        self.transaction(|| {
            for (message, event) in links {
                self.link_message_event(message, *event)?;
            }
            Ok(())
        })
    }

    pub fn event_for_message(&self, session_id: &str, message_id: &str) -> Result<Option<i64>> {
        self.one(
            "select id from event where type = 'message.added' and session_id = ? and json_extract(data, '$.id') = ? order by id limit 1",
            [session_id, message_id],
            |r| r.get(0),
        )
    }

    /// Every announced message id in one session mapped to its first `message.added` event.
    pub fn message_events(&self, session_id: &str) -> Result<HashMap<String, i64>> {
        let rows: Vec<(i64, Sql)> = self.rows(
            "select id, json_extract(data, '$.id') from event where type = 'message.added' and session_id = ? order by id",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut found = HashMap::new();
        for (id, message) in rows {
            if let Sql::Text(message) = message {
                found.entry(message).or_insert(id);
            }
        }
        Ok(found)
    }

    // -- handoff attempts --------------------------------------------------------

    pub fn start_handoff(&self, handoff_id: &str, session_id: &str, reason: &str, started_at: f64) -> Result<()> {
        self.exec(
            "insert into handoff (id, session_id, reason, status, started_at) values (?, ?, ?, 'running', ?)",
            (handoff_id, session_id, reason, started_at),
        )?;
        Ok(())
    }

    pub fn handoff(&self, handoff_id: &str) -> Result<Option<Map<String, Value>>> {
        self.map("select * from handoff where id = ?", [handoff_id])
    }

    pub fn active_handoff(&self, session_id: &str) -> Result<Option<Map<String, Value>>> {
        self.map(
            "select * from handoff where session_id = ? and status in ('running', 'stopping') order by started_at desc, rowid desc limit 1",
            [session_id],
        )
    }

    /// Running or stopping attempts and stopped ones for many sessions, in one query per chunk.
    #[allow(clippy::type_complexity)]
    pub fn handoffs_shared(
        &self,
        session_ids: &[String],
    ) -> Result<(HashMap<String, Map<String, Value>>, HashMap<String, Vec<Value>>)> {
        let mut active = HashMap::new();
        let mut stopped: HashMap<String, Vec<Value>> = HashMap::new();
        for chunk in session_ids.chunks(500) {
            let rows = self.maps(
                &format!("select id, session_id, reason, status, started_at, stopped_at from handoff where session_id in ({}) and status in ('running', 'stopping', 'stopped') order by started_at, rowid", marks(chunk.len())),
                params_from_iter(chunk),
            )?;
            for row in rows {
                let session = row.get("session_id").and_then(Value::as_str).unwrap_or_default().to_owned();
                if row.get("status").is_some_and(|s| s == "stopped") {
                    stopped.entry(session).or_default().push(
                        json!({"id": row["id"], "started_at": row["started_at"], "stopped_at": row["stopped_at"]}),
                    );
                } else {
                    active.insert(session, row);
                }
            }
        }
        Ok((active, stopped))
    }

    pub fn stopped_handoffs(&self, session_id: &str) -> Result<Vec<Map<String, Value>>> {
        self.maps(
            "select id, started_at, stopped_at from handoff where session_id = ? and status = 'stopped' order by started_at, rowid",
            [session_id],
        )
    }

    pub fn unfinished_handoffs(&self) -> Result<Vec<Map<String, Value>>> {
        self.maps("select * from handoff where status in ('running', 'stopping') order by started_at, rowid", [])
    }

    pub fn update_handoff(
        &self,
        handoff_id: &str,
        status: &str,
        stopped_at: Option<f64>,
        finished_at: Option<f64>,
        to_session_id: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        self.exec(
            "update handoff set status = ?, stopped_at = coalesce(?, stopped_at), finished_at = coalesce(?, finished_at), to_session_id = coalesce(?, to_session_id), error = coalesce(?, error) where id = ?",
            (status, stopped_at, finished_at, to_session_id, error, handoff_id),
        )?;
        Ok(())
    }

    // -- mutation journal --------------------------------------------------------

    /// One accepted mutation by client key, including its replayed response.
    pub fn mutation(&self, key: &str) -> Result<Option<Value>> {
        let Some(mut row) = self.map(
            "select key, fingerprint, operation, target, accepted, state, status, body, turn_id, resource, resolved, expires from mutation where key = ?",
            [key],
        )?
        else {
            return Ok(None);
        };
        let body = match row.get("body").and_then(Value::as_str).filter(|b| !b.is_empty()) {
            Some(body) => parse(body)?,
            None => Value::Null,
        };
        row.insert("body".into(), body);
        Ok(Some(Value::Object(row)))
    }

    fn required_mutation(&self, key: &str) -> Result<Value> {
        self.mutation(key)?.ok_or_else(|| Error::Key(format!("no pending mutation {key}")))
    }

    fn encode_body(mutation: &NewMutation, body: Option<&Value>) -> Option<String> {
        let body = body.filter(|b| !b.is_null())?;
        let encoded = compact(body);
        if encoded.len() <= MUTATION_BODY_MAX {
            return Some(encoded);
        }
        let mut bounded = json!({
            "replayed": true, "bounded": true, "key": mutation.key,
            "operation": mutation.operation, "target": mutation.target,
            "note": "the original response exceeded the retained size; inspect the resource for its current state",
            "resource": mutation.resource, "turn_id": mutation.turn_id,
        });
        if let Some(id) = body.as_object().and_then(|b| b.get("id")) {
            bounded["id"] = id.clone();
        }
        Some(text(&bounded))
    }

    /// Insert a journal row inside the caller's transaction.
    pub(crate) fn insert_mutation(&self, m: &NewMutation, at: f64) -> Result<()> {
        let encoded = Self::encode_body(m, m.body.as_ref());
        let state = m.state.as_deref().filter(|s| !s.is_empty()).unwrap_or("resolved");
        self.exec(
            "insert into mutation (key, fingerprint, operation, target, accepted, state, status, body, turn_id, resource, resolved, expires) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![m.key, m.fingerprint, m.operation, m.target, at, state, m.status, encoded, m.turn_id,
                m.resource, m.resolved, m.expires],
        )?;
        Ok(())
    }

    /// Persist intent for a keyed external effect before it runs.
    pub fn begin_mutation(
        &self,
        key: &str,
        fingerprint: &str,
        operation: &str,
        target: &str,
        resource: Option<&str>,
    ) -> Result<Value> {
        let mutation = NewMutation {
            key: key.into(),
            fingerprint: fingerprint.into(),
            operation: operation.into(),
            target: target.into(),
            state: Some("pending".into()),
            resource: resource.map(str::to_owned),
            ..Default::default()
        };
        self.insert_mutation(&mutation, now())?;
        self.required_mutation(key)
    }

    /// Record durable evidence that a keyed external effect returned.
    pub fn finish_mutation(
        &self,
        key: &str,
        status: i64,
        body: Option<&Value>,
        resource: Option<&str>,
        lifetime: Option<f64>,
    ) -> Result<Value> {
        let at = now();
        let entry = self.required_mutation(key)?;
        let field = |name: &str| entry[name].as_str().map(str::to_owned);
        let entry = NewMutation {
            key: key.into(),
            operation: field("operation").unwrap_or_default(),
            target: field("target").unwrap_or_default(),
            resource: field("resource"),
            turn_id: field("turn_id"),
            ..Default::default()
        };
        self.exec(
            "update mutation set state = 'resolved', status = ?, body = ?, resource = coalesce(?, resource), resolved = ?, expires = ? where key = ?",
            (status, Self::encode_body(&entry, body), resource, at, at + lifetime.unwrap_or(WEEK), key),
        )?;
        self.required_mutation(key)
    }

    /// Forget a pending intent whose request was refused before it took effect.
    pub fn discard_mutation(&self, key: &str) -> Result<()> {
        self.exec("delete from mutation where key = ? and state = 'pending'", [key])?;
        Ok(())
    }

    /// Turn an interrupted external effect into a stable, expiring unknown outcome.
    pub fn resolve_pending_mutations(&self, lifetime: Option<f64>, at: Option<f64>) -> Result<usize> {
        let moment = at.unwrap_or_else(now);
        let body = text(&json!({
            "error": "the daemon stopped before this operation's result was recorded; its outcome is unknown. Inspect the target before trying again.",
            "code": "mutation_outcome_unknown", "replayed": true, "bounded": true,
        }));
        self.exec(
            "update mutation set state = 'resolved', status = 409, body = ?, resolved = ?, expires = ? where state = 'pending'",
            (body, moment, moment + lifetime.unwrap_or(WEEK)),
        )
    }

    /// Record a completed mutation (keyed requests without their own transaction).
    pub fn record_mutation(&self, mut mutation: NewMutation, lifetime: Option<f64>) -> Result<Value> {
        let at = now();
        mutation.state = Some("resolved".into());
        mutation.resolved = Some(at);
        mutation.expires = Some(at + lifetime.unwrap_or(WEEK));
        self.insert_mutation(&mutation, at)?;
        self.required_mutation(&mutation.key)
    }

    /// Start the deduplication lifetime once a keyed turn reaches a terminal state.
    pub fn resolve_mutations_for_turn(&self, turn_id: &str, lifetime: Option<f64>) -> Result<usize> {
        let at = now();
        self.exec(
            "update mutation set state = 'resolved', resolved = ?, expires = ? where turn_id = ? and state != 'resolved'",
            (at, at + lifetime.unwrap_or(WEEK), turn_id),
        )
    }

    /// Remove expired resolved entries; unresolved entries never expire.
    pub fn prune_mutations(&self, at: Option<f64>) -> Result<usize> {
        self.exec(
            "delete from mutation where state = 'resolved' and expires is not null and expires < ?",
            [at.unwrap_or_else(now)],
        )
    }

    pub fn delete_mutation(&self, key: &str) -> Result<()> {
        self.exec("delete from mutation where key = ?", [key])?;
        Ok(())
    }

    /// Placeholder images are not prompts; used by input delivery.
    pub(crate) fn record_delivered_prompt(&self, session_id: &str, message: &Message) -> Result<()> {
        let (text, images) = prompt_text(message);
        if !nx_base::compat::py_strip(&text).is_empty() || images > 0 {
            self.exec(
                "insert into prompt_history (session_id, text, image_count, created) values (?, ?, ?, ?)",
                (session_id, text, images, now()),
            )?;
        }
        Ok(())
    }
}
