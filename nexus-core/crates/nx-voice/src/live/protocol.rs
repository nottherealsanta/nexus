//! Wire shapes for a GPT-Live call over the ChatGPT (Codex) sign-in.
//!
//! This protocol is undocumented and has not been verified against the service. Inbound names are accepted with or
//! without the `session.` prefix because the public guide and reference integrations disagree on it.

use serde_json::{Map, Value, json};
use std::fmt;

pub const MODEL: &str = "gpt-live-1-codex";
pub const VOICES: [&str; 9] = ["arbor", "breeze", "cove", "ember", "juniper", "maple", "sol", "spruce", "vale"];
pub const DEFAULT_VOICE: &str = "sol";
pub const MAX_APPEND_BYTES: usize = 500;
pub const MAX_EVENT_BYTES: usize = 1_048_576;
const FATAL_CODES: [&str; 4] = ["authentication_error", "invalid_token", "token_expired", "invalid_api_key"];

/// A typed Live failure; `code` is stable, and `message` is redacted and bounded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveError {
    pub code: String,
    pub message: String,
}

impl LiveError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl fmt::Display for LiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LiveError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveSession {
    pub instructions: String,
    pub voice: String,
    pub model: String,
}

impl LiveSession {
    pub fn new(instructions: impl Into<String>) -> Self {
        Self { instructions: instructions.into(), voice: DEFAULT_VOICE.to_owned(), model: MODEL.to_owned() }
    }

    pub fn to_payload(&self) -> Value {
        json!({
            "model": self.model,
            "instructions": self.instructions,
            "audio": {"output": {"voice": self.voice}},
            "delegation": {"type": "client"}
        })
    }
}

impl Default for LiveSession {
    fn default() -> Self {
        Self::new(String::new())
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct CallRequest {
    pub sdp: String,
    pub session: LiveSession,
}

impl CallRequest {
    pub fn to_payload(&self) -> Value {
        json!({"sdp": self.sdp, "session": self.session.to_payload()})
    }
}

// SDP contains ICE credentials; keep Debug equivalent to Python's redacted repr.
impl fmt::Debug for CallRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CallRequest(sdp=<{} chars>, voice={:?})", self.sdp.chars().count(), self.session.voice)
    }
}

pub fn resolve_voice(name: &str) -> Result<String, String> {
    let value = name.trim().to_lowercase();
    if value.is_empty() || value == "default" {
        return Ok(DEFAULT_VOICE.to_owned());
    }
    if VOICES.contains(&value.as_str()) {
        return Ok(value);
    }
    Err(format!("unknown voice {}; choose one of {}", python_repr(name), VOICES.join(", ")))
}

fn python_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum LiveEvent {
    SidebandOpen,
    SidebandReconnected { gap_s: f64 },
    SessionStarted { session_id: String },
    SessionClosed { reason: String },
    TranscriptDelta { role: String, delta: String },
    TranscriptAdded { role: String, text: String },
    TurnDone { role: String, transcript: String },
    DelegationCreated { id: String, text: String },
    SpeechStarted,
    SpeechStopped,
    ResponseStarted { id: String },
    ResponseEnded { id: String, status: String },
    ErrorEvent { message: String, code: String, status: Option<i64>, fatal: bool },
    Unknown { raw_type: String },
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}
fn truncated(value: &str, chars: usize) -> String {
    value.chars().take(chars).collect()
}
fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}
fn unknown(kind: &str) -> LiveEvent {
    LiveEvent::Unknown { raw_type: truncated(kind, 80) }
}

/// Parse a UTF-8 event frame. Malformed, oversized and unknown frames always become `Unknown`.
pub fn parse_event(raw: &str) -> LiveEvent {
    if raw.chars().count() > MAX_EVENT_BYTES {
        return LiveEvent::Unknown { raw_type: "oversize".into() };
    }
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return LiveEvent::Unknown { raw_type: "malformed".into() };
    };
    let Some(obj) = value.as_object() else {
        return LiveEvent::Unknown { raw_type: String::new() };
    };
    let Some(original) = obj.get("type").and_then(Value::as_str) else {
        return LiveEvent::Unknown { raw_type: String::new() };
    };
    let kind = original.strip_prefix("session.").unwrap_or(original);
    known(kind, original, obj)
}

/// Parse an arbitrary byte frame, preserving the byte-count limit and treating invalid UTF-8 as malformed.
pub fn parse_event_bytes(raw: &[u8]) -> LiveEvent {
    if raw.len() > MAX_EVENT_BYTES {
        return LiveEvent::Unknown { raw_type: "oversize".into() };
    }
    match std::str::from_utf8(raw) {
        Ok(value) => parse_event(value),
        Err(_) => LiveEvent::Unknown { raw_type: "malformed".into() },
    }
}

