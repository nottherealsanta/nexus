//! The agent loop (`loop.py`): model → tool calls → results → model, until the model stops calling tools.
//!
//! The loop owns no storage. It starts from `messages` (earlier history) and emits `MessageAdded` each time
//! it appends a message, so the host can save it before publishing it. It also emits every provider event
//! unchanged plus its own events, so a client sees the wire traffic, the deltas and each tool run in order.
//!
//! Cancellation reaches the provider stream, approvals, tools, hooks and retry waits, and `turn` then returns
//! `LoopError::Cancelled` without committing anything more. `Host::emit` is never interrupted: saving what
//! happened is the caller's bookkeeping.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use indexmap::IndexMap;
use nx_config::hooks::{HookOutcome, HookRunner};
use nx_llm::retry::{Retry, broken_after_output, incomplete_stream, is_network};
use nx_types::{
    CancellationToken, Event, Message, Part, Provider, ProviderError, Request, RetryPolicy, Role, SaveMedia, Stop,
    Text, Tool, ToolCall, ToolContext, ToolError, ToolOutput, ToolResult,
};
use serde_json::{Map, Value};
use tokio::time::Instant;

pub const MAX_STEPS: usize = 500;
pub const TOOL_BUDGET_STOP: &str = "tool_budget";
pub const HANDOFF_STOP: &str = "handoff";
/// Child launches: siblings in one message start together.
const CONCURRENT_TOOLS: [&str; 2] = ["session", "fork"];

pub const STEP_BUDGET_NOTICE: &str = "[Nexus notice: step budget] About 80% of this turn's step budget has been used. Finish the current task and verify the result with the remaining steps. If work remains, explain what is done and what still needs attention.";
pub const TOOL_BUDGET_NOTICE: &str = "[Nexus notice: tool budget] About 80% of this turn's tool-call budget has been used (calls inside code cells count). Finish the most important checks, then write your report with what remains unverified.";
pub const STEP_LIMIT_NOTICE: &str = "[Nexus notice: step limit] The maximum number of steps allowed for this turn has been reached. Tools are disabled until the next user message. Respond with text only; do not call any tool. Say that the step limit was reached, summarize what has been done so far, list any remaining tasks, and recommend what to do next.";
pub const STEP_LIMIT_REFUSAL: &str =
    "tools are disabled: the step limit for this turn was reached; reply with text only";

/// A notice added to the context. `text` is exactly what the model receives; `metadata` is client-facing
/// and never sent to the provider. Plain notices have none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    pub text: String,
    pub metadata: Option<Map<String, Value>>,
}

