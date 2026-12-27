//! JSON encoding for messages and events (`codec.py`): storage and the HTTP API use it. Key order matches
//! Python; parts and messages round-trip exactly.

use std::borrow::Cow;

use serde_json::{Map, Value, json};

use crate::types::*;

#[derive(Debug)]
pub struct CodecError(pub String);

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CodecError {}

impl Media {
    /// The bytes (`data_url`) never leave the provider layer.
    pub fn to_json(&self) -> Value {
        json!({"artifact": self.artifact, "mime": self.mime, "name": self.name})
    }
}

impl Usage {
    pub fn to_json(&self) -> Value {
        json!({"type": "usage", "input_tokens": self.input_tokens, "cached_input_tokens": self.cached_input_tokens,
               "output_tokens": self.output_tokens, "reasoning_tokens": self.reasoning_tokens})
    }
}

impl ToolSpec {
    pub fn to_json(&self) -> Value {
        json!({"type": "tool_spec", "name": self.name, "description": self.description, "parameters": self.parameters})
    }
}

impl Part {
    pub fn to_json(&self) -> Value {
        match self {
            Part::Text(t) => {
                let mut out = json!({"type": "text", "text": t.text, "origin": t.origin, "raw": t.raw});
                if t.collapsed {
                    out["collapsed"] = true.into();
                }
                if let Some(label) = &t.label {
                    out["label"] = label.as_str().into();
                }
                out
            }
            Part::Reasoning(r) => json!({"type": "reasoning", "summary": r.summary, "origin": r.origin, "raw": r.raw}),
            Part::ToolCall(c) => json!({"type": "tool_call", "id": c.id, "name": c.name, "arguments": c.arguments,
                                        "origin": c.origin, "raw": c.raw}),
            Part::ToolResult(r) => json!({"type": "tool_result", "call_id": r.call_id, "output": r.output,
                                          "is_error": r.is_error,
                                          "media": r.media.iter().map(Media::to_json).collect::<Vec<_>>(),
                                          "raw": r.raw, "diff": r.diff}),
            Part::Image(i) => match &i.artifact {
                Some(artifact) => json!({"type": "image", "name": i.name, "artifact": artifact, "mime": i.mime}),
                None => json!({"type": "image", "data_url": i.data_url, "name": i.name}),
            },
        }
    }

    pub fn from_json(data: &Value) -> Result<Part, CodecError> {
        Self::from_fields(Fields::new(data)?)
    }

    fn from_fields(mut f: Fields<'_>) -> Result<Part, CodecError> {
        let kind = f.string("type")?;
        let part = match kind.as_str() {
            "text" => Part::Text(Text {
                text: f.string("text")?,
                origin: f.optional("origin")?,
                raw: f.value("raw"),
                collapsed: f.boolean("collapsed")?,
                label: f.optional("label")?,
            }),
            "reasoning" => Part::Reasoning(Reasoning {
                summary: f.string("summary")?,
                origin: f.optional("origin")?,
                raw: f.value("raw"),
            }),
            "tool_call" => Part::ToolCall(ToolCall {
                id: f.string("id")?,
                name: f.string("name")?,
                arguments: f.string("arguments")?,
                origin: f.optional("origin")?,
                raw: f.value("raw"),
            }),
            "tool_result" => Part::ToolResult(ToolResult {
                call_id: f.string("call_id")?,
                output: f.string("output")?,
                is_error: f.boolean("is_error")?,
                media: match f.value("media") {
                    None => Vec::new(),
                    Some(Value::Array(items)) => items.iter().map(media_from_json).collect::<Result<_, _>>()?,
                    Some(_) => return Err(CodecError("media must be a list".into())),
                },
                raw: f.value("raw"),
                diff: f.optional("diff")?,
            }),
            "image" => Part::Image(Image {
                data_url: f.optional("data_url")?,
                name: f.optional("name")?.unwrap_or_else(|| "image.png".into()),
                artifact: f.optional("artifact")?,
                mime: f.optional("mime")?,
            }),
            other => return Err(CodecError(format!("unknown part type {other:?}"))),
        };
        f.finish()?;
        Ok(part)
    }
}

fn media_from_json(data: &Value) -> Result<Media, CodecError> {
    let mut f = Fields::new(data)?;
    let media = Media {
        artifact: f.string("artifact")?,
        mime: f.string("mime")?,
        name: f.optional("name")?.unwrap_or_default(),
        data_url: f.optional("data_url")?,
    };
    f.finish()?;
    Ok(media)
}

/// Strict field reading: a missing required or an unknown key is an error, as in Python.
struct Fields<'a> {
    map: Cow<'a, Map<String, Value>>,
    used: usize,
}

impl<'a> Fields<'a> {
    fn new(data: &'a Value) -> Result<Self, CodecError> {
        let map = data.as_object().ok_or_else(|| CodecError("expected an object".into()))?;
        Ok(Self { map: Cow::Borrowed(map), used: 0 })
    }
    fn get(&mut self, key: &str) -> Option<Value> {
        let value = match &mut self.map {
            Cow::Borrowed(map) => map.get(key).cloned(),
            Cow::Owned(map) => map.get_mut(key).map(Value::take),
        };
        self.used += usize::from(value.is_some());
        value
    }
    fn value(&mut self, key: &str) -> Option<Value> {
        self.get(key).filter(|v| !v.is_null())
    }
    fn string(&mut self, key: &str) -> Result<String, CodecError> {
        match self.get(key) {
            Some(Value::String(s)) => Ok(s),
            _ => Err(CodecError(format!("{key} must be a string"))),
        }
    }
    fn optional(&mut self, key: &str) -> Result<Option<String>, CodecError> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(CodecError(format!("{key} must be a string or null"))),
        }
    }
    fn boolean(&mut self, key: &str) -> Result<bool, CodecError> {
        match self.get(key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(b),
            Some(_) => Err(CodecError(format!("{key} must be a boolean"))),
        }
    }
    fn finish(self) -> Result<(), CodecError> {
        if self.used == self.map.len() { Ok(()) } else { Err(CodecError("unknown field".into())) }
    }
}