fn known(kind: &str, original: &str, obj: &Map<String, Value>) -> LiveEvent {
    match kind {
        "started" | "updated" if original.starts_with("session.") => {
            let id = object(obj.get("session")).map(|s| text(s.get("id"))).unwrap_or("");
            LiveEvent::SessionStarted { session_id: id.to_owned() }
        }
        "closed" => LiveEvent::SessionClosed { reason: truncated(text(obj.get("reason")), 200) },
        "input_transcript.added" | "output_transcript.added" => {
            let role = if kind.starts_with("input") { "user" } else { "assistant" };
            let value = object(obj.get("item")).map(|i| text(i.get("text"))).unwrap_or("");
            LiveEvent::TranscriptAdded { role: role.into(), text: value.into() }
        }
        "input_transcript.delta" | "output_transcript.delta" => LiveEvent::TranscriptDelta {
            role: if kind.starts_with("input") { "user" } else { "assistant" }.into(),
            delta: text(obj.get("delta")).into(),
        },
        "turn.done" => {
            let Some(turn) = object(obj.get("turn")) else {
                return unknown(kind);
            };
            let role = text(turn.get("role"));
            if role != "user" && role != "assistant" {
                return unknown(kind);
            }
            LiveEvent::TurnDone { role: role.into(), transcript: text(turn.get("transcript")).into() }
        }
        "delegation.created" => {
            let item = object(obj.get("item")).or_else(|| object(obj.get("delegation"))).unwrap_or(obj);
            let ident = item
                .get("id")
                .filter(|v| !v.is_null() && *v != "")
                .or_else(|| obj.get("delegation_id"))
                .or_else(|| obj.get("delegation_item_id"));
            let Some(ident) = ident.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                return unknown(kind);
            };
            if item.get("target").is_some_and(|target| !target.is_null() && target != "client") {
                return unknown(kind);
            }
            LiveEvent::DelegationCreated { id: truncated(ident, 200), text: delegation_text(item.get("content")) }
        }
        "input_audio_buffer.speech_started" | "speech_started" | "audio.speech_started" => LiveEvent::SpeechStarted,
        "input_audio_buffer.speech_stopped" | "speech_stopped" | "audio.speech_stopped" => LiveEvent::SpeechStopped,
        "response.created" | "response.started" | "response.start" => {
            let response = object(obj.get("response"));
            let id = response
                .and_then(|r| r.get("id"))
                .filter(|v| !v.is_null() && *v != "")
                .or_else(|| obj.get("response_id"));
            LiveEvent::ResponseStarted { id: truncated(text(id), 200) }
        }
        "response.done" | "response.completed" | "response.end" | "response.ended" => {
            let response = object(obj.get("response"));
            let id = response
                .and_then(|r| r.get("id"))
                .filter(|v| !v.is_null() && *v != "")
                .or_else(|| obj.get("response_id"));
            let status = response
                .and_then(|r| r.get("status"))
                .filter(|v| !v.is_null() && *v != "")
                .or_else(|| obj.get("status"));
            LiveEvent::ResponseEnded { id: truncated(text(id), 200), status: truncated(text(status), 80) }
        }
        "error" => {
            let err = object(obj.get("error"));
            let code_value =
                obj.get("code").filter(|v| !v.is_null() && *v != "").or_else(|| err.and_then(|e| e.get("code")));
            let code = text(code_value).to_lowercase();
            let status_value = obj
                .get("status")
                .filter(|v| v.as_i64().is_some() && !v.is_boolean())
                .or_else(|| err.and_then(|e| e.get("status")).filter(|v| v.as_i64().is_some() && !v.is_boolean()));
            let status = status_value.and_then(Value::as_i64);
            let message = obj
                .get("message")
                .filter(|v| !text(Some(v)).is_empty())
                .map(|v| text(Some(v)))
                .or_else(|| {
                    err.and_then(|e| e.get("message")).filter(|v| !text(Some(v)).is_empty()).map(|v| text(Some(v)))
                })
                .or_else(|| obj.get("error").and_then(Value::as_str))
                .unwrap_or("GPT Live error");
            let code = truncated(&code, 80);
            LiveEvent::ErrorEvent {
                message: truncated(message, 300),
                fatal: status == Some(401) || FATAL_CODES.contains(&code.as_str()),
                code,
                status,
            }
        }
        _ => unknown(original),
    }
}

