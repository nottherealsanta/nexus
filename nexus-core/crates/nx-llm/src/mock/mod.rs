//! The scripted offline provider and its scenarios (`mock/`).

mod dsl;
mod manager_demo;
mod scenarios;

use std::borrow::Borrow;
use std::fmt::Write;
use std::sync::LazyLock;

use nx_base::json::{PyOptions, py_dumps};
use nx_types::{
    Event, EventStream, Message, Part, Phase, Provider, ProviderError, Reasoning, Request, Role, Stop, Text, ToolCall,
    Usage,
};
use serde_json::{Map, Value, json};

pub use dsl::*;

use crate::http::{Sink, generate};
use crate::util::{head, repr};

/// The start of the runtime's fork marker.
const FORK_PREFIX: &str = "[Nexus fork]";

static CATALOG: LazyLock<Vec<Scenario>> = LazyLock::new(scenarios::all);

/// Every built-in scenario, in Python's catalog order.
pub fn catalog() -> &'static [Scenario] {
    &CATALOG
}

pub(crate) fn summaries() -> impl Iterator<Item = (&'static str, &'static str)> {
    let mut all: Vec<_> = catalog().iter().map(|s| (s.name, s.summary)).collect();
    all.sort_unstable();
    all.into_iter()
}

fn text_of(value: Option<&str>) -> String {
    value.map_or_else(|| "None".into(), nx_base::compat::py_repr)
}

fn raw_of(value: Option<&Value>) -> String {
    value.map_or_else(|| "None".into(), repr)
}

fn flag(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Python's `str()` of a part dataclass.
pub fn part_repr(part: &Part) -> String {
    let q = nx_base::compat::py_repr;
    match part {
        Part::Text(t) => format!(
            "Text(text={}, origin={}, raw={}, collapsed={}, label={})",
            q(&t.text),
            text_of(t.origin.as_deref()),
            raw_of(t.raw.as_ref()),
            flag(t.collapsed),
            text_of(t.label.as_deref())
        ),
        Part::Reasoning(r) => format!(
            "Reasoning(summary={}, origin={}, raw={})",
            q(&r.summary),
            text_of(r.origin.as_deref()),
            raw_of(r.raw.as_ref())
        ),
        Part::ToolCall(c) => format!(
            "ToolCall(id={}, name={}, arguments={}, origin={}, raw={})",
            q(&c.id),
            q(&c.name),
            q(&c.arguments),
            text_of(c.origin.as_deref()),
            raw_of(c.raw.as_ref())
        ),
        Part::ToolResult(r) => {
            let media: Vec<String> = r
                .media
                .iter()
                .map(|m| {
                    format!(
                        "Media(artifact={}, mime={}, name={}, data_url={})",
                        q(&m.artifact),
                        q(&m.mime),
                        q(&m.name),
                        text_of(m.data_url.as_deref())
                    )
                })
                .collect();
            let comma = if media.len() == 1 { "," } else { "" };
            let output = q(&r.output);
            let mut repr = String::with_capacity(output.len() + 128);
            write!(
                repr,
                "ToolResult(call_id={}, output={}, is_error={}, media=({}{comma}), raw={}, diff={})",
                q(&r.call_id),
                output,
                flag(r.is_error),
                media.join(", "),
                raw_of(r.raw.as_ref()),
                text_of(r.diff.as_deref())
            )
            .unwrap();
            repr
        }
        Part::Image(i) => format!(
            "Image(data_url={}, name={}, artifact={}, mime={})",
            text_of(i.data_url.as_deref()),
            q(&i.name),
            text_of(i.artifact.as_deref()),
            text_of(i.mime.as_deref())
        ),
    }
}

/// Chunks of `size` characters.
fn chunks(text: &str, size: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let (chunk, tail) = rest.split_at(head(rest, size).len());
        rest = tail;
        Some(chunk)
    })
}

#[derive(Clone, Debug)]
pub struct MockProvider {
    pub scenario: String,
}

fn wire(name: &str, data: Value) -> Event {
    Event::WireEvent { name: name.into(), data }
}

impl MockProvider {
    pub fn new(scenario: &str) -> Self {
        Self { scenario: scenario.into() }
    }

    fn build_body(&self, request: &Request, history: impl IntoIterator<Item = impl Borrow<Message>>) -> Value {
        let messages = history
            .into_iter()
            .map(|m| {
                let m = m.borrow();
                let mut message = json!({"role": m.role.as_str()});
                message["parts"] = Value::Array(m.parts.iter().map(|part| Value::String(part_repr(part))).collect());
                message
            })
            .collect();
        let mut body = json!({"model": format!("mock/{}", self.scenario), "instructions": request.instructions,
                             "messages": null, "tools": request.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>()});
        body["messages"] = Value::Array(messages);
        body
    }