impl From<String> for Notice {
    fn from(text: String) -> Self {
        Self { text, metadata: None }
    }
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// A command hook ran. An execution detail; only what it adds to context becomes a message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookFired {
    pub hook: String,
    pub event: String,
    pub decision: String,
    pub message: String,
    pub error: String,
    pub seconds: f64,
    pub tool: Option<String>,
    pub call_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopEvent {
    Provider(Event),
    StepStart {
        step: usize,
    },
    /// `args` is `None` when the arguments were not a JSON object.
    ToolStart {
        call: ToolCall,
        args: Option<Value>,
    },
    ToolEnd {
        call: ToolCall,
        result: ToolResult,
    },
    MessageAdded {
        message: Message,
        input_ids: Vec<String>,
        notices: Vec<Map<String, Value>>,
    },
    TurnEnd {
        stop: String,
        steps: usize,
    },
    /// A retryable pre-stream failure, or a broken sub agent response discarded after output
    /// (`phase = "retry_response"`, `discarded = true`). `phase` is `waiting_network` while the connection
    /// is down.
    RetryScheduled {
        attempt: u32,
        next_attempt: u32,
        attempt_id: String,
        delay: f64,
        reason: String,
        status: Option<u16>,
        retry_after: Option<f64>,
        max_attempts: u32,
        phase: &'static str,
        discarded: bool,
    },
    RetryStarted {
        attempt: u32,
        attempt_id: String,
    },
    RetryExhausted {
        attempts: u32,
        attempt_id: String,
        reason: String,
        status: Option<u16>,
        retry_after: Option<f64>,
        max_attempts: u32,
    },
    ModelFallback {
        previous: String,
        model: String,
        reason: String,
    },
    Hook(HookFired),
}

#[derive(Debug)]
pub enum LoopError {
    Cancelled,
    Provider(ProviderError),
    /// The host could not record or prepare something; the turn cannot go on.
    Host(String),
}

impl std::fmt::Display for LoopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopError::Cancelled => f.write_str("cancelled"),
            LoopError::Provider(error) => f.write_str(&error.message),
            LoopError::Host(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for LoopError {}

/// What the runtime supplies to one agent.
#[async_trait]
pub trait Host: Send + Sync {
    /// Take one event. `MessageAdded` must be saved before it is published.
    async fn emit(&self, event: LoopEvent) -> Result<(), LoopError>;

    /// `Ok(false)` is the user declining; an error is a permission rule refusing. No default: every host
    /// states its approval rule.
    async fn approve(&self, call: &ToolCall, args: &Value) -> Result<bool, ToolError>;

    /// Notices to add (as a user message) before the next model call; consumed.
    fn inbox(&self) -> Vec<Notice> {
        Vec::new()
    }

    /// Steers waiting for delivery, by input id. Not consumed here: saving the message delivers them.
    fn steering(&self) -> Vec<(String, Message)> {
        Vec::new()
    }

    /// Apply model, tool or workspace changes before a step or tool call.
    fn refresh(&self, _agent: &mut Agent) {}

    /// The messages as the provider gets them (fills tool images' bytes).
    fn render(&self, messages: &[Message]) -> Vec<Message> {
        messages.to_vec()
    }

    /// Every real attempt re-arms the session's cache warmer from the frozen request.
    async fn cache_dispatch(&self, _provider: &Arc<dyn Provider>, _request: &Request, _model_ref: &str) {}

    async fn should_stop_for_handoff(&self, _input_tokens: Option<i64>) -> bool {
        false
    }

    fn on_tool_attempt(&self, _count: usize) {}

    /// Publish a hook run by a nested tool now; `false` queues it until the outer call ends.
    fn publish_hook(&self, _fired: &HookFired) -> bool {
        false
    }
}

/// One user message for steers delivered together, their text separated by newlines.
pub fn merge_steering(mut messages: Vec<Message>) -> Message {
    if messages.len() == 1 {
        return messages.remove(0);
    }
    let mut parts: Vec<Part> = Vec::new();
    for part in messages.into_iter().flat_map(|m| m.parts) {
        match (part, parts.last_mut()) {
            (Part::Text(text), Some(Part::Text(previous))) => {
                *previous = plain(format!("{}\n{}", previous.text, text.text));
            }
            (part, _) => parts.push(part),
        }
    }
    Message { role: Role::User, parts }
}

fn plain(text: String) -> Text {
    Text { text, ..Text::default() }
}

fn user_text(text: String) -> Message {
    Message { role: Role::User, parts: vec![Part::Text(plain(text))] }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn attempt_id() -> String {
    format!("att_{}", nx_base::ids::token_hex(6))
}

pub fn parse_args(text: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(if text.is_empty() { "{}" } else { text }).ok()?;
    value.is_object().then_some(value)
}

#[derive(Default)]
struct Budget {
    calls: usize,
    deadline: Option<Instant>,
    notified: bool,
    tool_notified: bool,
}

/// What tool execution needs; shared with nested calls made from inside a tool.
struct Toolbox {
    tools: IndexMap<String, Arc<dyn Tool>>,
    /// Kernel-only functions: reachable by nested calls alone, never sent to the provider.
    nested: IndexMap<String, Arc<dyn Tool>>,
    host: Arc<dyn Host>,
    hooks: Option<Arc<HookRunner>>,
    turn_id: Option<String>,
    session_id: Option<String>,
    workspace: std::path::PathBuf,
    file_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    cwd_changed: bool,
    save_media: Option<SaveMedia>,
    max_tool_calls: Option<usize>,
    budget: Arc<Mutex<Budget>>,
    hook_notes: Arc<Mutex<Vec<String>>>,
    nested_events: Arc<Mutex<Vec<HookFired>>>,
    cancel: CancellationToken,
}

fn budget_error(budget: &Budget, max_tool_calls: Option<usize>) -> Option<String> {
    if let Some(max) = max_tool_calls
        && budget.calls >= max
    {
        return Some(format!("the {max}-call tool budget is exhausted"));
    }
    budget.deadline.is_some_and(|d| Instant::now() >= d).then(|| "the tool time budget is exhausted".to_owned())
}

/// Hook events of one tool call, delivered as they happen.
type Sink<'a> = &'a (dyn Fn(HookFired) -> BoxFuture<'a, Result<(), LoopError>> + Send + Sync);

fn error_result(call: &ToolCall, output: impl Into<String>) -> ToolResult {
    ToolResult { call_id: call.id.clone(), output: output.into(), is_error: true, ..ToolResult::default() }
}

async fn fire(
    hooks: Option<&HookRunner>,
    notes: &Mutex<Vec<String>>,
    turn_id: Option<&str>,
    event: &str,
    tool: Option<(&str, &Value, &str)>,
    mut extra: Map<String, Value>,
) -> (Vec<HookOutcome>, Vec<HookFired>) {
    let Some(hooks) = hooks.filter(|h| h.has(event)) else { return Default::default() };
    if let Some((_, _, call_id)) = tool {
        extra.insert("call_id".into(), call_id.into());
    }
    let outcomes = hooks.fire(event, tool.map(|t| t.0), tool.map(|t| t.1), turn_id, extra).await;
    let fired = outcomes
        .iter()
        .map(|o| HookFired {
            hook: o.hook.clone(),
            event: o.event.clone(),
            decision: o.decision.clone(),
            message: o.message.clone(),
            error: o.error.clone(),
            seconds: o.seconds,
            tool: tool.map(|t| t.0.to_owned()),
            call_id: tool.map(|t| t.2.to_owned()),
        })
        .collect();
    let mut notes = lock(notes);
    // A block is reported where it acts (tool result, ended turn).
    for o in outcomes.iter().filter(|o| o.decision != "block") {
        let warning = if o.decision == "warn" { o.message.as_str() } else { "" };
        for text in [warning, o.context.as_str()] {
            if !text.is_empty() {
                notes.push(format!("[hook {}] {text}", o.hook));
            }
        }
    }
    drop(notes);
    (outcomes, fired)
}

impl Toolbox {
    fn tool(&self, name: &str, nested: bool) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).or_else(|| nested.then(|| self.nested.get(name)).flatten()).cloned()
    }

    /// Run `future` unless the turn is cancelled or the tool time budget runs out (`Ok(None)`).
    async fn bounded<T>(&self, future: impl Future<Output = T>) -> Result<Option<T>, LoopError> {
        let deadline = lock(&self.budget).deadline;
        let timed = async {
            match deadline {
                Some(at) => tokio::time::timeout_at(at, future).await.ok(),
                None => Some(future.await),
            }
        };
        self.cancel.run_until_cancelled(timed).await.ok_or(LoopError::Cancelled)
    }

    async fn execute(
        self: &Arc<Self>,
        call: &ToolCall,
        args: Option<Value>,
        ctx: Option<ToolContext>,
        nested: bool,
        sink: Sink<'_>,
    ) -> Result<ToolResult, LoopError> {
        let count = {
            let mut budget = lock(&self.budget);
            if let Some(error) = budget_error(&budget, self.max_tool_calls) {
                return Ok(error_result(call, format!("refused: {error}; answer now without tools")));
            }
            budget.calls += 1;
            budget.calls
        };
        self.host.on_tool_attempt(count);
        let mut args = args;
        let known = self.tool(&call.name, nested).is_some();
        let mut result = None;
        let turn_id = self.turn_id.as_deref();
        let hooks = self.hooks.as_deref();
        if let Some(input) = args.clone().filter(|_| known) {
            let tool = Some((call.name.as_str(), &input, call.id.as_str()));
            let pre = fire(hooks, &self.hook_notes, turn_id, "PreToolUse", tool, Map::new());
            let Some((outcomes, fired)) = self.bounded(pre).await? else {
                return Ok(error_result(call, "the tool time budget expired before execution; this tool did not run"));
            };
            for event in fired {
                sink(event).await?;
            }
            for outcome in outcomes {
                if outcome.decision == "block" {
                    let reason = if outcome.message.is_empty() { "no reason given" } else { &outcome.message };
                    result = Some(error_result(call, format!("blocked by hook {}: {reason}", outcome.hook)));
                } else if outcome.decision == "modify"
                    && let Some(input) = outcome.tool_input
                {
                    let note = format!(
                        "[hook {}] changed the input of the {} call {} to {}",
                        outcome.hook,
                        call.name,
                        call.id,
                        nx_base::json::py_dumps(&input, &nx_base::json::PyOptions::default().unicode())
                    );
                    lock(&self.hook_notes).push(note);
                    args = Some(input);
                }
            }
        }
        let result = match result {
            Some(result) => result,
            None => self.bounded(self.run(call, args.clone(), ctx, nested)).await?.unwrap_or_else(|| {
                error_result(
                    call,
                    "the tool time budget expired; execution was cancelled but effects may already exist; \
                     do not blindly retry; report partial findings",
                )
            }),
        };
        if let Some(input) = args.filter(|_| known) {
            let tool = Some((call.name.as_str(), &input, call.id.as_str()));
            let mut extra = Map::new();
            extra.insert("tool_result".into(), result.output.clone().into());
            extra.insert("is_error".into(), result.is_error.into());
            let post = fire(hooks, &self.hook_notes, turn_id, "PostToolUse", tool, extra);
            match self.bounded(post).await {
                Ok(Some((_, fired))) => {
                    for event in fired {
                        sink(event).await?;
                    }
                }
                Ok(None) => lock(&self.hook_notes).push(format!(
                    "[Nexus notice: post-tool hook] The time budget expired after `{}` ({}); its completed result \
                     is preserved. Post-processing is incomplete.",
                    call.name, call.id
                )),
                // A cancelled post-hook cannot turn a completed external effect into an unknown result.
                Err(_) if nested => lock(&self.hook_notes).push(format!(
                    "[Nexus notice: post-tool hook] Post-processing of {} was interrupted; its completed nested \
                     result is preserved.",
                    call.id
                )),
                Err(error) => return Err(error),
            }
        }
        Ok(result)
    }

    async fn run(
        self: &Arc<Self>,
        call: &ToolCall,
        args: Option<Value>,
        ctx: Option<ToolContext>,
        nested: bool,
    ) -> ToolResult {
        let Some(tool) = self.tool(&call.name, nested) else {
            return error_result(call, format!("unknown tool {}", nx_base::compat::py_repr(&call.name)));
        };
        let Some(args) = args else { return error_result(call, "arguments were not a JSON object") };
        match self.host.approve(call, &args).await {
            Ok(true) => {}
            Ok(false) => return error_result(call, "the user declined this tool call"),
            Err(refusal) => return error_result(call, refusal.0),
        }
        let ctx = ctx.unwrap_or_else(|| self.context(&call.id));
        // A panic is that call's result, not the end of the turn.
        let outcome = AssertUnwindSafe(tool.run(args, ctx)).catch_unwind().await.unwrap_or_else(|panic| {
            let text = crate::turn::panic_text(&*panic);
            Err(ToolError::new(format!("internal error: the {} tool panicked: {text}", call.name)))
        });
        match outcome {
            Ok(output) => ToolResult {
                call_id: call.id.clone(),
                output: output.text,
                is_error: false,
                media: output.media,
                diff: output.diff,
                raw: output.shell.map(|shell| serde_json::json!({ "shell": shell })),
            },
            Err(error) => error_result(call, error.0),
        }
    }

    fn context(self: &Arc<Self>, call_id: &str) -> ToolContext {
        // Weak: the context may be kept by a kernel after the turn.
        let toolbox = Arc::downgrade(self);
        let mut ctx = ToolContext::new(self.workspace.clone());
        ctx.session_id = self.session_id.clone();
        ctx.call_id = Some(call_id.to_owned());
        ctx.file_lock = self.file_lock.clone();
        ctx.cwd_changed = self.cwd_changed;
        ctx.save_media = self.save_media.clone();
        ctx.execute = Some(Arc::new(move |call: ToolCall, args: Value, ctx: ToolContext| {
            let toolbox = toolbox.upgrade();
            async move {
                match toolbox {
                    Some(toolbox) => toolbox.run_nested(call, args, ctx).await,
                    None => Err(ToolError::new("nested tool returned no result")),
                }
            }
            .boxed()
        }));
        ctx
    }

    async fn run_nested(
        self: Arc<Self>,
        call: ToolCall,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let sink = |fired: HookFired| {
            if !self.host.publish_hook(&fired) {
                lock(&self.nested_events).push(fired);
            }
            futures::future::ready(Ok(())).boxed()
        };
        let result = self
            .execute(&call, Some(args), Some(ctx), true, &sink)
            .await
            .map_err(|_| ToolError::new("nested tool returned no result"))?;
        if result.is_error {
            return Err(ToolError(result.output));
        }
        Ok(ToolOutput {
            text: result.output,
            shell: result.raw.and_then(|raw| raw.get("shell").cloned()),
            ..ToolOutput::default()
        })
    }
}

/// A finished concurrent call with the hooks it ran. They are queued and emitted by the turn, so only one
/// future ever calls `Host::emit` at a time.
type Finished = (ToolCall, Vec<HookFired>, Result<ToolResult, LoopError>);
type Running = FuturesUnordered<BoxFuture<'static, Finished>>;

/// Run `future` while the concurrent calls in `running` make progress beside it.
async fn beside<T>(future: impl Future<Output = T>, running: &mut Running, finished: &mut Vec<Finished>) -> T {
    tokio::pin!(future);
    loop {
        tokio::select! {
            biased;
            Some(item) = running.next(), if !running.is_empty() => finished.push(item),
            value = &mut future => return value,
        }
    }
}

async fn settle(
    host: &dyn Host,
    (call, fired, result): Finished,
    done: &mut HashMap<String, ToolResult>,
) -> Result<(), LoopError> {
    for event in fired {
        host.emit(LoopEvent::Hook(event)).await?;
    }
    let result = result?;
    done.insert(call.id.clone(), result.clone());
    host.emit(LoopEvent::ToolEnd { call, result }).await
}

/// Phase timings of a turn start: called with the phase name and seconds spent.
pub type PhaseTiming = Arc<dyn Fn(&str, f64) + Send + Sync>;

/// What one step's response has collected so far. A discarded attempt resets it.
struct Draft {
    parts: Vec<Part>,
    stop: &'static str,
    tokens: Option<i64>,
    discards: u32,
    discarded: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Self { parts: Vec::new(), stop: "other", tokens: None, discards: 0, discarded: false }
    }
}

pub struct Agent {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub model_ref: String,
    /// Tried in order when a model fails before any response: `(ref, provider, model)`.
    pub fallback_models: Vec<(String, Arc<dyn Provider>, String)>,
    /// The configured model while a fallback runs this turn.
    pub fallback_from: Option<String>,
    pub workspace: std::path::PathBuf,
    pub tools: IndexMap<String, Arc<dyn Tool>>,
    pub nested_tools: IndexMap<String, Arc<dyn Tool>>,
    pub instructions: String,
    pub reasoning_effort: Option<String>,
    /// A fallback model runs with its own effort.
    pub model_efforts: HashMap<String, Option<String>>,
    pub max_steps: usize,
    pub messages: Vec<Message>,
    pub conversation_id: String,
    pub thread_id: Option<String>,
    pub file_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    pub cwd_changed: bool,
    pub save_media: Option<SaveMedia>,
    pub retry_policy: RetryPolicy,
    pub hooks: Option<Arc<HookRunner>>,
    /// Phase timings of a turn start: called with the phase name and seconds spent.
    pub phase_timing: Option<PhaseTiming>,
    pub turn_id: Option<String>,
    pub max_tool_calls: Option<usize>,
    pub max_tool_seconds: Option<f64>,
    pub retain_tools_on_budget: bool,
    /// How many broken responses after output a step may discard and request again (sub agents only).
    pub redo_broken_steps: u32,
    budget: Arc<Mutex<Budget>>,
    hook_notes: Arc<Mutex<Vec<String>>>,
    nested_events: Arc<Mutex<Vec<HookFired>>>,
}

impl Agent {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>, workspace: std::path::PathBuf) -> Self {
        Self {
            provider,
            model: model.into(),
            model_ref: String::new(),
            fallback_models: Vec::new(),
            fallback_from: None,
            workspace,
            tools: IndexMap::new(),
            nested_tools: IndexMap::new(),
            instructions: String::new(),
            reasoning_effort: None,
            model_efforts: HashMap::new(),
            max_steps: MAX_STEPS,
            messages: Vec::new(),
            conversation_id: nx_base::ids::token_hex(16),
            thread_id: None,
            file_lock: None,
            cwd_changed: false,
            save_media: None,
            retry_policy: RetryPolicy::default(),
            hooks: None,
            phase_timing: None,
            turn_id: None,
            max_tool_calls: None,
            max_tool_seconds: None,
            retain_tools_on_budget: false,
            redo_broken_steps: 0,
            budget: Arc::default(),
            hook_notes: Arc::default(),
            nested_events: Arc::default(),
        }
    }

