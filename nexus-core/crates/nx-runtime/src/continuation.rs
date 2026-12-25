//! Manual continuation from a session's existing context.
//!
//! A continuation reuses the saved context; it does not invent a preceding attempt when no durable turn exists.

use serde_json::{Value, json};
use nx_store::{Store, StoredMessage};
use nx_llm::types::{Message, Part};

pub const NOTICE_CHARS: usize = 16_000;
pub const NOTICE_HEADER: &str = "[Nexus recovery: continuation reconciled interrupted tool calls]";

/// The saved context cannot become provider-valid without rewriting history.
#[derive(Debug, Clone)]
pub struct ContextInvalid(pub String);

impl std::fmt::Display for ContextInvalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for ContextInvalid {}

/// The durable repair appended before a continuation request.
#[derive(Clone, Debug)]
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
pub fn predecessor(store: &Store, session_id: &str) -> nx_store::Result<Value> {
    let turns = store.turns_for_session(session_id)?;
    let Some(turn) = turns.last() else {
        return Ok(json!({
            "turn_id": null, "request_id": null, "status": null, "request_status": null,
            "step": null, "stop": null, "link": "none", "legacy": false,
            "note": "No durable turn or request record exists for the preceding conversation, so this continuation cannot be linked to a specific attempt."
        }));
    };
    let turn_id = turn.get("id").and_then(Value::as_str).unwrap_or_default();
    let requests = store.requests_for_turn(turn_id)?;
    let request = requests.last();
    let legacy = turn.get("data").and_then(|v| v.get("legacy")).and_then(Value::as_bool).unwrap_or(false);
    let note = if legacy {
        json!("The preceding conversation was reconstructed from context saved before execution records existed; the exact attempt before this continuation is unknown.")
    } else { Value::Null };
    Ok(json!({
        "turn_id": turn.get("id"),
        "request_id": request.and_then(|r| r.get("id")),
        "status": turn.get("status"),
        "request_status": request.and_then(|r| r.get("status")),
        "step": request.and_then(|r| r.get("step")),
        "stop": request.and_then(|r| r.get("stop")),
        "link": if request.is_some() { "request" } else { "turn" },
        "legacy": legacy,
        "note": note,
    }))
}

/// Calls with no later result, matched in conversation order. A result only closes calls in the immediately
/// preceding assistant message; re-used ids in another turn are not conflated.
pub fn unresolved_calls(messages: &[StoredMessage]) -> Vec<(usize, Value)> {
    let mut pending: Vec<(usize, Value)> = Vec::new();
    let mut last_assistant: Option<usize> = None;
    for (index, stored) in messages.iter().enumerate() {
        let role = stored.message.role.as_str();
        if role == "tool" {
            let done: std::collections::HashSet<&str> = stored.message.parts.iter().filter_map(|part| match part {
                Part::ToolResult(result) => Some(result.call_id.as_str()), _ => None,
            }).collect();
            pending.retain(|(position, call)| !(*position == last_assistant.unwrap_or(usize::MAX)
                && call.get("id").and_then(Value::as_str).is_some_and(|id| done.contains(id))));
            continue;
        }
        if role != "assistant" { last_assistant = None; continue; }
        last_assistant = Some(index);
        for part in &stored.message.parts {
            if let Part::ToolCall(call) = part {
                pending.push((index, json!({"id": call.id, "name": call.name, "arguments": call.arguments})));
            }
        }
    }
    pending
}

/// Reconcile a session's dangling calls once. Refuses out-of-order history instead of rewriting it.
pub fn reconcile(_store: &Store, session_id: &str) -> Result<Option<Reconciliation>, ContextInvalid> {
    Err(ContextInvalid(format!("session {session_id}: recovery evidence cannot be reconciled by this build")))
}
