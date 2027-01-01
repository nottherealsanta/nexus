//! runtime.py 4559-5230: sub agents, forks, messaging.
//!
//! Report routes are serialized with handoff route moves. A route is cleared durably before a
//! report is published, so a restart never delivers it twice.

use std::collections::HashSet;
use std::sync::Weak;
use std::time::{SystemTime, UNIX_EPOCH};

use nx_base::compat::{py_repr, py_strip};
use nx_base::json::{PyOptions, loads, py_dumps, py_float_repr};
use nx_types::{
    CoreError, EventSink, Message, Part, Publish, Role, Session, StoredMessage, Text, ToolError, ToolSpec,
    snapshot as snapshots,
};
use serde_json::{Map, Value, json};

use crate::Runtime;
use crate::agent_loop::TOOL_BUDGET_STOP;
use crate::common::strings;
use crate::prompt::Prompt;
use crate::registry::{MAX_DEPTH, effective_tool_names};

const MAX_ESCALATIONS: usize = 5;
const MAX_ESCALATION_FIELD: usize = 600;
const CHILD_RESULT_CHARS: usize = 30_000;
const FORK_RESULT_CHARS: usize = 4_000;
const FORK_MAX_STEPS: usize = 16;
const FORK_MAX_CALLS: usize = 100;
const FORK_MAX_SECONDS: u64 = 180;
const FORK_MIN_FREE: f64 = 0.10;
const TITLE_CHARS: usize = 60;

fn fork_marker(parent_id: &str, steps: i64) -> String {
    format!(
        "[Nexus fork] You are a fork of session {parent_id}. It is read-only: `edit`, `write`, `patch`, MCP tools \
         that may change state, and workspace changes are refused, and you may run only shell commands that change \
         no files. Your Python kernel is private; do not borrow other kernels. Do only the task below, in at most \
         {steps} steps (the last one is your report, without tools), {FORK_MAX_CALLS} total tool calls (including \
         nested calls), and {FORK_MAX_SECONDS} seconds before tools are disabled. Then give a dense report of at \
         most {} characters: findings first, then anything unverified.\n\nTask: ",
        comma(FORK_RESULT_CHARS as i64)
    )
}

const REJECTED: [i64; 7] = [400, 401, 402, 403, 404, 413, 422];

fn tool_error(error: impl std::fmt::Display) -> ToolError {
    ToolError::new(error.to_string())
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => n.to_string(),
        other => py_dumps(other, &PyOptions::compact().unicode()),
    }
}

fn is_fork(session: &Session) -> bool {
    session.fork_info().is_some_and(|info| info.as_object().is_some_and(|map| !map.is_empty()))
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn collapse(text: &str) -> String {
    text.split(is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `failure_advice`: the provider's own reason for a failed child turn, and whether resuming can help.
fn failure_advice(error: &Value) -> (String, String) {
    if error.get("kind").and_then(Value::as_str) != Some("provider") {
        return (String::new(), String::new());
    }
    let Some(status) = error.get("status").and_then(Value::as_i64) else {
        return (String::new(), String::new());
    };
    let mut reason = String::new();
    if let Some(body) = error.get("body").and_then(Value::as_str).map(py_strip).filter(|b| !b.is_empty()) {
        let data: Value = match loads(body) {
            Ok(data) => data,
            Err(_) => {
                let first = body.lines().next().unwrap_or_default();
                Value::String(first.to_owned())
            }
        };
        let inner = match &data {
            Value::Object(map) => map.get("error").cloned().unwrap_or_else(|| data.clone()),
            other => other.clone(),
        };
        match &inner {
            Value::Object(map) => {
                let code =
                    map.get("code").filter(|v| truthy(Some(v))).or_else(|| map.get("type").filter(|v| truthy(Some(v))));
                let text = map.get("message");
                let parts: Vec<String> = code.into_iter().chain(text).filter(|v| truthy(Some(v))).map(py_str).collect();
                reason = parts.join(": ");
            }
            Value::String(text) => reason = text.clone(),
            _ => {}
        }
        reason = collapse(&reason).chars().take(240).collect();
    }
    let advice = if REJECTED.contains(&status) {
        " The provider rejected the request itself, so resuming this sub agent on the same model will most \
         likely fail the same way; fix the cause (a different model, signing in again, a smaller request) or do \
         the work yourself."
    } else if status == 429 {
        " The provider is rate- or usage-limited; resuming works only once the limit resets, or on another model."
    } else {
        ""
    };
    let reason = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
    (reason, advice.to_owned())
}

fn elapsed(seconds: f64) -> String {
    let total = seconds.max(0.0) as i64;
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        format!("{}h {:02}m", total / 3600, (total % 3600) / 60)
    }
}

fn tool_duration(seconds: f64) -> String {
    if seconds < 60.0 { format!("{:.1}s", seconds.max(0.0)) } else { elapsed(seconds) }
}

fn tool_call_text(name: &str, arguments: &Value) -> String {
    let data = match arguments {
        Value::String(text) => loads(text).unwrap_or_else(|_| Value::String(text.clone())),
        other => other.clone(),
    };
    let summary = match &data {
        Value::Object(map) => {
            if name == "bash" && map.get("command").and_then(Value::as_str).is_some() {
                map["command"].as_str().unwrap_or_default().to_owned()
            } else if matches!(name, "edit" | "read" | "write") && map.get("path").and_then(Value::as_str).is_some() {
                map["path"].as_str().unwrap_or_default().to_owned()
            } else {
                py_dumps(&data, &PyOptions::compact().unicode())
            }
        }
        Value::String(text) => text.clone(),
        other => py_str(other),
    };
    let summary = collapse(&summary);
    let summary: String = if summary.chars().count() > 120 {
        format!("{}…", summary.chars().take(119).collect::<String>())
    } else {
        summary
    };
    if summary.is_empty() {
        name.to_owned()
    } else if name == "bash" {
        format!("{name} `{summary}`")
    } else {
        format!("{name} {summary}")
    }
}

fn clip_answer(answer: &str) -> String {
    let lines = nx_tools::py::splitlines(answer);
    let mut clipped = lines.len() > 5;
    let mut text = lines.iter().take(5).copied().collect::<Vec<_>>().join("\n");
    if text.chars().count() > 600 {
        text = text.chars().take(599).collect();
        clipped = true;
    }
    if clipped && text.chars().count() >= 600 {
        text = text.chars().take(599).collect();
    }
    if clipped {
        text.push('…');
    }
    text
}

fn token_total(count: i64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M tokens", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k tokens", count as f64 / 1_000.0)
    } else {
        format!("{count} tokens")
    }
}

fn comma(number: i64) -> String {
    let digits = number.unsigned_abs().to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if number < 0 { format!("-{out}") } else { out }
}

/// Interrupts the child if the waiting parent's tool future is cancelled, as Python's CancelledError handler does.
struct WaitGuard {
    runtime: Weak<Runtime>,
    child: String,
    parent: String,
    armed: bool,
}

