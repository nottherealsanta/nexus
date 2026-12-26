//! Durable recovery for turns interrupted by a daemon crash or restart (`recovery.py`, `Runtime.recover`).
//!
//! Recovery runs once while the daemon is starting, before it accepts requests. It never calls a provider and
//! never runs a tool. It reconciles only what the durable records prove:
//!
//! | record | meaning |
//! | --- | --- |
//! | `turn` `running` | the prompt was accepted and the turn never recorded an end |
//! | `turn_request` `started` | a provider request was sent and its stream never finished |
//! | `turn_request` `completed` + `message_id` null | a complete response whose assistant message was not saved |
//! | `turn_tool` `saved` | the call is in a saved assistant message and never started |
//! | `turn_tool` `started` | the tool was about to run; its result is unknown unless an approval was pending |
//! | `turn_tool` `finished` | the result is durable but never entered conversation history |
//! | `turn_tool` `inserted` | the result is in a saved tool message |
//! | unanswered `permission.asked` / `question.asked` | a wait that the restart lost |
//!
//! Each action is repeatable on its own, so a crash during recovery, followed by another start, appends no
//! duplicate result, notice, cancellation or completion event.
//!
//! **Partial output** of an interrupted stream stays on `turn_request.partial` for inspection and never enters
//! conversation history. **Kernels and background jobs** live in the daemon's memory: recovery reports their
//! loss; it does not kill a process using a persisted PID.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

type DeliveredInputRow =
    (String, String, String, String, f64, i64, String, Option<String>, Option<String>, Option<String>);

use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};

use nx_types::{
    CoreError, EventSink, Media, Message, Part, Publish, Role, StoredMessage, Text, ToolCall, ToolResult, clip,
};

use crate::Runtime;

const NOTICE_CHARS: usize = 16_000;
pub const RECOVERY_REASON: &str = "the daemon restarted while the turn was running";
const WAIT_REASON: &str = "the daemon restarted before this was answered";

const EXTERNAL_TOOL_TEXT: &str = "interrupted by a daemon restart; the CLI ran this tool itself, so it may have \
     finished or may still be running. Nexus did not retry it and its result is unknown";

/// What a recovery notice says about each classified call.
pub(crate) fn outcome_text(outcome: &str) -> &'static str {
    match outcome {
        "external" => {
            "the CLI ran it itself (external worker); it may have finished or may still be running. It was not \
             retried, and its result is unknown."
        }
        "restored" => "its completed result was preserved exactly and inserted as a tool result (known outcome).",
        "inserted" => "its result was already inserted; nothing changed.",
        "not_run" => "it did not run; there is no durable record that it started.",
        "approval_pending" => "it did not run; it was waiting for approval when the daemon restarted.",
        "approval_denied" => "it did not run; the approval was denied before the restart.",
        "approval_cancelled" => "it did not run; its approval had been cancelled before the restart.",
        "question_cancelled" => {
            "it was waiting for an answer; the question was cancelled and no answer was invented."
        }
        "question_answered" => {
            "its question had been answered; the durable answer was restored as its result (known outcome)."
        }
        "unknown_code" => {
            "it had started inside the lost kernel; its result is unknown and it may have changed the workspace. \
             Nested `code.call`/`code.cell` evidence remains in the event log; no successful result or kernel \
             state was invented."
        }
        "legacy_unknown" => {
            "its outcome is unknown: no execution record is linked to this saved call, so Nexus cannot tell \
             whether it ran. It was not re-run."
        }
        _ => "it had started; its result is unknown and it may have changed the workspace. It was not re-run.",
    }
}

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::Internal(error.to_string())
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn or_null(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn media(row: &Value) -> Vec<Media> {
    let text = |item: &Value, key| str_of(item, key).to_owned();
    row["media"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| Media {
            artifact: text(item, "artifact"),
            mime: text(item, "mime"),
            name: text(item, "name"),
            data_url: item["data_url"].as_str().map(str::to_owned),
        })
        .collect()
}

fn result(call_id: &str, output: impl Into<String>, is_error: bool) -> ToolResult {
    ToolResult { call_id: call_id.to_owned(), output: output.into(), is_error, ..ToolResult::default() }
}

/// The durable waits of a session, read as recovery needs them.
pub(crate) struct Evidence {
    pub questions: IndexMap<String, Value>,
    pub approvals: IndexMap<String, Value>,
    pub answers: HashMap<String, (bool, Option<String>)>,
}

impl Evidence {
    pub(crate) fn of(lifecycle: &Value) -> Self {
        Self {
            questions: open_questions(lifecycle),
            approvals: open_approvals(lifecycle),
            answers: question_answers(lifecycle),
        }
    }
}

fn list<'a>(lifecycle: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    lifecycle[key].as_array().into_iter().flatten()
}

/// Per `ask` call: whether it was answered and the durable answer text, or that it was cancelled.
fn question_answers(lifecycle: &Value) -> HashMap<String, (bool, Option<String>)> {
    let asked: HashMap<&str, &Value> =
        list(lifecycle, "questions_asked").map(|item| (str_of(item, "id"), item)).collect();
    let mut out = HashMap::new();
    for reply in list(lifecycle, "questions_replied") {
        let question = asked.get(str_of(reply, "id"));
        let call_id = str_of(question.copied().unwrap_or(reply), "call_id");
        if call_id.is_empty() {
            continue;
        }
        match question {
            Some(question) if reply["outcome"] == "answered" => {
                // A malformed old record: report uncertainty instead of inventing an answer.
                let Some(questions) = question["questions"].as_array() else { continue };
                let answers = reply["answers"].as_array().map_or(&[][..], Vec::as_slice);
                let known = |answer: &Value| {
                    answer.get("selected").is_some()
                        && answer.get("text").is_some()
                        && answer["question_id"].is_string()
                };
                if !answers.iter().all(known) {
                    continue;
                }
                let text = nx_types::questions::result_text(questions, answers);
                out.insert(call_id.to_owned(), (true, Some(text)));
            }
            _ => {
                out.insert(call_id.to_owned(), (false, None));
            }
        }
    }
    out
}

