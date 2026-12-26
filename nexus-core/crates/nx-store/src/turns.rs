//! The durable execution lifecycle: `turn`, `turn_request`, `turn_attempt`, `turn_tool` and the usage ledger.

use std::collections::HashMap;

use nx_base::ids::new_id;
use nx_base::time::now;
use nx_types::{Media, Message, Part, Role, StoredMessage, ToolCall, ToolResult, Usage};
use rusqlite::types::Value as Sql;
use rusqlite::{Row, params_from_iter};
use serde_json::{Map, Value, json};

use crate::db::{Db, compact, marks, parse, row_map, text};
use crate::error::{Error, Result};
use crate::events::NewMutation;

const USAGE_COLUMNS: [&str; 4] = ["input_tokens", "cached_input_tokens", "output_tokens", "reasoning_tokens"];
/// Their names in the API.
const USAGE_KEYS: [&str; 4] = ["input", "cached", "output", "reasoning"];
/// Ledger key for a request whose model was never recorded.
pub const UNKNOWN_MODEL: &str = "unknown";
const TOOL_SCAN_WINDOW: i64 = 500;

pub(crate) type Columns = Map<String, Value>;

pub(crate) fn field(row: &Columns, name: &str) -> Value {
    row.get(name).cloned().unwrap_or(Value::Null)
}

pub(crate) fn str_of<'a>(row: &'a Columns, name: &str) -> &'a str {
    row.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// A JSON column; `NULL` or empty text gives `default`.
pub(crate) fn json_column(row: &Columns, name: &str, default: Value) -> Result<Value> {
    match row.get(name).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(text) => parse(text),
        None => Ok(default),
    }
}

fn usage_values(row: &Columns) -> Option<[i64; 4]> {
    row.get("input_tokens").filter(|v| !v.is_null())?;
    Some(USAGE_COLUMNS.map(|c| row.get(c).and_then(Value::as_i64).unwrap_or(0)))
}

/// API usage (`input`, `cached`, `output`, `reasoning`); null is unknown, never zeros.
pub(crate) fn usage_json(row: &Columns) -> Value {
    usage_values(row).map_or(Value::Null, |v| {
        Value::Object(USAGE_KEYS.iter().map(|k| (*k).to_owned()).zip(v.map(Value::from)).collect())
    })
}

fn columns_of(row: &Row<'_>) -> rusqlite::Result<Columns> {
    row_map(row)
}

fn turn_value(row: Columns) -> Result<Value> {
    let get = |k| field(&row, k);
    Ok(json!({
        "id": get("id"), "session_id": get("session_id"), "status": get("status"),
        "started": get("started"), "finished": get("finished"), "steps": get("steps"),
        "start_seq": get("start_seq"), "error": json_column(&row, "error", Value::Null)?,
        "recovery": get("recovery"), "notice_id": get("notice_id"),
        "data": json_column(&row, "data", json!({}))?, "ended": json_column(&row, "ended", Value::Null)?,
    }))
}

fn request_value(row: Columns) -> Result<Value> {
    let get = |k| field(&row, k);
    let mut out = Map::new();
    for key in [
        "id",
        "turn_id",
        "session_id",
        "step",
        "status",
        "started",
        "finished",
        "event_after",
        "message_id",
        "stop",
        "response_id",
    ] {
        out.insert(key.into(), get(key));
    }
    out.insert("error".into(), json_column(&row, "error", Value::Null)?);
    out.insert("parts".into(), json_column(&row, "parts", json!([]))?);
    out.insert("data".into(), json_column(&row, "data", json!({}))?);
    out.insert("model".into(), get("model"));
    out.insert("effort".into(), get("effort"));
    out.insert("usage".into(), usage_json(&row));
    for key in ["reasoning_seconds", "first_output_at", "output_tps"] {
        out.insert(key.into(), get(key));
    }
    out.insert("partial".into(), json_column(&row, "partial", Value::Null)?);
    out.insert("http_status".into(), get("http_status"));
    out.insert("ttfb".into(), get("ttfb"));
    Ok(Value::Object(out))
}

fn media_json(media: &[Media]) -> Option<String> {
    (!media.is_empty()).then(|| text(&Value::Array(media.iter().map(Media::to_json).collect())))
}

/// `message`'s tool results, as `(call id, output)`.
fn tool_outputs(parts: &str) -> Result<Vec<(String, Value)>> {
    Ok(parse(parts)?
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == "tool_result")
        .filter_map(|p| Some((p["call_id"].as_str()?.to_owned(), p["output"].clone())))
        .collect())
}

