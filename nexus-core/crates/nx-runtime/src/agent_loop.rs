//! Provider-independent agent loop. The runtime supplies tools and publication through callbacks.
//!
//! The loop keeps conversation state locally; the caller persists each complete message before
//! publishing it. Provider deltas are live-only, so interruption never persists partial text,
//! reasoning, or tool calls.

use std::sync::Arc;

use futures::StreamExt;
use nx_types::{CancellationToken, Event, Message, Part, Provider, Request, RetryPolicy, Role, ToolCall, ToolResult};
use serde_json::{Map, Value};

pub const MAX_STEPS: usize = 500;
pub const TOOL_BUDGET_STOP: &str = "tool_budget";
pub const HANDOFF_STOP: &str = "handoff";
pub const STEP_BUDGET_NOTICE: &str = "[Nexus notice: step budget] About 80% of this turn's step budget has been used. Finish the current task and verify the result with the remaining steps. If work remains, explain what is done and what still needs attention.";
pub const TOOL_BUDGET_NOTICE: &str = "[Nexus notice: tool budget] About 80% of this turn's tool-call budget has been used (calls inside code cells count). Finish the most important checks, then write your report with what remains unverified.";
pub const STEP_LIMIT_NOTICE: &str = "[Nexus notice: step limit] The maximum number of steps allowed for this turn has been reached. Tools are disabled until the next user message. Respond with text only; do not call any tool. Say that the step limit was reached, summarize what has been done so far, list any remaining tasks, and recommend what to do next.";
pub const STEP_LIMIT_REFUSAL: &str = "tools are disabled: the step limit for this turn was reached; reply with text only";

/// Structured user-context notice. Metadata is client-facing and never sent to the provider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    pub text: String,
    pub metadata: Map<String, Value>,
}

/// An implemented tool call; implementations own approval, execution, and side effects.
#[derive(Clone, Debug)]
pub struct ToolInvocation {
    pub call: ToolCall,
    pub arguments: Option<Map<String, Value>>,
}

/// Tool execution boundary; callbacks keep this loop independent from Core's Runtime.
#[async_trait::async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(&self, call: ToolCall, arguments: Option<Map<String, Value>>) -> ToolResult;
}