    async fn run(self, request: Request, sink: Sink) -> Result<(), ProviderError> {
        let Some(scenario) = catalog().iter().find(|s| s.name == self.scenario) else {
            let name = nx_base::compat::py_repr(&self.scenario);
            return Err(ProviderError::new(format!("mock: unknown scenario {name}")));
        };
        let has = |name| scenario.actors.iter().any(|(n, _)| *n == name);
        let mut actor =
            if has("child") && !request.tools.iter().any(|t| t.name == "session") { "child" } else { "main" };
        let assistants = |messages: &[Message]| messages.iter().filter(|m| m.role == Role::Assistant).count();
        let mut index = assistants(&request.messages);
        // A fork keeps its parent's tools and history; its own steps count from its task message.
        let marker = request.messages.iter().position(|m| {
            m.role == Role::User
                && m.parts.iter().any(|p| matches!(p, Part::Text(t) if t.text.starts_with(FORK_PREFIX)))
        });
        if has("fork")
            && let Some(marker) = marker
        {
            actor = "fork";
            index = assistants(&request.messages[marker..]);
        }
        let steps = scenario.actors.iter().find(|(n, _)| *n == actor).map(|(_, s)| s.as_slice()).unwrap_or_default();
        let mut step =
            steps.get(index).cloned().unwrap_or_else(|| say(format!("[mock] {} script finished.", scenario.name)));
        let context = Ctx { scenario: scenario.name, actor, step: index, messages: &request.messages };
        for _ in 0..8 {
            match step {
                Step::Dyn(run) => step = run(&context),
                _ => break,
            }
        }
        if let Step::Fail { message, recover_at_user_turn, then } = step {
            if recover_at_user_turn.is_none_or(|turn| context.user_turns() < turn) {
                return Err(ProviderError {
                    message: message.clone(),
                    status: Some(503),
                    body: Some(message),
                    phase: Phase::Response,
                    ..ProviderError::default()
                });
            }
            step = then.map_or_else(|| Step::Turn(Turn::default()), |s| *s);
        }
        sink.put(Event::WireRequest {
            method: "MOCK".into(),
            url: format!("mock://{}", scenario.name),
            headers: Map::new(),
            body: self.build_body(&request, &request.messages),
        })
        .await;
        let mut headers = Map::new();
        headers.insert("content-type".into(), "text/event-stream".into());
        sink.put(Event::WireResponse { status: 200, headers }).await;
        let turn = match step {
            Step::Hang(text) => {
                for delta in chunks(&text, 12) {
                    sink.put(wire("text.delta", json!({"text": delta}))).await;
                    sink.put(Event::TextDelta { text: delta.into() }).await;
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                std::future::pending::<()>().await;
                return Ok(());
            }
            Step::Turn(turn) => turn,
            Step::Dyn(_) | Step::Fail { .. } => {
                return Err(ProviderError::new("mock: the scripted step did not resolve to a turn"));
            }
        };
        let origin = Some("mock".to_string());
        if !turn.think.is_empty() {
            for delta in chunks(&turn.think, 16) {
                sink.put(wire("reasoning.delta", json!({"text": delta}))).await;
                sink.put(Event::ReasoningDelta { text: delta.into() }).await;
                tokio::task::yield_now().await;
            }
            let part = Reasoning { summary: turn.think.clone(), origin: origin.clone(), raw: None };
            sink.put(Event::PartDone(Part::Reasoning(part))).await;
        }
        if !turn.text.is_empty() {
            for delta in chunks(&turn.text, 12) {
                sink.put(wire("text.delta", json!({"text": delta}))).await;
                sink.put(Event::TextDelta { text: delta.into() }).await;
                tokio::task::yield_now().await;
            }
            let part = Text { text: turn.text.clone(), origin: origin.clone(), ..Text::default() };
            sink.put(Event::PartDone(Part::Text(part))).await;
        }
        for (position, call) in turn.calls.iter().enumerate() {
            let id = format!("mock_{actor}_{index}_{position}");
            let arguments = py_dumps(&call.input, &PyOptions::default().unicode());
            sink.put(wire("tool.started", json!({"id": id, "name": call.name}))).await;
            sink.put(Event::ToolCallStarted { id: id.clone(), name: call.name.clone() }).await;
            sink.put(wire("tool.args", json!({"id": id, "arguments": arguments}))).await;
            sink.put(Event::ToolArgsDelta { id: id.clone(), delta: arguments.clone() }).await;
            sink.put(wire("tool.done", json!({"id": id, "name": call.name, "arguments": arguments}))).await;
            let raw = json!({"type": "mock_call", "id": id, "name": call.name, "arguments": arguments});
            let part = ToolCall { id, name: call.name.clone(), arguments, origin: origin.clone(), raw: Some(raw) };
            sink.put(Event::PartDone(Part::ToolCall(part))).await;
        }
        let (input, output) = turn.usage.unwrap_or_else(|| {
            let history: usize =
                request.messages.iter().flat_map(|m| &m.parts).map(|p| part_repr(p).chars().count()).sum();
            let said = turn.text.chars().count() + turn.think.chars().count();
            ((history / 4).max(1) as i64, (said / 4 + turn.calls.len() * 10).max(1) as i64)
        });
        sink.put(wire("usage", json!({"input_tokens": input, "output_tokens": output}))).await;
        // Python builds `Usage(*used)`, so the second number lands in `cached_input_tokens`.
        sink.put(Event::Usage(Usage { input_tokens: input, cached_input_tokens: output, ..Usage::default() })).await;
        let stop = if turn.calls.is_empty() { Stop::EndTurn } else { Stop::ToolCalls };
        sink.put(wire("done", json!({"stop": stop.as_str()}))).await;
        let response_id = Some(format!("mock-{}-{index}", scenario.name));
        sink.put(Event::Done { stop, response_id, detail: None }).await;
        Ok(())
    }
}

impl Provider for MockProvider {
    fn name(&self) -> &str {
        "mock"
    }

    fn body(&self, request: &Request) -> Result<Value, ProviderError> {
        Ok(self.build_body(request, &request.messages))
    }

    fn body_owned(&self, mut request: Request) -> Result<Value, ProviderError> {
        let history = std::mem::take(&mut request.messages);
        Ok(self.build_body(&request, history))
    }

    fn stream(&self, request: Request) -> EventStream {
        let provider = self.clone();
        generate(|sink| provider.run(request, sink))
    }
}
