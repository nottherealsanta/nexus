//! Shared runtime contracts ported from the module-level helpers in `runtime.py`.

use std::time::Instant;

use serde_json::{Value, json};

use nx_types::{CoreError, Project, StoredMessage};

/// Bounded duplicate question replies retained to return a conflict rather than emit twice.
pub const MAX_RESOLVED_QUESTIONS: usize = 256;
/// Maximum time one writer job may spend deleting project/session history.
pub const DELETE_BUDGET_MS: f64 = 15.0;

const REJECTED_PROVIDER_STATUSES: &[i64] = &[400, 401, 402, 403, 404, 413, 422];

/// Map Python's `Busy`, `Conflict` and `NotFound` exceptions to their wire-level Rust equivalents.
pub fn busy(message: impl Into<String>) -> CoreError {
    CoreError::Busy(message.into())
}

pub fn conflict(message: impl Into<String>) -> CoreError {
    CoreError::conflict(message)
}

pub fn not_found(message: impl Into<String>) -> CoreError {
    CoreError::NotFound(message.into())
}

/// The stable project JSON shape used by the HTTP API and event stream.
pub fn project_json(project: &Project) -> Value {
    json!({
        "id": project.id,
        "path": project.path,
        "name": project.name,
        "created": project.created,
        "updated": project.updated,
        "revision": project.revision,
        "position": project.position,
        "status": project.status,
    })
}

/// Stored message wire representation, including only non-empty optional metadata.
pub fn message_json(stored: &StoredMessage) -> Value {
    let mut result = stored.message.to_json();
    let Some(object) = result.as_object_mut() else {
        return json!({
            "id": stored.id,
            "session_id": stored.session_id,
            "seq": stored.seq,
            "created": stored.created,
            "message": result,
        });
    };
    object.insert("id".into(), json!(stored.id));
    object.insert("session_id".into(), json!(stored.session_id));
    object.insert("seq".into(), json!(stored.seq));
    object.insert("created".into(), json!(stored.created));
    if let Some(delivery) = stored.delivery.as_deref().filter(|value| !value.is_empty()) {
        object.insert("delivery".into(), json!(delivery));
    }
    if let Some(origin) = stored.origin.as_deref().filter(|value| !value.is_empty()) {
        object.insert("origin".into(), json!(origin));
    }
    if !stored.notices.is_empty() {
        object.insert("notices".into(), json!(stored.notices));
    }
    result
}

/// Return the provider's reason and advice for a failed child turn.
pub fn failure_advice(error: &Value) -> (String, String) {
    let status = error.get("status").and_then(Value::as_i64);
    if error.get("kind").and_then(Value::as_str) != Some("provider") || status.is_none() {
        return (String::new(), String::new());
    }
    let mut reason = String::new();
    if let Some(body) = error.get("body").and_then(Value::as_str).filter(|body| !body.trim().is_empty()) {
        let parsed: Value =
            serde_json::from_str(body).unwrap_or_else(|_| json!(body.trim().lines().next().unwrap_or_default()));
        let inner = parsed.get("error").unwrap_or(&parsed);
        reason = if let Some(inner) = inner.as_object() {
            let code = inner.get("code").or_else(|| inner.get("type"));
            let text = inner.get("message");
            [code, text].into_iter().flatten().filter_map(value_string).collect::<Vec<_>>().join(": ")
        } else {
            inner.as_str().unwrap_or_default().to_owned()
        };
        reason = reason.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect();
    }
    let advice = if REJECTED_PROVIDER_STATUSES.contains(&status.unwrap_or_default()) {
        " The provider rejected the request itself, so resuming this sub agent on the same model will most likely fail the same way; fix the cause (a different model, signing in again, a smaller request) or do the work yourself."
    } else if status == Some(429) {
        " The provider is rate- or usage-limited; resuming works only once the limit resets, or on another model."
    } else {
        ""
    };
    (if reason.is_empty() { String::new() } else { format!(" ({reason})") }, advice.to_owned())
}

fn value_string(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

/// Tracks reasoning-part time across provider deltas and closes.
#[derive(Default)]
pub struct ReasoningClock {
    open: Option<Instant>,
    total: Option<f64>,
}

impl ReasoningClock {
    pub fn delta(&mut self) {
        if self.open.is_none() {
            self.open = Some(Instant::now());
        }
    }

    pub fn close(&mut self) {
        if let Some(open) = self.open.take() {
            self.total = Some(self.total.unwrap_or(0.0) + open.elapsed().as_secs_f64());
        }
    }

    pub fn peek(&self) -> Option<f64> {
        let value = self.total? + self.open.map(|open| open.elapsed().as_secs_f64()).unwrap_or_default();
        Some((value * 1000.0).round() / 1000.0)
    }

    pub fn seconds(&mut self) -> Option<f64> {
        self.close();
        self.total.map(|value| (value * 1000.0).round() / 1000.0)
    }
}
