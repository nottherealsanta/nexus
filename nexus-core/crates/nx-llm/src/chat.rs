//! OpenAI Chat Completions dialect, shared by Copilot and OpenCode Go (`llmhub/chat.py`).
//!
//! A streamed `/chat/completions` request. Deltas are accumulated per choice 0: `content`, a reasoning field
//! (`reasoning_content`, `reasoning` or `reasoning_text`, whichever the host sends), and `tool_calls` by
//! index. The parts are emitted when the stream ends (`[DONE]`), because usage often arrives in a chunk
//! after `finish_reason`.
//!
//! Replay rule: reasoning from this same provider goes back on the assistant message under the field it
//! arrived in (some hosts, such as Kimi- and DeepSeek-style thinking models, require it next to tool
//! calls). Reasoning from another provider is dropped.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::sync::Arc;

use nx_types::{
    Event, EventStream, Message, Part, Phase, Provider, ProviderError, Reasoning, Request, Role, Stop, Text, ToolCall,
    Usage, has_images,
};
use serde_json::{Map, Value, json};

use crate::anthropic_schema::flatten_root_combinators;
use crate::auth::HeaderSource;
use crate::http::*;
use crate::image_prep::wire_url;
use crate::util::*;

const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChatQuirks {
    /// Header that carries the conversation id.
    pub session_header: Option<&'static str>,
    /// Copilot: `x-initiator: user|agent` per request.
    pub initiator_header: bool,
    /// Copilot: `copilot-vision-request: true` when the request carries an image.
    pub vision_header: bool,
}

fn chat_messages(
    instructions: &str,
    history: impl IntoIterator<Item = impl Borrow<Message>>,
    origin: &str,
) -> Vec<Value> {
    let mut wire = Vec::new();
    if !instructions.is_empty() {
        wire.push(json!({"role": "system", "content": instructions}));
    }
    for message in history {
        let message = message.borrow();
        if message.role == Role::Tool {
            let results: Vec<_> = message
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolResult(r) => Some(r),
                    _ => None,
                })
                .collect();
            wire.extend(
                results.iter().map(|r| json!({"role": "tool", "tool_call_id": r.call_id, "content": r.output})),
            );
            // A tool message holds text only, so images follow the whole group as one user message that says
            // where they came from.
            let mut content = Vec::new();
            for result in &results {
                for media in result.images() {
                    let name = if media.name.is_empty() { String::new() } else { format!(": {}", media.name) };
                    content.push(json!({"type": "text",
                        "text": format!("[Image returned by tool call {}{name}]", result.call_id)}));
                    content.push(json!({"type": "image_url",
                        "image_url": {"url": wire_url(media.data_url.as_deref())}}));
                }
            }
            if !content.is_empty() {
                let mut entry = json!({"role": "user"});
                entry["content"] = Value::Array(content);
                wire.push(entry);
            }
            continue;
        }
        let text: String = message
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        if message.role == Role::User {
            let content: Value = if message.parts.iter().any(|p| matches!(p, Part::Image(_))) {
                message
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text(t) => Some(json!({"type": "text", "text": t.text})),
                        Part::Image(i) => Some(json!({"type": "image_url",
                            "image_url": {"url": wire_url(i.data_url.as_deref())}})),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .into()
            } else {
                text.into()
            };
            let mut entry = json!({"role": "user"});
            entry["content"] = content;
            wire.push(entry);
            continue;
        }
        let mut entry = Map::new();
        entry.insert("role".into(), "assistant".into());
        entry.insert("content".into(), if text.is_empty() { Value::Null } else { text.into() });
        let calls: Vec<Value> = message
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall(c) => Some(json!({"id": c.id, "type": "function", "function": {"name": c.name,
                    "arguments": if c.arguments.is_empty() { "{}" } else { c.arguments.as_str() }}})),
                _ => None,
            })
            .collect();
        if !calls.is_empty() {
            entry.insert("tool_calls".into(), calls.into());
        }
        for part in &message.parts {
            if let Part::Reasoning(r) = part
                && r.origin.as_deref() == Some(origin)
                && let Some(field) = r.raw.as_ref().and_then(|raw| raw.get("field")).and_then(Value::as_str)
                && REASONING_FIELDS.contains(&field)
            {
                entry.insert(field.into(), r.summary.as_str().into());
            }
        }
        wire.push(entry.into());
    }
    wire
}