fn open_questions(lifecycle: &Value) -> IndexMap<String, Value> {
    let replied: HashSet<&str> = list(lifecycle, "questions_replied").map(|item| str_of(item, "id")).collect();
    list(lifecycle, "questions_asked")
        .filter(|item| !replied.contains(str_of(item, "id")))
        .map(|item| (str_of(item, "id").to_owned(), item.clone()))
        .collect()
}

/// Approvals by call id: unanswered ones and replied ones, so a denial is known.
pub(crate) fn open_approvals(lifecycle: &Value) -> IndexMap<String, Value> {
    let replies: HashMap<&str, &Value> =
        list(lifecycle, "approvals_replied").map(|item| (str_of(item, "id"), item)).collect();
    let mut out: IndexMap<String, Value> = IndexMap::new();
    for asked in list(lifecycle, "approvals_asked") {
        let reply = replies.get(str_of(asked, "id"));
        let mut entry = asked.clone();
        entry["replied"] = reply.is_some().into();
        entry["allow"] = reply.map_or(Value::Null, |reply| truthy(&reply["allow"]).into());
        entry["outcome"] = reply.map_or(Value::Null, |reply| or_null(reply, "outcome"));
        let call_id = str_of(asked, "call_id");
        if !call_id.is_empty() && (!out.contains_key(call_id) || reply.is_none()) {
            out.insert(call_id.to_owned(), entry);
        }
    }
    out
}

/// Classify one saved call from durable evidence; shared with continuation.
pub(crate) fn classify_call(
    call: &ToolCall,
    row: &Value,
    evidence: &Evidence,
    legacy: bool,
) -> (&'static str, ToolResult) {
    let id = call.id.as_str();
    let error = |outcome, text: &str| (outcome, result(id, text, true));
    if legacy {
        return error(
            "legacy_unknown",
            "no execution record is linked to this saved call; its outcome is unknown and it may have changed the \
             workspace. It was not re-run and no result was invented.",
        );
    }
    let state = str_of(row, "state");
    if state == "finished" || state == "inserted" {
        let mut stored = result(id, str_of(row, "output"), truthy(&row["is_error"]));
        stored.media = media(row);
        stored.diff = row["diff"].as_str().map(str::to_owned);
        return (if state == "finished" { "restored" } else { "inserted" }, stored);
    }
    if state == "saved" {
        return error("not_run", "interrupted by a daemon restart before this tool ran");
    }
    if let Some(approval) = evidence.approvals.get(id) {
        let replied = truthy(&approval["replied"]);
        if replied && !truthy(&approval["allow"]) {
            if approval["outcome"] == "cancelled" {
                return error(
                    "approval_cancelled",
                    "interrupted by a daemon restart after this call's approval was cancelled; it did not run",
                );
            }
            return error(
                "approval_denied",
                "interrupted by a daemon restart after this call's approval was denied; it did not run",
            );
        }
        if !replied {
            return error(
                "approval_pending",
                "interrupted by a daemon restart while this call was waiting for approval; it did not run",
            );
        }
    }
    if call.name == "ask" {
        let answer = evidence.answers.get(id);
        if let Some((true, Some(text))) = answer {
            // The validated answer is durable even though its tool message was lost.
            return ("question_answered", result(id, text.clone(), false));
        }
        if evidence.questions.values().any(|item| item["call_id"] == id) || matches!(answer, Some((false, _))) {
            return error(
                "question_cancelled",
                "interrupted by a daemon restart while waiting for the user's answer; the question was cancelled and \
                 the answer is unknown",
            );
        }
    }
    if call.name == "code" {
        return error(
            "unknown_code",
            "interrupted by a daemon restart while this code cell was running; its result is unknown and it may have \
             changed the workspace. Nested code.call/code.cell events were preserved in the log, but kernel state did \
             not survive the restart and was not invented.",
        );
    }
    error(
        "unknown",
        "interrupted by a daemon restart while this tool was running; its result is unknown and it may have changed \
         the workspace",
    )
}

fn calls_of(message: &Message) -> Vec<ToolCall> {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::ToolCall(call) => Some(call.clone()),
            _ => None,
        })
        .collect()
}

fn request_summary(request: Option<&Value>) -> Value {
    let Some(request) = request else { return Value::Null };
    let mut out = Map::new();
    for key in ["id", "step", "status", "stop", "response_id", "message_id"] {
        out.insert(key.to_owned(), or_null(request, key));
    }
    out.into()
}

/// What recovery did: one summary per recovered turn, and the sub agent reports that are still owed.
#[derive(Debug, Default)]
pub struct Recovered {
    pub turns: Vec<Value>,
    /// `(child, parent)` routes of finished children; the caller sends each report and clears its marker.
    pub reports: Vec<(String, String)>,
}

/// One startup reconciliation over durable turn records.
struct Recovery<'a> {
    runtime: &'a Runtime,
    db: Connection,
    job_probes: HashMap<(String, String), (Value, &'static str)>,
}