    pub fn request(&self, host: &dyn Host) -> Request {
        // Forks keep the request prefix stable for providers that bind replay to tool schemas.
        // Tool execution still enforces the budget, including for nested calls.
        let keep = self.retain_tools_on_budget || budget_error(&lock(&self.budget), self.max_tool_calls).is_none();
        Request {
            model: self.model.clone(),
            instructions: self.instructions.clone(),
            messages: host.render(&self.messages),
            tools: if keep { self.tools.values().map(|t| t.spec().clone()).collect() } else { Vec::new() },
            reasoning_effort: self.reasoning_effort.clone(),
            conversation_id: Some(self.conversation_id.clone()),
            thread_id: self.thread_id.clone(),
            direct: None,
        }
    }

    async fn add(
        &mut self,
        host: &dyn Host,
        message: Message,
        input_ids: Vec<String>,
        notices: Vec<Map<String, Value>>,
    ) -> Result<(), LoopError> {
        self.messages.push(message.clone());
        host.emit(LoopEvent::MessageAdded { message, input_ids, notices }).await
    }

    async fn flush_notes(&mut self, host: &dyn Host) -> Result<(), LoopError> {
        let notes = std::mem::take(&mut *lock(&self.hook_notes));
        if notes.is_empty() {
            return Ok(());
        }
        let parts = notes.into_iter().map(|n| Part::Text(plain(n))).collect();
        self.add(host, Message { role: Role::User, parts }, Vec::new(), Vec::new()).await
    }

