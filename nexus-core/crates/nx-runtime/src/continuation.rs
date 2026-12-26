//! Manual continuation from a session's existing context (`continuation.py`).
//!
//! Continuation is an explicit client action. It starts a normal turn without a new user message: the stored
//! system prompt and messages are sent unchanged. Before that request can be sent, every saved tool call needs a
//! result. [`reconcile`] closes calls a crash left dangling, using only durable evidence:
//!
//! | evidence | outcome |
//! | --- | --- |
//! | `turn_tool` `finished` | its completed result is preserved |
//! | `turn_tool` `started` | it may have run; the result is unknown and it is not re-run |
//! | `turn_tool` `saved` | it never ran |
//! | pending/denied/cancelled approval or question | did not run, or its durable answer is restored |
//! | no execution record at all | labelled unknown; Nexus cannot tell whether it ran |
//!
//! The repair is one transaction, so repeating a continuation finds no unresolved call and appends nothing.

use std::collections::HashSet;

use serde_json::{Value, json};

use nx_store::Db;
use nx_types::{CoreError, Message, Part, Role, StoredMessage, Text, ToolCall, clip};

use crate::recovery::{Evidence, classify_call, outcome_text};

const NOTICE_CHARS: usize = 16_000;
const NOTICE_HEADER: &str = "[Nexus recovery: continuation reconciled interrupted tool calls]";

/// The durable repair appended before a continuation request.
#[derive(Debug)]
pub struct Reconciliation {
    pub calls: Vec<Value>,
    pub tool_message: StoredMessage,
    pub notice: StoredMessage,
}

impl Reconciliation {
    pub fn json(&self) -> Value {
        json!({"calls": self.calls, "tool_message": self.tool_message.id, "notice": self.notice.id})
    }
}

/// The turn and request this continuation follows, or an honest missing link.
pub fn predecessor(db: &Db, session_id: &str) -> Result<Value, CoreError> {
    let mut turns = db.turns_for_session(session_id)?;
    let Some(turn) = turns.pop() else {
        return Ok(json!({
            "turn_id": null, "request_id": null, "status": null, "request_status": null, "step": null,
            "stop": null, "link": "none", "legacy": false,
            "note": "No durable turn or request record exists for the preceding conversation, so this \
                     continuation cannot be linked to a specific attempt.",
        }));
    };
    let turn_id = turn["id"].as_str().unwrap_or_default();
    let mut requests = db.requests_for_turn(turn_id)?;
    let request = requests.pop();
    let field = |key: &str| request.as_ref().map_or(Value::Null, |request| request[key].clone());
    let legacy = turn["data"]["legacy"].as_bool().unwrap_or(false);
    let note = legacy.then_some(
        "The preceding conversation was reconstructed from context saved before execution records existed; the \
         exact attempt before this continuation is unknown.",
    );
    Ok(json!({
        "turn_id": turn["id"], "request_id": field("id"), "status": turn["status"],
        "request_status": field("status"), "step": field("step"), "stop": field("stop"),
        "link": if request.is_some() { "request" } else { "turn" }, "legacy": legacy, "note": note,
    }))
}

/// Calls in saved messages with no later result, matched in conversation order.
///
/// Matching in order matters: providers are not guaranteed to use a call id only once across a conversation, so
/// a result from an earlier turn must not satisfy a later call that reuses the id.
pub(crate) fn unresolved_calls(messages: &[StoredMessage]) -> Vec<(usize, ToolCall)> {
    let mut pending: Vec<(usize, ToolCall)> = Vec::new();
    let mut last_assistant = None;
    for (index, stored) in messages.iter().enumerate() {
        match stored.message.role {
            Role::Tool => {
                let done: HashSet<&str> = stored
                    .message
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::ToolResult(result) => Some(result.call_id.as_str()),
                        _ => None,
                    })
                    .collect();
                // Only the assistant message these results follow can be closed here.
                pending.retain(|(position, call)| {
                    !(Some(*position) == last_assistant && done.contains(call.id.as_str()))
                });
            }
            Role::Assistant => {
                last_assistant = Some(index);
                for part in &stored.message.parts {
                    if let Part::ToolCall(call) = part {
                        pending.push((index, call.clone()));
                    }
                }
            }
            Role::User => last_assistant = None,
        }
    }
    pending
}