impl Db {
    // -- provider retry attempts -------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn start_attempt(
        &self,
        turn_id: &str,
        session_id: &str,
        request_id: Option<&str>,
        attempt_id: &str,
        attempt: i64,
        delay: Option<f64>,
        error: Option<&str>,
    ) -> Result<()> {
        self.exec(
            "insert into turn_attempt (id, turn_id, request_id, session_id, attempt, status, delay, started, error) values (?, ?, ?, ?, ?, 'scheduled', ?, ?, ?) on conflict(id) do update set delay = excluded.delay, error = excluded.error",
            (attempt_id, turn_id, request_id, session_id, attempt, delay, now(), error),
        )?;
        Ok(())
    }

    pub fn mark_attempt_started(&self, attempt_id: &str) -> Result<()> {
        self.exec("update turn_attempt set status = 'started', started = ? where id = ?", (now(), attempt_id))?;
        Ok(())
    }

    pub fn finish_attempt(&self, attempt_id: &str, status: &str, error: Option<&str>) -> Result<()> {
        self.exec(
            "update turn_attempt set status = ?, finished = ?, error = coalesce(?, error) where id = ?",
            (status, now(), error, attempt_id),
        )?;
        Ok(())
    }

    pub fn attempts_for_turn(&self, turn_id: &str) -> Result<Vec<Columns>> {
        self.maps("select * from turn_attempt where turn_id = ? order by started, attempt, id", [turn_id])
    }

    // -- turns -------------------------------------------------------------------

    /// Record an accepted turn; the row is durable before the task starts. `mutation` records an idempotent
    /// request acceptance, and `input_id` claims a pending input, in the same transaction.
    pub fn start_turn(
        &self,
        session_id: &str,
        start_seq: Option<i64>,
        started: Option<f64>,
        data: Option<Map<String, Value>>,
        mutation: Option<NewMutation>,
        input_id: Option<&str>,
    ) -> Result<Value> {
        let at = now();
        let start_seq = match start_seq {
            Some(seq) => seq,
            None => self.last_message_seq(session_id)?,
        };
        let data = Value::Object(data.unwrap_or_default());
        let (id, started) = (new_id("trn"), started.unwrap_or(at));
        self.transaction(|| {
            self.exec(
                "insert into turn (id, session_id, status, started, steps, start_seq, recovery, data) values (?, ?, 'running', ?, 0, ?, 'none', ?)",
                (&id, session_id, started, start_seq, text(&data)),
            )?;
            if let Some(input) = input_id {
                let claimed = self.exec(
                    "update pending_input set turn_id = ? where id = ? and session_id = ? and state = 'pending' and turn_id is null",
                    (&id, input, session_id),
                )?;
                if claimed != 1 {
                    return Err(Error::value("input is no longer available"));
                }
            }
            if let Some(mut mutation) = mutation {
                if let Some(Value::Object(body)) = &mut mutation.body {
                    body.insert("status".into(), "busy".into());
                    body.insert("turn_id".into(), id.clone().into());
                    body.insert("origin".into(), data["origin"].clone());
                }
                mutation.resource.get_or_insert_with(|| session_id.to_owned());
                mutation.turn_id = Some(id.clone());
                self.insert_mutation(&mutation, at)?;
            }
            Ok(())
        })?;
        Ok(json!({"id": id, "session_id": session_id, "status": "running", "started": started, "finished": null,
                  "steps": 0, "start_seq": start_seq, "error": null, "recovery": "none", "notice_id": null,
                  "data": data}))
    }

    /// Sessions from before execution records whose last saved message ends in tool calls.
    pub fn legacy_dangling_sessions(&self) -> Result<Vec<(String, StoredMessage)>> {
        let sessions: Vec<String> = self.rows(
            "select s.id from session s where not exists (select 1 from turn t where t.session_id = s.id)",
            [],
            |r| r.get(0),
        )?;
        let mut out = Vec::new();
        for session in sessions {
            let Some((id, seq, role, parts, created)) = self.one(
                "select id, seq, role, parts, created from message where session_id = ? order by seq desc limit 1",
                [&session],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, f64>(4)?,
                    ))
                },
            )?
            else {
                continue;
            };
            if role != "assistant" {
                continue;
            }
            let Some(values) = parse(&parts)?.as_array().cloned() else { continue };
            let Ok(parts) = values.iter().map(Part::from_json).collect::<Result<Vec<_>, _>>() else { continue };
            if !parts.iter().any(|p| matches!(p, Part::ToolCall(_))) {
                continue;
            }
            let message = StoredMessage {
                id,
                session_id: session.clone(),
                seq,
                message: Message::new(Role::Assistant, parts),
                created,
                delivery: None,
                origin: None,
                notices: Vec::new(),
            };
            out.push((session, message));
        }
        Ok(out)
    }

    pub(crate) fn turn_rows(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Value>> {
        self.rows(sql, params, columns_of)?.into_iter().map(turn_value).collect()
    }

    pub fn turn(&self, turn_id: &str) -> Result<Option<Value>> {
        Ok(self.turn_rows("select * from turn where id = ?", [turn_id])?.pop())
    }

    /// Turns a restart must reconcile: still running, or recovery did not finish.
    pub fn unfinished_turns(&self) -> Result<Vec<Value>> {
        self.turn_rows("select * from turn where status = 'running' or recovery = 'pending' order by started, id", [])
    }

    pub fn running_turns(&self) -> Result<Vec<Value>> {
        self.turn_rows("select * from turn where status = 'running' order by started, id", [])
    }

    pub fn turns_for_session(&self, session_id: &str) -> Result<Vec<Value>> {
        self.turn_rows("select * from turn where session_id = ? order by started, id", [session_id])
    }

    /// `(input id, parts JSON)` of the session's pending steers in queue order.
    pub fn pending_steers(&self, session_id: &str) -> Result<Vec<(String, String)>> {
        self.rows(
            "select id, parts from pending_input where session_id = ? and mode = 'steer' and state = 'pending' order by position, created, id",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Pending input rows in queue order and the ids of held sessions.
    pub fn pending_inputs(&self, session_id: Option<&str>, mode: Option<&str>) -> Result<(Vec<Columns>, Vec<String>)> {
        let rows = self.maps(
            "select * from pending_input where state = 'pending' and (?1 is null or session_id = ?1) and (?2 is null or mode = ?2) order by position, created, id",
            (session_id, mode),
        )?;
        let held = if rows.is_empty() {
            Vec::new()
        } else {
            self.held_sessions()?
        };
        Ok((rows, held))
    }

    /// Sessions whose queue waits for the user, also without an input in it.
    pub fn held_sessions(&self) -> Result<Vec<String>> {
        self.rows("select session_id from input_hold", [], |r| r.get(0))
    }

    pub fn has_pending_input(&self, session_id: &str, mode: Option<&str>) -> Result<bool> {
        self.exists(
            "select 1 from pending_input where session_id = ?1 and state = 'pending' and (?2 is null or mode = ?2) limit 1",
            (session_id, mode),
        )
    }

    /// Pending queue-mode rows, empty while the session's queue is held.
    pub fn queued_inputs(&self, session_id: &str) -> Result<(Vec<Columns>, Vec<String>)> {
        let (rows, held) = self.pending_inputs(Some(session_id), Some("queue"))?;
        Ok(if held.iter().any(|h| h == session_id) { (Vec::new(), held) } else { (rows, held) })
    }

    /// Close a running turn once. Returns whether a row changed.
    pub fn finish_turn(&self, turn_id: &str, status: &str, steps: i64, error: Option<&Value>) -> Result<bool> {
        if !matches!(status, "completed" | "interrupted" | "failed") {
            return Err(Error::value("status must be 'completed', 'interrupted' or 'failed'"));
        }
        self.transaction(|| {
            let changed = self.exec(
                "update turn set status = ?, finished = ?, steps = ?, error = ?, recovery = 'pending' where id = ? and status = 'running'",
                (status, now(), steps, error.map(text), turn_id),
            )? > 0;
            if changed {
                self.index_final_answer(turn_id, false, false)?;
            }
            Ok(changed)
        })
    }

    /// Record that the loop ended the turn, before the turn is closed.
    pub fn mark_turn_ended(&self, turn_id: &str, stop: &str, steps: i64) -> Result<()> {
        self.exec("update turn set ended = ? where id = ?", (text(&json!({"stop": stop, "steps": steps})), turn_id))?;
        Ok(())
    }

    pub fn set_turn_recovery(&self, turn_id: &str, state: &str, reindex: bool) -> Result<()> {
        if !matches!(state, "none" | "pending" | "done") {
            return Err(Error::value("recovery must be 'none', 'pending' or 'done'"));
        }
        self.transaction(|| {
            self.exec("update turn set recovery = ? where id = ?", (state, turn_id))?;
            if state == "done" && reindex {
                // Recovery may have restored the assistant message after the turn closed.
                self.index_final_answer(turn_id, true, false)?;
            }
            Ok(())
        })
    }

    /// Insert a turn's recovery notice once, atomically with its marker.
    pub fn set_recovery_notice(&self, turn_id: &str, message: &Message) -> Result<Option<StoredMessage>> {
        let at = now();
        self.transaction(|| {
            let row: Option<(String, Option<String>)> =
                self.one("select session_id, notice_id from turn where id = ?", [turn_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            let Some((session, None)) = row else { return Ok(None) };
            let stored = self.insert_message(&session, message, at, None, &[])?;
            self.exec("update turn set notice_id = ? where id = ?", (&stored.id, turn_id))?;
            Ok(Some(stored))
        })
    }

    // -- requests ----------------------------------------------------------------

    /// Record one provider request before it is sent, with the log watermark.
    pub fn start_request(
        &self,
        turn_id: &str,
        session_id: &str,
        step: i64,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Value> {
        let (id, at, after) = (new_id("req"), now(), self.log_head()?);
        self.exec(
            "insert into turn_request (id, turn_id, session_id, step, status, started, event_after, model, effort) values (?, ?, ?, ?, 'started', ?, ?, ?, ?)",
            (&id, turn_id, session_id, step, at, after, model, effort),
        )?;
        Ok(json!({"id": id, "turn_id": turn_id, "session_id": session_id, "step": step, "status": "started",
                  "started": at, "finished": null, "event_after": after, "message_id": null, "stop": null,
                  "response_id": null, "error": null, "parts": [], "data": {}, "model": model, "effort": effort,
                  "usage": null, "reasoning_seconds": null, "first_output_at": null, "output_tps": null}))
    }

    /// Note a wire event (`data["type"]`) on its request.
    pub fn note_wire(&self, request_id: &str, data: &Value) -> Result<()> {
        match data["type"].as_str() {
            Some("wire_request") => self.exec(
                "update turn_request set wire_started = ?, http_status = null, ttfb = null where id = ?",
                (now(), request_id),
            )?,
            Some("wire_response") => self.exec(
                "update turn_request set http_status = ? where id = ?",
                (data["status"].as_i64(), request_id),
            )?,
            Some("wire_event") => self.exec(
                "update turn_request set ttfb = max(0, ? - coalesce(wire_started, started)) where id = ? and ttfb is null",
                (now(), request_id),
            )?,
            _ => 0,
        };
        Ok(())
    }

    pub fn save_partial(&self, request_id: &str, partial: &Value) -> Result<()> {
        self.exec(
            "update turn_request set partial = ? where id = ? and message_id is null",
            (compact(partial), request_id),
        )?;
        Ok(())
    }

    pub fn record_usage(&self, request_id: &str, attempt_id: Option<&str>, usage: &Usage) -> Result<()> {
        let new = [usage.input_tokens, usage.cached_input_tokens, usage.output_tokens, usage.reasoning_tokens];
        let sets = USAGE_COLUMNS.map(|c| format!("{c} = ?")).join(", ");
        let columns = USAGE_COLUMNS.join(", ");
        self.transaction(|| {
            let Some(request) = self.map(
                &format!("select session_id, model, {columns} from turn_request where id = ?"),
                [request_id],
            )?
            else {
                return Ok(());
            };
            let counted = usage_values(&request).is_some(); // an earlier attempt already counted this request
            let attempt = match attempt_id {
                Some(id) => self.map(
                    &format!("select {columns} from turn_attempt where id = ? and request_id = ?"),
                    [id, request_id],
                )?,
                None => None,
            };
            let with = |last: &str| {
                let mut values: Vec<Sql> = new.iter().map(|n| Sql::from(*n)).collect();
                values.push(last.to_owned().into());
                params_from_iter(values)
            };
            let old = if let (Some(attempt), Some(attempt_id)) = (&attempt, attempt_id) {
                self.exec(&format!("update turn_attempt set {sets} where id = ?"), with(attempt_id))?;
                let sums = USAGE_COLUMNS.map(|c| format!("sum({c})")).join(", ");
                self.exec(
                    &format!("update turn_request set ({columns}) = (select {sums} from turn_attempt where request_id = ?1 and input_tokens is not null) where id = ?1"),
                    [request_id],
                )?;
                usage_values(attempt)
            } else {
                // no attempt row to hold it: the request's own report is replaced
                self.exec(&format!("update turn_request set {sets} where id = ?"), with(request_id))?;
                usage_values(&request)
            };
            let old = old.unwrap_or_default();
            let delta: Vec<i64> = new.iter().zip(old).map(|(n, o)| n - o).collect();
            if counted && delta.iter().all(|d| *d == 0) {
                return Ok(());
            }
            let model = Some(str_of(&request, "model")).filter(|m| !m.is_empty()).unwrap_or(UNKNOWN_MODEL);
            self.add_session_usage(str_of(&request, "session_id"), model, i64::from(!counted), &delta)
        })
    }

    fn add_session_usage(&self, session_id: &str, model: &str, requests: i64, delta: &[i64]) -> Result<()> {
        self.exec(
            "insert into session_usage (session_id, model, since) values (?, ?, ?) on conflict(session_id, model) do nothing",
            (session_id, model, now()),
        )?;
        let adds = USAGE_COLUMNS.map(|c| format!("{c} = {c} + ?")).join(", ");
        let mut values = vec![Sql::from(requests)];
        values.extend(delta.iter().map(|d| Sql::from(*d)));
        values.push(session_id.to_owned().into());
        values.push(model.to_owned().into());
        self.exec(
            &format!("update session_usage set requests = requests + ?, {adds} where session_id = ? and model = ?"),
            params_from_iter(values),
        )?;
        Ok(())
    }

    /// Add one cache refresh to the session ledger, without a turn or request.
    pub fn record_cache_refresh_usage(&self, session_id: &str, model: &str, usage: &Usage) -> Result<()> {
        let values = [usage.input_tokens, usage.cached_input_tokens, usage.output_tokens, usage.reasoning_tokens];
        self.transaction(|| self.add_session_usage(session_id, model, 1, &values))
    }

    /// Retained turns and tool calls for a session.
    pub fn session_counts(&self, session_id: &str) -> Result<Value> {
        Ok(json!({
            "turns": self.scalar::<i64>("select count(*) from turn where session_id = ?", [session_id])?,
            "tool_calls": self.scalar::<i64>("select count(*) from turn_tool where session_id = ?", [session_id])?,
        }))
    }

    /// The session's spend ledger, which outlives pruned turns.
    pub fn session_usage(&self, session_id: &str) -> Result<Value> {
        let rows = self.maps("select * from session_usage where session_id = ? order by model", [session_id])?;
        let since = rows.iter().filter_map(|r| r.get("since")?.as_f64()).reduce(f64::min);
        let models: Map<String, Value> = rows
            .iter()
            .map(|row| {
                let mut entry = Map::new();
                entry.insert("requests".into(), field(row, "requests"));
                for (key, column) in USAGE_KEYS.iter().zip(USAGE_COLUMNS) {
                    entry.insert((*key).into(), field(row, column));
                }
                (str_of(row, "model").to_owned(), Value::Object(entry))
            })
            .collect();
        Ok(json!({"since": since, "models": models}))
    }

    pub fn request(&self, request_id: &str) -> Result<Option<Value>> {
        self.map("select * from turn_request where id = ?", [request_id])?.map(request_value).transpose()
    }

    pub fn requests_for_turn(&self, turn_id: &str) -> Result<Vec<Value>> {
        self.maps("select * from turn_request where turn_id = ? order by step, started", [turn_id])?
            .into_iter()
            .map(request_value)
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_request(
        &self,
        request_id: &str,
        stop: Option<&str>,
        response_id: Option<&str>,
        parts: &Value,
        reasoning_seconds: Option<f64>,
        first_output_at: Option<f64>,
        output_tps: Option<f64>,
    ) -> Result<()> {
        self.exec(
            "update turn_request set status = 'completed', finished = ?, stop = ?, response_id = ?, parts = ?, reasoning_seconds = coalesce(?, reasoning_seconds), first_output_at = ?, output_tps = ? where id = ? and status = 'started'",
            (now(), stop, response_id, text(parts), reasoning_seconds, first_output_at, output_tps, request_id),
        )?;
        Ok(())
    }

    /// Close an unfinished provider request; its streamed output stays in the event log.
    pub fn interrupt_request(
        &self,
        request_id: &str,
        error: Option<&Value>,
        reason: Option<&str>,
        reasoning_seconds: Option<f64>,
    ) -> Result<()> {
        let data = match reason.filter(|r| !r.is_empty()) {
            Some(reason) => json!({"reason": reason}),
            None => json!({}),
        };
        self.exec(
            "update turn_request set status = 'interrupted', finished = ?, error = ?, data = ?, reasoning_seconds = coalesce(?, reasoning_seconds) where id = ? and status = 'started'",
            (now(), error.map(text), text(&data), reasoning_seconds, request_id),
        )?;
        Ok(())
    }

    pub fn fail_request(&self, request_id: &str, error: &Value, reasoning_seconds: Option<f64>) -> Result<()> {
        self.exec(
            "update turn_request set status = 'failed', finished = ?, error = ?, reasoning_seconds = coalesce(?, reasoning_seconds) where id = ? and status = 'started'",
            (now(), text(error), reasoning_seconds, request_id),
        )?;
        Ok(())
    }

    // -- tool calls --------------------------------------------------------------

    fn tool_value(&self, row: &Columns, outputs: Option<&HashMap<String, Value>>) -> Result<Value> {
        let get = |k| field(row, k);
        let mut output = get("output");
        if output.is_null() && str_of(row, "state") == "inserted" {
            let call = str_of(row, "call_id");
            output = match outputs {
                Some(outputs) => outputs.get(call).cloned(),
                None => self.result_outputs(str_of(row, "session_id"), &[call])?.remove(call),
            }
            .unwrap_or(Value::Null);
        }
        Ok(json!({
            "turn_id": get("turn_id"), "session_id": get("session_id"), "call_id": get("call_id"),
            "name": get("name"), "arguments": get("arguments"), "state": get("state"),
            "started": get("started"), "finished": get("finished"), "output": output,
            "is_error": get("is_error").as_i64().unwrap_or(0) != 0,
            "observations": json_column(row, "observations", json!([]))?,
            "media": json_column(row, "media", json!([]))?, "diff": get("diff"),
            "shell": json_column(row, "shell", Value::Null)?,
        }))
    }

    /// The outputs of these calls' results in the session's tool messages (the newest, if a call was answered
    /// twice). An `inserted` tool row keeps no output of its own.
    fn result_outputs(&self, session_id: &str, call_ids: &[&str]) -> Result<HashMap<String, Value>> {
        let mut found = HashMap::new();
        // Stay well inside SQLite's expression depth.
        for chunk in call_ids.chunks(400) {
            let conditions = vec!["instr(parts, ?) > 0"; chunk.len()].join(" or ");
            let mut values = vec![Sql::from(session_id.to_owned())];
            values.extend(chunk.iter().map(|c| Sql::from(text(&json!(c)))));
            let rows: Vec<String> = self.rows(
                &format!("select parts from message where session_id = ? and role = 'tool' and ({conditions}) order by seq desc"),
                params_from_iter(values),
                |r| r.get(0),
            )?;
            for parts in rows {
                for (call, output) in tool_outputs(&parts)? {
                    if chunk.contains(&call.as_str()) {
                        found.entry(call).or_insert(output);
                    }
                }
            }
        }
        Ok(found)
    }

    /// Drop the second copy of old tool outputs, resumably. Returns the rows cleared.
    pub fn dedupe_tool_outputs(&self, limit: usize, window: Option<i64>) -> Result<usize> {
        let window = window.unwrap_or(TOOL_SCAN_WINDOW);
        let cursor: i64 =
            self.one("select tool_output_cursor from storage_metrics where id = 1", [], |r| r.get(0))?.unwrap_or(0);
        let rows: Vec<(i64, String, String, String)> = self.rows(
            "select rowid, session_id, call_id, output from turn_tool where rowid > ? and state = 'inserted' and output is not null and rowid <= ? order by rowid limit ?",
            (cursor, cursor + window, limit as i64),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let Some(last) = rows.last().map(|r| r.0) else {
            // Step over a window with nothing to clear, but never past the newest rows: they may still finish.
            let newest: i64 = self.scalar("select coalesce(max(rowid), 0) from turn_tool", [])?;
            if cursor + window < newest {
                self.exec("update storage_metrics set tool_output_cursor = ? where id = 1", [cursor + window])?;
            }
            return Ok(0);
        };
        self.transaction(|| {
            let mut cleared = 0;
            for (rowid, session, call, output) in &rows {
                if self.result_outputs(session, &[call])?.get(call).and_then(Value::as_str) == Some(output) {
                    self.exec("update turn_tool set output = null where rowid = ?", [rowid])?;
                    cleared += 1;
                }
            }
            self.exec("update storage_metrics set tool_output_cursor = ? where id = 1", [last])?;
            Ok(cleared)
        })
    }

    fn tool_values(&self, session_id: Option<&str>, rows: &[Columns]) -> Result<Vec<Value>> {
        let Some(first) = rows.first() else { return Ok(Vec::new()) };
        let missing: Vec<&str> = rows
            .iter()
            .filter(|r| field(r, "output").is_null() && str_of(r, "state") == "inserted")
            .map(|r| str_of(r, "call_id"))
            .collect();
        let outputs = self.result_outputs(session_id.unwrap_or_else(|| str_of(first, "session_id")), &missing)?;
        rows.iter().map(|r| self.tool_value(r, Some(&outputs))).collect()
    }

    pub fn tools_for_turn(&self, turn_id: &str) -> Result<Vec<Value>> {
        let rows = self.maps("select * from turn_tool where turn_id = ? order by started, call_id", [turn_id])?;
        self.tool_values(None, &rows)
    }

    /// A session's latest tool calls across retained turns, newest first.
    pub fn recent_tools(&self, session_id: &str, limit: usize) -> Result<Vec<Value>> {
        let rows = self.maps(
            "select * from turn_tool where session_id = ? order by coalesce(started, 0) desc, rowid desc limit ?",
            (session_id, limit as i64),
        )?;
        self.tool_values(Some(session_id), &rows)
    }

    /// The newest tool call of a session still marked started.
    pub fn running_tool(&self, session_id: &str) -> Result<Option<Value>> {
        self.map(
            "select * from turn_tool where session_id = ? and state = 'started' order by coalesce(started, 0) desc, rowid desc limit 1",
            [session_id],
        )?
        .map(|row| self.tool_value(&row, None))
        .transpose()
    }

    /// The latest recorded activity time for a session.
    pub fn last_activity(&self, session_id: &str) -> Result<Option<f64>> {
        Ok(self
            .one(
                "select max(t) from ( select max(coalesce(finished, started)) t from turn_tool where session_id = ?1 union all select max(coalesce(finished, started)) t from turn_request where session_id = ?1 union all select max(created) t from message where session_id = ?1 union all select max(finished) t from turn where session_id = ?1 union all select max(started) t from turn where session_id = ?1)",
                [session_id],
                |r| r.get(0),
            )?
            .flatten())
    }

    /// Whether a turn recorded a `code` call that was not merely saved.
    pub fn turn_used_code(&self, turn_id: &str) -> Result<bool> {
        self.exists(
            "select 1 from turn_tool where turn_id = ? and name = 'code' and state != 'saved' limit 1",
            [turn_id],
        )
    }

    /// Execution evidence for calls in a particular saved assistant message, newest turn first.
    pub fn latest_tool_rows(
        &self,
        session_id: &str,
        call_ids: &[String],
        message_id: &str,
    ) -> Result<Map<String, Value>> {
        let mut out = Map::new();
        if call_ids.is_empty() {
            return Ok(out);
        }
        let mut values = vec![session_id.to_owned()];
        values.extend(call_ids.iter().cloned());
        values.extend([message_id.to_owned(), message_id.to_owned()]);
        let rows = self.maps(
            &format!("select tt.* from turn_tool tt join turn t on t.id = tt.turn_id where tt.session_id = ? and tt.call_id in ({}) and (tt.message_id = ? or (tt.message_id is null and exists (select 1 from turn_request r where r.turn_id = tt.turn_id and r.message_id = ?))) order by t.started desc, t.id desc", marks(call_ids.len())),
            params_from_iter(values),
        )?;
        for row in rows {
            let call = str_of(&row, "call_id").to_owned();
            if !out.contains_key(&call) {
                out.insert(call, self.tool_value(&row, None)?);
            }
        }
        Ok(out)
    }

    /// Record that a call is about to run, before the tool is invoked.
    pub fn mark_tool_started(&self, turn_id: &str, session_id: &str, call: &ToolCall) -> Result<()> {
        self.exec(
            "insert into turn_tool (turn_id, session_id, call_id, name, arguments, state, started) values (?, ?, ?, ?, ?, 'started', ?) on conflict(turn_id, call_id) do update set name = excluded.name, arguments = excluded.arguments, state = case when turn_tool.state = 'saved' then 'started' else turn_tool.state end, started = coalesce(turn_tool.started, excluded.started)",
            (turn_id, session_id, &call.id, &call.name, &call.arguments, now()),
        )?;
        Ok(())
    }

    /// Keep a completed result durable before it enters the conversation.
    pub fn mark_tool_finished(
        &self,
        turn_id: &str,
        session_id: &str,
        call: &ToolCall,
        result: &ToolResult,
        observations: &[Value],
    ) -> Result<()> {
        let at = now();
        let shell = result.raw.as_ref().and_then(|raw| raw.get("shell")).map(text);
        let observations = text(&json!(observations));
        let media = media_json(&result.media);
        let is_error = i64::from(result.is_error);
        self.transaction(|| {
            let changed = self.exec(
                "update turn_tool set state = 'finished', finished = ?, output = ?, is_error = ?, observations = ?, media = ?, diff = ?, shell = ? where turn_id = ? and call_id = ? and state in ('started', 'saved', 'finished')",
                rusqlite::params![at, result.output, is_error, observations, media, result.diff, shell, turn_id,
                    result.call_id],
            )?;
            if changed == 0 {
                self.exec(
                    "insert into turn_tool (turn_id, session_id, call_id, name, arguments, state, started, finished, output, is_error, observations, media, diff, shell) values (?, ?, ?, ?, ?, 'finished', ?, ?, ?, ?, ?, ?, ?, ?)",
                    rusqlite::params![turn_id, session_id, result.call_id, call.name, call.arguments, at, at,
                        result.output, is_error, observations, media, result.diff, shell],
                )?;
            }
            Ok(())
        })
    }

    /// Save one assistant message, its request link and its calls as one transaction.
    pub fn save_assistant_message(
        &self,
        session_id: &str,
        message: &Message,
        turn_id: &str,
        request_id: Option<&str>,
    ) -> Result<StoredMessage> {
        let at = now();
        self.transaction(|| {
            let stored = self.insert_message(session_id, message, at, None, &[])?;
            if let Some(request) = request_id {
                self.exec(
                    "update turn_request set message_id = ?, parts = '[]', partial = null where id = ? and message_id is null",
                    (&stored.id, request),
                )?;
            }
            for part in &message.parts {
                if let Part::ToolCall(call) = part {
                    self.exec(
                        "insert into turn_tool (turn_id, session_id, call_id, name, arguments, message_id, state) values (?, ?, ?, ?, ?, ?, 'saved') on conflict(turn_id, call_id) do update set name = excluded.name, arguments = excluded.arguments, message_id = excluded.message_id, state = 'saved', started = null, finished = null, output = null, is_error = 0, observations = '[]', diff = null, shell = null",
                        (turn_id, session_id, &call.id, &call.name, &call.arguments, &stored.id),
                    )?;
                }
            }
            Ok(stored)
        })
    }

    /// Mark one message's results inserted, or record a result with no known call.
    fn apply_tool_results(&self, session_id: &str, message: &Message, turn_id: Option<&str>, at: f64) -> Result<()> {
        let Some(turn) = turn_id else { return Ok(()) };
        for part in &message.parts {
            let Part::ToolResult(result) = part else { continue };
            let (is_error, media) = (i64::from(result.is_error), media_json(&result.media));
            // The tool message now holds the output: the row drops its copy.
            let changed = self.exec(
                "update turn_tool set state = 'inserted', output = null, is_error = ?, finished = coalesce(finished, ?), media = ? where turn_id = ? and call_id = ?",
                (is_error, at, &media, turn, &result.call_id),
            )?;
            if changed == 0 {
                // a result whose call predates the lifecycle record still closes visibly
                self.exec(
                    "insert into turn_tool (turn_id, session_id, call_id, name, arguments, state, finished, output, is_error, media) values (?, ?, ?, '', '', 'inserted', ?, null, ?, ?)",
                    (turn, session_id, &result.call_id, at, is_error, &media),
                )?;
            }
        }
        Ok(())
    }

    /// Save a tool message and mark its results inserted, as one transaction.
    pub fn save_tool_message(
        &self,
        session_id: &str,
        message: &Message,
        turn_id: Option<&str>,
    ) -> Result<StoredMessage> {
        let at = now();
        self.transaction(|| {
            let stored = self.insert_message(session_id, message, at, None, &[])?;
            self.apply_tool_results(session_id, message, turn_id, at)?;
            Ok(stored)
        })
    }

    /// One tool message and one follow-up context message, atomically.
    pub fn save_tool_message_with_notice(
        &self,
        session_id: &str,
        message: &Message,
        notice: &Message,
        turn_id: Option<&str>,
    ) -> Result<(StoredMessage, StoredMessage)> {
        let at = now();
        self.transaction(|| {
            let stored = self.insert_message(session_id, message, at, None, &[])?;
            self.apply_tool_results(session_id, message, turn_id, at)?;
            let explained = self.insert_message(session_id, notice, at, None, &[])?;
            Ok((stored, explained))
        })
    }
}