    fn refresh_timed(&mut self, host: &dyn Host) {
        let started = Instant::now();
        host.refresh(self);
        if let Some(timing) = self.phase_timing.as_ref() {
            timing("refresh", started.elapsed().as_secs_f64());
        }
    }

    /// Fire a hook that is not about a tool call, emitting what ran.
    async fn fire_turn(
        &self,
        host: &dyn Host,
        event: &str,
        extra: Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<Vec<HookOutcome>, LoopError> {
        let has_hooks = self.hooks.as_deref().is_some_and(|hooks| hooks.has(event));
        let started = Instant::now();
        let run = fire(self.hooks.as_deref(), &self.hook_notes, self.turn_id.as_deref(), event, None, extra);
        let awaited = cancel.run_until_cancelled(run).await;
        if has_hooks && let Some(timing) = self.phase_timing.as_ref() {
            timing("hooks", started.elapsed().as_secs_f64());
        }
        let (outcomes, fired) = awaited.ok_or(LoopError::Cancelled)?;
        for event in fired {
            host.emit(LoopEvent::Hook(event)).await?;
        }
        Ok(outcomes)
    }

    async fn end(
        &mut self,
        host: &dyn Host,
        hook_stop: &str,
        stop: &str,
        steps: usize,
        cancel: &CancellationToken,
    ) -> Result<(), LoopError> {
        let mut extra = Map::new();
        extra.insert("stop".into(), hook_stop.into());
        extra.insert("steps".into(), steps.into());
        self.fire_turn(host, "TurnEnd", extra, cancel).await?;
        self.flush_notes(host).await?;
        host.emit(LoopEvent::TurnEnd { stop: stop.into(), steps }).await
    }

    fn toolbox(&self, host: &Arc<dyn Host>, cancel: &CancellationToken) -> Arc<Toolbox> {
        Arc::new(Toolbox {
            tools: self.tools.clone(),
            nested: self.nested_tools.clone(),
            host: host.clone(),
            hooks: self.hooks.clone(),
            turn_id: self.turn_id.clone(),
            session_id: Some(self.conversation_id.clone()),
            workspace: self.workspace.clone(),
            file_lock: self.file_lock.clone(),
            cwd_changed: self.cwd_changed,
            save_media: self.save_media.clone(),
            max_tool_calls: self.max_tool_calls,
            budget: self.budget.clone(),
            hook_notes: self.hook_notes.clone(),
            nested_events: self.nested_events.clone(),
            cancel: cancel.clone(),
        })
    }

    /// Run one turn. `user` is `None` for a continuation, which starts from the stored context.
    pub async fn turn(
        &mut self,
        host: Arc<dyn Host>,
        user: Option<Message>,
        notices: Vec<Map<String, Value>>,
        cancel: CancellationToken,
    ) -> Result<(), LoopError> {
        *lock(&self.budget) = Budget {
            deadline: self.max_tool_seconds.map(|s| Instant::now() + Duration::from_secs_f64(s.max(0.0))),
            ..Budget::default()
        };
        let h = host.as_ref();
        if self.messages.is_empty() {
            self.fire_turn(h, "SessionStart", Map::new(), &cancel).await?;
        }
        if let Some(message) = user {
            let prompt: Vec<&str> = message
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect();
            let mut extra = Map::new();
            extra.insert("prompt".into(), prompt.join("\n").into());
            self.add(h, message, Vec::new(), notices).await?;
            let outcomes = self.fire_turn(h, "UserPromptSubmit", extra, &cancel).await?;
            if let Some(blocked) = outcomes.iter().find(|o| o.decision == "block") {
                // The prompt stays in the context; the model is not called for it.
                let text = format!("[hook {}] blocked this prompt: {}", blocked.hook, blocked.message);
                self.add(h, user_text(text), Vec::new(), Vec::new()).await?;
                return h.emit(LoopEvent::TurnEnd { stop: "blocked".into(), steps: 0 }).await;
            }
        }
        let mut last_input_tokens = None;
        let mut step = 0;
        while step < self.max_steps {
            step += 1;
            if cancel.is_cancelled() {
                return Err(LoopError::Cancelled);
            }
            let last = step == self.max_steps && self.max_steps > 1;
            self.refresh_timed(h);
            let mut notices = h.inbox();
            notices.extend(std::mem::take(&mut *lock(&self.hook_notes)).into_iter().map(Notice::from));
            {
                let mut budget = lock(&self.budget);
                if !budget.notified
                    && let Some(error) = budget_error(&budget, self.max_tool_calls)
                {
                    budget.notified = true;
                    let tail =
                        if self.retain_tools_on_budget { " Answer now without calling any more tools." } else { "" };
                    notices.push(Notice::from(format!(
                        "[Nexus notice: tool budget] {error}. Tools are disabled for this turn. Reply with an honest \
                         partial report: what you checked, what you found, and what remains unverified.{tail}"
                    )));
                }
                if let Some(max) = self.max_tool_calls
                    && !budget.tool_notified
                    && (max * 4).div_ceil(5) <= budget.calls
                    && budget.calls < max
                {
                    budget.tool_notified = true;
                    notices.push(TOOL_BUDGET_NOTICE.into());
                }
            }
            if last {
                notices.push(STEP_LIMIT_NOTICE.into());
            } else if step == (self.max_steps.saturating_mul(4).div_ceil(5)).max(2) {
                notices.push(STEP_BUDGET_NOTICE.into());
            }
            if !notices.is_empty() {
                let meta = notices.iter().filter_map(|n| n.metadata.clone()).collect();
                let parts = notices.into_iter().map(|n| Part::Text(plain(n.text))).collect();
                self.add(h, Message { role: Role::User, parts }, Vec::new(), meta).await?;
            }
            let steering = h.steering();
            if !steering.is_empty() {
                let (ids, messages) = steering.into_iter().unzip();
                self.add(h, merge_steering(messages), ids, Vec::new()).await?;
            }
            h.emit(LoopEvent::StepStart { step }).await?;
            let (parts, stop, tokens) = self.response(h, &cancel).await?;
            last_input_tokens = tokens.or(last_input_tokens);
            let calls: Vec<ToolCall> = parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolCall(call) => Some(call.clone()),
                    _ => None,
                })
                .collect();
            self.add(h, Message { role: Role::Assistant, parts }, Vec::new(), Vec::new()).await?;
            if calls.is_empty() {
                if !h.steering().is_empty() {
                    continue;
                }
                let budget_stop = self.retain_tools_on_budget && lock(&self.budget).notified;
                let turn_stop = if budget_stop {
                    TOOL_BUDGET_STOP
                } else if last {
                    "max_steps"
                } else {
                    stop
                };
                return self.end(h, stop, turn_stop, step, &cancel).await;
            }
            let results = self.call_tools(&host, &calls, last, &cancel).await?;
            let parts = results.into_iter().map(Part::ToolResult).collect();
            self.add(h, Message { role: Role::Tool, parts }, Vec::new(), Vec::new()).await?;
            if h.should_stop_for_handoff(last_input_tokens).await {
                return self.end(h, HANDOFF_STOP, HANDOFF_STOP, step, &cancel).await;
            }
        }
        let budget_stop = self.retain_tools_on_budget && lock(&self.budget).notified;
        let stop = if budget_stop { TOOL_BUDGET_STOP } else { "max_steps" };
        h.emit(LoopEvent::TurnEnd { stop: stop.into(), steps: self.max_steps }).await
    }

    async fn call_tools(
        &mut self,
        host: &Arc<dyn Host>,
        calls: &[ToolCall],
        last: bool,
        cancel: &CancellationToken,
    ) -> Result<Vec<ToolResult>, LoopError> {
        let h = host.as_ref();
        let sink = |fired: HookFired| h.emit(LoopEvent::Hook(fired));
        let mut done: HashMap<String, ToolResult> = HashMap::new();
        let mut launched: Vec<String> = Vec::new();
        let mut running: Running = FuturesUnordered::new();
        let mut finished = Vec::new();
        if !last && calls.iter().filter(|c| CONCURRENT_TOOLS.contains(&c.name.as_str())).count() > 1 {
            // Sibling child launches start together; `wait` only holds the parent for the answers.
            for call in calls.iter().filter(|c| CONCURRENT_TOOLS.contains(&c.name.as_str())) {
                self.refresh_timed(h);
                let args = parse_args(&call.arguments);
                h.emit(LoopEvent::ToolStart { call: call.clone(), args: args.clone() }).await?;
                launched.push(call.id.clone());
                let toolbox = self.toolbox(host, cancel);
                let call = call.clone();
                running.push(
                    async move {
                        let fired = Mutex::new(Vec::new());
                        let sink = |event: HookFired| {
                            lock(&fired).push(event);
                            futures::future::ready(Ok(())).boxed()
                        };
                        let result = toolbox.execute(&call, args, None, false, &sink).await;
                        let fired = std::mem::take(&mut *lock(&fired));
                        (call, fired, result)
                    }
                    .boxed(),
                );
            }
        }
        for call in calls {
            if launched.contains(&call.id) || done.contains_key(&call.id) {
                continue;
            }
            self.refresh_timed(h);
            let args = parse_args(&call.arguments);
            h.emit(LoopEvent::ToolStart { call: call.clone(), args: args.clone() }).await?;
            let result = if last {
                error_result(call, STEP_LIMIT_REFUSAL)
            } else {
                let toolbox = self.toolbox(host, cancel);
                beside(toolbox.execute(call, args, None, false, &sink), &mut running, &mut finished).await?
            };
            let nested = std::mem::take(&mut *lock(&self.nested_events));
            for event in nested {
                h.emit(LoopEvent::Hook(event)).await?;
            }
            done.insert(call.id.clone(), result.clone());
            h.emit(LoopEvent::ToolEnd { call: call.clone(), result }).await?;
            for item in finished.drain(..) {
                settle(h, item, &mut done).await?;
            }
        }
        while let Some(item) = running.next().await {
            settle(h, item, &mut done).await?;
        }
        Ok(calls
            .iter()
            .map(|c| done.get(&c.id).cloned().unwrap_or_else(|| error_result(c, "nested tool returned no result")))
            .collect())
    }

    /// One response, falling back to the next model when this one fails before any of it arrived.
    async fn response(
        &mut self,
        host: &dyn Host,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Part>, &'static str, Option<i64>), LoopError> {
        let mut draft = Draft::default();
        loop {
            let mut received = false;
            let attempt = self.stream_with_retry(host, cancel, &mut received, &mut draft).await;
            let error = match attempt {
                Ok(()) => return Ok((draft.parts, draft.stop, draft.tokens)),
                Err(LoopError::Provider(error)) => error,
                Err(other) => return Err(other),
            };
            // A network failure never switches models: the connection is the problem, not the model.
            if received || draft.discarded || self.fallback_models.is_empty() || is_network(&error) {
                let mut error = error;
                if let Some(primary) = self.fallback_from.as_deref().filter(|primary| *primary != self.model_ref) {
                    error.message =
                        format!("{primary} failed; fallback {} also failed: {}", self.model_ref, error.message);
                }
                return Err(LoopError::Provider(error));
            }
            let (reference, provider, model) = self.fallback_models.remove(0);
            let previous = std::mem::replace(&mut self.model_ref, reference.clone());
            self.fallback_from.get_or_insert_with(|| previous.clone());
            self.provider = provider;
            self.model = model;
            if let Some(effort) = self.model_efforts.get(&reference) {
                self.reasoning_effort = effort.clone();
            }
            host.emit(LoopEvent::ModelFallback {
                previous: previous.clone(),
                model: reference.clone(),
                reason: error.message,
            })
            .await?;
            let note = format!(
                "[Nexus notice: model fallback] {previous} failed before a response; continuing with {reference}."
            );
            self.add(host, user_text(note), Vec::new(), Vec::new()).await?;
        }
    }

    /// One provider request, retried before any response stream event or, for an eligible sub agent, with
    /// the partial response discarded after output. Every attempt's wire traffic is emitted, and every
    /// attempt sends the request built here.
    async fn stream_with_retry(
        &self,
        host: &dyn Host,
        cancel: &CancellationToken,
        received: &mut bool,
        draft: &mut Draft,
    ) -> Result<(), LoopError> {
        let policy = &self.retry_policy;
        let request = self.request(host); // freeze model, tools and context across backoff
        let started = Instant::now();
        let mut failed = 0u32;
        loop {
            failed = failed.saturating_add(1);
            host.cache_dispatch(&self.provider, &request, &self.model_ref).await;
            let mut stream = self.provider.stream(request.clone());
            let mut finished = false;
            let error = loop {
                let item = cancel.run_until_cancelled(stream.next()).await.ok_or(LoopError::Cancelled)?;
                let event = match item {
                    None => break None,
                    Some(Err(error)) => break Some(error),
                    Some(Ok(event)) => event,
                };
                if !matches!(event, Event::WireRequest { .. } | Event::WireResponse { .. }) {
                    *received = true;
                }
                match &event {
                    Event::PartDone(part) => draft.parts.push(part.clone()),
                    Event::Done { stop: reason, .. } => {
                        draft.stop = stop_name(*reason);
                        finished = true;
                    }
                    Event::Usage(usage) => draft.tokens = Some(usage.input_tokens),
                    _ => {}
                }
                host.emit(LoopEvent::Provider(event)).await?;
            };
            drop(stream);
            // An eligible sub agent treats a stream that ended without its finish marker as broken.
            let error = match error {
                Some(error) => Some(error),
                None if !finished && *received && self.redo_broken_steps > 0 => {
                    Some(incomplete_stream("stream ended without its finish marker"))
                }
                None => None,
            };
            let Some(error) = error else { return Ok(()) };
            if *received && self.redo_broken_steps > 0 && broken_after_output(&error) {
                if draft.discards < self.redo_broken_steps {
                    draft.discards += 1;
                    draft.discarded = true;
                    let delay = policy.discard_delay(draft.discards, None);
                    let id = attempt_id();
                    draft.parts.clear();
                    draft.stop = "other";
                    draft.tokens = None;
                    *received = false;
                    host.emit(LoopEvent::RetryScheduled {
                        attempt: failed,
                        next_attempt: failed + 1,
                        attempt_id: id.clone(),
                        delay,
                        reason: error.message.clone(),
                        status: error.status,
                        retry_after: error.retry_after,
                        max_attempts: policy.max_attempts,
                        phase: "retry_response",
                        discarded: true,
                    })
                    .await?;
                    sleep(delay, cancel).await?;
                    host.emit(LoopEvent::RetryStarted { attempt: failed + 1, attempt_id: id }).await?;
                    continue;
                }
                return Err(LoopError::Provider(error));
            }
            let retryable = !*received && policy.retryable(&error);
            if retryable && is_network(&error) {
                // Wait for the network on the same model; only an interrupt ends this.
                let delay = policy.network_delay(failed, None);
                let id = attempt_id();
                host.emit(LoopEvent::RetryScheduled {
                    attempt: failed,
                    next_attempt: failed + 1,
                    attempt_id: id.clone(),
                    delay,
                    reason: error.message,
                    status: None,
                    retry_after: None,
                    max_attempts: policy.max_attempts,
                    phase: "waiting_network",
                    discarded: false,
                })
                .await?;
                sleep(delay, cancel).await?;
                host.emit(LoopEvent::RetryStarted { attempt: failed + 1, attempt_id: id }).await?;
                continue;
            }
            let remaining = policy.max_elapsed - started.elapsed().as_secs_f64();
            let delay = if retryable { policy.delay(failed, error.retry_after, Some(remaining), None) } else { None };
            let exhausted = |attempt_id: String| LoopEvent::RetryExhausted {
                attempts: failed,
                attempt_id,
                reason: error.message.clone(),
                status: error.status,
                retry_after: error.retry_after,
                max_attempts: policy.max_attempts,
            };
            let Some(delay) = delay else {
                if retryable && policy.max_attempts > 1 {
                    host.emit(exhausted(attempt_id())).await?;
                }
                return Err(LoopError::Provider(error));
            };
            let id = attempt_id();
            host.emit(LoopEvent::RetryScheduled {
                attempt: failed,
                next_attempt: failed + 1,
                attempt_id: id.clone(),
                delay,
                reason: error.message.clone(),
                status: error.status,
                retry_after: error.retry_after,
                max_attempts: policy.max_attempts,
                phase: "retry",
                discarded: false,
            })
            .await?;
            sleep(delay, cancel).await?;
            if started.elapsed().as_secs_f64() > policy.max_elapsed {
                host.emit(exhausted(id)).await?;
                return Err(LoopError::Provider(error));
            }
            host.emit(LoopEvent::RetryStarted { attempt: failed + 1, attempt_id: id }).await?;
        }
    }
}

async fn sleep(seconds: f64, cancel: &CancellationToken) -> Result<(), LoopError> {
    let wait = Duration::try_from_secs_f64(seconds).unwrap_or_default();
    cancel.run_until_cancelled(tokio::time::sleep(wait)).await.ok_or(LoopError::Cancelled)
}

fn stop_name(stop: Stop) -> &'static str {
    stop.as_str()
}
