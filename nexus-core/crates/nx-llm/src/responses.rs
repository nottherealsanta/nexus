//! OpenAI Responses dialect, shared by Codex and grok (`llmhub/responses.py`).
//!
//! One request builder and one stream parser; what differs per host is data in `ResponsesQuirks`. Requests
//! are always `store: false` and streamed, so the whole history is resent each time.
//!
//! Replay rule: an item this same provider produced is sent back verbatim (`raw`) when the host is known to
//! accept that (`replay_raw`); otherwise it is rebuilt from the normalized fields. Reasoning is sent back
//! only as a raw item that carries `encrypted_content`. Without it the server has nothing to resume from,
//! so the item is dropped.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::sync::Arc;

use nx_types::{
    Event, EventStream, Message, Part, Phase, Provider, ProviderError, Reasoning, Request, Role, Stop, Text, ToolCall,
    Usage, has_images,
};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use crate::auth::HeaderSource;
use crate::http::*;
use crate::image_prep::wire_url;
use crate::util::*;

/// RFC 4122 OID namespace; omp derives the base-instructions item id with it.
const OID_NAMESPACE: [u8; 16] =
    [0x6b, 0xa7, 0xb8, 0x12, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8];
const BASE_INSTRUCTIONS_KIND: &str = "model.base_instructions";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ResponsesQuirks {
    /// Ask for `reasoning.encrypted_content` and replay it.
    pub encrypted_reasoning: bool,
    /// Send this provider's own output items back verbatim.
    pub replay_raw: bool,
    /// Send the conversation id as `prompt_cache_key`.
    pub prompt_cache_key: bool,
    /// Header that carries the conversation id.
    pub session_header: Option<&'static str>,
    /// Send `thread-id` and `x-client-request-id` for the session.
    pub thread_headers: bool,
    /// Copilot: `x-initiator: user|agent` per request.
    pub initiator_header: bool,
    /// Copilot: `copilot-vision-request: true` when the request carries an image.
    pub vision_header: bool,
    /// Codex: send base instructions as the first developer input item, not `instructions`.
    pub instructions_in_input: bool,
}

/// Translate the conversation into a Responses `input` item list, in order.
pub fn input_items(
    messages: impl IntoIterator<Item = impl Borrow<Message>>,
    origin: &str,
    quirks: &ResponsesQuirks,
) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::new();
    for message in messages {
        let message = message.borrow();
        let start = items.len();
        for part in &message.parts {
            let own =
                |from: &Option<String>, raw: &Option<Value>| raw.clone().filter(|_| from.as_deref() == Some(origin));
            match part {
                Part::Text(t) => match own(&t.origin, &t.raw).filter(|_| quirks.replay_raw) {
                    Some(raw) => items.push(raw),
                    None if message.role == Role::Assistant => items.push(json!({"type": "message",
                        "role": "assistant", "content": [{"type": "output_text", "text": t.text}]})),
                    None => items.push(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": t.text}]})),
                },
                Part::Image(image) => {
                    let content = json!({"type": "input_image", "image_url": wire_url(image.data_url.as_deref())});
                    let previous = items
                        .get_mut(start..)
                        .and_then(<[Value]>::last_mut)
                        .filter(|item| item.get("role").and_then(Value::as_str) == Some("user"))
                        .and_then(|item| item.get_mut("content"))
                        .and_then(Value::as_array_mut);
                    match previous {
                        Some(list) => list.push(content),
                        None => items.push(json!({"type": "message", "role": "user", "content": [content]})),
                    }
                }
                Part::Reasoning(r) => {
                    if quirks.encrypted_reasoning
                        && let Some(raw) = own(&r.origin, &r.raw)
                        && raw.get("encrypted_content").is_some_and(truthy)
                    {
                        items.push(raw);
                    }
                }
                Part::ToolCall(c) => match own(&c.origin, &c.raw).filter(|_| quirks.replay_raw) {
                    Some(raw) => items.push(raw),
                    None => items.push(json!({"type": "function_call", "call_id": c.id, "name": c.name,
                        "arguments": c.arguments})),
                },
                Part::ToolResult(result) => {
                    // Text-only results stay a plain string; with images `output` is an ordered content array.
                    let output = if result.images().next().is_some() {
                        let mut list = vec![json!({"type": "input_text", "text": result.output})];
                        list.extend(
                            result
                                .images()
                                .map(|m| json!({"type": "input_image", "image_url": wire_url(m.data_url.as_deref())})),
                        );
                        Value::Array(list)
                    } else {
                        Value::from(result.output.as_str())
                    };
                    let mut item = json!({"type": "function_call_output", "call_id": result.call_id});
                    item["output"] = output;
                    items.push(item);
                }
            }
        }
    }
    items
}

