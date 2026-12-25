//! Durable recovery for turns interrupted by a daemon restart.
//!
//! Recovery is evidence-only: it does not call a provider, run tools, or resume
//! work whose outcome was not durably recorded.

use serde_json::{json, Value};

pub const NOTICE_CHARS: usize = 16_000;
pub const RECOVERY_REASON: &str = "the daemon restarted while the turn was running";
pub const WAIT_REASON: &str = "the daemon restarted before this was answered";
pub const EXTERNAL_TOOL_TEXT: &str = "interrupted by a daemon restart; the CLI ran this tool itself, so it may have finished or may still be running. Nexus did not retry it and its result is unknown";

/// Human-readable explanation for each durable tool-call outcome.
pub const OUTCOMES: &[(&str, &str)] = &[
    ("external", "the CLI ran it itself (external worker); it may have finished or may still be running. It was not retried, and its result is unknown."),
    ("restored", "its completed result was preserved exactly and inserted as a tool result (known outcome)."),
    ("inserted", "its result was already inserted; nothing changed."),
    ("not_run", "it did not run; there is no durable record that it started."),
    ("approval_pending", "it did not run; it was waiting for approval when the daemon restarted."),
    ("approval_denied", "it did not run; the approval was denied before the restart."),
    ("approval_cancelled", "it did not run; its approval had been cancelled before the restart."),
    ("question_cancelled", "it was waiting for an answer; the question was cancelled and no answer was invented."),
    ("question_answered", "its question had been answered; the durable answer was restored as its result (known outcome)."),
    ("unknown", "it had started; its result is unknown and it may have changed the workspace. It was not re-run."),
    ("unknown_code", "it had started inside the lost kernel; its result is unknown and it may have changed the workspace. Nested `code.call`/`code.cell` evidence remains in the event log; no successful result or kernel state was invented."),
    ("legacy_unknown", "its outcome is unknown: no execution record is linked to this saved call, so Nexus cannot tell whether it ran. It was not re-run."),
];

/// Build the stable recovery summary for a missing tool result.
/// The result is a JSON representation so callers can adapt it to their tool wire type.
pub fn classify_call(
    call_id: &str,
    call_name: &str,
    row: &Value,
    questions: &Value,
    approvals: &Value,
    answers: &Value,
    legacy: bool,
) -> (String, Value) {
    let state = row.get("state").and_then(Value::as_str).unwrap_or("saved");
    let (outcome, content, is_error) = if legacy {
        ("legacy_unknown", "no execution record is linked to this saved call; its outcome is unknown and it may have changed the workspace. It was not re-run and no result was invented.".to_owned(), true)
    } else if state == "finished" || state == "inserted" {
        let outcome = if state == "finished" { "restored" } else { "inserted" };
        return (outcome.into(), json!({
            "call_id": call_id,
            "content": row.get("output").and_then(Value::as_str).unwrap_or_default(),
            "is_error": row.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            "media": row.get("media").cloned().unwrap_or_else(|| json!([])),
            "diff": row.get("diff").cloned().unwrap_or(Value::Null),
        }));
    } else if state == "saved" {
        ("not_run", "interrupted by a daemon restart before this tool ran".to_owned(), true)
    } else if let Some(approval) = approvals.get(call_id) {
        if approval.get("replied").and_then(Value::as_bool) == Some(true)
            && approval.get("allow").and_then(Value::as_bool) == Some(false)
        {
            if approval.get("outcome").and_then(Value::as_str) == Some("cancelled") {
                ("approval_cancelled", "interrupted by a daemon restart after this call's approval was cancelled; it did not run".to_owned(), true)
            } else {
                ("approval_denied", "interrupted by a daemon restart after this call's approval was denied; it did not run".to_owned(), true)
            }
        } else if approval.get("replied").and_then(Value::as_bool) != Some(true) {
            ("approval_pending", "interrupted by a daemon restart while this call was waiting for approval; it did not run".to_owned(), true)
        } else {
            classify_unknown(call_id, call_name, questions, answers)
        }
    } else {
        classify_unknown(call_id, call_name, questions, answers)
    };
    (outcome.into(), json!({"call_id": call_id, "content": content, "is_error": is_error}))
}

fn classify_unknown(call_id: &str, call_name: &str, questions: &Value, answers: &Value) -> (String, String, bool) {
    if call_name == "ask" {
        if let Some(answer) = answers.get(call_id) {
            if answer.get(0).and_then(Value::as_str) == Some("answered") {
                if let Some(text) = answer.get(1).and_then(Value::as_str) {
                    return ("question_answered", text.to_owned(), false);
                }
            }
            if answer.get(0).and_then(Value::as_str) == Some("cancelled") {
                return ("question_cancelled", "interrupted by a daemon restart while waiting for the user's answer; the question was cancelled and the answer is unknown".to_owned(), true);
            }
        }
        if questions.as_object().is_some_and(|items| items.values().any(|item| item.get("call_id").and_then(Value::as_str) == Some(call_id))) {
            return ("question_cancelled", "interrupted by a daemon restart while waiting for the user's answer; the question was cancelled and the answer is unknown".to_owned(), true);
        }
    }
    if call_name == "code" {
        return ("unknown_code", "interrupted by a daemon restart while this code cell was running; its result is unknown and it may have changed the workspace. Nested code.call/code.cell events were preserved in the log, but kernel state did not survive the restart and was not invented.".to_owned(), true);
    }
    ("unknown", "interrupted by a daemon restart while this tool was running; its result is unknown and it may have changed the workspace".to_owned(), true)
}

