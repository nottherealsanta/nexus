//! Adapter from CLI-owned loops to Nexus's existing durable loop-event surface (`workers/agent.py`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use nx_base::json::{PyOptions, loads, py_dumps};
use nx_types::{
    Event, Message, Part, ProviderError, Reasoning, Request, Role, Stop, Text, ToolCall, ToolResult, Usage,
};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::antigravity::{
    ACP_TRANSPORT, AcpPolicy, AcpRun, AntigravityAcpWorker, Approve, LEGACY_TRANSPORT, acp_resumable,
};
use crate::base::{Emit, WorkerError, WorkerEvent, WorkerResult, py_str, py_value_repr, re, truthy};
use crate::labels::display_worker;
use crate::records::{Records, process_start};
use crate::registry::{DISCLOSURE, Registry, facts};

static EFFORT_SUFFIX: LazyLock<Regex> = LazyLock::new(|| re(r"-(low|medium|high)$"));

/// What a turn yields, in order. The names follow the Python loop events.
#[derive(Clone, Debug)]
pub enum AgentEvent {
    /// A copy of the worker row to persist and show.
    WorkerState(Value),
    MessageAdded {
        message: Message,
        notices: Vec<Value>,
    },
    StepStart(u32),
    ToolStart {
        call: ToolCall,
        arguments: Value,
    },
    ToolEnd {
        call: ToolCall,
        result: ToolResult,
    },
    /// Always an `end_turn`.
    TurnEnd {
        steps: u32,
    },
    /// `PartDone`, `Usage`, `Done`, `TextDelta`, `ReasoningDelta`, `ToolCallStarted`, `ToolArgsDelta` or `WireEvent`.
    Stream(Event),
}

#[derive(Debug)]
pub enum AgentError {
    Provider(ProviderError),
    /// Refused input (Python `ValueError`).
    Invalid(String),
    /// Cancelled, or the event receiver went away.
    Cancelled,
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider(error) => error.fmt(f),
            Self::Invalid(text) => f.write_str(text),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for AgentError {}

fn provider(text: impl Into<String>) -> AgentError {
    AgentError::Provider(ProviderError::new(text))
}

fn invalid(error: WorkerError) -> AgentError {
    AgentError::Invalid(error.to_string())
}

pub fn usage_event(value: Option<&Value>) -> Option<Usage> {
    let value = value.filter(|v| truthy(v))?;
    let count = |names: &[&str]| names.iter().find_map(|n| value[*n].as_i64().filter(|c| *c >= 0)).unwrap_or(0);
    Some(Usage {
        input_tokens: count(&["input_tokens", "input", "prompt_tokens"]),
        cached_input_tokens: count(&["cache_read_input_tokens", "cached_input_tokens"]),
        output_tokens: count(&["output_tokens", "output", "completion_tokens"]),
        reasoning_tokens: count(&["reasoning_tokens"]),
    })
}

pub fn display_tool(name: &str) -> &'static str {
    match name {
        "Read" | "read_file" => "read",
        "Edit" => "edit",
        "Write" | "write_file" => "write",
        "Bash" | "run_command" => "bash",
        "Grep" => "grep",
        "Glob" => "glob",
        _ => "generic",
    }
}

pub struct ExternalAgent {
    pub pid: String,
    pub model: String,
    pub model_ref: String,
    pub workspace: PathBuf,
    pub messages: Vec<Message>,
    pub permission: String,
    pub reasoning_effort: Option<String>,
    pub project: Option<PathBuf>,
    pub approve: Option<Approve>,
    pub worker: Map<String, Value>,
    pub turn_id: String,
    registry: Arc<Registry>,
    records: Records,
}

fn text<'a>(worker: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    worker.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn set(worker: &mut Map<String, Value>, data: &Value) {
    if let Some(data) = data.as_object() {
        for (key, value) in data {
            worker.insert(key.clone(), value.clone());
        }
    }
}

fn add_note(worker: &mut Map<String, Value>, note: Value) {
    let notes = worker.entry("notes").or_insert_with(|| json!([]));
    if let Some(notes) = notes.as_array_mut() {
        notes.push(note);
    }
}