impl WaitGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(runtime) = self.runtime.upgrade() else { return };
        let child = self.child.clone();
        let parent = self.parent.clone();
        let keep = runtime.state().kept_interrupts.contains(&parent);
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        handle.spawn(async move {
            if keep {
                if let Err(error) = runtime.route_kept_wait_report(&child, &parent).await {
                    tracing::error!("routing kept sub agent {child}'s report failed: {error}");
                }
                return;
            }
            let target =
                runtime.continuation_head(&child).ok().flatten().map(|s| s.id).unwrap_or_else(|| child.clone());
            let _ = runtime.interrupt(&target, None).await;
        });
    }
}

impl Runtime {
    /// Construct the live session tool schema for the parent's current launchable agents.
    pub fn session_tool(&self, parent: &Session) -> Result<ToolSpec, CoreError> {
        let project = self.project(&parent.project_id)?;
        let found = self.agents(Some(&project.path))?;
        let launchable: Vec<String> = found.find(&parent.agent).map(|spec| found.launchable(spec)).unwrap_or_default();
        let records: Vec<Value> =
            launchable.iter().filter_map(|n| found.find(n)).map(snapshots::agent_summary).collect();
        let definition = crate::registry::session_definition(&Value::Array(records));
        Ok(ToolSpec {
            name: "session".into(),
            description: definition["description"].as_str().unwrap_or_default().to_owned(),
            parameters: definition["parameters"].clone(),
        })
    }

    /// Launch a named child or a bounded fork.
    pub async fn launch(
        &self,
        parent_id: &str,
        args: &Value,
        call_id: Option<&str>,
        wait_default: bool,
    ) -> Result<String, ToolError> {
        self._launch(parent_id, args, call_id, wait_default).await
    }

    /// Make a read-only child with the parent's settled conversation prefix.
    pub async fn fork(
        &self,
        parent: &Session,
        prompt: &str,
        title: Option<&str>,
        call_id: Option<&str>,
        btw: bool,
        max_steps: usize,
    ) -> Result<Session, CoreError> {
        self._fork(parent, prompt, title, call_id, btw, max_steps).await
    }

    /// How messages from the agent that launched this child are labelled in its timeline.
    pub fn agent_origin(&self, launcher_id: &str) -> Result<String, CoreError> {
        self._agent_origin(launcher_id)
    }

    /// Send a follow-up to a child owned by the requesting session.
    pub async fn message_child(&self, parent_id: &str, args: &Value) -> Result<String, ToolError> {
        self._message_child(parent_id, args).await
    }

    /// List direct and carried sub agents.
    pub fn list_children(&self, parent_id: &str) -> Result<String, ToolError> {
        self._list_children(parent_id)
    }

    /// Inspect one child and its recent activity.
    pub fn inspect_child(&self, parent_id: &str, args: &Value) -> Result<String, ToolError> {
        self._inspect_child(parent_id, args)
    }