/// Make one session's saved context provider-valid, durably and once.
///
/// It never calls a provider or runs a tool. It refuses (instead of guessing) a dangling call that later user or
/// assistant messages already follow, because closing that call at the end would not be the order the model saw.
pub fn reconcile(db: &Db, session_id: &str) -> Result<Option<Reconciliation>, CoreError> {
    let messages = db.messages(session_id)?;
    let missing = unresolved_calls(&messages);
    let Some((first, _)) = missing.first() else { return Ok(None) };
    for (index, call) in &missing {
        if messages[index + 1..].iter().any(|later| later.message.role != Role::Tool) {
            return Err(CoreError::Invalid(format!(
                "session {session_id} has unresolved tool call {} followed by later conversation; continuation \
                 cannot repair that without rewriting history. Inspect the event log or start a new session.",
                call.id
            )));
        }
    }
    let assistant = &messages[*first];
    let ids: Vec<String> = missing.iter().map(|(_, call)| call.id.clone()).collect();
    let rows = db.latest_tool_rows(session_id, &ids, &assistant.id)?;
    let lifecycle = db.wait_lifecycle(session_id, Some(assistant.created))?;
    let evidence = Evidence::of(&lifecycle);
    let legacy = db.turns_for_session(session_id)?.is_empty();
    let turn_id =
        ids.iter().find_map(|id| rows.get(id)).and_then(|row| row["turn_id"].as_str()).map(str::to_owned);

    let mut results = Vec::new();
    let mut summary = Vec::new();
    for (_, call) in &missing {
        let recorded = rows.get(&call.id);
        let row = recorded
            .cloned()
            .unwrap_or_else(|| json!({"call_id": call.id, "name": call.name, "state": "saved"}));
        let (outcome, result) = classify_call(call, &row, &evidence, recorded.is_none());
        results.push(Part::ToolResult(result));
        summary.push(json!({"call_id": call.id, "name": call.name, "state": row["state"], "outcome": outcome}));
    }
    let text = notice_text(session_id, &summary, legacy);
    let notice = Message { role: Role::User, parts: vec![Part::Text(Text { text, ..Text::default() })] };
    let message = Message { role: Role::Tool, parts: results };
    let (tool_message, notice) =
        db.save_tool_message_with_notice(session_id, &message, &notice, turn_id.as_deref())?;
    Ok(Some(Reconciliation { calls: summary, tool_message, notice }))
}

fn notice_text(session_id: &str, calls: &[Value], legacy: bool) -> String {
    let count = calls.len();
    let mut lines = vec![NOTICE_HEADER.to_owned()];
    lines.push(if legacy {
        format!(
            "Session {session_id} · manual continuation found {count} saved tool call(s) without a result. This \
             conversation predates durable execution records, so Nexus cannot tell whether they ran. They are \
             labelled unknown, not 'did not run'. They were not re-run and no provider request was made to obtain \
             their results."
        )
    } else {
        format!(
            "Session {session_id} · manual continuation found {count} saved tool call(s) without a result and \
             closed them so the stored context is valid for a provider request. No provider request was made to \
             obtain their results and no tool was run or re-run."
        )
    });
    for call in calls {
        let text = |key: &str| call[key].as_str().unwrap_or_default();
        lines.push(format!("- `{}` `{}`: {}", text("call_id"), text("name"), outcome_text(text("outcome"))));
    }
    lines.push(
        "These results are ordinary tool results in this conversation. Earlier messages are unchanged. This notice \
         is added once; later continuations send the reconciled context unchanged."
            .to_owned(),
    );
    clip(&lines.join("\n"), NOTICE_CHARS)
}