pub fn build_body(request: &Request, origin: &str) -> Value {
    body_with_messages(request, chat_messages(&request.instructions, &request.messages, origin))
}

fn body_with_messages(request: &Request, messages: Vec<Value>) -> Value {
    let mut body = json!({"model": request.model, "messages": null, "stream": true,
                          "stream_options": {"include_usage": true}});
    body["messages"] = Value::Array(messages);
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {"name": t.name, "description": t.description,
                       "parameters": flatten_root_combinators(&t.parameters)}})
            })
            .collect();
        body["tools"] = tools.into();
        body["tool_choice"] = "auto".into();
        body["parallel_tool_calls"] = false.into();
    }
    if let Some(effort) = request.reasoning_effort.as_deref().filter(|e| !e.is_empty()) {
        body["reasoning_effort"] = effort.into();
    }
    body
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct State {
    text: String,
    reasoning: String,
    reasoning_field: Option<&'static str>,
    calls: BTreeMap<i64, Call>,
    finish: Option<String>,
    usage: Option<Usage>,
    response_id: Option<String>,
}

pub fn events_for_chunk(chunk: &Value, state: &mut State, origin: &str) -> Result<Vec<Event>, ProviderError> {
    if !chunk.is_object() {
        return Ok(Vec::new());
    }
    if let Some(error) = chunk.get("error").filter(|e| e.is_object()) {
        let code = some(error, "code").or_else(|| some(error, "type")).map(py_str).unwrap_or_default();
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
    if state.response_id.is_none() {
        state.response_id = some(chunk, "id").map(py_str);
    }
    if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
        state.usage = Some(Usage {
            input_tokens: int_or_zero(usage.get("prompt_tokens")),
            cached_input_tokens: int_or_zero(obj(usage, "prompt_tokens_details").get("cached_tokens")),
            output_tokens: int_or_zero(usage.get("completion_tokens")),
            reasoning_tokens: int_or_zero(obj(usage, "completion_tokens_details").get("reasoning_tokens")),
        });
    }
    let mut out = Vec::new();
    for choice in chunk.get("choices").and_then(Value::as_array).into_iter().flatten() {
        if !choice.is_object() || choice.get("index").is_some_and(|i| i.as_f64() != Some(0.0)) {
            continue;
        }
        let delta = obj(choice, "delta");
        let nonempty = |key: &str| delta.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
        if let Some((field, value)) = REASONING_FIELDS.iter().find_map(|f| Some((*f, nonempty(f)?))) {
            state.reasoning_field.get_or_insert(field);
            state.reasoning.push_str(value);
            out.push(Event::ReasoningDelta { text: value.into() });
        }
        if let Some(content) = nonempty("content") {
            state.text.push_str(content);
            out.push(Event::TextDelta { text: content.into() });
        }
        for raw in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let index = int_or_zero(raw.get("index"));
            let function = obj(raw, "function");
            let call = state.calls.entry(index).or_insert_with(|| {
                let id = some(raw, "id").map(py_str).unwrap_or_else(|| format!("call_{index}"));
                let name = str_or_empty(function, "name");
                out.push(Event::ToolCallStarted { id: id.clone(), name: name.clone() });
                Call { id, name, arguments: String::new() }
            });
            if call.name.is_empty() {
                call.name = str_or_empty(function, "name");
            }
            if let Some(arguments) = function.get("arguments").and_then(Value::as_str).filter(|a| !a.is_empty()) {
                call.arguments.push_str(arguments);
                out.push(Event::ToolArgsDelta { id: call.id.clone(), delta: arguments.into() });
            }
        }
        if let Some(finish) = some(choice, "finish_reason") {
            state.finish = Some(py_str(finish));
        }
    }
    Ok(out)
}