    /// Record a block for the parent; escalation grants no access and asks the user nothing.
    pub fn escalate(&self, child: &Session, args: &Value) -> Result<String, ToolError> {
        let mut fields = Vec::with_capacity(2);
        for key in ["needed", "why"] {
            let value = args
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !py_strip(s).is_empty())
                .ok_or_else(|| ToolError::new("escalate needs non-empty 'needed' and 'why'"))?;
            fields.push(collapse(value).chars().take(MAX_ESCALATION_FIELD).collect::<String>());
        }
        let mut state = self.state();
        let recorded = state.escalations.entry(child.id.clone()).or_default();
        if recorded.len() >= MAX_ESCALATIONS {
            return Err(ToolError::new(format!(
                "escalation limit reached ({MAX_ESCALATIONS}); stop and report what you have"
            )));
        }
        recorded.push(format!("{} (why: {})", fields[0], fields[1]));
        drop(state);
        self.bus
            .publish(
                "session.escalated",
                json!({"needed": fields[0], "why": fields[1], "parent_id": child.parent_id}),
                Publish::session(&child.id),
            )
            .map_err(tool_error)?;
        Ok("Escalation recorded for the agent that launched you. It grants nothing. Stop now and give a final \
            report: what you finished, what is left, and what you need."
            .to_owned())
    }

    /// Consume escalation blocks for a finished child report.
    pub fn attention(&self, child_id: &str) -> String {
        let blocks = self.state().escalations.shift_remove(child_id).unwrap_or_default();
        if blocks.is_empty() {
            return String::new();
        }
        format!(
            "\n\nAttention: a sub agent reported it is blocked. You are the escalation point: resolve what you can \
             (then send that sub agent a follow-up with `message_session`), and ask the user for anything only they \
             can decide. The sub agent does not wait for an answer.\n{}",
            blocks.iter().map(|b| format!("- {b}")).collect::<Vec<_>>().join("\n")
        )
    }

    /// Label child tool results as a fork or named agent.
    pub fn child_label(child: &Session) -> String {
        if is_fork(child) { "fork".to_owned() } else { format!("agent {}", child.agent) }
    }

    pub(crate) fn resume_hint(&self, parent_id: Option<&str>, child_id: &str) -> Result<String, CoreError> {
        let Some(parent_id) = parent_id else { return Ok(String::new()) };
        let Some(parent) = self.read_db(|db| db.session(parent_id))? else { return Ok(String::new()) };
        let snapshot = self.snapshot_for(&parent)?;
        if !strings(&snapshot["tools"]).iter().any(|t| t == nx_config::agents::MESSAGE_TOOL) {
            return Ok(String::new());
        }
        Ok(format!(
            " It is idle and keeps its conversation. To resume or redirect this work, send it a message with \
             `message_session` (session {child_id}) instead of starting a new sub agent, unless its context is \
             already large; drop the work only if the user says so."
        ))
    }

    /// The newest request of a session that reported input tokens: `(model, input_tokens)`.
    fn latest_measured_request(&self, session_id: &str) -> Result<Option<(Option<String>, i64)>, CoreError> {
        let turns = self.read_db(|db| db.turns_for_session(session_id))?;
        for turn in turns.iter().rev() {
            let Some(id) = turn["id"].as_str() else { continue };
            let requests = self.read_db(|db| db.requests_for_turn(id))?;
            for request in requests.iter().rev() {
                if let Some(input) = request["usage"]["input"].as_i64() {
                    let model = request["model"].as_str().map(str::to_owned);
                    return Ok(Some((model, input)));
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn child_size_parts(&self, child_id: &str) -> Result<Option<(usize, Option<u8>, bool)>, CoreError> {
        let turns = self.read_db(|db| db.turns_for_session(child_id))?;
        let mut steps = 0usize;
        for turn in &turns {
            if let Some(id) = turn["id"].as_str() {
                steps += self.read_db(|db| db.requests_for_turn(id))?.len();
            }
        }
        let Some((model, used)) = self.latest_measured_request(child_id)? else { return Ok(None) };
        drop(turns);
        let window = model.as_deref().and_then(Runtime::cached_window_for).filter(|w| *w != 0);
        let percent = window.map(|window| {
            let value = (used as f64) * 100.0 / (window as f64);
            value.round_ties_even().clamp(0.0, 100.0) as u8
        });
        Ok(Some((steps, percent, window.is_some())))
    }

    pub(crate) fn child_size(&self, child_id: &str) -> Result<String, CoreError> {
        let Some((count, percent, window_known)) = self.child_size_parts(child_id)? else {
            return Ok(String::new());
        };
        let step_word = if count == 1 { "step" } else { "steps" };
        let steps = format!("{count} {step_word}");
        let descendants = self.read_db(|db| db.descendants(child_id))?;
        let mut subtree = String::new();
        if !descendants.is_empty() {
            let mut tokens = 0i64;
            for id in std::iter::once(child_id.to_owned()).chain(descendants.iter().map(|c| c.id.clone())) {
                let usage = self.read_db(|db| db.session_usage(&id))?;
                for model in usage["models"].as_object().into_iter().flat_map(|m| m.values()) {
                    tokens += model["input"].as_i64().unwrap_or(0);
                }
            }
            subtree = format!("; with its sub agents {}", token_total(tokens));
        }
        if !window_known {
            return Ok(format!("\n\n[Sub agent size: {steps}; context window unknown{subtree}]"));
        }
        Ok(format!("\n\n[Sub agent size: context {}% full, {steps}{subtree}]", percent.unwrap_or(0)))
    }

    /// The child launched by a particular `session` tool call, if still present.
    pub(crate) fn child_for_call(&self, parent_id: &str, call_id: &str) -> Result<Option<Session>, CoreError> {
        let children = self.read_db(|db| db.children(parent_id, "include"))?;
        let Some(child) = children.into_iter().find(|c| c.parent_call_id.as_deref() == Some(call_id)) else {
            return Ok(None);
        };
        Ok(Some(self.continuation_head(&child.id)?.unwrap_or(child)))
    }

    /// The newest session in a continuation chain.
    pub(crate) fn continuation_head(&self, session_id: &str) -> Result<Option<Session>, CoreError> {
        let Some(mut session) = self.read_db(|db| db.session(session_id))? else { return Ok(None) };
        let mut seen = HashSet::from([session.id.clone()]);
        loop {
            let Some(newer_id) = self.read_db(|db| db.continuation_of(&session.id))? else {
                return Ok(Some(session));
            };
            if !seen.insert(newer_id.clone()) {
                return Ok(Some(session));
            }
            let Some(newer) = self.read_db(|db| db.session(&newer_id))? else { return Ok(Some(session)) };
            session = newer;
        }
    }

    /// Direct children and carried children from continued-from ancestors, as continuation heads.
    pub(crate) fn owned_children(&self, parent_id: &str) -> Result<Vec<Session>, CoreError> {
        let mut candidates = self.read_db(|db| db.children(parent_id, "include"))?;
        let mut chain = HashSet::from([parent_id.to_owned()]);
        let mut ancestors = Vec::new();
        let mut previous = self.read_db(|db| db.session(parent_id))?.and_then(|current| current.continued_from);
        while let Some(prev) = previous.clone().filter(|p| !chain.contains(p)) {
            chain.insert(prev.clone());
            let Some(ancestor) = self.read_db(|db| db.session(&prev))? else { break };
            previous = ancestor.continued_from.clone();
            ancestors.push(ancestor);
        }
        for ancestor in &ancestors {
            for child in self.read_db(|db| db.children(&ancestor.id, "include"))? {
                if !child.carried_to.as_ref().is_some_and(|c| !c.is_empty() && chain.contains(c)) {
                    continue;
                }
                candidates.push(child);
            }
        }
        let mut children = Vec::new();
        let mut seen = HashSet::new();
        for child in candidates {
            let Some(head) = self.continuation_head(&child.id)? else { continue };
            if seen.contains(&head.id) {
                continue;
            }
            let owned = head.parent_id.as_deref() == Some(parent_id)
                || head.carried_to.as_ref().is_some_and(|c| !c.is_empty() && chain.contains(c));
            if !owned {
                continue;
            }
            seen.insert(head.id.clone());
            children.push(head);
        }
        children.sort_by(|a, b| {
            a.created.partial_cmp(&b.created).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.id.cmp(&b.id))
        });
        Ok(children)
    }

    /// Resolve a child id, allowing carried children owned through a continuation chain.
    pub(crate) fn owned_child(&self, parent_id: &str, child_id: &str) -> Result<Option<Session>, CoreError> {
        let Some(child) = self.read_db(|db| db.session(child_id))? else { return Ok(None) };
        let Some(head) = self.continuation_head(&child.id)? else { return Ok(None) };
        if head.parent_id.as_deref() == Some(parent_id) {
            return Ok(Some(head));
        }
        Ok(self.owned_children(parent_id)?.into_iter().find(|item| item.id == head.id))
    }

    /// Format the final result of a completed child.
    pub(crate) fn child_report(&self, child_id: &str) -> Result<String, CoreError> {
        self._child_report(child_id)
    }

    /// The request body the next turn would send, with no new user message.
    pub fn context(&self, session_id: &str) -> Result<Value, CoreError> {
        let session = self.session(session_id)?;
        if session.kind == "manager" {
            return Err(CoreError::Invalid("the Manager is not available in this build of Nexus yet".into()));
        }
        if self.worker_ref(&session)?.is_some() {
            let agent = self.external_agent(&session, "")?;
            let provider = nx_workers::registry::ExternalProvider { name: agent.pid.clone() };
            return nx_types::Provider::body(&provider, &agent.request()).map_err(CoreError::from);
        }
        let live: crate::assembly::LiveMessages = Default::default();
        let built = self.agent(&session, &live)?;
        let agent = built.agent;
        let history = self.read_db(|db| db.context_messages(session_id))?;
        let messages = history.into_iter().map(|m| self.render_media_owned(m, &agent.model)).collect();
        let tools = agent.tools.values().map(|t| t.spec().clone()).collect();
        let request = nx_types::Request {
            model: agent.model.clone(),
            instructions: agent.instructions.clone(),
            messages,
            tools,
            reasoning_effort: agent.reasoning_effort.clone(),
            conversation_id: Some(agent.conversation_id.clone()),
            thread_id: agent.thread_id.clone(),
            direct: None,
        };
        agent.provider.body_owned(request).map_err(CoreError::from)
    }

    /// The model's context window from the current catalog; catalog failures are unknown windows.
    pub async fn window_for(&self, model: &str) -> Option<i64> {
        let (provider, model_id) = nx_llm::hub::split_ref(model).ok()?;
        let (data, _) = nx_llm::catalog::load(false).await.ok()?;
        nx_llm::catalog::models_for(&data, &provider)
            .into_iter()
            .find(|item| item.id == model_id)
            .and_then(|item| item.context)
    }

    /// The cached catalog window only; this synchronous path never downloads the catalog.
    pub(crate) fn cached_window_for(model: &str) -> Option<i64> {
        let (provider, model_id) = nx_llm::hub::split_ref(model).ok()?;
        let path = nx_llm::catalog::cache_path()?;
        let data: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        nx_llm::catalog::models_for(&data, &provider)
            .into_iter()
            .find(|item| item.id == model_id)
            .and_then(|item| item.context)
    }

    /// Input token count from the newest request reporting usage, if it used this model.
    pub fn measured_input(&self, session_id: &str, model: &str) -> Result<Option<i64>, CoreError> {
        let Some((found_model, tokens)) = self.latest_measured_request(session_id)? else { return Ok(None) };
        Ok((found_model.as_deref() == Some(model)).then_some(tokens))
    }

    fn _session_tool(&self, _parent: &Session) -> Result<Value, CoreError> {
        let spec = self.session_tool(_parent)?;
        Ok(snapshots::tool_record(&spec))
    }

    /// Launch a named child or a bounded fork.
    pub(crate) async fn _launch(
        &self,
        parent_id: &str,
        args: &Value,
        call_id: Option<&str>,
        wait_default: bool,
    ) -> Result<String, ToolError> {
        let parent = self.session(parent_id).map_err(tool_error)?;
        if is_fork(&parent) {
            return Err(ToolError::new(
                "refused: a fork cannot launch subagents or forks (`session` and `fork` are unavailable inside a \
                 fork). Do the task yourself with your own tools and report back to the session that forked you.",
            ));
        }
        let depth = self.depth(&parent).map_err(tool_error)?;
        if depth >= MAX_DEPTH {
            return Err(ToolError::new(
                "refused: sub agents of sub agents cannot launch (at most two levels below the root)",
            ));
        }
        let project = self.project(&parent.project_id).map_err(tool_error)?;
        let found = self.agents(Some(&project.path)).map_err(tool_error)?;
        let parent_spec = found.find(&parent.agent);
        if depth > 0 {
            let snapshot = self.snapshot_for(&parent).map_err(tool_error)?;
            let control = strings(&snapshot["control"]);
            let tool = if args.get("agent").and_then(Value::as_str) == Some(nx_config::agents::FORK_AGENT) {
                nx_config::agents::FORK_TOOL
            } else {
                "session"
            };
            if !control.iter().any(|c| c == tool) {
                return Err(ToolError::new(format!(
                    "refused: {} is a sub agent and may not use `{tool}`",
                    parent.agent
                )));
            }
        }
        if !args.get("prompt").and_then(Value::as_str).is_some_and(|s| !py_strip(s).is_empty()) {
            return Err(ToolError::new("prompt must be a non-empty string"));
        }
        let Some(agent) = args.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return Err(ToolError::new(
                "agent must be a non-empty string; choose one of the sub agent names in the tool schema",
            ));
        };
        let allowed: Vec<String> = parent_spec.map(|spec| found.launchable(spec)).unwrap_or_default();
        if agent != nx_config::agents::FORK_AGENT && found.find(agent).is_some() && !allowed.iter().any(|a| a == agent)
        {
            let options = if allowed.is_empty() { "no agents".to_owned() } else { allowed.join(" or ") };
            return Err(ToolError::new(format!(
                "refused: {} may launch {options}, not {}",
                parent.agent,
                py_repr(agent)
            )));
        }
        let wait = match args.get("wait") {
            Some(Value::Bool(false)) => false,
            Some(_) => true,
            None => wait_default,
        };
        let share_kernel = match args.get("share_kernel") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(ToolError::new("share_kernel must be a boolean")),
        };
        if share_kernel {
            if agent == nx_config::agents::FORK_AGENT {
                return Err(ToolError::new("`fork` does not take share_kernel; a fork has a private kernel"));
            }
            if !wait {
                return Err(ToolError::new(
                    "share_kernel requires wait=true; a background sub agent cannot share your kernel",
                ));
            }
            let snapshot = self.snapshot_for(&parent).map_err(tool_error)?;
            if !effective_tool_names(&snapshot, &parent, None).iter().any(|n| n == "code") {
                return Err(ToolError::new("refused: this session has no `code` tool, so it has no kernel to share"));
            }
        }
        let directory = match args.get("directory") {
            None => None,
            Some(_) if agent == nx_config::agents::FORK_AGENT => {
                return Err(ToolError::new("`fork` does not take directory"));
            }
            Some(directory) => {
                let target = self.resolve_session_directory(directory, &parent.directory).map_err(tool_error)?;
                Some(target.to_string_lossy().into_owned())
            }
        };
        let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or_default();
        let title = args.get("title").and_then(Value::as_str).filter(|t| !t.is_empty());
        let child = if agent == nx_config::agents::FORK_AGENT {
            let max_steps = match args.get("max_steps") {
                None => FORK_MAX_STEPS,
                Some(Value::Bool(_)) => {
                    return Err(ToolError::new(format!("max_steps must be an integer from 1 to {FORK_MAX_STEPS}")));
                }
                Some(value) => match value.as_u64().filter(|v| (1..=FORK_MAX_STEPS as u64).contains(v)) {
                    Some(steps) => steps as usize,
                    None => {
                        return Err(ToolError::new(format!("max_steps must be an integer from 1 to {FORK_MAX_STEPS}")));
                    }
                },
            };
            self._fork(&parent, prompt, title, call_id, false, max_steps).await.map_err(tool_error)?
        } else {
            let mut disabled = parent.disabled();
            disabled.sort();
            let fields = nx_types::NewSession {
                title: title.map(str::to_owned),
                model: None,
                permission: Some(parent.permission.clone()),
                agent: Some(agent.to_owned()),
                parent: Some(parent.clone()),
                parent_call_id: call_id.map(str::to_owned),
                launched_by: Some("agent".into()),
                disabled_tools: Some(disabled),
                directory,
                ..nx_types::NewSession::default()
            };
            self.create_session_ready(&project, fields, None, true).await.map_err(tool_error)?
        };
        let previous_kernel = self.kernels.main(&child.id);
        if share_kernel {
            let kernel = self.kernels.select(&parent.id, &parent.id, None).map_err(tool_error)?;
            self.kernels.set_main(&child.id, Some(kernel.id.clone()));
        } else if agent != nx_config::agents::FORK_AGENT {
            self.copy_kernel_for_child(&parent.id, &child).await;
        }
        let result = async {
            if !wait {
                self.route_report(&child.id, &parent.id).map_err(tool_error)?;
            }
            let text = if is_fork(&child) {
                let steps =
                    child.fork_info().and_then(|info| info["max_steps"].as_i64()).unwrap_or(FORK_MAX_STEPS as i64);
                format!("{}{prompt}", fork_marker(&parent.id, steps))
            } else {
                prompt.to_owned()
            };
            self.prompt(&child.id, Prompt { text, ..Prompt::default() }).map_err(tool_error)?;
            if !wait {
                return Ok(format!(
                    "Started sub agent {} ({}). Its answer will arrive as a message when it finishes and starts a \
                     new turn for you; continue with other work, or end your turn if there is none (do not sleep or \
                     poll).",
                    child.id,
                    Runtime::child_label(&child)
                ));
            }
            let mut current = child.clone();
            let mut seen = HashSet::new();
            let mut guard =
                WaitGuard { runtime: self.weak(), child: child.id.clone(), parent: parent.id.clone(), armed: true };
            loop {
                let handle = self.state().turns.get(&current.id).cloned();
                if let Some(handle) = handle {
                    let mut done = handle.done;
                    let _ = done.wait_for(|done| *done).await;
                }
                seen.insert(current.id.clone());
                let newer = self.continuation_head(&current.id).map_err(tool_error)?;
                let Some(newer) = newer.filter(|newer| newer.id != current.id && !seen.contains(&newer.id)) else {
                    break;
                };
                current = newer;
            }
            guard.disarm();
            drop(guard);
            self.child_report_with_shared(&current.id).await.map_err(tool_error)
        }
        .await;
        if share_kernel {
            self.kernels.set_main(&child.id, previous_kernel);
        }
        result
    }

    /// Create a read-only child with the parent's settled conversation prefix.
    pub(crate) async fn _fork(
        &self,
        parent: &Session,
        prompt: &str,
        title: Option<&str>,
        call_id: Option<&str>,
        btw: bool,
        max_steps: usize,
    ) -> Result<Session, CoreError> {
        if !(1..=FORK_MAX_STEPS).contains(&max_steps) {
            return Err(CoreError::Invalid(format!("max_steps must be an integer from 1 to {FORK_MAX_STEPS}")));
        }
        let parent = self.session(&parent.id)?;
        if self.worker_ref(&parent)?.is_some() {
            return Err(CoreError::conflict(
                "External workers cannot be forked: CLI context and tools cannot be made into a Nexus read-only fork",
            ));
        }
        if self.state().closing_sessions.contains(&parent.id) {
            return Err(CoreError::conflict("session is being deleted"));
        }
        if self.state().closing_projects.contains(&parent.project_id) {
            return Err(CoreError::conflict("project is being deleted"));
        }
        if parent.archived != 0 {
            return Err(CoreError::conflict(format!(
                "session {} is archived; unarchive it before creating a sub agent",
                parent.id
            )));
        }
        let mut snapshot = self.snapshot_for(&parent)?;
        let model = self.resolve_model(&parent, &snapshot["agent"])?.0;
        if model.is_empty() {
            return Err(CoreError::Invalid("no model selected; choose one first".into()));
        }
        let effort = Runtime::resolve_effort(&parent, &snapshot, &model).0;
        let window = self.window_for(&model).await;
        if let Some(window) = window.filter(|w| *w != 0) {
            let body = self.context(&parent.id)?;
            let measured = self.measured_input(&parent.id, &model)?;
            let budget = nx_llm::counting::budget(&body, Some(window), measured);
            let used = budget["used"].as_i64().unwrap_or(0);
            if ((window - used) as f64) < window as f64 * FORK_MIN_FREE {
                return Err(CoreError::Tool(format!(
                    "cannot fork: this session's context is about {} of {} tokens, which leaves less than 10% of the \
                     window for the fork's task. Launch a named sub agent with a complete brief instead.",
                    comma(used),
                    comma(window)
                )));
            }
        }
        let stored = self.read_db(|db| db.messages(&parent.id))?;
        let plain: Vec<Message> = stored.iter().map(|m| m.message.clone()).collect();
        let settled = nx_llm::oneshot::settled(&plain).len();
        let inherited: Vec<StoredMessage> = stored.into_iter().take(settled).collect();
        snapshot["origin"] = "fork".into();
        snapshot["created"] = now().into();
        let _ = self.session(&parent.id)?;
        if self.state().closing_sessions.contains(&parent.id) {
            return Err(CoreError::conflict("session is being deleted"));
        }
        let project = self.project(&parent.project_id)?;
        let title_text: String = match title.filter(|t| !t.is_empty()) {
            Some(title) => title.to_owned(),
            None => {
                let joined = collapse(prompt);
                joined.chars().take(TITLE_CHARS).collect()
            }
        };
        let mut info = Map::new();
        info.insert("parent_id".into(), parent.id.clone().into());
        info.insert("inherited".into(), inherited.len().into());
        if max_steps != FORK_MAX_STEPS && !btw {
            info.insert("max_steps".into(), max_steps.into());
        }
        if btw {
            let cache_key = parent
                .fork_info()
                .and_then(|info| {
                    info["cache_key"]
                        .as_str()
                        .filter(|k| !k.is_empty())
                        .or_else(|| info["parent_id"].as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| parent.id.clone());
            info.insert("btw".into(), true.into());
            info.insert("calls".into(), 0.into());
            info.insert("cache_key".into(), cache_key.into());
        }
        let mut disabled = parent.disabled();
        disabled.sort();
        let fields = nx_store::NewSession {
            title: title_text,
            agent: parent.agent.clone(),
            model,
            permission: parent.permission.clone(),
            effort,
            parent: if btw { None } else { Some(parent.clone()) },
            parent_call_id: call_id.map(str::to_owned),
            launched_by: "agent".into(),
            disabled_tools: disabled,
            snapshot: Some(snapshot),
            directory: Some(parent.directory.clone()),
            kind: if btw { "btw" } else { "user" }.into(),
            fork: Some(info.into()),
            inherit: inherited,
            ..nx_store::NewSession::new("", parent.agent.clone())
        };
        let child = self.write_db(|db| db.create_session(&project, fields))?;
        let data = self.session_json(&child)?;
        self.bus.apublish("session.created", data, Publish::session(&child.id)).await?;
        let count = child.fork_info().and_then(|info| info["inherited"].as_u64()).unwrap_or(0) as usize;
        let stored = self.read_db(|db| db.messages(&child.id))?;
        for item in stored.iter().take(count) {
            self.publish_message(&child.id, item)?;
        }
        self.copy_kernel_for_child(&parent.id, &child).await;
        Ok(child)
    }

    /// Give a newly launched child a lazy copy of its launcher's default kernel. Failures only log.
    pub(crate) async fn copy_kernel_for_child(&self, parent_id: &str, child: &Session) {
        if self.worker_ref(child).ok().flatten().is_some() {
            return;
        }
        let snapshot = match self.snapshot_for(child) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!("copying kernel for child {}: reading its snapshot failed: {error}", child.id);
                return;
            }
        };
        if !effective_tool_names(&snapshot, child, None).iter().any(|name| name == "code") {
            return;
        }
        let Some(kernel) = self.kernels.main(parent_id) else { return };
        self.kernels.copy_to_child(&kernel, &child.id).await;
    }

    /// The report line naming values the child or its descendants shared and that are still in the store.
    pub(crate) async fn shared_report_line(&self, child_id: &str) -> String {
        let Ok(child) = self.session(child_id) else { return String::new() };
        let Ok(root) = self.shared_store_root(&child) else { return String::new() };
        let Some(entries) = self.kernels.shared_entries(&root.id).await else { return String::new() };
        let mut writers = HashSet::from([child_id.to_owned()]);
        if let Ok(rows) = self.read_db(|db| db.descendants(child_id)) {
            writers.extend(rows.into_iter().map(|session| session.id));
        }
        let filtered: Vec<Value> = entries
            .into_iter()
            .filter(|entry| entry["writer"].as_str().is_some_and(|writer| writers.contains(writer)))
            .collect();
        if filtered.is_empty() {
            return String::new();
        }
        let total = filtered.len();
        let mut items: Vec<String> = filtered
            .iter()
            .take(20)
            .map(|entry| {
                let name = entry["name"].as_str().unwrap_or_default();
                let kind = entry["type"].as_str().unwrap_or_default();
                let size = entry["size"].as_u64();
                let detail = match size {
                    Some(count) if kind == "str" => {
                        format!("{kind}, {} characters", comma(count as i64))
                    }
                    Some(count) if kind == "list" || kind == "dict" => {
                        format!("{kind}, {} items", comma(count as i64))
                    }
                    _ => kind.to_owned(),
                };
                format!("{name} ({detail})")
            })
            .collect();
        if total > 20 {
            items.push(format!("and {} more", total - 20));
        }
        format!("shared: {}", items.join(", "))
    }

    pub(crate) async fn child_report_with_shared(&self, child_id: &str) -> Result<String, CoreError> {
        let mut report = self.child_report(child_id)?;
        let line = self.shared_report_line(child_id).await;
        if !line.is_empty() {
            report.push('\n');
            report.push_str(&line);
        }
        Ok(report)
    }

    /// How messages from the agent that launched this child are labelled in its timeline.
    pub(crate) fn _agent_origin(&self, launcher_id: &str) -> Result<String, CoreError> {
        let launcher = self.session(launcher_id)?;
        Ok(if launcher.parent_id.is_none() { "root agent" } else { "sub agent" }.to_owned())
    }

    /// Send a follow-up to a child owned by the requesting session.
    pub(crate) async fn _message_child(&self, parent_id: &str, args: &Value) -> Result<String, ToolError> {
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .filter(|s| !py_strip(s).is_empty())
            .ok_or_else(|| ToolError::new("message must be a non-empty string"))?;
        let mode = match args.get("mode") {
            None => "steer",
            Some(Value::String(mode)) if matches!(mode.as_str(), "steer" | "queue" | "interrupt") => mode.as_str(),
            Some(_) => return Err(ToolError::new("mode must be \"steer\", \"queue\" or \"interrupt\"")),
        };
        let child_id = args
            .get("session")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::new("session must be the id of a sub agent you launched"))?;
        if is_fork(&self.session(parent_id).map_err(tool_error)?) {
            return Err(ToolError::new(
                "refused: a fork cannot message other sessions. Do the task yourself and report back to the \
                 session that forked you.",
            ));
        }
        let Some(child) = self.owned_child(parent_id, child_id).map_err(tool_error)? else {
            return Err(ToolError::new(format!(
                "{child_id} is not a sub agent of this session; message only sub agents you launched"
            )));
        };
        let child_id = child.id.clone();
        let origin = self.agent_origin(parent_id).map_err(tool_error)?;
        if self.has_turn(&child_id) {
            if mode == "interrupt" {
                if self.worker_ref(&child).map_err(tool_error)?.is_some() {
                    return Err(ToolError::new(format!(
                        "external-worker sub agent {child_id} cannot be interrupted mid-turn; use mode \"queue\" to \
                         send it as the next turn"
                    )));
                }
                self.interrupt_prompt(
                    &child_id,
                    Prompt { text: message.to_owned(), via: Some(origin), ..Prompt::default() },
                    true,
                )
                .await
                .map_err(tool_error)?;
                self.route_report(&child_id, parent_id).map_err(tool_error)?;
                return Ok(format!(
                    "Interrupted sub agent {child_id} ({}); it started a new turn with your message. Its answer will \
                     arrive as a message when it finishes.",
                    Runtime::child_label(&child)
                ));
            }
            self.route_report(&child_id, parent_id).map_err(tool_error)?;
            if self.worker_ref(&child).map_err(tool_error)?.is_some() || mode == "queue" {
                self.prompt(
                    &child_id,
                    Prompt {
                        text: message.to_owned(),
                        mode: Some("queue".into()),
                        via: Some(origin),
                        ..Prompt::default()
                    },
                )
                .map_err(tool_error)?;
                if self.worker_ref(&child).map_err(tool_error)?.is_some() {
                    return Ok(format!(
                        "Message queued for external-worker subagent {child_id}; it will run in a follow-up turn, not \
                         steer the CLI mid-turn."
                    ));
                }
                return Ok(format!(
                    "Message queued for sub agent {child_id} ({}), which is working; it will run as a new turn after \
                     the current one finishes. Its answer will arrive as a message when it finishes.",
                    Runtime::child_label(&child)
                ));
            }
            self.prompt(
                &child_id,
                Prompt { text: message.to_owned(), mode: Some("steer".into()), via: Some(origin), ..Prompt::default() },
            )
            .map_err(tool_error)?;
            return Ok(format!(
                "Message sent to sub agent {child_id} ({}), which is working; it will see it before its next model \
                 call. Its answer will arrive as a message when it finishes.",
                Runtime::child_label(&child)
            ));
        }
        self.check_turn_start(&child, false).map_err(tool_error)?;
        self.route_report(&child_id, parent_id).map_err(tool_error)?;
        self.prompt(&child_id, Prompt { text: message.to_owned(), via: Some(origin), ..Prompt::default() })
            .map_err(tool_error)?;
        Ok(format!(
            "Sub agent {child_id} ({}) was idle; started a new turn with your message. Its answer will arrive as a \
             message when it finishes.",
            Runtime::child_label(&child)
        ))
    }

    /// List the requesting session's sub agents.
    pub(crate) fn _list_children(&self, parent_id: &str) -> Result<String, ToolError> {
        if is_fork(&self.session(parent_id).map_err(tool_error)?) {
            return Err(ToolError::new("refused: a fork has no sub agents to list."));
        }
        let children = self.owned_children(parent_id).map_err(tool_error)?;
        if children.is_empty() {
            return Ok("No sub agents launched by this session.".to_owned());
        }
        let rows: Vec<String> = children
            .iter()
            .map(|child| {
                let status = if self.has_turn(&child.id) { "working" } else { "idle" };
                let title =
                    if collapse(&child.title).is_empty() { "(untitled)".to_owned() } else { collapse(&child.title) };
                format!(
                    "- {} ({}) {status}: {title} [updated {}]",
                    child.id,
                    Runtime::child_label(child),
                    py_float_repr(child.updated)
                )
            })
            .collect();
        Ok(format!("{} sub agent(s):\n{}", rows.len(), rows.join("\n")))
    }

    /// Inspect one child and its recent activity.
    pub(crate) fn _inspect_child(&self, parent_id: &str, args: &Value) -> Result<String, ToolError> {
        let child_id = args
            .get("session")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::new("session must be the id of a sub agent you launched"))?;
        let last = match args.get("last") {
            None => 5,
            Some(Value::Bool(_)) => {
                return Err(ToolError::new("last must be an integer between 1 and 20"));
            }
            Some(value) => match value.as_i64() {
                Some(n) => n.clamp(1, 20) as usize,
                None => return Err(ToolError::new("last must be an integer between 1 and 20")),
            },
        };
        let Some(child) = self.owned_child(parent_id, child_id).map_err(tool_error)? else {
            return Err(ToolError::new(format!(
                "{child_id} is not a sub agent of this session; inspect only sub agents you launched"
            )));
        };
        let child_id = child.id.as_str();
        let now = now();
        let working = self.has_turn(child_id);
        let title = if collapse(&child.title).is_empty() { "(untitled)".to_owned() } else { collapse(&child.title) };
        let mut lines = vec![format!(
            "{} ({}) {}: {title}",
            child.id,
            Runtime::child_label(&child),
            if working { "working" } else { "idle" }
        )];
        let turns = self.read_db(|db| db.turns_for_session(child_id)).map_err(tool_error)?;
        let size = self.child_size_parts(child_id).map_err(tool_error)?;
        if working {
            let turn = turns.iter().rev().find(|t| t["status"] == "running").or_else(|| turns.last());
            let mut segments = Vec::new();
            let mut first = "running".to_owned();
            if let Some(turn) = turn
                && let Some(started) = turn["started"].as_f64()
            {
                first += &format!(" {}", elapsed(now - started));
            }
            if let Some((steps, ..)) = size
                && steps > 0
            {
                first += &format!(", step {steps}");
            }
            segments.push(first);
            if let Some((_, Some(percent), _)) = size {
                segments.push(format!("context {percent}% full"));
            }
            let activity = self.read_db(|db| db.last_activity(child_id)).map_err(tool_error)?;
            if let Some(activity) = activity {
                segments.push(format!("last activity {} ago", elapsed(now - activity)));
            }
            lines.push(format!("turn: {}", segments.join(" | ")));
            let running = self.read_db(|db| db.running_tool(child_id)).map_err(tool_error)?;
            if let Some(running) = running {
                let mut line = format!(
                    "running now: {}",
                    tool_call_text(running["name"].as_str().unwrap_or_default(), &running["arguments"])
                );
                if let Some(started) = running["started"].as_f64() {
                    line += &format!(" for {}", elapsed(now - started));
                }
                lines.push(line);
            }
        } else if let Some(turn) = turns.last() {
            let mut segments = Vec::new();
            if let Some(status) = turn["status"].as_str().filter(|s| !s.is_empty()) {
                segments.push(status.to_owned());
            }
            if let Some(finished) = turn["finished"].as_f64() {
                segments.push(format!("finished {} ago", elapsed(now - finished)));
            }
            if !segments.is_empty() {
                lines.push(format!("turn: {}", segments.join(", ")));
            }
        }
        let rows = self.read_db(|db| db.recent_tools(child_id, last)).map_err(tool_error)?;
        if !rows.is_empty() {
            let plural = if rows.len() == 1 { "" } else { "s" };
            lines.push(format!("last {} tool call{plural} (newest first):", rows.len()));
            for row in &rows {
                let mut line =
                    format!("- {}", tool_call_text(row["name"].as_str().unwrap_or_default(), &row["arguments"]));
                let running_now = row["finished"].is_null() && row["state"] == "started";
                if let Some(started) = row["started"].as_f64() {
                    let end = if running_now { Some(now) } else { row["finished"].as_f64() };
                    if let Some(end) = end {
                        line += &format!(" {}", tool_duration(end - started));
                    }
                }
                if row["is_error"] == true {
                    line += " error";
                }
                if running_now {
                    line += " (running)";
                }
                lines.push(line);
            }
        }
        let mut answer = String::new();
        let messages = self.read_db(|db| db.messages(child_id)).map_err(tool_error)?;
        for stored in messages.iter().rev() {
            if stored.message.role == Role::Assistant {
                answer = stored
                    .message
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text(Text { text, .. }) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if !answer.is_empty() {
                    break;
                }
            }
        }
        if !answer.is_empty() {
            lines.push(format!("last answer: {}", clip_answer(&answer)));
        }
        Ok(lines.join("\n"))
    }

    pub(crate) fn _child_report(&self, child_id: &str) -> Result<String, CoreError> {
        let child = self.session(child_id)?;
        let (error, details) = {
            let state = self.state();
            (state.errors.get(child_id).cloned(), state.error_details.get(child_id).cloned())
        };
        if let Some(error) = error {
            let outcome = if error == "interrupted by the user" {
                "was interrupted by the user".to_owned()
            } else {
                format!("failed: {}", error.trim_end_matches('.'))
            };
            let (reason, advice) = failure_advice(details.as_ref().unwrap_or(&Value::Null));
            return Ok(format!(
                "Sub agent {child_id} ({}) {outcome}{reason}.{advice}{}{}{}",
                Runtime::child_label(&child),
                self.resume_hint(child.parent_id.as_deref(), child_id)?,
                self.child_size(child_id)?,
                self.attention(child_id)
            ));
        }
        let mut answer = String::new();
        let messages = self.read_db(|db| db.messages(child_id))?;
        for stored in messages.iter().rev() {
            if stored.message.role == Role::Assistant {
                answer = stored
                    .message
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text(Text { text, .. }) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if !answer.is_empty() {
                    break;
                }
            }
        }
        let limit = if is_fork(&child) { FORK_RESULT_CHARS } else { CHILD_RESULT_CHARS };
        let total = answer.chars().count();
        if total > limit {
            answer = format!(
                "{}\n[… answer clipped at {limit} of {total} characters]",
                answer.chars().take(limit).collect::<String>()
            );
        }
        let mut budget_handoff = String::new();
        if is_fork(&child) {
            let turns = self.read_db(|db| db.turns_for_session(child_id))?;
            if turns.last().and_then(|t| t["ended"]["stop"].as_str()) == Some(TOOL_BUDGET_STOP) {
                budget_handoff = "\n\nThe fork reached its tool budget. Use its report and finish any remaining work \
                    yourself, or use `message_session` to continue the fork on a fresh turn if that tool is \
                    available."
                    .to_owned();
            }
        }
        let body = if answer.is_empty() { "(no text answer)".to_owned() } else { answer };
        Ok(format!(
            "Sub agent {child_id} ({}) finished.\n\n{body}{budget_handoff}{}{}",
            Runtime::child_label(&child),
            self.child_size(child_id)?,
            self.attention(child_id)
        ))
    }

    /// Structured facts about a finished child, for clients; never model text.
    pub(crate) fn child_notice(&self, child_id: &str) -> Result<Value, CoreError> {
        let child = self.session(child_id)?;
        let state = self.state();
        let error = state.errors.get(child_id).cloned();
        drop(state);
        let status = match error.as_deref() {
            None => "finished",
            Some("interrupted by the user") => "interrupted",
            Some(_) => "failed",
        };
        let mut agent = if is_fork(&child) { "fork".to_owned() } else { child.agent.clone() };
        let mut model = child.model.clone();
        let mut effort = child.effort.clone();
        if let Ok(snapshot) = self.snapshot_for(&child) {
            let worker = snapshot.get("worker").cloned().unwrap_or(Value::Null);
            let worker = nx_store::worker_labels::display_worker(worker);
            if let Some(label) = worker["label"].as_str().filter(|l| !l.is_empty()) {
                agent = label.to_owned();
            }
            if let Some(spec) = snapshot.get("agent").filter(|a| a.is_object())
                && let Ok((resolved_model, _)) = self.resolve_model(&child, spec)
            {
                let (resolved_effort, _) = Runtime::resolve_effort(&child, &snapshot, &resolved_model);
                model = resolved_model;
                effort = resolved_effort;
            }
        }
        let mut duration = ((child.updated - child.created) * 1000.0).round_ties_even() / 1000.0;
        if duration <= 0.0 {
            duration = 0.0;
        }
        Ok(json!({
            "kind": "subagent",
            "state": status,
            "session_id": child.id,
            "agent": agent,
            "title": child.title,
            "model": (!model.is_empty()).then_some(model),
            "effort": effort.filter(|e| !e.is_empty()),
            "duration": duration,
        }))
    }

    pub(crate) fn notice_text(report: &str) -> String {
        format!("[Notification: sub agent finished]\n{report}")
    }

    /// Publish a finished child's report to its parent and wake it.
    pub(crate) async fn send_report(&self, child_id: &str, parent_id: &str) -> Result<(), CoreError> {
        let report = self.child_report_with_shared(child_id).await?;
        let notice = Runtime::notice_text(&report);
        let meta = self.child_notice(child_id)?;
        self.bus.publish(
            "session.notified",
            json!({"from": child_id, "text": notice, "notice": meta}),
            Publish::session(parent_id),
        )?;
        let metadata = meta.as_object().cloned().into_iter().collect();
        self.notify_session(parent_id, &notice, metadata, true)
    }

    /// A kept interrupt released a `wait: true` call: route its child's report to the parent, and deliver
    /// now if it already finished in the gap. `deliver` takes the route once under `report_lock`.
    pub(crate) async fn route_kept_wait_report(&self, child_id: &str, parent_id: &str) -> Result<(), CoreError> {
        let head = {
            // A handoff moves the route under this lock, so it sees this one or its new session is the head here.
            let _lock = self.report_lock.lock().await;
            let Some(head) = self.continuation_head(child_id)? else { return Ok(()) };
            self.route_report(&head.id, parent_id)?;
            head
        };
        // A handoff creates the new session before starting its turn; until then the old one is still working.
        let working = |id: &str| self.has_turn(id) || self.state().handoffs.contains(id);
        if !head.continued_from.as_deref().is_some_and(working) && !working(&head.id) {
            self.deliver(&head.id).await?;
        }
        Ok(())
    }

    /// A `wait: false` child finished: hand its report to the parent.
    pub(crate) async fn deliver(&self, child_id: &str) -> Result<(), CoreError> {
        let _lock = self.report_lock.lock().await;
        let parent_id = {
            // Deferral and a hold's release are serialized so a report racing the release lands in one place.
            let _gate = self.rate_hold_gate();
            let mut state = self.state();
            let Some(parent_id) = state.notify.get(child_id).cloned() else { return Ok(()) };
            if state.handoffs.contains(&parent_id) || state.rate_holds.contains_key(&parent_id) {
                let waiting = state.deferred_reports.entry(parent_id).or_default();
                if !waiting.iter().any(|id| id == child_id) {
                    waiting.push(child_id.to_owned());
                }
                return Ok(());
            }
            parent_id
        };
        self.state().notify.shift_remove(child_id);
        // Clear the durable route before the notice lands, so a restart never sends it twice.
        self.store.db().set_report_pending(child_id, None)?;
        if self.read_db(|db| db.session(&parent_id))?.is_none() {
            return Ok(());
        }
        let pending = self.state().resume_waiting.get(&parent_id).cloned();
        if pending.is_some_and(|pending| pending.contains(child_id)) {
            let resume = {
                let mut state = self.state();
                let Some(pending) = state.resume_waiting.get_mut(&parent_id) else { return Ok(()) };
                pending.remove(child_id);
                let empty = pending.is_empty();
                if empty {
                    state.resume_waiting.remove(&parent_id);
                }
                empty
            };
            let report = self.child_report_with_shared(child_id).await?;
            let notice = Runtime::notice_text(&report);
            let meta = self.child_notice(child_id)?;
            self.bus
                .apublish(
                    "session.notified",
                    json!({"from": child_id, "text": notice, "notice": meta}),
                    Publish::session(&parent_id),
                )
                .await?;
            let message =
                Message { role: Role::User, parts: vec![Part::Text(Text { text: notice, ..Text::default() })] };
            let stored = self.store.db().append_message(&parent_id, &message, None, std::slice::from_ref(&meta))?;
            self.publish_message(&parent_id, &stored)?;
            if resume && let Some(parent) = self.read_db(|db| db.session(&parent_id))? {
                let result = if Runtime::resume_marker(&parent).is_some() {
                    self.resume_marked_session(&parent).map(drop)
                } else {
                    self.begin_continuation(&parent, None, None).map(drop)
                };
                if let Err(error) = result {
                    tracing::error!("resuming interrupted session {parent_id} failed: {error}");
                }
            }
            return Ok(());
        }
        self.cache_waiting(&parent_id).await; // its last notifying child may be gone
        self.send_report(child_id, &parent_id).await
    }

    /// Deliver reports held while `parent_id` handed off, now following the moved routes.
    pub async fn flush_deferred_reports(&self, parent_id: &str) -> Result<(), CoreError> {
        let child_ids = {
            let _lock = self.report_lock.lock().await;
            self.state().deferred_reports.remove(parent_id).unwrap_or_default()
        };
        for child_id in child_ids {
            if let Err(error) = self.deliver(&child_id).await {
                tracing::error!("deferred report for {child_id} failed to deliver: {error}");
            }
        }
        let jobs = self.state().deferred_jobs.remove(parent_id).unwrap_or_default();
        for job in jobs {
            let id = job.id.clone();
            if let Err(error) = self.deliver_job_notice(job) {
                tracing::error!("deferred notice for job {id} failed to deliver: {error}");
            }
        }
        Ok(())
    }

    /// Deliver routes a restart recovered: finished children whose parents have not been notified.
    pub fn deliver_pending_reports(&self) -> Result<(), CoreError> {
        for (child_id, parent_id) in self.read_db(|db| db.pending_reports())? {
            {
                let _gate = self.rate_hold_gate();
                let mut state = self.state();
                if state.rate_holds.contains_key(&parent_id) {
                    let waiting = state.deferred_reports.entry(parent_id).or_default();
                    if !waiting.iter().any(|id| id == &child_id) {
                        waiting.push(child_id.clone());
                    }
                    continue;
                }
            }
            let routed = self.state().notify.contains_key(&child_id);
            if !routed || self.read_db(|db| db.session(&parent_id))?.is_none() {
                self.store.db().set_report_pending(&child_id, None)?;
                self.state().notify.shift_remove(&child_id);
                continue;
            }
            self.state().notify.shift_remove(&child_id);
            self.store.db().set_report_pending(&child_id, None)?;
            let report = self.child_report(&child_id)?;
            let notice = Runtime::notice_text(&report);
            let meta = self.child_notice(&child_id)?;
            self.bus.publish(
                "session.notified",
                json!({"from": child_id, "text": notice, "notice": meta}),
                Publish::session(&parent_id),
            )?;
            let metadata = meta.as_object().cloned().into_iter().collect();
            self.notify_session(&parent_id, &notice, metadata, true)?;
        }
        Ok(())
    }
}

// Last Python function ported in this range: _child_notice.