fn delegation_text(content: Option<&Value>) -> String {
    let Some(items) = content.and_then(Value::as_array) else {
        return String::new();
    };
    items
        .iter()
        .filter_map(|part| {
            let part = part.as_object()?;
            (part.get("type").and_then(Value::as_str) == Some("input_text"))
                .then(|| part.get("text").and_then(Value::as_str))
                .flatten()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Split text into UTF-8-safe chunks no larger than `limit` bytes.
pub fn chunk_utf8(text: &str, limit: usize) -> Result<Vec<String>, String> {
    if limit < 4 {
        return Err("limit must be at least 4 bytes".into());
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut size = 0;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf8();
        if size + width > limit {
            chunks.push(text[start..index].to_owned());
            start = index;
            size = 0;
        }
        size += width;
    }
    chunks.push(text[start..].to_owned());
    Ok(chunks)
}

pub const STYLES: [&str; 2] = ["codex", "api"];

/// Build outbound context messages using the Codex or documented API wire shape.
pub fn outbound(kind: &str, text: &str, delegation_id: Option<&str>, style: &str) -> Result<Vec<Value>, String> {
    if !["say", "quiet", "instruct"].contains(&kind) || !STYLES.contains(&style) {
        return Err("unknown kind or style".into());
    }
    let mut out = Vec::new();
    for chunk in chunk_utf8(text, MAX_APPEND_BYTES)? {
        if chunk.is_empty() {
            continue;
        }
        if style == "api" {
            let wire = match kind {
                "say" => "session.commentary.append",
                "quiet" => "session.thinking.append",
                _ => "session.instructions.append",
            };
            out.push(json!({"type": wire, "delegation_id": delegation_id, "content": chunk}));
        } else {
            if kind == "instruct" {
                return Ok(Vec::new());
            }
            let mut message = Map::new();
            if let Some(id) = delegation_id.filter(|id| !id.is_empty()) {
                message.insert("type".into(), json!("delegation.context.append"));
                message.insert("delegation_item_id".into(), json!(id));
            } else {
                message.insert("type".into(), json!("session.context.append"));
            }
            message.insert("channel".into(), json!(if kind == "say" { "speakable" } else { "commentary" }));
            message.insert("content".into(), json!([{"type":"input_text", "text": chunk}]));
            out.push(Value::Object(message));
        }
    }
    Ok(out)
}

pub fn close_message() -> Value {
    json!({"type": "session.close"})
}

/// Validate Codex RTC identifiers or canonical hexadecimal UUIDs.
pub fn valid_call_id(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("rtc_") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    }
    let bytes = value.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|i| bytes[*i] == b'-')
        && bytes.iter().enumerate().all(|(i, b)| [8, 13, 18, 23].contains(&i) || b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_parse_is_total_and_reads_both_routes() {
        assert_eq!(parse_event("not json"), LiveEvent::Unknown { raw_type: "malformed".into() });
        assert_eq!(
            parse_event(r#"{"type":"turn.done","turn":{"role":"user","transcript":"hi"}}"#),
            LiveEvent::TurnDone { role: "user".into(), transcript: "hi".into() }
        );
        assert_eq!(
            parse_event(r#"{"type":"session.delegation.created","delegation":{"id":"item_1","target":"client"}}"#),
            LiveEvent::DelegationCreated { id: "item_1".into(), text: String::new() }
        );
        assert_eq!(
            parse_event(
                r#"{"type":"delegation.created","item":{"id":"d2","target":"client","content":[{"type":"input_text","text":"x"}]}}"#
            ),
            LiveEvent::DelegationCreated { id: "d2".into(), text: "x".into() }
        );
        assert_eq!(
            parse_event(r#"{"type":"session.delegation.created","delegation":{"id":"r","target":"responses"}}"#),
            LiveEvent::Unknown { raw_type: "delegation.created".into() }
        );
        assert_eq!(
            parse_event(r#"{"type":"session.input_transcript.delta","delta":"yo"}"#),
            LiveEvent::TranscriptDelta { role: "user".into(), delta: "yo".into() }
        );
        assert_eq!(
            parse_event(r#"{"type":"error","status":401,"message":"no"}"#),
            LiveEvent::ErrorEvent { message: "no".into(), code: String::new(), status: Some(401), fatal: true }
        );
    }

    #[test]
    fn chunks_stay_within_byte_limit_on_code_points() {
        let input = format!("{}{}", "é".repeat(700), "😀".repeat(200));
        let chunks = chunk_utf8(&input, MAX_APPEND_BYTES).expect("valid chunk size");
        assert_eq!(chunks.concat(), input);
        assert!(chunks.iter().all(|chunk| chunk.len() <= MAX_APPEND_BYTES));
    }

    #[test]
    fn outbound_routes_have_expected_wire_shapes() {
        let say = outbound("say", "hello", Some("d1"), "codex").expect("valid route");
        assert_eq!(
            say[0],
            json!({"type":"delegation.context.append", "delegation_item_id":"d1", "channel":"speakable", "content":[{"type":"input_text","text":"hello"}]})
        );
        let quiet = outbound("quiet", "fyi", None, "codex").expect("valid route");
        assert_eq!(quiet[0]["type"], "session.context.append");
        assert_eq!(quiet[0]["channel"], "commentary");
        assert!(outbound("instruct", "stop", None, "codex").expect("valid route").is_empty());
        assert_eq!(
            outbound("say", "hello", Some("d1"), "api").expect("valid route")[0],
            json!({"type":"session.commentary.append", "delegation_id":"d1", "content":"hello"})
        );
        assert_eq!(
            outbound("instruct", "stop", None, "api").expect("valid route")[0]["type"],
            "session.instructions.append"
        );
    }
}
