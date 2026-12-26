//! Context budget (`counting.py`).
//!
//! Provider usage is the exact size of the newest measured request, not a claim that subsequently appended
//! context has already been tokenized by the provider.

use nx_base::json::{encoded_size, has_big_int, string_size};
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

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// The length of a request's entry as `without_images` leaves it, in characters. Nothing is copied or built: a request
/// can be hundreds of megabytes.
fn entry_characters(key: &str, value: &Value, native: bool) -> usize {
    let size = if key == "encrypted_content" && value.is_string() {
        ENCRYPTED_TOKENS * 4 + 2
    } else {
        characters(value, native)
    };
    string_size(key, chars) + 1 + size
}

/// `dumps(without_images(value))` in characters, for a value without big integers.
fn characters(value: &Value, native: bool) -> usize {
    let image = IMAGE_TOKENS * 4 + 2;
    match value {
        Value::String(s) if s.starts_with("data:") => image,
        Value::Object(_)
            if native
                && value["type"] == "image"
                && value["source"].is_object()
                && value["source"]["type"] == "base64" =>
        {
            image
        }
        Value::Object(map) => {
            2 + map.len().saturating_sub(1) + map.iter().map(|(k, v)| entry_characters(k, v, native)).sum::<usize>()
        }
        Value::Array(items) => {
            2 + items.len().saturating_sub(1) + items.iter().map(|v| characters(v, native)).sum::<usize>()
        }
        scalar => encoded_size(scalar, chars),
    }
}

/// The character-based estimate `budget` falls back to, for one part of a request.
pub fn estimate_tokens(value: &Value, native_images: bool) -> usize {
    let characters = match value {
        Value::String(s) => s.chars().count(),
        _ => {
            let native = native_images || direct_body(value);
            if has_big_int(value) {
                nx_base::json::dumps_string(&without_images(value, native)).chars().count()
            } else {
                characters(value, native)
            }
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
    let mut blocks: Vec<&Value> = Vec::new();
    let mock = body["model"].as_str().is_some_and(|m| m.starts_with("mock/"));
    for item in list(history).filter(|i| i.is_object()) {
        if matches!(item["type"].as_str(), Some("function_call" | "function_call_output")) || item["role"] == "tool" {
            blocks.push(item);
            continue;
        }
        blocks.extend(list(item.get("tool_calls")));
        blocks.extend(
            list(item.get("content")).filter(|b| matches!(b["type"].as_str(), Some("tool_use" | "tool_result"))),
        );
        // The mock provider serializes canonical parts by their dataclass names.
        if mock {
            blocks.extend(list(item.get("parts")).filter(|p| p.as_str().is_some_and(|s| s.starts_with("ToolCall("))));
        }
    }
    if blocks.is_empty() {
        return 0;
    }
    if blocks.iter().any(|block| has_big_int(block)) {
        return estimate_tokens(&blocks.into_iter().cloned().collect::<Vec<_>>().into(), true);
    }
    (1 + blocks.len() + blocks.iter().map(|block| characters(block, true)).sum::<usize>()).div_ceil(4)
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

/// `estimate_tokens(context_body(body))` without copying the request.
fn context_tokens(body: &Value) -> usize {
    let Some(map) = body.as_object().filter(|_| !has_big_int(body)) else {
        return estimate_tokens(&context_body(body), false);
    };
    let direct = direct_body(body);
    let zero = Value::from(0);
    let reasoning = map.get("reasoning").and_then(Value::as_object).map(|options| {
        let mut options = options.clone();
        options.shift_remove("effort");
        Value::Object(options)
    });
    let mut entries = 0;
    let mut total = 2;
    for (key, value) in map {
        let value = match key.as_str() {
            "reasoning_effort" | "effort" => continue,
            "thinking" | "output_config" if direct => continue,
            "max_tokens" if direct => &zero,
            "reasoning" => match &reasoning {
                Some(options) if options.as_object().is_some_and(Map::is_empty) => continue,
                Some(options) => options,
                None => value,
            },
            _ => value,
        };
        entries += 1;
        total += entry_characters(key, value, direct);
    }
    (total + usize::saturating_sub(entries, 1)).div_ceil(4)
}

/// Prefer measured request input; label the character-based fallback.
pub fn budget(body: &Value, window: Option<i64>, input_tokens: Option<i64>) -> Value {
    let used = input_tokens.unwrap_or_else(|| context_tokens(body) as i64);
    json!({"used": used, "window": window, "exact": input_tokens.is_some()})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counting in place must give what building the text gives, as Python does it.
    #[test]
    fn counting_equals_building() {
        let built = |value: &Value, native| nx_base::json::dumps_string(&without_images(value, native)).chars().count();
        let image = json!({"type": "image", "source": {"type": "base64", "data": "QUJD"}});
        let content = json!([{"type": "text", "text": "quote \" back \\ tab \t bell \u{7} ünï 😀\n"}, image,
            {"type": "tool_result", "content": [image, "data:image/png;base64,QUJD"]}, {"type": "tool_use", "input": {}},
            {"type": "reasoning", "encrypted_content": "abc"}, {"encrypted_content": null, "n": [1.50, -0.0, 1e-7, 12, true, null]}]);
        let claude = json!({"model": "claude-x", "max_tokens": 64000, "stream": true, "system": [], "thinking": {"type": "on"},
            "output_config": {"effort": "high"}, "messages": [{"role": "user", "content": content}]});
        let openai = json!({"model": "gpt", "reasoning": {"effort": "high", "summary": "auto"}, "input": content, "effort": "low"});
        let bare = json!({"model": "gpt", "reasoning": {"effort": "high"}, "reasoning_effort": "x", "messages": []});
        let big: Value =
            serde_json::from_str(r#"{"model": "gpt", "input": ["é", 123456789012345678901234567890]}"#).unwrap();
        for body in [&claude, &openai, &bare, &big, &json!({}), &json!({"effort": 1}), &json!("text"), &json!([])] {
            assert_eq!(context_tokens(body), estimate_tokens(&context_body(body), false), "{body}");
            if !has_big_int(body) && !body.is_string() {
                for native in [false, true] {
                    assert_eq!(characters(body, native), built(body, native), "{body}");
                    assert_eq!(estimate_tokens(body, native), built(body, native || direct_body(body)).div_ceil(4));
                }
            }
        }
    }
}
