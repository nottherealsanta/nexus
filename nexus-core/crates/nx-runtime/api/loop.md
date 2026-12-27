# Runtime loop API (lane-b)

Public Rust surface proposed for `nx-runtime` consumers. Callback boundaries keep the loop independent of `Runtime`, `nx-manager`, and `nx-services`.

```rust
pub const MAX_STEPS: usize;
pub const TOOL_BUDGET_STOP: &str;
pub const HANDOFF_STOP: &str;

pub struct Notice { pub text: String, pub metadata: serde_json::Value }
pub struct MessageAdded { pub message: nx_types::Message,
    pub input_ids: Vec<String>, pub notices: Vec<serde_json::Value> }
pub enum LoopEvent { Provider(nx_types::Event), StepStart { step: usize },
    ToolStart { call: nx_types::ToolCall, args: Option<serde_json::Value> },
    ToolEnd { call: nx_types::ToolCall, result: nx_types::ToolResult },
    MessageAdded(MessageAdded), TurnEnd { stop: String, steps: usize } }
pub enum TurnInput { Text(String), Message(nx_types::Message), NoUserMessage }

pub trait ToolExecutor: Send + Sync {
    async fn execute(&self, call: &nx_types::ToolCall,
        args: Option<serde_json::Value>, cancel: tokio_util::sync::CancellationToken)
        -> nx_types::ToolResult;
}
pub struct Agent { /* provider, workspace, frozen request prefix, context, callbacks */ }
impl Agent {
    pub fn new(provider: std::sync::Arc<dyn nx_types::Provider>, model: String,
        instructions: String, tools: Vec<nx_types::ToolSpec>, executor: std::sync::Arc<dyn ToolExecutor>) -> Self;
    pub fn request(&self) -> nx_types::Request;
    pub fn messages(&self) -> &[nx_types::Message];
    pub async fn turn(&mut self, input: TurnInput,
        cancel: tokio_util::sync::CancellationToken)
        -> Result<impl futures::Stream<Item = LoopEvent>, AgentError>;
}

pub fn merge_steering(messages: Vec<nx_types::Message>) -> nx_types::Message;
```

Supporting modules expose `continuation::{ContextInvalid, Reconciliation, predecessor, unresolved_calls, reconcile}`, `handoff_tail::{Tail, select_tail}`, and the runtime/server performance counters in `perf`.

The loop contract: save/append messages before emitting `MessageAdded`; emit provider deltas only as live events; freeze each request across retries; cancellation retains completed text and drops incomplete reasoning/tool calls.