impl Message {
    /// Move the stored parts' strings and raw provider data into a message, with the same field checks as `from_json`.
    pub fn from_stored_parts(role: Role, parts: Value) -> Result<Message, CodecError> {
        let Value::Array(items) = parts else { return Err(CodecError("parts must be a list".into())) };
        let mut parts = Vec::with_capacity(items.len());
        for item in items {
            let Value::Object(map) = item else { return Err(CodecError("expected an object".into())) };
            parts.push(Part::from_fields(Fields { map: Cow::Owned(map), used: 0 })?);
        }
        Ok(Message { role, parts })
    }

    /// `message_to_json`.
    pub fn to_json(&self) -> Value {
        json!({"role": self.role.as_str(), "parts": self.parts.iter().map(Part::to_json).collect::<Vec<_>>()})
    }

    /// `message_from_json`.
    pub fn from_json(data: &Value) -> Result<Message, CodecError> {
        let role = match data["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            Some("tool") => Role::Tool,
            _ => return Err(CodecError("unknown role".into())),
        };
        let parts = data["parts"].as_array().ok_or_else(|| CodecError("parts must be a list".into()))?;
        Ok(Message { role, parts: parts.iter().map(Part::from_json).collect::<Result<_, _>>()? })
    }
}

impl Event {
    /// Keep the wire envelope's key order without copying the entire request or response chunk.
    pub fn into_json(mut self) -> Value {
        let (key, payload) = match &mut self {
            Event::WireRequest { body, .. } => ("body", body.take()),
            Event::WireEvent { data, .. } => ("data", data.take()),
            _ => return self.to_json(),
        };
        let mut value = self.to_json();
        value[key] = payload;
        value
    }

    /// `{"type": "<snake_name>", ...fields}`.
    pub fn to_json(&self) -> Value {
        match self {
            Event::WireRequest { method, url, headers, body } => {
                json!({"type": "wire_request", "method": method, "url": url, "headers": headers, "body": body})
            }
            Event::WireResponse { status, headers } => {
                json!({"type": "wire_response", "status": status, "headers": headers})
            }
            Event::WireEvent { name, data } => json!({"type": "wire_event", "name": name, "data": data}),
            Event::TextDelta { text } => json!({"type": "text_delta", "text": text}),
            Event::ReasoningDelta { text } => json!({"type": "reasoning_delta", "text": text}),
            Event::ToolCallStarted { id, name } => json!({"type": "tool_call_started", "id": id, "name": name}),
            Event::ToolArgsDelta { id, delta } => json!({"type": "tool_args_delta", "id": id, "delta": delta}),
            Event::PartDone(part) => json!({"type": "part_done", "part": part.to_json()}),
            Event::Usage(usage) => usage.to_json(),
            Event::Done { stop, response_id, detail } => {
                json!({"type": "done", "stop": stop.as_str(), "response_id": response_id, "detail": detail})
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nx_base::json::dumps_string;

    #[test]
    fn round_trips_python_fixtures() {
        let data: Value = serde_json::from_str(include_str!("../tests/fixtures/codec.json")).unwrap();
        for text in data["messages"].as_array().unwrap() {
            let text = text.as_str().unwrap();
            let message = Message::from_json(&serde_json::from_str(text).unwrap()).unwrap();
            assert_eq!(dumps_string(&message.to_json()), text);
            let mut row: Value = serde_json::from_str(text).unwrap();
            let stored = Message::from_stored_parts(message.role, row["parts"].take()).unwrap();
            assert_eq!(dumps_string(&stored.to_json()), text);
        }
        let messages: Vec<Message> = data["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| Message::from_json(&serde_json::from_str(t.as_str().unwrap()).unwrap()).unwrap())
            .collect();
        let part = messages[1].parts[0].clone();
        let events = [
            Event::WireRequest { method: "POST".into(), url: "u".into(), headers: Map::new(), body: json!({"a": 1}) },
            Event::WireResponse { status: 200, headers: Map::new() },
            Event::WireEvent { name: "n".into(), data: json!([1.5]) },
            Event::TextDelta { text: "t".into() },
            Event::ReasoningDelta { text: "r".into() },
            Event::ToolCallStarted { id: "i".into(), name: "n".into() },
            Event::ToolArgsDelta { id: "i".into(), delta: "d".into() },
            Event::PartDone(part),
            Event::Usage(Usage { input_tokens: 1, cached_input_tokens: 2, output_tokens: 3, reasoning_tokens: 4 }),
            Event::Done { stop: Stop::ToolCalls, response_id: Some("x".into()), detail: None },
        ];
        for (event, want) in events.into_iter().zip(data["events"].as_array().unwrap()) {
            assert_eq!(dumps_string(&event.to_json()), want.as_str().unwrap());
            assert_eq!(dumps_string(&event.into_json()), want.as_str().unwrap());
        }
        assert!(Part::from_json(&json!({"type": "text", "text": "a", "extra": 1})).is_err());
    }
}