fn state(worker: &Map<String, Value>) -> AgentEvent {
    AgentEvent::WorkerState(Value::Object(worker.clone()))
}

/// Clears the crash-recovery record however the turn ends; only a daemon crash leaves one behind.
struct ClearRecord(Records, String);

impl Drop for ClearRecord {
    fn drop(&mut self) {
        self.0.clear(&self.1);
    }
}

enum Item {
    Event(WorkerEvent),
    Done(Result<WorkerResult, WorkerError>),
}

/// The response being assembled from the CLI's events.
#[derive(Default)]
struct Response {
    step: u32,
    active: bool,
    key: Value,
    parts: Vec<Part>,
    streamed: String,
    last_text: String,
    usage: Option<Value>,
    calls: HashMap<String, ToolCall>,
    results: HashMap<String, ToolResult>,
    open_calls: Vec<String>,
    seen_parts: HashSet<String>,
    sidechains: HashMap<String, Value>,
}

impl Response {
    fn unanswered(&self) -> bool {
        self.open_calls.iter().any(|c| !self.results.contains_key(c))
    }
}

/// An event and the receiver's sign that it has been handled (persisted and published).
pub type Delivery = (AgentEvent, oneshot::Sender<()>);

struct Out(mpsc::Sender<Delivery>);

impl Out {
    /// Returns once the event is handled, as a Python generator resumes: the worker's process must not start before
    /// its state is stored.
    async fn send(&self, event: AgentEvent) -> Result<(), AgentError> {
        let (handled, done) = oneshot::channel();
        self.0.send((event, handled)).await.map_err(|_| AgentError::Cancelled)?;
        done.await.map_err(|_| AgentError::Cancelled)
    }

    async fn stream(&self, event: Event) -> Result<(), AgentError> {
        self.send(AgentEvent::Stream(event)).await
    }

    async fn part(&self, response: &mut Response, part: Part) -> Result<(), AgentError> {
        response.parts.push(part.clone());
        self.stream(Event::PartDone(part)).await
    }
}

