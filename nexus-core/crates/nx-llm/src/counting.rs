//! Context budget (`counting.py`).
//!
//! Provider usage is the exact size of the newest measured request, not a claim that subsequently appended
//! context has already been tokenized by the provider.

use serde_json::{Map, Value, json};

/// A flat cost per inline image; its base64 characters are not tokens.
pub const IMAGE_TOKENS: usize = 1_000;
/// A flat cost per replayed reasoning item; its encrypted blob is ~5 KB for ~50 tokens.
pub const ENCRYPTED_TOKENS: usize = 200;

fn image_stand_in() -> Value {
    "x".repeat(IMAGE_TOKENS * 4).into()
}

fn without_images(value: &Value, native: bool) -> Value {
    match value {
        Value::String(s) if s.starts_with("data:") => image_stand_in(),
        Value::Object(map) => {
            if native && value["type"] == "image" && value["source"].is_object() && value["source"]["type"] == "base64"
            {
                return image_stand_in();
            }
            map.iter()
                .map(|(k, v)| {
                    let v = if k == "encrypted_content" && v.is_string() {
                        "x".repeat(ENCRYPTED_TOKENS * 4).into()
                    } else {
                        without_images(v, native)
                    };
                    (k.clone(), v)
                })
                .collect::<Map<_, _>>()
                .into()
        }
        Value::Array(items) => items.iter().map(|v| without_images(v, native)).collect::<Vec<_>>().into(),
        other => other.clone(),
    }
}

/// The character-based estimate `budget` falls back to, for one part of a request.
pub fn estimate_tokens(value: &Value, native_images: bool) -> usize {
    let characters = match value {
        Value::String(s) => s.chars().count(),
        _ => {
            let native = native_images || direct_body(value);
            nx_base::json::dumps_string(&without_images(value, native)).chars().count()
        }
    };
    characters.div_ceil(4)
}

fn list(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value.and_then(Value::as_array).into_iter().flatten()
}

/// Tool traffic in the request history, not the available tool definitions.
pub fn tool_history_tokens(body: &Value) -> usize {
    let history = ["input", "messages", "history"].iter().find_map(|k| crate::util::some(body, k));
    let mut blocks: Vec<Value> = Vec::new();
    let mock = body["model"].as_str().is_some_and(|m| m.starts_with("mock/"));
    for item in list(history).filter(|i| i.is_object()) {
        if matches!(item["type"].as_str(), Some("function_call" | "function_call_output")) || item["role"] == "tool" {
            blocks.push(item.clone());
            continue;
        }
        blocks.extend(list(item.get("tool_calls")).cloned());
        blocks.extend(
            list(item.get("content"))
                .filter(|b| matches!(b["type"].as_str(), Some("tool_use" | "tool_result")))
                .cloned(),
        );
        // The mock provider serializes canonical parts by their dataclass names.
        if mock {
            blocks.extend(
                list(item.get("parts")).filter(|p| p.as_str().is_some_and(|s| s.starts_with("ToolCall("))).cloned(),
            );
        }
    }
    if blocks.is_empty() { 0 } else { estimate_tokens(&blocks.into(), true) }
}

fn direct_body(body: &Value) -> bool {
    body["model"].as_str().is_some_and(|m| m.starts_with("claude-"))
        && body["messages"].is_array()
        && body.get("max_tokens").is_some()
        && body.get("stream").is_some()
        && (body["system"].is_array()
            || list(body.get("tools")).any(|t| t.get("input_schema").is_some())
            || list(body.get("messages")).any(|m| {
                list(m.get("content")).any(|b| {
                    matches!(
                        b["type"].as_str(),
                        Some("image" | "tool_use" | "tool_result" | "thinking" | "redacted_thinking")
                    )
                })
            }))
}

/// The request with its reasoning-effort options removed. Effort steers the model; it is not part of the
/// context the model reads, so switching it must not move the estimate.
fn context_body(body: &Value) -> Value {
    let Some(map) = body.as_object() else { return body.clone() };
    let mut map = map.clone();
    map.shift_remove("reasoning_effort");
    map.shift_remove("effort");
    if direct_body(&Value::Object(map.clone())) {
        map.shift_remove("thinking");
        map.shift_remove("output_config");
        map.insert("max_tokens".into(), 0.into()); // keep dialect detection, excluding the generation cap
    }
    if let Some(Value::Object(reasoning)) = map.get_mut("reasoning") {
        reasoning.shift_remove("effort");
        if reasoning.is_empty() {
            map.shift_remove("reasoning");
        }
    }
    map.into()
}

/// Prefer measured request input; label the character-based fallback.
pub fn budget(body: &Value, window: Option<i64>, input_tokens: Option<i64>) -> Value {
    let used = input_tokens.unwrap_or_else(|| estimate_tokens(&context_body(body), false) as i64);
    json!({"used": used, "window": window, "exact": input_tokens.is_some()})
}