pub fn finish(state: State, origin: &str) -> Vec<Event> {
    let mut out = Vec::new();
    let origin = Some(origin.to_string());
    if !state.reasoning.is_empty() {
        out.push(Event::PartDone(Part::Reasoning(Reasoning {
            summary: state.reasoning,
            origin: origin.clone(),
            raw: Some(json!({"field": state.reasoning_field})),
        })));
    }
    if !state.text.is_empty() {
        out.push(Event::PartDone(Part::Text(Text { text: state.text, origin: origin.clone(), ..Text::default() })));
    }
    let called = !state.calls.is_empty();
    for call in state.calls.into_values() {
        out.push(Event::PartDone(Part::ToolCall(ToolCall {
            id: call.id,
            name: call.name,
            arguments: call.arguments,
            origin: origin.clone(),
            raw: None,
        })));
    }
    out.extend(state.usage.map(Event::Usage));
    let stop = if called {
        Stop::ToolCalls
    } else {
        match state.finish.as_deref().unwrap_or("stop") {
            "stop" => Stop::EndTurn,
            "length" => Stop::MaxTokens,
            _ => Stop::Other,
        }
    };
    let detail = state.finish.filter(|_| stop == Stop::Other);
    out.push(Event::Done { stop, response_id: state.response_id, detail });
    out
}

#[derive(Clone)]
pub struct ChatProvider {
    name: String,
    base_url: String,
    auth: Arc<dyn HeaderSource>,
    quirks: ChatQuirks,
}

impl ChatProvider {
    pub fn new(name: &str, base_url: &str, auth: Arc<dyn HeaderSource>, quirks: ChatQuirks) -> Self {
        Self { name: name.into(), base_url: base_url.trim_end_matches('/').into(), auth, quirks }
    }

    async fn run(self, request: Request, sink: Sink) -> Result<(), ProviderError> {
        let name = self.name.clone();
        let url = format!("{}/chat/completions", self.base_url);
        let mut headers: Headers =
            vec![("content-type".into(), "application/json".into()), ("accept".into(), "text/event-stream".into())];
        let id = request.conversation_id.as_deref().filter(|c| !c.is_empty());
        if let (Some(header), Some(id)) = (self.quirks.session_header, id) {
            set_header(&mut headers, header, head(id, CACHE_KEY_MAX));
        }
        if self.quirks.initiator_header {
            let user = request.messages.last().is_none_or(|m| m.role == Role::User);
            set_header(&mut headers, "x-initiator", if user { "user" } else { "agent" });
        }
        if self.quirks.vision_header && has_images(&request.messages) {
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
        let mut ended = false; // `[DONE]` seen
        let mut events = SseBody::new(response);
        loop {
            let (event, text) = match events.next().await {
                Ok(Some(next)) => next,
                Ok(None) => break,
                Err(SseError::Network(e)) => return Err(network(&e)),
                Err(SseError::TooLarge(m)) => return Err(ProviderError::new(m)),
            };
            if nx_base::compat::py_strip(&text) == "[DONE]" {
                sink.put(Event::WireEvent { name: event, data: "[DONE]".into() }).await;
                ended = true;
                break;
            }
            let data = crate::util::py_loads(&text).unwrap_or(Value::String(text));
            sink.put(Event::WireEvent { name: event, data: data.clone() }).await;
            for event in events_for_chunk(&data, &mut state, &name)? {
                sink.put(event).await;
            }
        }
        if !ended && state.finish.is_none() {
            return Err(crate::retry::incomplete_stream(format!(
                "{name}: stream ended before a finish_reason or [DONE]; the reply may be cut off"
            )));
        }
        for event in finish(state, &name) {
            sink.put(event).await;
        }
        Ok(())
    }
}

impl Provider for ChatProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn body(&self, request: &Request) -> Result<Value, ProviderError> {
        Ok(build_body(request, &self.name))
    }

    fn body_owned(&self, mut request: Request) -> Result<Value, ProviderError> {
        let history = std::mem::take(&mut request.messages);
        Ok(body_with_messages(&request, chat_messages(&request.instructions, history, &self.name)))
    }

    fn stream(&self, request: Request) -> EventStream {
        let provider = self.clone();
        generate(|sink| provider.run(request, sink))
    }
}