/// Return unanswered questions indexed by their request id.
pub fn open_questions(lifecycle: &Value) -> serde_json::Map<String, Value> {
    let replied: std::collections::HashSet<&str> = lifecycle.get("questions_replied")
        .and_then(Value::as_array).into_iter().flatten()
        .filter_map(|item| item.get("id").and_then(Value::as_str)).collect();
    lifecycle.get("questions_asked").and_then(Value::as_array).into_iter().flatten()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?;
            (!replied.contains(id)).then(|| (id.to_owned(), item.clone()))
        }).collect()
}

/// Return approvals indexed by tool call id, retaining replies needed to distinguish denial.
pub fn open_approvals(lifecycle: &Value) -> serde_json::Map<String, Value> {
    let replies: std::collections::HashMap<&str, &Value> = lifecycle.get("approvals_replied")
        .and_then(Value::as_array).into_iter().flatten()
        .filter_map(|item| Some((item.get("id")?.as_str()?, item))).collect();
    let mut out = serde_json::Map::new();
    for asked in lifecycle.get("approvals_asked").and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = asked.get("id").and_then(Value::as_str) else { continue };
        let mut entry = asked.clone();
        let reply = replies.get(id).copied();
        entry["replied"] = json!(reply.is_some());
        entry["allow"] = reply.and_then(|value| value.get("allow")).cloned().unwrap_or(Value::Null);
        entry["outcome"] = reply.and_then(|value| value.get("outcome")).cloned().unwrap_or(Value::Null);
        if let Some(call_id) = asked.get("call_id").and_then(Value::as_str) {
            if !out.get(call_id).and_then(|value: &Value| value.get("replied")).and_then(Value::as_bool).unwrap_or(false) || reply.is_none() {
                out.insert(call_id.to_owned(), entry);
            }
        }
    }
    out
}

/// Compact provider request state for the `turn.recovered` event.
pub fn request_summary(request: Option<&Value>) -> Value {
    let Some(request) = request else { return Value::Null };
    json!({"id": request.get("id"), "step": request.get("step"), "status": request.get("status"),
        "stop": request.get("stop"), "response_id": request.get("response_id"),
        "message_id": request.get("message_id")})
}

impl crate::Runtime {
    /// Reconcile durable state before the daemon accepts new work.
    ///
    /// Pending inputs are held instead of being replayed: a restart does not
    /// prove that their original turn can safely consume them.
    pub fn recover(&self) -> Result<Vec<Value>, nx_types::CoreError> {
        self.recover_pending_inputs()?;
        self.recover_handoffs()?;
        let summaries = self.recover_unfinished_turns()?;
        self.deliver_pending_reports()?;
        self.recover_pending_mutations()?;
        self.load_attention()?;
        Ok(summaries)
    }

    /// Resolve handoffs interrupted before or after their child-session commit point.
    pub(crate) fn recover_handoffs(&self) -> Result<(), nx_types::CoreError> {
        let now = self.recovery_now();
        for row in self.unfinished_handoffs()? {
            let session_id = row.get("session_id").and_then(Value::as_str).unwrap_or_default();
            if !self.recovery_session_exists(session_id)? {
                continue; // deletion of the source session covers its handoff events
            }
            let continuation = self.continuation_of(session_id)?;
            let created = match continuation.as_deref() {
                Some(id) => self.recovery_session_created(id)?,
                None => None,
            };
            let started = row.get("started_at").and_then(Value::as_f64).unwrap_or_default();
            let handoff_id = row.get("id").and_then(Value::as_str).unwrap_or_default();
            if let Some((child_id, created_at)) = created.filter(|(_, created)| *created >= started) {
                // The child row is the durable commit point; do not emit failure after it exists.
                self.update_handoff(handoff_id, "completed", Some(now), Some(child_id), None, None)?;
                let _ = created_at;
                continue;
            }
            if row.get("reason").and_then(Value::as_str) == Some("auto") {
                let error = "the daemon restarted while the handoff was running";
                if !self.recovery_has_event(session_id, "session.handoff_failed", handoff_id)? {
                    // This event is idempotently checked against the durable log before publishing.
                    self.publish_recovery_event("session.handoff_failed", json!({
                        "session_id": session_id, "reason": "auto", "error": error,
                        "handoff_id": handoff_id,
                    }), session_id)?;
                }
                self.update_handoff(handoff_id, "failed", Some(now), None, None, Some(error))?;
            } else {
                if !self.recovery_has_event(session_id, "session.handoff_stopped", handoff_id)? {
                    self.publish_recovery_event("session.handoff_stopped", json!({
                        "handoff_id": handoff_id,
                        "started_at": started,
                        "stopped_at": now,
                    }), session_id)?;
                }
                self.update_handoff(handoff_id, "stopped", Some(now), None, Some(now), None)?;
            }
        }
        Ok(())
    }
}