impl ExternalAgent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        registry: Arc<Registry>,
        records: Records,
        model_ref: &str,
        workspace: impl Into<PathBuf>,
        messages: Vec<Message>,
        permission: &str,
        effort: Option<&str>,
        worker: Option<&Map<String, Value>>,
    ) -> Result<Self, AgentError> {
        let Some((pid, model)) = model_ref.split_once('/') else {
            return Err(AgentError::Invalid("an external worker model is `provider/model`".into()));
        };
        let mut base = facts(pid).as_object().cloned().unwrap_or_default();
        if let Some(stored) = worker {
            // A stored row without a marker stays unmarked (legacy detection).
            if !stored.contains_key("transport") {
                base.shift_remove("transport");
            }
            base.extend(stored.clone());
        }
        let worker = display_worker(&Value::Object(base)).as_object().cloned().unwrap_or_default();
        Ok(Self {
            pid: pid.into(),
            model: model.into(),
            model_ref: model_ref.into(),
            workspace: workspace.into(),
            messages,
            permission: permission.into(),
            reasoning_effort: effort.map(str::to_owned),
            project: None,
            approve: None,
            worker,
            turn_id: String::new(),
            registry,
            records,
        })
    }

    /// The request as observed; a Nexus agent's prompt is never sent to an external CLI, so it carries none.
    pub fn request(&self) -> Request {
        Request {
            model: self.model.clone(),
            instructions: String::new(),
            messages: self.messages.clone(),
            tools: Vec::new(),
            reasoning_effort: self.reasoning_effort.clone(),
            conversation_id: None,
            thread_id: None,
            direct: None,
        }
    }

    /// Why a stored Antigravity row cannot take another turn, or the policy to run it with.
    fn policy(&mut self, resume: Option<&str>, workspace: &Path) -> Result<Result<AcpPolicy, String>, AgentError> {
        let marker = self.worker.get("transport").filter(|m| !m.is_null()).cloned();
        let status = self.worker.get("status").filter(|s| !s.is_null());
        let existing = !self.messages.is_empty() || resume.is_some() || status.is_some_and(|s| s != "not_started");
        match &marker {
            Some(marker) if marker == ACP_TRANSPORT => {
                if resume.is_none() && existing {
                    return Ok(Err(
                        "This Antigravity ACP sub agent has no saved CLI session id from its previous turn. \
                        Continuing would start a new CLI context and diverge from the visible timeline. Its history \
                        remains readable; start a new sub agent session."
                            .into(),
                    ));
                }
            }
            // A new Antigravity child uses ACP from this turn on.
            None if !existing => {}
            Some(marker) if marker != LEGACY_TRANSPORT => {
                return Ok(Err(format!(
                    "This Antigravity session uses an unknown transport {} and cannot be continued. Its history \
                     remains readable; start a new sub agent session.",
                    py_value_repr(marker)
                )));
            }
            _ => {
                if marker.is_none() {
                    self.worker.insert("transport".into(), LEGACY_TRANSPORT.into());
                }
                return Ok(Err(
                    "This Antigravity session was created by the legacy transport and cannot be continued. \
                    Its history remains readable; start a new sub agent session."
                        .into(),
                ));
            }
        }
        let effort = if EFFORT_SUFFIX.is_match(&self.model) { None } else { self.reasoning_effort.as_deref() };
        // The session policy picks the mode on every turn, so a child created in the prompting mode moves to Auto
        // when its policy is allow (and back to prompting under ask).
        let mode = if self.permission == "ask" { "default" } else { "auto" };
        let policy = AcpPolicy::new(mode, effort).map_err(invalid)?;
        if resume.is_some() {
            if !acp_resumable(&Value::Object(self.worker.clone())) {
                return Ok(Err(
                    "This Antigravity ACP session's transport or policy could not be verified, so it cannot \
                    be continued. Its history remains readable; start a new sub agent session."
                        .into(),
                ));
            }
            if !policy.resumes(text(&self.worker, "policy_fingerprint"), &self.model, workspace) {
                return Ok(Err("This Antigravity ACP session was created with a different model, mode, effort or \
                    directory; start a new sub agent session. Its history remains readable."
                    .into()));
            }
        }
        Ok(Ok(policy))
    }

    /// Run one turn, sending every event to `events` in order. `None` is a continuation without a user message.
    pub async fn turn(
        &mut self,
        user: Option<Message>,
        notices: Vec<Value>,
        events: mpsc::Sender<Delivery>,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        let out = Out(events);
        self.registry.require(&self.pid).map_err(invalid)?;
        let Some(message) = user else {
            return Err(provider("External workers cannot continue without a user message; send a follow-up instead"));
        };
        let mut prompt = Vec::new();
        for part in &message.parts {
            let Part::Text(part) = part else {
                return Err(AgentError::Invalid(
                    "External workers accept text-only assignments; images are unavailable".into(),
                ));
            };
            prompt.push(part.text.as_str());
        }
        let prompt = prompt.join("\n");
        let Some(executable) = self.registry.cli_path(&self.pid) else {
            let label = self.worker.get("label").map(py_str).unwrap_or_default();
            return Err(AgentError::Invalid(format!("{label} CLI is not installed on the Core machine")));
        };
        let resume = text(&self.worker, "session_id").map(str::to_owned);
        let workspace = std::fs::canonicalize(&self.workspace).map_err(|e| invalid(e.into()))?;
        let policy = match self.policy(resume.as_deref(), &workspace)? {
            Ok(policy) => policy,
            Err(refusal) => {
                set(&mut self.worker, &json!({"status": "failed", "error": refusal}));
                out.send(state(&self.worker)).await?;
                return Err(provider(refusal));
            }
        };
        let fingerprint = policy.fingerprint(&self.model, &workspace);
        // Persist the ACP marker and policy fingerprint before the first message or process spawn, so an
        // interrupt or crash in this turn cannot make the session look legacy on the next prompt.
        set(
            &mut self.worker,
            &json!({"status": "running", "error": null, "model": self.model_ref,
                    "directory": self.workspace.to_string_lossy(), "permission_mode": policy.permission_mode(),
                    "effort": policy.effort(), "transport": ACP_TRANSPORT, "policy_fingerprint": fingerprint}),
        );
        out.send(state(&self.worker)).await?;
        self.messages.push(message.clone());
        out.send(AgentEvent::MessageAdded { message, notices }).await?;

        let (sender, receiver) = mpsc::channel(128);
        let emit_to = sender.clone();
        let emit: Emit = Arc::new(move |event| {
            let sender = emit_to.clone();
            Box::pin(async move { sender.send(Item::Event(event)).await.map_err(|_| WorkerError::Cancelled) })
        });
        let child = cancel.child_token();
        let stop = child.clone();
        let _clear = ClearRecord(self.records.clone(), self.turn_id.clone());
        let previous_transport = text(&self.worker, "transport").map(str::to_owned);
        let previous_fingerprint = text(&self.worker, "policy_fingerprint").map(str::to_owned);
        let (model, approve, directory) = (self.model.clone(), self.approve.clone(), self.workspace.clone());
        let resumed = resume.clone();
        let work = async move {
            let result = match AntigravityAcpWorker::new(&executable.to_string_lossy(), None) {
                Ok(worker) => {
                    worker
                        .run(AcpRun {
                            prompt: &prompt,
                            model: &model,
                            workspace: directory,
                            policy,
                            emit: Some(emit),
                            resume: resumed.as_deref(),
                            previous_transport: previous_transport.as_deref(),
                            previous_fingerprint: previous_fingerprint.as_deref(),
                            approve,
                            cancel: child,
                        })
                        .await
                }
                Err(error) => Err(error),
            };
            // A closed channel means the turn already ended.
            let _ = sender.send(Item::Done(result)).await;
        };
        let consume = async {
            // Cancellation first: an interrupted turn records nothing the CLI sends after it, such as its reply to
            // the cancel.
            let outcome = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(AgentError::Cancelled),
                outcome = self.consume(receiver, &out, resume.as_deref()) => outcome,
            };
            // The receiver is gone; the worker stops and cleans up.
            stop.cancel();
            outcome
        };
        let ((), outcome) = tokio::join!(work, consume);
        outcome
    }

    async fn save(&mut self, out: &Out, role: Role, parts: Vec<Part>) -> Result<(), AgentError> {
        let message = Message::new(role, parts);
        self.messages.push(message.clone());
        out.send(AgentEvent::MessageAdded { message, notices: Vec::new() }).await
    }

    async fn begin(out: &Out, response: &mut Response) -> Result<(), AgentError> {
        if !response.active {
            response.step += 1;
            response.active = true;
            out.send(AgentEvent::StepStart(response.step)).await?;
        }
        Ok(())
    }

    async fn flush(&mut self, out: &Out, response: &mut Response) -> Result<(), AgentError> {
        if !response.active {
            return Ok(());
        }
        if !response.streamed.is_empty() {
            let streamed = std::mem::take(&mut response.streamed);
            response.last_text.clone_from(&streamed);
            let part = Part::Text(Text { text: streamed, origin: Some(self.pid.clone()), ..Text::default() });
            out.part(response, part).await?;
        }
        if let Some(usage) = usage_event(response.usage.as_ref()) {
            out.stream(Event::Usage(usage)).await?;
        }
        let parts = std::mem::take(&mut response.parts);
        let calls: Vec<ToolCall> = parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        response.open_calls = calls.iter().map(|c| c.id.clone()).collect();
        let stop = if calls.is_empty() { Stop::EndTurn } else { Stop::ToolCalls };
        out.stream(Event::Done { stop, response_id: None, detail: None }).await?;
        if !parts.is_empty() {
            self.save(out, Role::Assistant, parts).await?;
        }
        for call in calls {
            let arguments = loads(&call.arguments).unwrap_or_else(|_| json!({}));
            response.calls.insert(call.id.clone(), call.clone());
            out.send(AgentEvent::ToolStart { call, arguments }).await?;
        }
        response.usage = None;
        response.seen_parts.clear();
        response.active = false;
        Ok(())
    }

    async fn finish_result(
        &mut self,
        out: &Out,
        response: &mut Response,
        id: &str,
        output: String,
        is_error: bool,
    ) -> Result<(), AgentError> {
        let Some(call) = response.calls.get(id).cloned() else { return Ok(()) };
        if response.results.contains_key(id) {
            return Ok(());
        }
        let raw = response.sidechains.get(id).filter(|s| truthy(s)).map(|s| json!({"sidechain": s}));
        let result = ToolResult { call_id: id.into(), output, is_error, raw, ..ToolResult::default() };
        response.results.insert(id.into(), result.clone());
        out.send(AgentEvent::ToolEnd { call, result }).await?;
        if !response.open_calls.is_empty() && !response.unanswered() {
            let parts = response.open_calls.iter().map(|c| Part::ToolResult(response.results[c].clone())).collect();
            self.save(out, Role::Tool, parts).await?;
        }
        Ok(())
    }

    async fn consume(
        &mut self,
        mut receiver: mpsc::Receiver<Item>,
        out: &Out,
        resume: Option<&str>,
    ) -> Result<(), AgentError> {
        let mut response = Response::default();
        // Assistant entries that arrived before the previous response's tool results.
        let mut held: VecDeque<Item> = VecDeque::new();
        loop {
            let ready = match held.front() {
                Some(Item::Done(_)) => true,
                Some(Item::Event(_)) => !response.unanswered(),
                None => false,
            };
            let taken = if ready { held.pop_front() } else { None };
            let from_held = taken.is_some();
            let item = match taken {
                Some(item) => item,
                None => receiver.recv().await.ok_or(AgentError::Cancelled)?,
            };
            let event = match item {
                Item::Event(event) => event,
                Item::Done(done) => {
                    let result = match done {
                        Ok(result) => result,
                        Err(WorkerError::Cancelled) => return Err(AgentError::Cancelled),
                        Err(error) => WorkerResult {
                            status: "failed".into(),
                            authority: DISCLOSURE.into(),
                            error: Some(error.to_string()),
                            ..WorkerResult::default()
                        },
                    };
                    if result.usage.as_ref().is_some_and(truthy) {
                        response.usage.clone_from(&result.usage);
                    }
                    self.flush(out, &mut response).await?;
                    for id in response.open_calls.clone() {
                        if !response.results.contains_key(&id) {
                            let output = "CLI ended without a tool result; its outcome is unknown".into();
                            self.finish_result(out, &mut response, &id, output, true).await?;
                        }
                    }
                    if !held.is_empty() {
                        held.push_back(Item::Done(Ok(result)));
                        continue;
                    }
                    return self.finish(out, &mut response, result, resume).await;
                }
            };
            let data = &event.data;
            match event.kind.as_str() {
                "wire" => {
                    let raw = match &event.raw {
                        Some(raw) if !raw.is_empty() => json!(String::from_utf8_lossy(raw)),
                        _ => data.clone(),
                    };
                    out.stream(Event::WireEvent {
                        name: self.pid.clone(),
                        data: json!({"raw": raw, "context_complete": false}),
                    })
                    .await?;
                }
                "init" if truthy(&data["conversation_id"]) => {
                    // An interrupted turn returns no result, so the CLI session id is stored as soon as it is known.
                    self.worker.insert("session_id".into(), data["conversation_id"].clone());
                    out.send(state(&self.worker)).await?;
                }
                "launch" => {
                    set(&mut self.worker, data);
                    self.record(data).await;
                    out.send(state(&self.worker)).await?;
                }
                "process" => {
                    // Save the session row (session id included) before updating the crash-recovery record.
                    set(&mut self.worker, data);
                    out.send(state(&self.worker)).await?;
                    self.record(data).await;
                }
                "notice" => add_note(&mut self.worker, data["text"].clone()),
                "subagent" => {
                    let mut entry = data.as_object().cloned().unwrap_or_default();
                    let parent = entry.shift_remove("tool_use_id").map(|v| py_str(&v)).unwrap_or_default();
                    response.sidechains.insert(parent, Value::Object(entry));
                }
                "context" => {
                    self.flush(out, &mut response).await?;
                    let part = Text {
                        text: py_str(&data["text"]),
                        origin: Some(self.pid.clone()),
                        raw: data.get("raw").filter(|r| !r.is_null()).cloned(),
                        ..Text::default()
                    };
                    self.save(out, Role::User, vec![Part::Text(part)]).await?;
                }
                "assistant" => {
                    let key = data["message_id"].clone();
                    if response.active && response.key != key {
                        self.flush(out, &mut response).await?;
                    }
                    // An entry taken from the queue keeps its place at the front.
                    if from_held && response.unanswered() {
                        held.push_front(Item::Event(event));
                        continue;
                    }
                    if !from_held && (!held.is_empty() || response.unanswered()) {
                        held.push_back(Item::Event(event));
                        continue;
                    }
                    response.key = key;
                    Self::begin(out, &mut response).await?;
                    if truthy(&data["usage"]) {
                        response.usage = Some(data["usage"].clone());
                    }
                    self.blocks(out, &mut response, data).await?;
                }
                "text" => {
                    if !response.open_calls.is_empty() && response.unanswered() {
                        return Err(provider("agy emitted another response before its tool results"));
                    }
                    Self::begin(out, &mut response).await?;
                    let delta = py_str(&data["text"]);
                    response.streamed.push_str(&delta);
                    out.stream(Event::TextDelta { text: delta }).await?;
                }
                "tool.start" => {
                    Self::begin(out, &mut response).await?;
                    let name = py_str(&data["name"]);
                    let input = data.get("input").cloned().unwrap_or_else(|| json!({}));
                    let call = ToolCall {
                        id: self.call_id(data),
                        arguments: py_dumps(&input, &PyOptions::default()),
                        origin: Some(self.pid.clone()),
                        raw: Some(json!({"entry": data, "display": display_tool(&name)})),
                        name,
                    };
                    self.announce(out, &call).await?;
                    out.part(&mut response, Part::ToolCall(call)).await?;
                }
                kind @ ("tool.end" | "tool.result") => {
                    self.flush(out, &mut response).await?;
                    let id = if kind == "tool.end" { self.call_id(data) } else { py_str(&data["id"]) };
                    let mut output = match data.get("output") {
                        None => String::new(),
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => py_dumps(other, &PyOptions::default()),
                    };
                    if truthy(&data["error"]) {
                        output.push('\n');
                        output.push_str(&py_str(&data["error"]));
                    }
                    let is_error = data.get("is_error").map_or_else(|| data["state"] != "DONE", truthy);
                    self.finish_result(out, &mut response, &id, output, is_error).await?;
                }
                "result" => response.usage = Some(data["usage"].clone()),
                _ => {}
            }
        }
    }

    fn call_id(&self, data: &Value) -> String {
        match data["id"].as_str().filter(|s| !s.is_empty()) {
            Some(id) => id.into(),
            None => format!("{}:agy:{}", self.turn_id, py_str(&data["index"])),
        }
    }

    async fn announce(&self, out: &Out, call: &ToolCall) -> Result<(), AgentError> {
        out.stream(Event::ToolCallStarted { id: call.id.clone(), name: call.name.clone() }).await?;
        out.stream(Event::ToolArgsDelta { id: call.id.clone(), delta: call.arguments.clone() }).await
    }

    /// The content blocks of one Claude assistant entry.
    async fn blocks(&mut self, out: &Out, response: &mut Response, data: &Value) -> Result<(), AgentError> {
        let origin = Some(self.pid.clone());
        let raw = data.get("raw").filter(|r| !r.is_null()).cloned();
        for block in data["parts"].as_array().into_iter().flatten().filter(|b| b.is_object()) {
            if !response.seen_parts.insert(py_dumps(block, &PyOptions::default().sorted())) {
                continue;
            }
            let field = |key: &str, missing: &str| block.get(key).map_or_else(|| missing.to_owned(), py_str);
            let part = match block["type"].as_str() {
                Some("text") => {
                    let text = field("text", "");
                    response.last_text.clone_from(&text);
                    out.stream(Event::TextDelta { text: text.clone() }).await?;
                    Part::Text(Text { text, origin: origin.clone(), raw: raw.clone(), ..Text::default() })
                }
                Some("thinking") => {
                    let summary = field("thinking", "");
                    out.stream(Event::ReasoningDelta { text: summary.clone() }).await?;
                    Part::Reasoning(Reasoning { summary, origin: origin.clone(), raw: raw.clone() })
                }
                Some("tool_use") => {
                    let name = field("name", "None");
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    let call = ToolCall {
                        id: field("id", "None"),
                        arguments: py_dumps(&input, &PyOptions::default()),
                        origin: origin.clone(),
                        raw: Some(json!({"entry": raw, "display": display_tool(&name)})),
                        name,
                    };
                    self.announce(out, &call).await?;
                    Part::ToolCall(call)
                }
                _ => {
                    let kind = py_value_repr(&block["type"]);
                    add_note(&mut self.worker, format!("Claude block {kind} is wire-only").into());
                    continue;
                }
            };
            out.part(response, part).await?;
        }
        Ok(())
    }

    /// Durable pid + start time + CLI session for recovery and orphan offers; a failure never fails the turn.
    async fn record(&mut self, data: &Value) {
        let Some(pid) = data["pid"].as_i64() else { return };
        let session = match data["session_id"].as_str().filter(|s| !s.is_empty()) {
            Some(session) => json!(session),
            None => self.worker.get("session_id").cloned().unwrap_or(Value::Null),
        };
        let record = json!({"pid": pid, "provider": self.pid, "directory": self.workspace.to_string_lossy(),
            "transport": self.worker.get("transport"), "cli_session": session,
            "transcript_path": data["transcript_path"]});
        let (records, turn) = (self.records.clone(), self.turn_id.clone());
        let written = tokio::task::spawn_blocking(move || {
            let mut ordered =
                Map::from_iter([("pid".to_owned(), json!(pid)), ("started".to_owned(), json!(process_start(pid)))]);
            ordered.extend(record.as_object().cloned().unwrap_or_default());
            records.write(&turn, &ordered)
        })
        .await;
        if !matches!(written, Ok(Ok(()))) {
            add_note(&mut self.worker, "worker record could not be written; orphan cleanup cannot be offered".into());
        }
    }

    async fn finish(
        &mut self,
        out: &Out,
        response: &mut Response,
        result: WorkerResult,
        resume: Option<&str>,
    ) -> Result<(), AgentError> {
        // ACP text is delivered as `text` events. Replaying the bounded WorkerResult text would persist the answer
        // twice (and a clipped prefix) when the full deltas were already flushed.
        let acp = self.worker.get("transport").is_some_and(|t| t == ACP_TRANSPORT);
        if !result.text.is_empty() && result.text != response.last_text && !acp {
            Self::begin(out, response).await?;
            response.streamed.clone_from(&result.text);
            response.usage.clone_from(&result.usage);
            self.flush(out, response).await?;
        }
        if let Some(usage) = usage_event(response.usage.take().as_ref()) {
            out.stream(Event::Usage(usage)).await?;
        }
        self.records.clear(&self.turn_id);
        // A result built from an error carries no CLI identity; keep what `process`/`init` recorded so the next
        // turn resumes the same CLI context instead of silently starting a blank one.
        let kept = |value: Option<&str>, key: &str| match value.filter(|v| !v.is_empty()) {
            Some(value) => json!(value),
            None => self.worker.get(key).cloned().unwrap_or(Value::Null),
        };
        let mut session = kept(result.session_id.as_deref(), "session_id");
        if !truthy(&session) {
            session = json!(resume);
        }
        let transcript = kept(result.transcript_path.as_deref(), "transcript_path");
        let fingerprint = kept(result.policy_fingerprint.as_deref(), "policy_fingerprint");
        let mut notes: Vec<Value> = self.worker.get("notes").and_then(Value::as_array).cloned().unwrap_or_default();
        notes.extend(result.notes.iter().map(|n| json!(n)));
        let mut unique = HashSet::new();
        notes.retain(|n| unique.insert(n.to_string()));
        set(
            &mut self.worker,
            &json!({"status": result.status, "session_id": session, "transcript_path": transcript,
                    "policy_fingerprint": fingerprint, "usage": result.usage, "error": result.error,
                    "diagnostics": result.diagnostics, "notes": notes, "denied_actions": result.denied_actions}),
        );
        out.send(state(&self.worker)).await?;
        if result.status != "completed" {
            let error = result.error.filter(|e| !e.is_empty());
            return Err(provider(error.unwrap_or_else(|| "External worker failed".into())));
        }
        out.send(AgentEvent::TurnEnd { steps: response.step }).await
    }
}