fn uuid5(namespace: &[u8; 16], name: &str) -> [u8; 16] {
    let digest = Sha1::new().chain_update(namespace).chain_update(name).finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out[6] = out[6] & 0x0f | 0x50;
    out[8] = out[8] & 0x3f | 0x80;
    out
}

fn uuid_text(id: &[u8; 16]) -> String {
    let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// The leading developer message omp and Codex CLI send for base instructions.
pub fn instructions_item(instructions: &str, prompt_cache_key: &str) -> Value {
    let mut item = Map::new();
    if !prompt_cache_key.is_empty() {
        let namespace = uuid5(&OID_NAMESPACE, prompt_cache_key);
        item.insert("id".into(), format!("msg_{}", uuid_text(&uuid5(&namespace, instructions))).into());
    }
    item.insert("type".into(), "message".into());
    item.insert("role".into(), "developer".into());
    item.insert("content".into(), json!([{"type": "input_text", "text": instructions}]));
    item.insert(
        "internal_chat_message_metadata_passthrough".into(),
        json!({"content_item_kinds": [BASE_INSTRUCTIONS_KIND]}),
    );
    item.into()
}

fn cache_id(request: &Request) -> Option<&str> {
    request.conversation_id.as_deref().filter(|c| !c.is_empty()).map(|c| head(c, CACHE_KEY_MAX))
}

pub fn build_body(request: &Request, origin: &str, quirks: &ResponsesQuirks) -> Value {
    body_with_items(request, input_items(&request.messages, origin, quirks), quirks)
}

fn body_with_items(request: &Request, mut items: Vec<Value>, quirks: &ResponsesQuirks) -> Value {
    let cache_key = cache_id(request).filter(|_| quirks.prompt_cache_key);
    let mut body = Map::new();
    body.insert("model".into(), request.model.as_str().into());
    if quirks.instructions_in_input {
        if !request.instructions.is_empty() {
            items.insert(0, instructions_item(&request.instructions, cache_key.unwrap_or("")));
        }
    } else {
        body.insert("instructions".into(), request.instructions.as_str().into());
    }
    body.insert("input".into(), items.into());
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|t| {
            json!({"type": "function", "name": t.name, "description": t.description,
                   "parameters": t.parameters, "strict": false})
        })
        .collect();
    body.insert("tools".into(), tools.into());
    body.insert("tool_choice".into(), "auto".into());
    body.insert("parallel_tool_calls".into(), false.into());
    let mut reasoning = json!({"summary": "auto"});
    if let Some(effort) = request.reasoning_effort.as_deref().filter(|e| !e.is_empty()) {
        reasoning["effort"] = effort.into();
    }
    body.insert("reasoning".into(), reasoning);
    body.insert("store".into(), false.into());
    body.insert("stream".into(), true.into());
    if quirks.encrypted_reasoning {
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }
    if let Some(key) = cache_key {
        body.insert("prompt_cache_key".into(), key.into());
    }
    body.into()
}

#[derive(Default)]
pub struct State {
    /// Output item id -> call_id.
    call_ids: HashMap<String, String>,
    summary_parts: usize,
    saw_tool_call: bool,
}

fn join_text(content: Option<&Value>, kind: &str) -> String {
    let parts = content.and_then(Value::as_array).into_iter().flatten();
    parts
        .filter(|c| c.get("type").and_then(Value::as_str) == Some(kind))
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect()
}

fn usage(response: &Value) -> Option<Usage> {
    let usage = response.get("usage").filter(|u| u.is_object())?;
    Some(Usage {
        input_tokens: int_or_zero(usage.get("input_tokens")),
        cached_input_tokens: int_or_zero(obj(usage, "input_tokens_details").get("cached_tokens")),
        output_tokens: int_or_zero(usage.get("output_tokens")),
        reasoning_tokens: int_or_zero(obj(usage, "output_tokens_details").get("reasoning_tokens")),
    })
}