impl Recovery<'_> {
    fn session_exists(&self, session_id: &str) -> Result<bool, CoreError> {
        Ok(self.runtime.store.db().session(session_id)?.is_some())
    }

    fn external(&self, session_id: &str) -> Result<bool, CoreError> {
        let session = self.runtime.store.db().session(session_id)?;
        Ok(session.is_some_and(|session| nx_workers::registry::external(&session.model)))
    }

    fn home(&self) -> PathBuf {
        self.runtime.store.path().parent().map(PathBuf::from).unwrap_or_default()
    }

    fn records(&self) -> nx_workers::records::Records {
        nx_workers::records::Records::new(self.home())
    }

    /// What a Claude Code CLI wrote after the daemon died: its last answer, read once and labelled as recovered.
    /// Reads only the transcript path the worker record named, under the CLI's own config directory.
    fn transcript_tail(&self, turn: &Value) -> Option<String> {
        let record = self.records().read(str_of(turn, "id"))?;
        if record.get("provider").and_then(Value::as_str) != Some("claude-code") {
            return None;
        }
        let named = record.get("transcript_path")?.as_str().filter(|path| !path.is_empty())?;
        let config = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")))?;
        // The transcript is untrusted; recovery never fails on it.
        let path = nx_workers::records::transcript_path(named, &config).ok()?;
        if std::fs::metadata(&path).ok()?.len() > 32 * 1024 * 1024 {
            return None;
        }
        let mut answer = String::new();
        for raw in std::fs::read(&path).ok()?.split(|&b| b == b'\n') {
            let Ok(entry) = serde_json::from_slice::<Value>(raw) else { continue };
            let message = &entry["message"];
            if !message.is_object() || truthy(&entry["isSidechain"]) {
                continue;
            }
            let content = &message["content"];
            let texts = content.as_array().into_iter().flatten().filter(|block| block["type"] == "text");
            if entry["type"] == "user" && (content.is_string() || texts.clone().next().is_some()) {
                answer.clear();
            } else if entry["type"] == "assistant" && content.is_array() {
                let text: String = texts.filter_map(|block| block["text"].as_str()).collect();
                if !text.is_empty() {
                    answer = text;
                }
            }
        }
        (!answer.is_empty()).then(|| clip(&answer, 8_000))
    }

    fn publish(&self, kind: &str, data: Value, session_id: &str) -> Result<Value, CoreError> {
        self.runtime.bus.publish(kind, data, Publish::session(session_id))
    }

    fn has_event(&self, kind: &str, fields: Value, session_id: &str) -> Result<bool, CoreError> {
        let fields = fields.as_object().cloned().unwrap_or_default();
        Ok(self.runtime.store.db().has_event(kind, &fields, Some(session_id))?)
    }

    fn run(&mut self) -> Result<Vec<Value>, CoreError> {
        self.probe_open_jobs()?;
        // Routes for background children whose report had not been delivered when the daemon stopped.
        let routes = self.runtime.store.db().pending_reports()?;
        self.runtime.state().notify.extend(routes);
        self.publish_unannounced_messages()?;
        self.prepare_legacy()?;
        let mut by_session: IndexMap<String, Vec<Value>> = IndexMap::new();
        let turns = self.runtime.store.db().unfinished_turns()?;
        for turn in turns {
            by_session.entry(str_of(&turn, "session_id").to_owned()).or_default().push(turn);
        }
        let mut summaries = Vec::new();
        for (session_id, turns) in by_session {
            for turn in turns {
                summaries.push(self.recover(&session_id, turn)?);
            }
        }
        // After the notices, so an interrupted turn still reports the jobs it lost.
        self.close_lost_bash_jobs()?;
        Ok(summaries)
    }

    /// Read-only: is each unfinished job's process still there? Never signals anything.
    fn probe_open_jobs(&mut self) -> Result<(), CoreError> {
        let jobs = self.runtime.store.db().open_bash_jobs()?;
        for (session_id, job_id) in jobs {
            let started: Option<Option<String>> = self
                .db
                .query_row(
                    "select started from bash_job where session_id = ? and ident = ?",
                    [&session_id, &job_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(internal)?;
            let data: Value = started
                .flatten()
                .and_then(|text| nx_base::json::loads(&text).ok())
                .unwrap_or_else(|| json!({}));
            let pid = or_null(&data, "pid");
            let state = nx_tools::bash_jobs::probe(&pid, &data["started"]);
            self.job_probes.insert((session_id, job_id), (pid, state));
        }
        Ok(())
    }

    /// Publish the terminal `bash.finished` for jobs a restart discarded, so their sessions can be retained
    /// normally again.
    fn close_lost_bash_jobs(&self) -> Result<(), CoreError> {
        let jobs = self.runtime.store.db().open_bash_jobs()?;
        for (session_id, job_id) in jobs {
            if !self.session_exists(&session_id)? {
                continue; // the session's deletion covers its events
            }
            if self.has_event("bash.finished", json!({"id": job_id}), &session_id)? {
                continue;
            }
            let process = self
                .job_probes
                .get(&(session_id.clone(), job_id.clone()))
                .map_or(Value::Null, |(pid, state)| json!({"pid": pid, "state": state}));
            self.publish(
                "bash.finished",
                json!({"id": job_id, "session_id": session_id, "root": session_id, "status": "interrupted",
                       "outcome": "lost", "reason": RECOVERY_REASON, "process": process}),
                &session_id,
            )?;
        }
        Ok(())
    }

    /// Give an older dangling session a durable turn so recovery can label it once.
    fn prepare_legacy(&self) -> Result<(), CoreError> {
        let dangling = self.runtime.store.db().legacy_dangling_sessions()?;
        for (session_id, message) in dangling {
            let data = json!({"legacy": true, "reason": "the session predates durable execution records"});
            self.runtime.store.db().start_turn(
                &session_id,
                Some((message.seq - 1).max(0)),
                Some(message.created),
                data.as_object().cloned(),
                None,
                None,
            )?;
        }
        Ok(())
    }

    fn publish_message(&self, session_id: &str, stored: &StoredMessage) -> Result<(), CoreError> {
        self.runtime.publish_message(session_id, stored)
    }

    /// Announce messages saved just before a crash whose event commit was lost. The message row is the context;
    /// the event is only its announcement.
    fn publish_unannounced_messages(&self) -> Result<(), CoreError> {
        let mut events: HashMap<String, HashMap<String, i64>> = HashMap::new();
        let mut links = Vec::new();
        let missing = self.runtime.store.db().messages_missing_events()?;
        for stored in missing {
            let session_id = stored.session_id.as_str();
            if !self.session_exists(session_id)? {
                continue;
            }
            if !events.contains_key(session_id) {
                let found = self.runtime.store.db().message_events(session_id)?;
                events.insert(session_id.to_owned(), found);
            }
            match events.get(session_id).and_then(|events| events.get(&stored.id)) {
                Some(event) => links.push((stored.id.clone(), *event)),
                None => self.publish_message(session_id, &stored)?,
            }
        }
        self.runtime.store.db().link_message_events(&links)?;
        Ok(())
    }

    fn turn_summary(&self, session_id: &str, turn_id: &str) -> Result<(), CoreError> {
        if !self.session_exists(session_id)? {
            return Ok(());
        }
        let summary = self.runtime.store.db().turn_summary(turn_id)?;
        if let Some(summary) = summary {
            self.publish("turn.summary", summary, session_id)?;
        }
        Ok(())
    }

    fn turn(&self, turn_id: &str, otherwise: Value) -> Result<Value, CoreError> {
        Ok(self.runtime.store.db().turn(turn_id)?.unwrap_or(otherwise))
    }

    fn recover(&mut self, session_id: &str, mut turn: Value) -> Result<Value, CoreError> {
        let turn_id = str_of(&turn, "id").to_owned();
        if !self.session_exists(session_id)? {
            // Deleted with its session: the tombstone covers it.
            return Ok(json!({"turn_id": turn_id, "session_id": session_id, "skipped": "session deleted"}));
        }
        let mut requests = self.runtime.store.db().requests_for_turn(&turn_id)?;
        if turn["status"] == "completed" {
            // A previous run finished the turn but not its recovery bookkeeping.
            return self.finish_completed(&turn, &requests);
        }
        if turn["status"] == "running" {
            // `turn.ended` is the only record that the loop ended the turn before the crash.
            let ended = turn.get("ended").filter(|ended| !ended.is_null()).cloned();
            self.runtime.store.db().set_turn_recovery(&turn_id, "pending", true)?;
            if let Some(end) = ended {
                // Only its closing bookkeeping was lost. Do not call it interrupted.
                let steps = end["steps"].as_i64().unwrap_or(0);
                self.runtime.store.db().finish_turn(&turn_id, "completed", steps, None)?;
                let turn = self.turn(&turn_id, turn)?;
                return self.finish_completed(&turn, &requests);
            }
            let steps = requests
                .iter()
                .filter_map(|request| request["step"].as_i64())
                .max()
                .unwrap_or_else(|| turn["steps"].as_i64().unwrap_or(0));
            let error = json!({"kind": "interrupted", "message": RECOVERY_REASON});
            self.runtime.store.db().finish_turn(&turn_id, "interrupted", steps, Some(&error))?;
        }
        self.runtime.store.db().set_turn_recovery(&turn_id, "pending", true)?;
        turn = self.turn(&turn_id, turn)?;

        for request in &mut requests {
            if request["status"] == "started" {
                // The stream ended with the daemon, not with the provider.
                let id = str_of(request, "id").to_owned();
                self.runtime.store.db().interrupt_request(&id, None, Some(RECOVERY_REASON), None)?;
                request["status"] = "interrupted".into();
            }
        }
        let mut last = requests.pop();
        let assistant = self.restore_completed_response(&turn, last.as_ref())?;
        if let (Some(assistant), Some(last)) = (&assistant, &mut last) {
            last["message_id"] = assistant.id.clone().into();
        }

        let lifecycle = self.runtime.store.db().wait_lifecycle(session_id, None)?;
        let legacy = truthy(&turn["data"]["legacy"]);
        let tools = self.close_tool_calls(&turn, legacy)?;
        let waits = self.cancel_waits(session_id, &lifecycle)?;
        let losses = self.losses(session_id, &turn_id)?;
        let partial = last.as_ref().filter(|request| request["status"] != "completed").map(|request| {
            let mut partial = json!({"diagnostic_only": true});
            if let (Some(partial), Value::Object(summary)) =
                (partial.as_object_mut(), nx_store::live::request_summary(request))
            {
                partial.extend(summary);
            }
            partial
        });
        let text = self.notice_text(
            &turn,
            last.as_ref(),
            assistant.as_ref(),
            &tools,
            &waits,
            &losses,
            partial.as_ref(),
        )?;
        let notice = self.notice(session_id, &turn, text)?;
        self.finish_worker_record(&turn_id);
        self.publish_idle(&turn, None)?;

        let reason = &turn["data"]["reason"];
        let reason = if truthy(reason) { reason.clone() } else { RECOVERY_REASON.into() };
        let summary = json!({
            "turn_id": turn_id, "session_id": session_id, "outcome": "interrupted", "reason": reason,
            "legacy": legacy, "origin": or_null(&turn["data"], "origin"),
            "continuation": or_null(&turn["data"], "continuation"),
            "request": request_summary(last.as_ref()),
            "assistant_message": assistant.as_ref().map(|message| message.id.clone()),
            "tool_message": tools.message_id,
            "tools": tools.calls,
            "waits": waits,
            "losses": losses,
            "partial_output": partial,
            "notice": notice.map_or_else(|| or_null(&turn, "notice_id"), Value::from),
        });
        self.publish_recovered(&turn, &summary)?;
        self.runtime.store.db().set_turn_recovery(&turn_id, "done", true)?;
        self.turn_summary(session_id, &turn_id)?;
        self.runtime.store.db().resolve_mutations_for_turn(&turn_id, Some(self.runtime.mutation_lifetime))?;
        Ok(summary)
    }

    /// Close the bookkeeping of a turn whose durable end (`turn.ended`) says it finished.
    fn finish_completed(&self, turn: &Value, requests: &[Value]) -> Result<Value, CoreError> {
        let (turn_id, session_id) = (str_of(turn, "id"), str_of(turn, "session_id"));
        self.publish_idle(turn, Some("the daemon restarted after the turn completed"))?;
        let last = requests.last();
        let summary = json!({
            "turn_id": turn_id, "session_id": session_id, "outcome": "completed",
            "reason": "the turn had durably ended before the daemon restarted", "legacy": false,
            "origin": or_null(&turn["data"], "origin"),
            "continuation": or_null(&turn["data"], "continuation"),
            "request": request_summary(last),
            "assistant_message": last.map_or(Value::Null, |request| or_null(request, "message_id")),
            "tool_message": null,
            "tools": [], "waits": {"questions": [], "approvals": []},
            "losses": self.losses(session_id, turn_id)?, "partial_output": null, "notice": null,
        });
        self.publish_recovered(turn, &summary)?;
        // The turn finished normally, so its final answer was indexed when `finish_turn` closed it.
        self.runtime.store.db().set_turn_recovery(turn_id, "done", false)?;
        self.turn_summary(session_id, turn_id)?;
        self.runtime.store.db().resolve_mutations_for_turn(turn_id, Some(self.runtime.mutation_lifetime))?;
        Ok(summary)
    }

    /// Restore a durably completed response whose message was never saved. Only parts recorded after `Done`
    /// count: an interrupted stream is never turned into an assistant message.
    fn restore_completed_response(
        &self,
        turn: &Value,
        request: Option<&Value>,
    ) -> Result<Option<StoredMessage>, CoreError> {
        let Some(request) = request else { return Ok(None) };
        if request["status"] != "completed" || truthy(&request["message_id"]) || !truthy(&request["parts"]) {
            return Ok(None);
        }
        let session_id = str_of(turn, "session_id");
        let messages = self.runtime.store.db().messages(session_id)?;
        if messages.last().is_some_and(|last| last.message.role == Role::Assistant) {
            return Ok(None);
        }
        // An unreadable record is not invented back.
        let Some(parts) = request["parts"]
            .as_array()
            .and_then(|parts| parts.iter().map(|part| Part::from_json(part).ok()).collect::<Option<Vec<_>>>())
        else {
            return Ok(None);
        };
        let message = Message { role: Role::Assistant, parts };
        let stored = self.runtime.store.db().save_assistant_message(
            session_id,
            &message,
            str_of(turn, "id"),
            request["id"].as_str(),
        )?;
        self.publish_message(session_id, &stored)?;
        Ok(Some(stored))
    }

    /// Close the last assistant message's calls with the best durable evidence.
    fn close_tool_calls(&self, turn: &Value, legacy: bool) -> Result<Closed, CoreError> {
        let session_id = str_of(turn, "session_id");
        let turn_id = str_of(turn, "id");
        let messages = self.runtime.store.db().messages(session_id)?;
        let Some(last) = messages.last().filter(|last| last.message.role == Role::Assistant) else {
            return Ok(Closed::default());
        };
        let calls = calls_of(&last.message);
        if calls.is_empty() {
            return Ok(Closed::default());
        }
        let rows: HashMap<String, Value> = self
            .runtime
            .store
            .db()
            .tools_for_turn(turn_id)?
            .into_iter()
            .map(|row| (str_of(&row, "call_id").to_owned(), row))
            .collect();
        let lifecycle = self.runtime.store.db().wait_lifecycle(session_id, Some(last.created))?;
        let evidence = Evidence::of(&lifecycle);
        if calls.iter().any(|call| rows.get(&call.id).is_some_and(|row| row["state"] == "inserted")) {
            // A tool message already holds at least one result; never append a second partial batch.
            return Ok(Closed::default());
        }
        let external = self.external(session_id)?;
        let mut results = Vec::new();
        let mut summary = Vec::new();
        for call in &calls {
            let row = rows.get(&call.id).cloned().unwrap_or_else(|| {
                json!({"call_id": call.id, "name": call.name, "state": if legacy { "unknown" } else { "saved" }})
            });
            let (mut outcome, mut closed) = classify_call(call, &row, &evidence, legacy);
            if external && outcome != "inserted" && outcome != "restored" {
                (outcome, closed) = ("external", result(&call.id, EXTERNAL_TOOL_TEXT, true));
            }
            results.push(Part::ToolResult(closed));
            summary.push(json!({"call_id": call.id, "name": call.name, "state": row["state"], "outcome": outcome}));
        }
        let message = Message { role: Role::Tool, parts: results };
        let stored = self.runtime.store.db().save_tool_message(session_id, &message, Some(turn_id))?;
        self.publish_message(session_id, &stored)?;
        Ok(Closed { message_id: Some(stored.id), calls: summary })
    }

    /// Close every pending question and approval with an explicit cancellation.
    fn cancel_waits(&self, session_id: &str, lifecycle: &Value) -> Result<Value, CoreError> {
        let mut questions = Vec::new();
        let mut approvals = Vec::new();
        for (id, request) in open_questions(lifecycle) {
            if !self.has_event("question.replied", json!({"id": id}), session_id)? {
                self.publish(
                    "question.replied",
                    json!({"id": id, "session_id": session_id, "call_id": or_null(&request, "call_id"),
                           "outcome": "cancelled", "answers": [], "reason": WAIT_REASON}),
                    session_id,
                )?;
            }
            // The old id can no longer resolve work, including when a previous recovery published it.
            self.runtime.mark_question_resolved(&id, "cancelled");
            questions.push(id);
        }
        for request in open_approvals(lifecycle).values() {
            if truthy(&request["replied"]) {
                continue; // already answered; not a lost wait
            }
            let id = str_of(request, "id");
            if !self.has_event("permission.replied", json!({"id": id}), session_id)? {
                self.publish(
                    "permission.replied",
                    json!({"id": id, "session_id": session_id, "call_id": or_null(request, "call_id"),
                           "allow": false, "outcome": "cancelled", "reason": WAIT_REASON}),
                    session_id,
                )?;
            }
            approvals.push(id.to_owned());
        }
        Ok(json!({"questions": questions, "approvals": approvals}))
    }

    /// Report in-memory runtime state the restart necessarily discarded.
    fn losses(&self, session_id: &str, turn_id: &str) -> Result<Value, CoreError> {
        let mut code = self.runtime.store.db().code_used(session_id)?;
        if !code {
            code = self.runtime.store.db().turn_used_code(turn_id)?;
        }
        let jobs = self.runtime.store.db().unfinished_bash_jobs(session_id)?;
        Ok(json!({"kernels": code, "bash_jobs": jobs}))
    }

    fn notice(&self, session_id: &str, turn: &Value, text: String) -> Result<Option<String>, CoreError> {
        let message = Message { role: Role::User, parts: vec![Part::Text(Text { text, ..Text::default() })] };
        let stored = self.runtime.store.db().set_recovery_notice(str_of(turn, "id"), &message)?;
        if let Some(stored) = stored {
            self.publish_message(session_id, &stored)?;
            return Ok(Some(stored.id));
        }
        let Some(existing) = turn["notice_id"].as_str().filter(|id| !id.is_empty()) else { return Ok(None) };
        let messages = self.runtime.store.db().messages(session_id)?;
        Ok(messages.into_iter().find(|message| message.id == existing).map(|message| message.id))
    }

    #[allow(clippy::too_many_arguments)]
    fn notice_text(
        &self,
        turn: &Value,
        request: Option<&Value>,
        assistant: Option<&StoredMessage>,
        tools: &Closed,
        waits: &Value,
        losses: &Value,
        partial: Option<&Value>,
    ) -> Result<String, CoreError> {
        let (session_id, turn_id) = (str_of(turn, "session_id"), str_of(turn, "id"));
        let archived = self.runtime.store.db().session(session_id)?.is_some_and(|session| session.archived != 0);
        let legacy = truthy(&turn["data"]["legacy"]);
        let started = turn["started"].as_f64().map_or_else(|| "unknown".to_owned(), nx_base::time::utc_seconds);
        let mut lines: Vec<String> = Vec::new();
        if legacy {
            lines.push("[Nexus recovery: legacy interrupted turn]".into());
            lines.push(format!(
                "Session {session_id} · legacy turn {turn_id} was reconstructed from context saved before execution \
                 records existed (last message {started}). Nothing was retried or resumed automatically; recovery \
                 made no provider request and ran no tool."
            ));
        } else {
            lines.push("[Nexus recovery: interrupted turn]".into());
            lines.push(format!(
                "Session {session_id} · turn {turn_id} was interrupted by a daemon restart (started {started}). \
                 Nothing was retried or resumed automatically; recovery made no provider request and ran no tool."
            ));
        }
        if !self.runtime.inputs.list(Some(session_id), None)?.is_empty() {
            lines.push(
                "Pending input is held after restart; undelivered steering was moved to the queue.".into(),
            );
        }
        if legacy {
            lines.push(
                "This session was saved before this Nexus version recorded durable turn, request and tool execution \
                 state. Its last assistant message ends in tool calls, but Nexus cannot tell which of them started \
                 or completed. Their results are therefore labelled unknown, not 'did not run'. The conversation is \
                 closed with unknown results so it stays valid for a later prompt."
                    .into(),
            );
        }
        if turn["data"]["origin"] == "continuation" {
            let predecessor = &turn["data"]["continuation"]["predecessor"];
            if truthy(&predecessor["turn_id"]) {
                let mut attempt = format!("turn {}", str_of(predecessor, "turn_id"));
                if truthy(&predecessor["request_id"]) {
                    attempt += &format!(" request {}", str_of(predecessor, "request_id"));
                }
                if !predecessor["step"].is_null() {
                    let status = predecessor["status"].as_str().filter(|s| !s.is_empty()).unwrap_or("unknown");
                    attempt += &format!(" (step {}, {status})", predecessor["step"]);
                }
                lines.push(format!("This turn was started by manual continuation of {attempt}."));
            } else {
                lines.push(
                    "This turn was started by manual continuation, but no durable preceding turn or request record \
                     exists to link it to; the exact earlier attempt is unknown."
                        .into(),
                );
            }
        }
        match request {
            None if legacy => lines.push("No provider request record exists for this legacy turn.".into()),
            None => {
                let after = self
                    .runtime
                    .store
                    .db()
                    .messages_after_seq(session_id, turn["start_seq"].as_i64().unwrap_or(0))?;
                let saved = after.iter().any(|message| message.message.role == Role::User);
                lines.push(format!(
                    "No provider request was recorded, so no model output exists for this turn.{}",
                    if saved { "" } else { " The prompt itself was not saved either." }
                ));
            }
            Some(request) if request["status"] == "completed" => {
                let step = &request["step"];
                lines.push(match assistant {
                    Some(assistant) => format!(
                        "The provider response in step {step} had completed; its durable parts were restored as \
                         assistant message {} exactly as recorded, without a provider call.",
                        assistant.id
                    ),
                    None if truthy(&request["message_id"]) => format!(
                        "The provider response in step {step} had completed and is already in the conversation."
                    ),
                    None => format!(
                        "The provider response in step {step} completed with no output parts, so no assistant \
                         message was recorded."
                    ),
                });
            }
            Some(request) if request["status"] == "failed" => {
                let message =
                    request["error"]["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("an unrecorded error");
                lines.push(format!(
                    "The provider request in step {} had failed ({message}) before the daemon stopped; the turn did \
                     not finish. Its last partial-output checkpoint remains diagnostic-only for inspection. Saved \
                     messages and events are unchanged.",
                    request["step"]
                ));
            }
            Some(request) => {
                let summary = match partial {
                    Some(partial) => partial.clone(),
                    None => nx_store::live::request_summary(request),
                };
                let count = |kind: &str, key: &str| summary["counts"][kind][key].as_i64().unwrap_or(0);
                let joined = |items: Vec<String>| {
                    if items.is_empty() { "none".to_owned() } else { items.join(", ") }
                };
                let names = joined(
                    list(&summary, "tool_calls").map(|call| format!("`{}`", python_str(&call["name"]))).collect(),
                );
                let mut parts: Vec<(&String, &Value)> = summary["parts"].as_object().into_iter().flatten().collect();
                parts.sort_by(|a, b| a.0.cmp(b.0));
                let parts = joined(parts.into_iter().map(|(name, count)| format!("{name}×{count}")).collect());
                lines.push(format!(
                    "Provider request in step {} did not finish: it was interrupted while streaming. Received before \
                     the stop: {} text characters, {} reasoning characters, {} tool-argument characters, started \
                     tool call(s) {names}, and completed part(s) {parts}.",
                    request["step"],
                    count("text_delta", "chars"),
                    count("reasoning_delta", "chars"),
                    count("tool_args_delta", "arg_chars"),
                ));
                lines.push(
                    "The last checkpoint of that output remains diagnostic-only in the request partial for \
                     inspection. It is not added to the conversation: an interrupted response cannot be replayed \
                     safely, because restoring it would present a partial response, partial arguments or partial \
                     reasoning as complete."
                        .into(),
                );
            }
        }
        if !tools.calls.is_empty() {
            lines.push("Tool calls in the last assistant message:".into());
            for call in &tools.calls {
                lines.push(format!(
                    "- `{}` `{}`: {}",
                    str_of(call, "call_id"),
                    str_of(call, "name"),
                    outcome_text(str_of(call, "outcome"))
                ));
            }
            if let Some(message) = &tools.message_id {
                lines.push(format!("Their results are in tool message {message}."));
            }
        }
        let pending: Vec<String> = list(waits, "questions")
            .map(|id| format!("question `{}`", python_str(id)))
            .chain(list(waits, "approvals").map(|id| format!("approval `{}`", python_str(id))))
            .collect();
        if !pending.is_empty() {
            lines.push(format!(
                "Cancelled pending waits: {}. Their ids cannot resume this turn.",
                pending.join(", ")
            ));
        }
        if truthy(&losses["kernels"]) {
            lines.push(
                "Kernels do not survive a daemon restart: Monty variable and cell state is gone, and no kernel state \
                 was invented. Any earlier `code.call` and `code.cell` events remain in the event log."
                    .into(),
            );
        }
        let jobs: Vec<String> = list(losses, "bash_jobs").map(python_str).collect();
        if !jobs.is_empty() {
            self.job_lines(session_id, &jobs, &mut lines);
        }
        if self.external(session_id)? {
            lines.push(
                "This turn ran on an external worker CLI. The CLI's own process may have outlived the daemon; Nexus \
                 never kills a process by a stored PID. The CLI session id is kept, so the next prompt resumes it."
                    .into(),
            );
            if let Some(recovered) = self.transcript_tail(turn) {
                lines.push(format!(
                    "Recovered from the CLI's transcript after the crash (the CLI's last answer, not verified by \
                     Nexus):\n{recovered}"
                ));
            }
            if let Some(record) = self.records().read(turn_id)
                && let (Some(pid), Some(started)) =
                    (record.get("pid").and_then(Value::as_i64), record.get("started").and_then(Value::as_str))
                && nx_workers::records::process_start(pid).as_deref() == Some(started)
            {
                lines.push(format!(
                    "The CLI process {pid} (started {started}) still appears to be running. Nexus did not stop it; \
                     `nexus doctor` lists it and `nexus workers clean` stops it on request."
                ));
            }
        }
        if archived {
            lines.push("The session remains archived and idle.".into());
        }
        lines.push(format!(
            "Send a new prompt or use manual continuation (POST /api/session/{session_id}/continue or `/continue` in \
             chat) to resume from this context; earlier context is unchanged."
        ));
        lines.retain(|line| !line.is_empty());
        Ok(clip(&lines.join("\n"), NOTICE_CHARS))
    }

    fn job_lines(&self, session_id: &str, jobs: &[String], lines: &mut Vec<String>) {
        let probe = |job: &String| self.job_probes.get(&(session_id.to_owned(), job.clone()));
        let with = |state: &str| -> Vec<&String> {
            jobs.iter().filter(|job| probe(job).map_or("unknown", |p| p.1) == state).collect()
        };
        let named = |jobs: &[&String]| {
            jobs.iter().map(|job| format!("`{job}`")).collect::<Vec<_>>().join(", ")
        };
        let unknown = with("unknown");
        if !unknown.is_empty() {
            lines.push(format!(
                "Background job(s) {} have no finished record. Their retained output is lost and the command may \
                 still be running; it was not killed by PID because a reused pid could belong to another process.",
                named(&unknown)
            ));
        }
        let running = with("running");
        if !running.is_empty() {
            let listed: Vec<String> = running
                .iter()
                .map(|job| {
                    let pid = probe(job).map_or_else(|| "None".to_owned(), |p| python_str(&p.0));
                    format!("`{job}` (pid {pid})")
                })
                .collect();
            lines.push(format!(
                "Background job(s) {} are still running as the same process group (checked by pid, group and start \
                 time). Their retained output is lost, and Nexus no longer supervises them or can stop them for you; \
                 nothing was killed.",
                listed.join(", ")
            ));
        }
        let gone = with("gone");
        if !gone.is_empty() {
            lines.push(format!(
                "Background job(s) {} have no finished record and their process is no longer running. Their retained \
                 output is lost.",
                named(&gone)
            ));
        }
    }

    /// Drop a record whose process is gone; keep one that still matches a live process, so it can be offered.
    fn finish_worker_record(&self, turn_id: &str) {
        let records = self.records();
        let Some(record) = records.read(turn_id) else { return };
        let alive = record.get("pid").and_then(Value::as_i64).is_some_and(|pid| {
            nx_workers::records::process_start(pid).as_deref() == record.get("started").and_then(Value::as_str)
        });
        if !alive {
            records.clear(turn_id);
        }
    }

    fn publish_idle(&self, turn: &Value, reason: Option<&str>) -> Result<(), CoreError> {
        let (turn_id, session_id) = (str_of(turn, "id"), str_of(turn, "session_id"));
        if self.has_event("session.status", json!({"status": "idle", "turn_id": turn_id}), session_id)? {
            return Ok(());
        }
        let reason = reason
            .or_else(|| turn["data"]["reason"].as_str().filter(|r| !r.is_empty()))
            .unwrap_or(RECOVERY_REASON);
        self.publish("session.status", json!({"status": "idle", "reason": reason, "turn_id": turn_id}), session_id)?;
        Ok(())
    }

    fn publish_recovered(&self, turn: &Value, summary: &Value) -> Result<(), CoreError> {
        let session_id = str_of(turn, "session_id");
        if !self.has_event("turn.recovered", json!({"turn_id": turn["id"]}), session_id)? {
            self.publish("turn.recovered", summary.clone(), session_id)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Closed {
    message_id: Option<String>,
    calls: Vec<Value>,
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_owned(),
        other => other.to_string(),
    }
}

impl Runtime {
    fn recovery_connection(&self) -> Result<Connection, CoreError> {
        let db = Connection::open(self.store.path()).map_err(internal)?;
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(internal)?;
        db.execute_batch("pragma foreign_keys = on; pragma synchronous = normal; pragma wal_autocheckpoint = 0")
            .map_err(internal)?;
        Ok(db)
    }

    /// Reconcile the unfinished turns alone (`Recovery(runtime).run()`). Blocks.
    pub fn recover_turns(&self) -> Result<Vec<Value>, CoreError> {
        Recovery { runtime: self, db: self.recovery_connection()?, job_probes: HashMap::new() }.run()
    }

    /// Reconcile everything a crash left unfinished. Runs before the daemon serves requests; blocks.
    pub fn recover(&self) -> Result<Recovered, CoreError> {
        // Never resume queued work during startup; any orphaned steer is held.
        for item in self.inputs.list(None, None)? {
            let id = str_of(&item, "id");
            if item["mode"] == "steer" {
                self.inputs.requeue(id)?;
            } else {
                self.recovery_connection()?
                    .execute("update pending_input set turn_id = null where id = ?", [id])
                    .map_err(internal)?;
            }
            self.inputs.hold(str_of(&item, "session_id"), true)?;
        }
        self.recover_handoffs()?;
        // Runs that were `running` when the Core stopped are closed as `unclear`.
        self.checks();
        let turns = self.recover_turns()?;
        self.deliver_pending_reports()?;
        self.announce_delivered_inputs()?;
        self.store.db().resolve_pending_mutations(Some(self.mutation_lifetime), None)?;
        if let Some(services) = self.services() {
            services.attention_load()?;
        }
        Ok(Recovered { turns, reports: Vec::new() })
    }

    fn announce_delivered_inputs(&self) -> Result<(), CoreError> {
        let db = self.recovery_connection()?;
        let rows: Vec<DeliveredInputRow> = db
            .prepare(
                "select id, session_id, mode, parts, created, position, state, origin, message_id, turn_id \
                 from pending_input where state = 'delivered' and event_id is null",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                        ))
                    })?
                    .collect()
            })
            .map_err(internal)?;
        for (id, session_id, mode, parts, created, position, state, origin, message_id, turn_id) in rows {
            let fields = json!({"id": id}).as_object().cloned().unwrap_or_default();
            let mut event_id = -1;
            if !self.store.db().has_event("input.delivered", &fields, Some(&session_id))? {
                let held: bool = db
                    .query_row("select 1 from input_hold where session_id = ?", [&session_id], |_| Ok(true))
                    .optional()
                    .map_err(internal)?
                    .unwrap_or(false);
                let mut item = json!({
                    "id": id, "session_id": session_id, "mode": mode, "parts": serde_json::from_str::<Value>(&parts).map_err(internal)?,
                    "created": created, "position": position, "state": state, "held": held,
                });
                if let Some(origin) = origin.filter(|origin| !origin.is_empty()) {
                    item["origin"] = origin.into();
                }
                item["message_id"] = message_id.into();
                item["turn_id"] = turn_id.into();
                let event = self.bus.publish("input.delivered", item, Publish::session(session_id.as_str()))?;
                event_id = event["id"].as_i64().unwrap_or(-1);
            }
            self.inputs.link_event(&id, event_id)?;
        }
        Ok(())
    }

    /// Finish handoff attempts a restart interrupted: no running state survives in memory.
    fn recover_handoffs(&self) -> Result<(), CoreError> {
        let now = nx_base::time::now();
        let unfinished = self.store.db().unfinished_handoffs()?;
        for row in unfinished {
            let row = Value::Object(row);
            let (id, session_id) = (str_of(&row, "id"), str_of(&row, "session_id"));
            if self.store.db().session(session_id)?.is_none() {
                continue;
            }
            let continuation = self.store.db().continuation_of(session_id)?;
            let created = match continuation {
                Some(continuation) => self.store.db().session(&continuation)?,
                None => None,
            };
            let started = row["started_at"].as_f64().unwrap_or(0.0);
            if let Some(created) = created.filter(|created| created.created >= started) {
                // The crash landed after the commit point: the continuation session exists.
                self.store.db().update_handoff(id, "completed", None, Some(now), Some(&created.id), None)?;
                continue;
            }
            let fields = json!({"handoff_id": id}).as_object().cloned().unwrap_or_default();
            if row["reason"] == "auto" {
                let error = "the daemon restarted while the handoff was running";
                if !self.store.db().has_event("session.handoff_failed", &fields, Some(session_id))? {
                    self.bus.publish(
                        "session.handoff_failed",
                        json!({"session_id": session_id, "reason": "auto", "error": error, "handoff_id": id}),
                        Publish::session(session_id),
                    )?;
                }
                self.store.db().update_handoff(id, "failed", None, Some(now), None, Some(error))?;
                continue;
            }
            if !self.store.db().has_event("session.handoff_stopped", &fields, Some(session_id))? {
                self.bus.publish(
                    "session.handoff_stopped",
                    json!({"handoff_id": id, "started_at": or_null(&row, "started_at"), "stopped_at": now}),
                    Publish::session(session_id),
                )?;
            }
            self.store.db().update_handoff(id, "stopped", Some(now), Some(now), None, None)?;
        }
        Ok(())
    }
}

/// Behavior tests of approvals, questions, the handoff tail and recovery.
#[cfg(test)]
#[path = "section_tests.rs"]
mod section_tests;