/// Every committed message is handed to this callback before it is sent to the event publisher.
#[async_trait::async_trait]
pub trait LoopCallbacks: Send + Sync {
    async fn save_message(&self, message: &Message) -> Result<(), String>;
    async fn publish_message(&self, message: &Message) -> Result<(), String>;
    async fn publish_event(&self, event: LoopEvent) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopEvent {
    Provider(Event),
    StepStart { step: usize },
    ToolStart { call: ToolCall, arguments: Option<Map<String, Value>> },
    ToolEnd { call: ToolCall, result: ToolResult },
    MessageAdded(Message),
    TurnEnd { stop: String, steps: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnOutcome {
    pub stop: String,
    pub steps: usize,
    pub messages: Vec<Message>,
}

#[derive(Clone)]
pub struct AgentLoop {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub instructions: String,
    pub messages: Vec<Message>,
    pub tools: Vec<nx_types::ToolSpec>,
    pub conversation_id: String,
    pub thread_id: Option<String>,
    pub max_steps: usize,
    pub retry_policy: RetryPolicy,
}

impl AgentLoop {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>, instructions: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            instructions: instructions.into(),
            messages: Vec::new(),
            tools: Vec::new(),
            conversation_id: uuid::Uuid::new_v4().simple().to_string(),
            thread_id: None,
            max_steps: MAX_STEPS,
            retry_policy: RetryPolicy::default(),
        }
    }

    pub fn request(&self) -> Request {
        Request {
            model: self.model.clone(),
            instructions: self.instructions.clone(),
            messages: self.messages.clone(),
            tools: self.tools.clone(),
            reasoning_effort: None,
            conversation_id: Some(self.conversation_id.clone()),
            thread_id: self.thread_id.clone(),
            direct: None,
        }
    }

    async fn commit<C: LoopCallbacks>(&mut self, message: Message, callbacks: &C) -> Result<(), String> {
        self.messages.push(message.clone());
        callbacks.save_message(&message).await?;
        callbacks.publish_message(&message).await?;
        callbacks.publish_event(LoopEvent::MessageAdded(message)).await
    }

    /// Run one user turn. Cancellation drops the in-flight provider stream, retaining only
    /// messages already committed by `commit`; unfinished response parts are local variables.
    pub async fn turn<C: LoopCallbacks, X: ToolExecutor>(
        &mut self,
        user: Message,
        executor: &X,
        callbacks: &C,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, String> {
        self.commit(user, callbacks).await?;
        let mut steps = 0;
        for step in 1..=self.max_steps.min(MAX_STEPS) {
            steps = step;
            if cancel.is_cancelled() { break; }
            callbacks.publish_event(LoopEvent::StepStart { step }).await?;
            let request = self.request();
            let mut stream = self.provider.stream(request);
            let mut response_parts = Vec::new();
            let mut calls = Vec::new();
            let mut partial_text = String::new();
            let mut stop = String::from("other");
            loop {
                let next = tokio::select! {
                    _ = cancel.cancelled() => break,
                    item = stream.next() => item,
                };
                let Some(item) = next else { break };
                let event = item.map_err(|error| error.to_string())?;
                if let Event::TextDelta { text } = &event { partial_text.push_str(text); }
                if let Event::PartDone(part) = &event {
                    if let nx_types::Part::ToolCall(call) = part { calls.push(call.clone()); }
                    response_parts.push(part.clone());
                }
                if let Event::Done { stop: reason, .. } = &event { stop = format!("{reason:?}").to_lowercase(); }
                callbacks.publish_event(LoopEvent::Provider(event)).await?;
            }
            if cancel.is_cancelled() {
                // Keep only user-visible text from an unfinished response; reasoning and tool calls are not replayable.
                let text = partial_text.trim_end().to_owned();
                if !text.is_empty() {
                    self.commit(Message {
                        role: Role::Assistant,
                        parts: vec![Part::Text(nx_types::Text { text, ..Default::default() })],
                    }, callbacks).await?;
                }
                break;
            }
            let assistant = Message { role: Role::Assistant, parts: response_parts };
            self.commit(assistant, callbacks).await?;
            if calls.is_empty() {
                let outcome = TurnOutcome { stop, steps, messages: self.messages.clone() };
                callbacks.publish_event(LoopEvent::TurnEnd { stop: outcome.stop.clone(), steps }).await?;
                return Ok(outcome);
            }
            let mut results = Vec::with_capacity(calls.len());
            for call in calls {
                let args = parse_arguments(&call.arguments);
                callbacks.publish_event(LoopEvent::ToolStart { call: call.clone(), arguments: args.clone() }).await?;
                let result = if step == self.max_steps.min(MAX_STEPS) {
                    ToolResult { call_id: call.id.clone(), output: STEP_LIMIT_REFUSAL.into(), is_error: true, ..ToolResult::default() }
                } else {
                    tokio::select! {
                        _ = cancel.cancelled() => ToolResult {
                            call_id: call.id.clone(),
                            output: "interrupted by the user before this tool result was available".into(),
                            is_error: true,
                            ..ToolResult::default()
                        },
                        result = executor.execute(call.clone(), args) => result,
                    }
                };
                callbacks.publish_event(LoopEvent::ToolEnd { call, result: result.clone() }).await?;
                results.push(result);
            }
            // Commit a result for every assistant tool call, including calls whose executor was interrupted.
            let tool_message = Message { role: Role::Tool, parts: results.into_iter().map(Part::ToolResult).collect() };
            if !tool_message.parts.is_empty() { self.commit(tool_message, callbacks).await?; }
            if cancel.is_cancelled() { break; }
        }
        let stop = if cancel.is_cancelled() { "cancelled" } else { "max_steps" }.to_string();
        callbacks.publish_event(LoopEvent::TurnEnd { stop: stop.clone(), steps }).await?;
        Ok(TurnOutcome { stop, steps, messages: self.messages.clone() })
    }
}

fn parse_arguments(input: &str) -> Option<Map<String, Value>> {
    serde_json::from_str::<Value>(if input.is_empty() { "{}" } else { input })
        .ok()?.as_object().cloned()
}

/// Test-only deterministic stream provider: scripted results are consumed in order, without sleeps.
#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use std::sync::Mutex;

    struct ScriptedProvider(Mutex<Vec<Vec<Result<Event, nx_types::ProviderError>>>>);
    impl Provider for ScriptedProvider {
        fn name(&self) -> &str { "scripted" }
        fn body(&self, _: &Request) -> Result<Value, nx_types::ProviderError> { Ok(Value::Null) }
        fn stream(&self, _: Request) -> nx_types::EventStream {
            let events = self.0.lock().unwrap().pop().unwrap_or_default();
            Box::pin(stream::iter(events))
        }
    }

    #[test]
    fn invalid_arguments_are_not_treated_as_an_object() {
        assert!(parse_arguments("not-json").is_none());
        assert_eq!(parse_arguments("{}"), Some(Map::new()));
    }
}