/// Normalize one Responses stream event (the wire event is emitted separately).
pub fn events_for(name: &str, data: &Value, state: &mut State, origin: &str) -> Result<Vec<Event>, ProviderError> {
    if !data.is_object() {
        return Ok(Vec::new());
    }
    let kind = some(data, "type").map(py_str).unwrap_or_else(|| name.to_string());
    let delta = || str_or_empty(data, "delta");
    Ok(match kind.as_str() {
        "error" | "response.failed" => {
            let error = some(data, "error").or_else(|| some(obj(data, "response"), "error")).unwrap_or(&Value::Null);
            let code = some(error, "code").or_else(|| some(error, "type")).map(py_str).unwrap_or(kind.clone());
            let message = str_or_empty(error, "message");
            let text = format!("{origin}: stream error {code}: {}", head(&message, ERROR_BODY_CHARS));
            let status = error.get("status").and_then(Value::as_u64).and_then(|status| u16::try_from(status).ok());
            if crate::retry::classify_stream_error(error) == crate::retry::StreamErrorClass::Client {
                let text = match crate::retry::safe_stream_error_type(error) {
                    Some(kind) if !text.contains(kind) => format!("{text} ({kind})"),
                    _ => text,
                };
                return Err(crate::retry::client_stream_error(text));
            }
            return Err(crate::retry::stream_error(text, status));
        }
        "response.output_item.added" => {
            let item = obj(data, "item");
            match item.get("type").and_then(Value::as_str) {
                Some("function_call") => {
                    let call_id = some(item, "call_id").or_else(|| some(item, "id")).map(py_str).unwrap_or_default();
                    let item_id = some(item, "id").map(py_str).unwrap_or_else(|| call_id.clone());
                    state.call_ids.insert(item_id, call_id.clone());
                    state.saw_tool_call = true;
                    vec![Event::ToolCallStarted { id: call_id, name: str_or_empty(item, "name") }]
                }
                Some("reasoning") => {
                    state.summary_parts = 0;
                    Vec::new()
                }
                _ => Vec::new(),
            }
        }
        "response.reasoning_summary_part.added" => {
            state.summary_parts += 1;
            if state.summary_parts > 1 { vec![Event::ReasoningDelta { text: "\n\n".into() }] } else { Vec::new() }
        }
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            vec![Event::ReasoningDelta { text: delta() }]
        }
        "response.output_text.delta" => vec![Event::TextDelta { text: delta() }],
        "response.function_call_arguments.delta" => {
            let item_id = str_or_empty(data, "item_id");
            let id = state.call_ids.get(&item_id).cloned().unwrap_or(item_id);
            vec![Event::ToolArgsDelta { id, delta: delta() }]
        }
        "response.output_item.done" => {
            let item = some(data, "item").cloned().unwrap_or_else(|| json!({}));
            let origin = Some(origin.to_string());
            let part = match item.get("type").and_then(Value::as_str) {
                Some("message") => Part::Text(Text {
                    text: join_text(item.get("content"), "output_text"),
                    origin,
                    raw: Some(item),
                    ..Text::default()
                }),
                Some("reasoning") => {
                    let texts = some(&item, "summary").or_else(|| some(&item, "content"));
                    let summary = texts
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter(|s| s.is_object())
                        .map(|s| s.get("text").and_then(Value::as_str).unwrap_or(""))
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    Part::Reasoning(Reasoning { summary, origin, raw: Some(item) })
                }
                Some("function_call") => Part::ToolCall(ToolCall {
                    id: str_or_empty(&item, "call_id"),
                    name: str_or_empty(&item, "name"),
                    arguments: str_or_empty(&item, "arguments"),
                    origin,
                    raw: Some(item),
                }),
                _ => return Ok(Vec::new()),
            };
            vec![Event::PartDone(part)]
        }
        "response.completed" | "response.incomplete" => {
            let response = obj(data, "response");
            let response_id = response.get("id").and_then(Value::as_str).map(str::to_owned);
            let mut out: Vec<Event> = usage(response).map(Event::Usage).into_iter().collect();
            out.push(if kind == "response.incomplete" {
                let reason = str_or_empty(obj(response, "incomplete_details"), "reason");
                let stop = if reason == "max_output_tokens" { Stop::MaxTokens } else { Stop::Other };
                Event::Done { stop, response_id, detail: Some(reason).filter(|r| !r.is_empty()) }
            } else {
                let stop = if state.saw_tool_call { Stop::ToolCalls } else { Stop::EndTurn };
                Event::Done { stop, response_id, detail: None }
            });
            out
        }
        _ => Vec::new(),
    })
}

#[derive(Clone)]
pub struct ResponsesProvider {
    name: String,
    base_url: String,
    auth: Arc<dyn HeaderSource>,
    quirks: ResponsesQuirks,
}

impl ResponsesProvider {
    pub fn new(name: &str, base_url: &str, auth: Arc<dyn HeaderSource>, quirks: ResponsesQuirks) -> Self {
        Self { name: name.into(), base_url: base_url.trim_end_matches('/').into(), auth, quirks }
    }

    async fn run(self, request: Request, sink: Sink) -> Result<(), ProviderError> {
        let name = self.name.clone();
        let url = format!("{}/responses", self.base_url);
        let quirks = self.quirks;
        let mut headers: Headers =
            vec![("content-type".into(), "application/json".into()), ("accept".into(), "text/event-stream".into())];
        if let (Some(header), Some(id)) = (quirks.session_header, cache_id(&request)) {
            set_header(&mut headers, header, id);
        }
        if quirks.thread_headers && cache_id(&request).is_some() {
            let thread = request.thread_id.as_deref().filter(|t| !t.is_empty()).or(cache_id(&request));
            let thread = head(thread.unwrap_or_default(), CACHE_KEY_MAX);
            set_header(&mut headers, "thread-id", thread);
            set_header(&mut headers, "x-client-request-id", thread);
        }
        if quirks.initiator_header {
            let user = request.messages.last().is_none_or(|m| m.role == Role::User);
            set_header(&mut headers, "x-initiator", if user { "user" } else { "agent" });
        }
        if quirks.vision_header && has_images(&request.messages) {
            set_header(&mut headers, "copilot-vision-request", "true");
        }
        let provider = self.clone();
        let body = blocking(move || provider.body_owned(request)).await?;
        for (key, value) in self.auth.headers().await? {
            set_header(&mut headers, &key, value);
        }
        let payload = nx_base::json::py_dumps(&body, &nx_base::json::PyOptions::compact().unicode());
        sink.put(Event::WireRequest { method: "POST".into(), url: url.clone(), headers: redacted(&headers), body })
            .await;

        let network = |e: &reqwest::Error| network_error(&name, e, Phase::Transport);
        let mut post = stream_client()?.post(&url);
        for (key, value) in &headers {
            post = post.header(key, value);
        }
        let response = post.body(payload).send().await.map_err(|e| network(&e))?;
        let status = response.status().as_u16();
        sink.put(Event::WireResponse { status, headers: response_headers(&response) }).await;
        if status >= 400 {
            return Err(status_error(&name, response).await?);
        }
        let mut state = State::default();
        let mut finished = false;
        let mut events = SseBody::new(response);
        loop {
            let (event, text) = match events.next().await {
                Ok(Some(next)) => next,
                Ok(None) => break,
                Err(SseError::Network(e)) => return Err(network(&e)),
                Err(SseError::TooLarge(m)) => return Err(ProviderError::new(m)),
            };
            let data = crate::util::py_loads(&text).unwrap_or(Value::String(text));
            sink.put(Event::WireEvent { name: event.clone(), data: data.clone() }).await;
            for event in events_for(&event, &data, &mut state, &name)? {
                finished |= matches!(event, Event::Done { .. });
                sink.put(event).await;
            }
        }
        if !finished {
            return Err(crate::retry::incomplete_stream(format!("{name}: stream ended before response.completed")));
        }
        Ok(())
    }
}

impl Provider for ResponsesProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn body(&self, request: &Request) -> Result<Value, ProviderError> {
        Ok(build_body(request, &self.name, &self.quirks))
    }

    fn body_owned(&self, mut request: Request) -> Result<Value, ProviderError> {
        let history = std::mem::take(&mut request.messages);
        Ok(body_with_items(&request, input_items(history, &self.name, &self.quirks), &self.quirks))
    }

    fn stream(&self, request: Request) -> EventStream {
        let provider = self.clone();
        generate(|sink| provider.run(request, sink))
    }
}
