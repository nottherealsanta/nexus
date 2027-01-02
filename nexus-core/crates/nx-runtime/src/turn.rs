//! Turn tasks: `_run` and its event bookkeeping, failure, interrupt and message publication.
//!
//! `TurnRun` is the loop's host. `emit` is never interrupted (cancellation only reaches the loop's waits), so
//! each event's writes and publishes are complete before an interrupt is handled. The task itself is never
//! aborted and catches panics, so a turn is always closed in the database.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::FutureExt;
use nx_files::diskspace;
use nx_store::Db;
use nx_store::live::{LivePartial, SpeedMeter};
use nx_types::{
    CancellationToken, CoreError, Event, EventSink, Message, Part, Provider, Publish, Request, Role, StoredMessage,
    Text, ToolCall, ToolError, ToolResult,
};
use nx_workers::agent::{AgentError, AgentEvent};
use serde_json::{Map, Value, json};

use crate::agent_loop::{Agent, Host, LoopError, LoopEvent, Notice};
use crate::assembly::LiveMessages;
use crate::prompt::TurnStart;
use crate::{InboxItem, Runtime, TurnHandle};

const EPHEMERAL: [&str; 5] = ["text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "request_speed"];

/// The built-in orchestrator whose sub agents keep running when the user interrupts it.
const ORCHESTRATE_AGENT: &str = "orchestrate";

/// A user interrupt keeps descendants only for the orchestrator; every other interrupt stops the whole tree.
fn keeps_descendants(agent: &str, reason: Option<&str>) -> bool {
    reason.is_none() && agent == ORCHESTRATE_AGENT
}

/// Marks a session whose kept interrupt is in progress, removing the mark on every exit path.
struct KeptInterrupt<'a> {
    runtime: &'a Runtime,
    session_id: String,
}

impl Drop for KeptInterrupt<'_> {
    fn drop(&mut self) {
        self.runtime.state().kept_interrupts.remove(&self.session_id);
    }
}

pub(crate) fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn text_part(text: impl Into<String>) -> Part {
    Part::Text(Text { text: text.into(), ..Text::default() })
}

fn host_error(error: impl std::fmt::Display) -> LoopError {
    LoopError::Host(error.to_string())
}

/// A best-effort write during cleanup: the rest of the cleanup must still run.
fn tolerate<T, E: std::fmt::Display>(turn_id: &str, label: &str, result: Result<T, E>) -> Option<T> {
    result.map_err(|error| tracing::warn!("turn {turn_id}: {label} failed: {error}")).ok()
}

/// Thinking time of one provider request: a reasoning part runs from its first delta to its end, or to the
/// first delta of another part.
#[derive(Default)]
struct ReasoningClock {
    open: Option<Instant>,
    total: Option<f64>,
}

impl ReasoningClock {
    fn delta(&mut self) {
        self.open.get_or_insert_with(Instant::now);
    }
    fn close(&mut self) {
        if let Some(open) = self.open.take() {
            self.total = Some(self.total.unwrap_or(0.0) + open.elapsed().as_secs_f64());
        }
    }
    fn round(value: f64) -> f64 {
        (value * 1000.0).round() / 1000.0
    }
    fn peek(&self) -> Option<f64> {
        (self.total.is_some() || self.open.is_some())
            .then(|| Self::round(self.total.unwrap_or(0.0) + self.open.map_or(0.0, |o| o.elapsed().as_secs_f64())))
    }
    fn seconds(&mut self) -> Option<f64> {
        self.close();
        self.total.map(Self::round)
    }
}

struct Progress {
    started: Vec<String>,
    finished: HashMap<String, ToolResult>,
    active_request: Option<String>,
    active_attempt: Option<String>,
    last_request: Option<String>,
    last_attempt: Option<String>,
    request_parts: Vec<Value>,
    clock: ReasoningClock,
    speed: SpeedMeter,
    output_tokens: Option<i64>,
    reasoning_tokens: Option<i64>,
    last_partial_save: Option<Instant>,
    first_byte_recorded: bool,
    step: i64,
    input_id: Option<String>,
    via: Option<String>,
    prompt_stored: bool,
    /// What the current step runs with, copied from the agent at each refresh.
    model: String,
    model_ref: String,
    handoff_stop: bool,
    /// Turn-start diagnostics, recorded up to the first `turn_request`.
    turn_started: Option<Instant>,
    phases: HashMap<String, f64>,
    start_diag_done: bool,
    begin_exec_started: Option<Instant>,
    vision_ready: bool,
    reasoning_effort: Option<String>,
    fallback_from: Option<String>,
    builtin_lsp: bool,
    /// A Manager turn: its tools enforce their own authority and never ask the approval dialog.
    manager: bool,
}

struct TurnRun {
    runtime: Arc<Runtime>,
    session_id: String,
    turn_id: String,
    progress: Mutex<Progress>,
    live: LiveMessages,
}

/// Removes the active-turn entry and wakes waiters on every task exit, including panic.
struct TurnTaskGuard {
    runtime: Arc<Runtime>,
    session_id: String,
    done: tokio::sync::watch::Sender<bool>,
}

impl Drop for TurnTaskGuard {
    fn drop(&mut self) {
        let mut state = self.runtime.state();
        // The turn removes itself before it starts a queued one, whose entry must stay.
        if state.turns.get(&self.session_id).is_some_and(|turn| turn.done.same_channel(&self.done.subscribe())) {
            state.turns.remove(&self.session_id);
        }
        drop(state);
        self.done.send_replace(true);
    }
}

impl Runtime {
    /// Start a turn body after the caller has committed its durable turn row. `false` if the session
    /// already runs a turn (nothing is started).
    ///
    /// The task always runs to its end: cancelling only sets the token, which the body hands to the
    /// provider stream and the tools, so its bookkeeping cannot be interrupted however often it is asked.
    pub fn spawn_turn<F, Fut>(self: &Arc<Self>, session_id: &str, run: F) -> bool
    where
        F: FnOnce(Arc<Self>, CancellationToken) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let (done, done_rx) = tokio::sync::watch::channel(false);
        match self.state().turns.entry(session_id.to_owned()) {
            std::collections::hash_map::Entry::Occupied(_) => return false,
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(TurnHandle { cancel: cancel.clone(), done: done_rx });
            }
        }
        let guard = TurnTaskGuard { runtime: self.clone(), session_id: session_id.to_owned(), done };
        let held = self.state().held_starts.remove(session_id);
        let body = run(self.clone(), cancel);
        self.turn_tasks.spawn(async move {
            let _guard = guard;
            if let Some(mut held) = held {
                // Nothing is ever sent: this ends when the holder drops its sender.
                let _ = held.changed().await;
            }
            body.await;
        });
        true
    }

    /// Wait until no turn task is left, a queued turn started by an ending one included.
    pub(crate) async fn turns_settled(&self) {
        // Closing only lets `wait` resolve; later turns are still tracked.
        self.turn_tasks.close();
        self.turn_tasks.wait().await;
    }

    /// Cancel a running turn and wait until its task has ended; `false` if none runs.
    pub(crate) async fn stop_turn(&self, session_id: &str) -> bool {
        let Some(turn) = self.state().turns.get(session_id).cloned() else {
            return false;
        };
        let mut done = turn.done;
        turn.cancel.cancel();
        // An error means the sender is gone, which only happens once the task has ended.
        let _ = done.wait_for(|done| *done).await;
        true
    }
}

impl TurnRun {
    async fn w<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> nx_store::Result<T> + Send + 'static,
    ) -> Result<T, LoopError> {
        self.runtime.store.w(f).await.map_err(host_error)
    }

    fn to(&self, durable: bool) -> Publish {
        Publish { session_id: Some(self.session_id.clone()), turn_id: Some(self.turn_id.clone()), durable }
    }

    fn note_phase(&self, name: &str, seconds: f64) {
        let mut p = lock(&self.progress);
        if !p.start_diag_done {
            *p.phases.entry(name.to_owned()).or_default() += seconds * 1000.0;
        }
    }

    async fn image_capability(&self, reference: &str) -> bool {
        let started = Instant::now();
        let result = self.runtime.image_input(reference).await;
        self.note_phase("image_lookup", started.elapsed().as_secs_f64());
        result
    }

    async fn vision_lookup(&self) {
        let (ready, reference, model) = {
            let p = lock(&self.progress);
            (p.vision_ready, p.model_ref.clone(), p.model.clone())
        };
        if ready {
            return;
        }
        let vision = self.image_capability(&reference).await;
        self.runtime.state().vision.insert(model, vision);
        lock(&self.progress).vision_ready = true;
    }

    /// A request row with its first attempt, already started.
    async fn begin_request(
        &self,
        step: i64,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<String, LoopError> {
        let (turn_id, session_id) = (self.turn_id.clone(), self.session_id.clone());
        let diagnose = !lock(&self.progress).start_diag_done;
        let submit_at = Instant::now();
        let exec_started = Arc::new(Mutex::new(None));
        let exec_slot = exec_started.clone();
        let request = self
            .w(move |db| {
                if diagnose {
                    *lock(&exec_slot) = Some(Instant::now());
                }
                db.transaction(|| {
                    let row = db.start_request(&turn_id, &session_id, step, model.as_deref(), effort.as_deref())?;
                    let request_id = row["id"].as_str().unwrap_or_default().to_owned();
                    let attempt_id = format!("{request_id}:1");
                    db.start_attempt(&turn_id, &session_id, Some(&request_id), &attempt_id, 1, None, None)?;
                    db.mark_attempt_started(&attempt_id)?;
                    Ok(request_id)
                })
            })
            .await?;
        if diagnose {
            let request_done = Instant::now();
            let exec = lock(&exec_started).unwrap_or(submit_at);
            let recorded = {
                let mut p = lock(&self.progress);
                if p.start_diag_done {
                    None
                } else {
                    *p.phases.entry("writer_wait".to_owned()).or_default() +=
                        exec.saturating_duration_since(submit_at).as_secs_f64() * 1000.0;
                    *p.phases.entry("begin_request".to_owned()).or_default() +=
                        request_done.saturating_duration_since(exec).as_secs_f64() * 1000.0;
                    p.start_diag_done = true;
                    p.begin_exec_started = Some(exec);
                    let started = p.turn_started.unwrap_or(submit_at);
                    Some((request_done.saturating_duration_since(started).as_secs_f64() * 1000.0, p.phases.clone()))
                }
            };
            if let Some((total_ms, phases)) = recorded {
                self.runtime.perf.record_turn_start(&self.turn_id, total_ms, &phases);
            }
        }
        Ok(request)
    }

    /// Reset what belongs to one request.
    fn new_request(&self, request_id: &str) {
        let mut p = lock(&self.progress);
        p.active_request = Some(request_id.to_owned());
        p.active_attempt = Some(format!("{request_id}:1"));
        p.request_parts.clear();
        p.clock = ReasoningClock::default();
        p.speed.start_request();
        (p.output_tokens, p.reasoning_tokens, p.last_partial_save) = (None, None, None);
        drop(p);
        self.runtime.state().live_partials.insert(self.session_id.clone(), LivePartial::new(request_id));
    }

    fn partial_json(&self) -> Option<(String, Value)> {
        let state = self.runtime.state();
        state.live_partials.get(&self.session_id).map(|p| (p.request_id.clone(), p.json()))
    }

    async fn save_partial(&self) -> Result<(), LoopError> {
        if let Some((request_id, partial)) = self.partial_json() {
            self.w(move |db| db.save_partial(&request_id, &partial)).await?;
        }
        Ok(())
    }

    async fn message_added(
        &self,
        message: Message,
        input_ids: Vec<String>,
        notices: Vec<Map<String, Value>>,
    ) -> Result<(), LoopError> {
        let (session_id, turn_id) = (self.session_id.clone(), self.turn_id.clone());
        let is_user = message.role == Role::User;
        let is_assistant = message.role == Role::Assistant;
        let services = self.runtime.services().cloned();
        let stored = match message.role {
            Role::Assistant => {
                let request = {
                    let mut p = lock(&self.progress);
                    p.started.clear();
                    p.finished.clear();
                    p.active_request.clone()
                };
                let stored = self
                    .w(move |db| db.save_assistant_message(&session_id, &message, &turn_id, request.as_deref()))
                    .await?;
                self.runtime.state().live_partials.remove(&self.session_id);
                let mut p = lock(&self.progress);
                (p.active_request, p.active_attempt) = (None, None);
                p.request_parts.clear();
                p.clock = ReasoningClock::default();
                p.speed.reset();
                (p.output_tokens, p.reasoning_tokens) = (None, None);
                stored
            }
            Role::Tool => self.w(move |db| db.save_tool_message(&session_id, &message, Some(&turn_id))).await?,
            Role::User => {
                let pending = lock(&self.progress).input_id.clone();
                let ids = if input_ids.is_empty() { pending.into_iter().collect() } else { input_ids };
                if ids.is_empty() {
                    // The turn's own prompt is the first user message; later ones are notices.
                    let via = lock(&self.progress).via.take();
                    let notices: Vec<Value> = notices.into_iter().map(Value::Object).collect();
                    let started = Instant::now();
                    let stored =
                        self.w(move |db| db.append_message(&session_id, &message, via.as_deref(), &notices)).await?;
                    self.note_phase("prompt_persist", started.elapsed().as_secs_f64());
                    lock(&self.progress).prompt_stored = true;
                    stored
                } else {
                    return self.deliver_inputs(message, ids).await;
                }
            }
        };
        if let Some(services) = &services {
            services.manager_catch_up().await;
        }
        self.runtime.apublish_message(&self.session_id, &stored).await.map_err(host_error)?;
        if is_assistant && let Some(services) = services {
            services.manager_catch_up().await;
        }
        if is_user {
            self.vision_lookup().await;
        }
        Ok(())
    }

    async fn deliver_inputs(&self, message: Message, ids: Vec<String>) -> Result<(), LoopError> {
        let runtime = self.runtime.clone();
        let (session_id, turn_id, wanted) = (self.session_id.clone(), self.turn_id.clone(), ids.clone());
        runtime.inputs.claim_many(&session_id, &wanted, &turn_id).map_err(host_error)?;
        let started = Instant::now();
        let (items, stored) = self
            .w(move |_| {
                let items = wanted
                    .iter()
                    .map(|id| runtime.inputs.get(&session_id, id))
                    .collect::<nx_store::Result<Vec<_>>>()?;
                let stored = runtime.inputs.deliver_many(&session_id, &wanted, &turn_id, Some(message))?;
                Ok((items, stored))
            })
            .await?;
        self.note_phase("prompt_persist", started.elapsed().as_secs_f64());
        lock(&self.progress).prompt_stored = true;
        for (id, mut item) in ids.into_iter().zip(items) {
            item["state"] = "delivered".into();
            item["message_id"] = stored.id.clone().into();
            item["turn_id"] = self.turn_id.clone().into();
            let published = self
                .runtime
                .bus
                .apublish("input.delivered", item, Publish::session(&self.session_id))
                .await
                .map_err(host_error)?;
            let runtime = self.runtime.clone();
            let event = published["id"].as_i64().unwrap_or(-1);
            self.w(move |_| runtime.inputs.link_event(&id, event)).await?;
        }
        lock(&self.progress).input_id = None;
        self.runtime.apublish_message(&self.session_id, &stored).await.map_err(host_error)
    }

    async fn handle(&self, event: LoopEvent) -> Result<(), LoopError> {
        let mut speed_event = None;
        {
            let mut p = lock(&self.progress);
            let measured = match &event {
                LoopEvent::Provider(Event::TextDelta { text }) => Some((text.chars().count(), false)),
                LoopEvent::Provider(Event::ReasoningDelta { text }) => Some((text.chars().count(), true)),
                LoopEvent::Provider(Event::ToolCallStarted { .. }) => Some((0, false)),
                LoopEvent::Provider(Event::ToolArgsDelta { delta, .. }) => Some((delta.chars().count(), false)),
                _ => None,
            };
            if let Some((chars, reasoning)) = measured
                && let Some(at) = p.speed.delta(chars, reasoning)
                && let Some(request) = &p.active_request
            {
                speed_event = Some(speed_json(request, p.speed.estimate(at), true));
            }
        }
        if let LoopEvent::MessageAdded { message, input_ids, notices } = event {
            return self.message_added(message, input_ids, notices).await;
        }
        let (session_id, turn_id) = (self.session_id.clone(), self.turn_id.clone());
        match &event {
            LoopEvent::StepStart { step } => {
                let step = *step as i64;
                lock(&self.progress).step = step;
                // `refresh` has re-bound the agent: record what this step runs with.
                let recorded = lock(&self.progress).model_ref.clone();
                let model = if recorded.is_empty() {
                    self.runtime.model_ref(&self.session_id).map_err(host_error)?
                } else {
                    Some(recorded)
                };
                let effort = lock(&self.progress).reasoning_effort.clone();
                let request = self.begin_request(step, model, effort).await?;
                self.new_request(&request);
            }
            LoopEvent::Provider(Event::ReasoningDelta { .. }) => lock(&self.progress).clock.delta(),
            LoopEvent::Provider(Event::TextDelta { .. } | Event::ToolCallStarted { .. }) => {
                lock(&self.progress).clock.close()
            }
            LoopEvent::Provider(Event::PartDone(part)) => {
                let mut p = lock(&self.progress);
                if matches!(part, Part::Reasoning(_)) {
                    p.clock.close();
                }
                p.request_parts.push(part.to_json());
            }
            LoopEvent::Provider(Event::Usage(usage)) => {
                // A CLI may report usage after its final Done; the last completed request still gets it.
                let (request, attempt, active) = {
                    let p = lock(&self.progress);
                    match &p.active_request {
                        Some(r) => (Some(r.clone()), p.active_attempt.clone(), true),
                        None => (p.last_request.clone(), p.last_attempt.clone(), false),
                    }
                };
                let usage = *usage;
                if let Some(request) = request {
                    self.w(move |db| db.record_usage(&request, attempt.as_deref(), &usage)).await?;
                }
                if active {
                    let mut p = lock(&self.progress);
                    p.output_tokens = Some(usage.output_tokens);
                    p.reasoning_tokens = Some(usage.reasoning_tokens);
                }
            }
            LoopEvent::Provider(Event::Done { stop, response_id, .. }) => {
                let active = {
                    let mut p = lock(&self.progress);
                    let active = p.active_request.clone();
                    if let Some(request) = &active {
                        p.last_request = Some(request.clone());
                        p.last_attempt = p.active_attempt.clone();
                    }
                    active
                };
                if let Some(request) = active {
                    self.save_partial().await?;
                    let (parts, reasoning, first_output, tps) = {
                        let mut p = lock(&self.progress);
                        let (output, hidden) = (p.output_tokens, p.reasoning_tokens.unwrap_or(0));
                        let first = p.speed.first_output_at;
                        let tps = p.speed.exact(output, now(), hidden);
                        (Value::Array(p.request_parts.clone()), p.clock.seconds(), first, tps)
                    };
                    let (stop, response_id, id) = (stop.as_str(), response_id.clone(), request.clone());
                    self.w(move |db| {
                        db.finish_request(&id, Some(stop), response_id.as_deref(), &parts, reasoning, first_output, tps)
                    })
                    .await?;
                    speed_event = Some(speed_json(&request, tps, false));
                    let mut p = lock(&self.progress);
                    p.speed.reset();
                    (p.output_tokens, p.reasoning_tokens) = (None, None);
                }
                let attempt = lock(&self.progress).active_attempt.clone();
                if let Some(attempt) = attempt {
                    self.w(move |db| db.finish_attempt(&attempt, "completed", None)).await?;
                }
            }
            LoopEvent::TurnEnd { stop, steps } => {
                let (stop, steps) = (stop.clone(), *steps as i64);
                self.w(move |db| db.mark_turn_ended(&turn_id, &stop, steps)).await?;
            }
            LoopEvent::ToolStart { call, .. } => {
                lock(&self.progress).started.push(call.id.clone());
                let call = call.clone();
                self.w(move |db| db.mark_tool_started(&turn_id, &session_id, &call)).await?;
                self.runtime.state().cache_blocked.insert(self.session_id.clone(), true);
                self.runtime.cache_waiting(&self.session_id).await;
            }
            LoopEvent::ToolEnd { call, result } => {
                let blocked = {
                    let mut p = lock(&self.progress);
                    p.finished.insert(call.id.clone(), result.clone());
                    p.started.len() > p.finished.len()
                };
                let (call, result) = (call.clone(), result.clone());
                self.w(move |db| db.mark_tool_finished(&turn_id, &session_id, &call, &result, &[])).await?;
                self.runtime.state().cache_blocked.insert(self.session_id.clone(), blocked);
                self.runtime.cache_waiting(&self.session_id).await;
            }
            LoopEvent::RetryScheduled { attempt_id, next_attempt, delay, reason, discarded, .. } => {
                let (failed, request) = {
                    let mut p = lock(&self.progress);
                    let failed = p.active_attempt.replace(attempt_id.clone());
                    p.speed.start_attempt();
                    (p.output_tokens, p.reasoning_tokens) = (None, None);
                    if *discarded {
                        p.request_parts.clear();
                        p.clock = ReasoningClock::default();
                    }
                    (failed, p.active_request.clone())
                };
                let (id, next, delay, reason) = (attempt_id.clone(), *next_attempt as i64, *delay, reason.clone());
                self.w(move |db| {
                    if let Some(failed) = failed {
                        db.finish_attempt(&failed, "failed", Some(&reason))?;
                    }
                    db.start_attempt(&turn_id, &session_id, request.as_deref(), &id, next, Some(delay), Some(&reason))
                })
                .await?;
                if *discarded {
                    // The discarded partial response must not survive in live state or its checkpoint.
                    let request = self
                        .runtime
                        .state()
                        .live_partials
                        .get(&self.session_id)
                        .map(|partial| partial.request_id.clone());
                    if let Some(request) = request {
                        self.runtime.state().live_partials.insert(self.session_id.clone(), LivePartial::new(request));
                    }
                    self.save_partial().await?;
                    lock(&self.progress).last_partial_save = Some(Instant::now());
                }
            }
            LoopEvent::RetryStarted { attempt_id, .. } => {
                lock(&self.progress).speed.start_attempt();
                let id = attempt_id.clone();
                self.w(move |db| db.mark_attempt_started(&id)).await?;
            }
            LoopEvent::ModelFallback { model, reason, previous } => {
                self.fallback(previous, model, reason).await?;
            }
            _ => {}
        }
        self.record(event).await?;
        if let Some(data) = speed_event {
            let to = self.to(false);
            self.runtime.bus.publish("request_speed", data, to).map_err(host_error)?;
        }
        Ok(())
    }

    /// Publish the event itself, folding stream parts into the live partial.
    async fn record(&self, event: LoopEvent) -> Result<(), LoopError> {
        let mut data = event_json(event);
        let kind = data["type"].as_str().unwrap_or_default().to_owned();
        let note = {
            let mut p = lock(&self.progress);
            if kind == "wire_request" {
                p.first_byte_recorded = false;
                if p.active_request.is_some() {
                    p.speed.note_wire_start();
                }
            }
            let note = matches!(kind.as_str(), "wire_request" | "wire_response")
                || (kind == "wire_event" && !p.first_byte_recorded);
            p.active_request.clone().filter(|_| note)
        };
        if let Some(request) = note {
            data = self
                .w(move |db| {
                    db.note_wire(&request, &data)?;
                    Ok(data)
                })
                .await?;
            if kind == "wire_event" {
                lock(&self.progress).first_byte_recorded = true;
            }
        }
        if EPHEMERAL.contains(&kind.as_str()) && kind != "request_speed" || kind == "part_done" {
            let (reasoning, due) = {
                let p = lock(&self.progress);
                let due = kind == "part_done" || p.last_partial_save.is_none_or(|at| at.elapsed().as_secs_f64() >= 1.0);
                (p.clock.peek(), due)
            };
            let applied = {
                let mut state = self.runtime.state();
                state.live_partials.get_mut(&self.session_id).map(|partial| {
                    partial.reasoning_seconds = reasoning;
                    partial.apply(&data)
                })
            };
            if let Some(applied) = applied {
                data = applied;
                if due {
                    self.save_partial().await?;
                    lock(&self.progress).last_partial_save = Some(Instant::now());
                }
            }
        }
        let durable = !EPHEMERAL.contains(&kind.as_str());
        let to = self.to(durable);
        if durable {
            self.runtime.bus.apublish(&kind, data, to).await.map_err(host_error)?;
        } else {
            self.runtime.bus.publish(&kind, data, to).map_err(host_error)?;
        }
        Ok(())
    }
}

fn speed_json(request: &str, tokens_per_sec: Option<f64>, estimated: bool) -> Value {
    json!({"type": "request_speed", "request_id": request, "tokens_per_sec": tokens_per_sec, "estimated": estimated})
}

/// `codec.to_json` of a loop event.
fn event_json(event: LoopEvent) -> Value {
    let call_json = |call: ToolCall| Part::ToolCall(call).to_json();
    match event {
        LoopEvent::Provider(event) => event.into_json(),
        LoopEvent::StepStart { step } => json!({"type": "step_start", "step": step}),
        LoopEvent::ToolStart { call, args } => json!({"type": "tool_start", "call": call_json(call), "args": args}),
        LoopEvent::ToolEnd { call, result } => {
            json!({"type": "tool_end", "call": call_json(call), "result": Part::ToolResult(result).to_json()})
        }
        LoopEvent::MessageAdded { message, input_ids, notices } => json!({"type": "message_added",
            "message": message.to_json(), "input_ids": input_ids, "notices": notices}),
        LoopEvent::TurnEnd { stop, steps } => json!({"type": "turn_end", "stop": stop, "steps": steps}),
        LoopEvent::RetryScheduled {
            attempt,
            next_attempt,
            attempt_id,
            delay,
            reason,
            status,
            retry_after,
            max_attempts,
            phase,
            discarded,
        } => {
            let mut value = json!({"type": "retry_scheduled", "attempt": attempt, "next_attempt": next_attempt,
                "attempt_id": attempt_id, "delay": delay, "reason": reason, "status": status,
                "retry_after": retry_after, "max_attempts": max_attempts, "phase": phase});
            if discarded {
                value["discarded"] = true.into();
            }
            value
        }
        LoopEvent::RetryStarted { attempt, attempt_id } => {
            json!({"type": "retry_started", "attempt": attempt, "attempt_id": attempt_id})
        }
        LoopEvent::RetryExhausted { attempts, attempt_id, reason, status, retry_after, max_attempts } => {
            json!({"type": "retry_exhausted", "attempts": attempts, "attempt_id": attempt_id, "reason": reason,
                "status": status, "retry_after": retry_after, "max_attempts": max_attempts})
        }
        LoopEvent::ModelFallback { previous, model, reason } => {
            json!({"type": "model_fallback", "previous": previous, "model": model, "reason": reason})
        }
        LoopEvent::Hook(h) => json!({"type": "hook_fired", "hook": h.hook, "event": h.event, "decision": h.decision,
            "message": h.message, "error": h.error, "seconds": h.seconds, "tool": h.tool, "call_id": h.call_id}),
    }
}

#[async_trait]
impl Host for TurnRun {
    async fn emit(&self, event: LoopEvent) -> Result<(), LoopError> {
        self.handle(event).await
    }

    async fn approve(&self, call: &ToolCall, args: &Value) -> Result<bool, ToolError> {
        let (builtin_lsp, manager) = {
            let p = lock(&self.progress);
            (p.builtin_lsp, p.manager)
        };
        if manager {
            return Ok(true);
        }
        self.runtime.approve(&self.session_id, call, args, builtin_lsp).await
    }

    fn inbox(&self) -> Vec<Notice> {
        let items = self.runtime.state().inboxes.remove(&self.session_id).unwrap_or_default();
        items.into_iter().map(notice_of).collect()
    }

    fn steering(&self) -> Vec<(String, Message)> {
        let rows = self.runtime.store.db().pending_steers(&self.session_id);
        let Some(rows) = tolerate(&self.turn_id, "reading steers", rows) else { return Vec::new() };
        rows.into_iter()
            .filter(|(id, _)| !self.runtime.inputs.is_reserved(id))
            .filter_map(|(id, parts)| {
                let parts: Value = serde_json::from_str(&parts).ok()?;
                let message = Message::from_json(&json!({"role": "user", "parts": parts}));
                Some((id, tolerate(&self.turn_id, "decoding a steer", message)?))
            })
            .collect()
    }

    fn refresh(&self, agent: &mut Agent) {
        // A failed rebind keeps the agent as it was; Python would fail the turn here.
        let refreshed = self.runtime.refresh_call(agent, &self.session_id, &self.live);
        if let Some(builtin_lsp) = tolerate(&self.turn_id, "refreshing the agent", refreshed) {
            lock(&self.progress).builtin_lsp = builtin_lsp;
        }
        let mut p = lock(&self.progress);
        p.model = agent.model.clone();
        p.model_ref = agent.model_ref.clone();
        p.reasoning_effort = agent.reasoning_effort.clone();
        p.fallback_from = agent.fallback_from.clone();
    }

    fn render(&self, messages: &[Message]) -> Vec<Message> {
        let model = lock(&self.progress).model.clone();
        *lock(&self.live) = messages.to_vec();
        messages.iter().map(|m| self.runtime.render_media(m, &model)).collect()
    }

    fn on_tool_attempt(&self, calls: usize) {
        tolerate(&self.turn_id, "recording the budget", self.runtime.btw_budget(&self.session_id, calls));
    }

    async fn cache_dispatch(&self, provider: &Arc<dyn Provider>, request: &Request, model_ref: &str) {
        self.runtime.cache_dispatch(&self.session_id, provider, request, model_ref).await;
    }

    async fn should_stop_for_handoff(&self, tokens: Option<i64>) -> bool {
        let Some(tokens) = tokens else { return false };
        let (eligible, fallback) = {
            let p = lock(&self.progress);
            (p.handoff_stop, p.model_ref.clone())
        };
        if !eligible {
            return false;
        }
        let Ok(values) = crate::common::config_values() else { return false };
        let settings = &values["context"];
        let token_limit = settings["child_handoff_tokens"].as_f64().unwrap_or(0.0);
        let percent = settings["child_handoff_percent"].as_f64().unwrap_or(0.0);
        if token_limit != 0.0 && tokens as f64 >= token_limit {
            return true;
        }
        if percent == 0.0 {
            return false;
        }
        let current = self
            .runtime
            .model_ref(&self.session_id)
            .ok()
            .flatten()
            .filter(|reference| !reference.is_empty())
            .unwrap_or(fallback);
        self.runtime
            .window_for(&current)
            .await
            .is_some_and(|window| window > 0 && (tokens as f64) * 100.0 >= percent * window as f64)
    }
}

impl Progress {
    fn new() -> Self {
        Self {
            started: Vec::new(),
            finished: HashMap::new(),
            active_request: None,
            active_attempt: None,
            last_request: None,
            last_attempt: None,
            request_parts: Vec::new(),
            clock: ReasoningClock::default(),
            speed: SpeedMeter::new(now),
            output_tokens: None,
            reasoning_tokens: None,
            last_partial_save: None,
            first_byte_recorded: false,
            step: 0,
            input_id: None,
            via: None,
            prompt_stored: false,
            model: String::new(),
            model_ref: String::new(),
            handoff_stop: false,
            turn_started: None,
            phases: HashMap::new(),
            start_diag_done: false,
            begin_exec_started: None,
            vision_ready: false,
            reasoning_effort: None,
            fallback_from: None,
            builtin_lsp: false,
            manager: false,
        }
    }
}

fn notice_of(item: InboxItem) -> Notice {
    match item {
        InboxItem::Text(text) => Notice::from(text),
        InboxItem::Notice(notice) => *notice,
    }
}

pub(crate) fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("unknown panic")
        .to_owned()
}

/// Why the turn did not complete.
enum Failure {
    Interrupted,
    /// `retry_after` is carried in memory for the rate hold and never written to the stored error.
    Provider {
        error: Value,
        retry_after: Option<f64>,
    },
    Request(Value),
    DiskFull,
    Internal(String),
}

fn failure_of_host(message: String) -> Failure {
    if diskspace::is_disk_full_sqlite(None, &message) {
        Failure::DiskFull
    } else {
        Failure::Internal(format!("RuntimeError: {message}"))
    }
}

fn failure_of_loop(error: LoopError) -> Failure {
    match error {
        LoopError::Cancelled => Failure::Interrupted,
        LoopError::Provider(e) if nx_llm::auth::is_sign_in_failure(&e) => {
            Failure::Request(json!({"kind": "auth", "message": e.message}))
        }
        LoopError::Provider(e) => Failure::Provider {
            error: json!({"kind": "provider", "message": e.message, "status": e.status, "body": e.body}),
            retry_after: e.retry_after,
        },
        LoopError::Host(message) => failure_of_host(message),
    }
}

impl TurnRun {
    async fn drive(self: &Arc<Self>, start: &TurnStart, cancel: CancellationToken) -> Result<(), Failure> {
        let runtime = &self.runtime;
        let run_started = Instant::now();
        let setup = |error: CoreError| match error {
            CoreError::Internal(message) => Failure::Internal(format!("RuntimeError: {message}")),
            other => Failure::Request(json!({"kind": "request", "message": other.to_string()})),
        };
        let build_started = Instant::now();
        let session = runtime.session(&self.session_id).map_err(setup)?;
        let external = if runtime.worker_ref(&session).map_err(setup)?.is_some() {
            Some(runtime.external_agent(&session, &self.turn_id).map_err(setup)?)
        } else {
            None
        };
        let mut preflight: Option<(String, String, String)> = None;
        let mut built = match &external {
            Some(_) => None,
            None => {
                let mut built = match runtime.agent(&session, &self.live) {
                    Ok(built) => built,
                    Err(error) if session.kind == "manager" => {
                        match crate::manager_turn::build_fallback(runtime, &session, &self.live, &error)
                            .map_err(setup)?
                        {
                            Some((built, previous, reason)) => {
                                preflight = Some((previous, built.agent.model_ref.clone(), reason));
                                built
                            }
                            None => return Err(setup(error)),
                        }
                    }
                    Err(error) if session.kind == "chat" => {
                        match crate::channel_turn::build_fallback(runtime, &session, &self.live, &error)
                            .map_err(setup)?
                        {
                            Some((built, previous, reason)) => {
                                preflight = Some((previous, built.agent.model_ref.clone(), reason));
                                built
                            }
                            None => return Err(setup(error)),
                        }
                    }
                    Err(error) => return Err(setup(error)),
                };
                let history = runtime.store.db().messages(&self.session_id).map_err(|e| setup(e.into()))?;
                built.agent.messages = history.into_iter().map(|m| m.message).collect();
                built.agent.turn_id = Some(self.turn_id.clone());
                built.agent.redo_broken_steps =
                    if session.parent_id.is_some() && !session.fork.as_deref().is_some_and(|fork| !fork.is_empty()) {
                        // Sub agents (not forks) may resend a step whose stream broke after output.
                        2
                    } else {
                        0
                    };
                let run = self.clone();
                let timing: crate::agent_loop::PhaseTiming =
                    Arc::new(move |name: &str, seconds: f64| run.note_phase(name, seconds));
                built.agent.phase_timing = Some(timing);
                Some(built)
            }
        };
        let (model, model_ref, reasoning_effort, builtin_lsp) = match &external {
            Some(agent) => (agent.model.clone(), agent.model_ref.clone(), agent.reasoning_effort.clone(), false),
            None => {
                let built = built.as_ref().expect("a non-external turn has a built agent");
                (
                    built.agent.model.clone(),
                    built.agent.model_ref.clone(),
                    built.agent.reasoning_effort.clone(),
                    built.builtin_lsp,
                )
            }
        };
        {
            let mut p = lock(&self.progress);
            p.model = model.clone();
            p.model_ref = model_ref.clone();
            let reference = model_ref.clone();
            p.handoff_stop = external.is_none()
                && session.parent_id.is_some()
                && !session.fork.as_deref().is_some_and(|fork| !fork.is_empty())
                && session.kind == "user"
                && runtime.depth(&session).is_ok_and(|depth| depth <= 2)
                && runtime.background_requests.load(std::sync::atomic::Ordering::Relaxed)
                && !(reference.is_empty() || reference.starts_with("mock/"));
            p.reasoning_effort = reasoning_effort.clone();
            if external.is_none() {
                p.fallback_from = built.as_ref().and_then(|built| built.agent.fallback_from.clone());
            }
            p.builtin_lsp = builtin_lsp;
            p.manager = matches!(session.kind.as_str(), "manager" | "chat");
            p.turn_started = Some(start.started_at);
            let scheduling = run_started.saturating_duration_since(start.started_at).as_secs_f64() * 1000.0;
            p.phases.insert("scheduling".into(), scheduling.max(0.0));
        }
        self.note_phase("agent_build", build_started.elapsed().as_secs_f64());
        let mut vision_ready = false;
        if start.message.is_none() {
            let vision = self.image_capability(&model_ref).await;
            runtime.state().vision.insert(model.clone(), vision);
            vision_ready = true;
        }
        lock(&self.progress).vision_ready = vision_ready;
        if let Some(agent) = external {
            return self.drive_external(agent, start, cancel).await;
        }
        let mut built = built.take().expect("a non-external turn has a built agent");
        if let Some((previous, model, reason)) = preflight {
            self.record(LoopEvent::ModelFallback { previous, model, reason }).await.map_err(failure_of_loop)?;
        }
        let host: Arc<dyn Host> = self.clone();
        built.agent.turn(host, start.message.clone(), start.notices.clone(), cancel).await.map_err(failure_of_loop)
    }

    /// Run one external worker turn through the same event bookkeeping as a Nexus loop turn.
    async fn drive_external(
        self: &Arc<Self>,
        mut agent: nx_workers::agent::ExternalAgent,
        start: &TurnStart,
        cancel: CancellationToken,
    ) -> Result<(), Failure> {
        let notices: Vec<Value> = start.notices.iter().cloned().map(Value::Object).collect();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(128);
        let worker_cancel = cancel.child_token();
        let agent_cancel = worker_cancel.clone();
        let user = start.message.clone();
        let task = tokio::spawn(async move {
            let outcome = agent.turn(user, notices, sender, agent_cancel).await;
            (agent, outcome)
        });
        let mut failed: Option<LoopError> = None;
        while let Some((event, done)) = receiver.recv().await {
            if failed.is_some() {
                continue;
            }
            let handled = match event {
                AgentEvent::WorkerState(worker) => match self.runtime.save_worker_state(&self.session_id, &worker) {
                    Ok(()) => Ok(()),
                    Err(error) => Err(host_error(error)),
                },
                AgentEvent::MessageAdded { message, notices } => {
                    let notices = notices
                        .into_iter()
                        .filter_map(|notice| match notice {
                            Value::Object(map) => Some(map),
                            _ => None,
                        })
                        .collect();
                    self.handle(LoopEvent::MessageAdded { message, input_ids: Vec::new(), notices }).await
                }
                AgentEvent::StepStart(step) => self.handle(LoopEvent::StepStart { step: step as usize }).await,
                AgentEvent::ToolStart { call, arguments } => {
                    self.handle(LoopEvent::ToolStart { call, args: Some(arguments) }).await
                }
                AgentEvent::ToolEnd { call, result } => self.handle(LoopEvent::ToolEnd { call, result }).await,
                AgentEvent::TurnEnd { steps } => {
                    self.handle(LoopEvent::TurnEnd { stop: "end_turn".into(), steps: steps as usize }).await
                }
                AgentEvent::Stream(event) => self.handle(LoopEvent::Provider(event)).await,
            };
            match handled {
                // The worker goes on only once the event is stored.
                Ok(()) => drop(done.send(())),
                Err(error) => {
                    failed = Some(error);
                    worker_cancel.cancel();
                }
            }
        }
        let joined = task.await;
        if let Some(error) = failed {
            return Err(failure_of_loop(error));
        }
        let outcome = match joined {
            Ok((_, outcome)) => outcome,
            Err(error) => return Err(Failure::Internal(format!("RuntimeError: {error}"))),
        };
        match outcome {
            Ok(()) => Ok(()),
            Err(AgentError::Cancelled) => Err(Failure::Interrupted),
            Err(AgentError::Provider(error)) => Err(Failure::Provider {
                error: json!({"kind": "provider", "message": error.message, "status": error.status, "body": error.body}),
                retry_after: error.retry_after,
            }),
            Err(AgentError::Invalid(text)) => Err(Failure::Request(json!({"kind": "request", "message": text}))),
        }
    }

    async fn fallback(&self, previous: &str, model: &str, reason: &str) -> Result<(), LoopError> {
        let expected = lock(&self.progress).fallback_from.clone().unwrap_or_else(|| previous.to_owned());
        if self.runtime.model_ref(&self.session_id).map_err(host_error)?.as_deref() != Some(expected.as_str()) {
            return Err(LoopError::Host("model changed while the fallback was being selected".into()));
        }
        let (request, attempt, reasoning, step) = {
            let mut p = lock(&self.progress);
            (p.active_request.clone(), p.active_attempt.clone(), p.clock.seconds(), p.step)
        };
        if let Some(request) = request {
            self.save_partial().await?;
            let error = json!({"kind": "provider", "message": reason});
            self.w(move |db| db.fail_request(&request, &error, reasoning)).await?;
        }
        if let Some(attempt) = attempt {
            let reason = reason.to_owned();
            self.w(move |db| db.finish_attempt(&attempt, "failed", Some(&reason))).await?;
        }
        // The fallback lasts this turn only: the session row keeps its model.
        let name = model.split_once('/').map_or(model, |(_, name)| name).to_owned();
        let vision = self.image_capability(model).await;
        self.runtime.state().vision.insert(name.clone(), vision);
        let effort = {
            let mut p = lock(&self.progress);
            p.model = name;
            p.model_ref = model.to_owned();
            p.fallback_from.get_or_insert_with(|| previous.to_owned());
            p.reasoning_effort = self.runtime.effort_for(&self.session_id, model).map_err(host_error)?;
            p.reasoning_effort.clone()
        };
        let request = self.begin_request(step, Some(model.to_owned()), effort).await?;
        self.new_request(&request);
        Ok(())
    }

    fn clock_seconds(&self) -> Option<f64> {
        lock(&self.progress).clock.seconds()
    }

    /// Record how a turn that did not complete ended. Each write is attempted even when an earlier one fails.
    fn fail(&self, failure: Failure, start: &TurnStart) -> bool {
        let runtime = &self.runtime;
        let id = self.turn_id.as_str();
        let (request, attempt, started, finished, step, prompt_stored, via) = {
            let p = lock(&self.progress);
            (
                p.active_request.clone(),
                p.active_attempt.clone(),
                p.started.clone(),
                p.finished.clone(),
                p.step,
                p.prompt_stored,
                p.via.clone(),
            )
        };
        let reasoning = self.clock_seconds();
        let db = || runtime.store.db();
        let (error, status, attempt_status, call_failure) = match &failure {
            Failure::Interrupted => (
                json!({"kind": "interrupted", "message": "interrupted by the user"}),
                "interrupted",
                "interrupted",
                None,
            ),
            Failure::Provider { error, .. } | Failure::Request(error) => (error.clone(), "failed", "failed", None),
            Failure::DiskFull => (
                json!({"kind": "disk_full", "message": diskspace::turn_message()}),
                "failed",
                "failed",
                Some("the disk was full".to_owned()),
            ),
            Failure::Internal(text) => {
                tracing::error!("turn {id} of session {} failed unexpectedly: {text}", self.session_id);
                let text: String = text.chars().take(300).collect();
                (
                    json!({"kind": "internal", "message": format!("Nexus failed during this turn: {text}")}),
                    "failed",
                    "failed",
                    Some(text),
                )
            }
        };
        let message = error["message"].as_str().unwrap_or_default().to_owned();
        if let Some(request) = &request {
            match &failure {
                Failure::Interrupted => {
                    // The text streamed so far stays in the conversation. Reasoning and unfinished tool
                    // calls cannot be replayed, so they are not kept.
                    let text: String =
                        runtime.state().live_partials.get(&self.session_id).map_or_else(String::new, |partial| {
                            partial
                                .parts
                                .iter()
                                .filter(|p| p["type"] == "text")
                                .filter_map(|p| p["text"].as_str())
                                .collect()
                        });
                    let text = text.trim_end();
                    if !text.is_empty() {
                        let message = Message { role: Role::Assistant, parts: vec![text_part(text)] };
                        let stored = db().save_assistant_message(&self.session_id, &message, id, Some(request));
                        if let Some(stored) = tolerate(id, "saving the partial text", stored) {
                            tolerate(id, "publishing it", runtime.publish_message(&self.session_id, &stored));
                        }
                    }
                    let done = db().interrupt_request(request, None, Some("interrupted by the user"), reasoning);
                    tolerate(id, "interrupt_request", done);
                }
                Failure::DiskFull | Failure::Internal(_) => {
                    let done = db().interrupt_request(request, None, Some(&message), reasoning);
                    tolerate(id, "interrupt_request", done);
                }
                Failure::Provider { .. } | Failure::Request(_) => {
                    tolerate(id, "fail_request", db().fail_request(request, &error, reasoning));
                }
            }
        }
        if let Some(attempt) = &attempt {
            let reason = (!matches!(failure, Failure::Interrupted)).then_some(message.as_str());
            tolerate(id, "finish_attempt", db().finish_attempt(attempt, attempt_status, reason));
        }
        if matches!(failure, Failure::Interrupted | Failure::DiskFull | Failure::Internal(_)) {
            let waiting = if matches!(failure, Failure::Interrupted) {
                tolerate(id, "reading pending approvals", runtime.pending_approval_calls(&self.session_id))
                    .unwrap_or_default()
            } else {
                HashSet::new()
            };
            let closed = runtime.close_dangling_calls(
                &self.session_id,
                &started,
                &finished,
                id,
                &waiting,
                call_failure.as_deref(),
            );
            tolerate(id, "closing calls", closed);
        }
        if matches!(failure, Failure::DiskFull) {
            if !prompt_stored && let Some(prompt) = &start.message {
                runtime.state().disk_full_prompts.insert(self.session_id.clone(), (prompt.clone(), via));
                if tolerate(id, "saving the accepted prompt", runtime.flush_disk_full_prompt(&self.session_id))
                    .is_some()
                {
                    lock(&self.progress).prompt_stored = true;
                }
            }
            runtime.state().disk_full_turns.insert(id.to_owned());
        }
        runtime.fail_session(&self.session_id, &error);
        let done = db().finish_turn(id, status, step, Some(&error));
        tolerate(id, "finishing turn", done).is_some()
    }

    /// What `_run`'s `finally` does: close what is open, settle inputs and waits, and announce idle or start
    /// the next turn.
    async fn finish(
        &self,
        closed: bool,
        completed: bool,
        interrupted: bool,
        start: &TurnStart,
        cancel: &CancellationToken,
        rate_hold: Option<(Option<f64>, String)>,
    ) {
        let runtime = &self.runtime;
        let id = self.turn_id.as_str();
        let sid = self.session_id.as_str();
        let db = || runtime.store.db();
        let (step, input_id, request, attempt, reasoning) = {
            let p = lock(&self.progress);
            let reasoning = p.clock.peek();
            (p.step, p.input_id.clone(), p.active_request.clone(), p.active_attempt.clone(), reasoning)
        };
        let partial = runtime.state().live_partials.remove(sid);
        if let Some(mut partial) = partial {
            partial.reasoning_seconds = reasoning;
            tolerate(id, "saving partial", db().save_partial(&partial.request_id, &partial.json()));
        }
        if !closed {
            let message = "the turn ended without a recorded outcome";
            if let Some(request) = request {
                let seconds = self.clock_seconds();
                tolerate(id, "interrupt_request", db().interrupt_request(&request, None, Some(message), seconds));
            }
            if let Some(attempt) = attempt {
                tolerate(id, "finish_attempt", db().finish_attempt(&attempt, "failed", Some(message)));
            }
            let error = json!({"kind": "internal", "message": message});
            tolerate(id, "finishing turn", db().finish_turn(id, "interrupted", step, Some(&error)));
        }
        // Before idle, so a client has the closed turn when it sees the session idle.
        tolerate(id, "publishing the turn summary", runtime.publish_turn_summary(sid, id, closed).await);
        if completed && let Some(services) = runtime.services() {
            services.after_turn(sid);
        }
        if let Some(browser) = runtime.browser_service.get() {
            browser.turn_ended(sid).await;
        }
        let mut handed_off = false;
        let before = tolerate(id, "reading the session", db().session(sid)).flatten();
        let mock_model = tolerate(id, "reading the model", runtime.model_ref(sid))
            .flatten()
            .is_none_or(|reference| reference.is_empty() || reference.starts_with("mock/"));
        if completed
            && runtime.background_requests.load(std::sync::atomic::Ordering::Relaxed)
            && before
                .as_ref()
                .is_some_and(|s| s.parent_id.is_some() && !s.fork.as_deref().is_some_and(|fork| !fork.is_empty()))
            && !cancel.is_cancelled()
            && !mock_model
        {
            handed_off = runtime.auto_handoff_current(sid, cancel).await;
        }
        runtime.state().turns.remove(sid);
        runtime.state().cache_blocked.insert(sid.to_owned(), false);
        runtime.cache_waiting(sid).await;
        // Taken only after the turn is gone, so a due timer or a user message can start the next turn at once.
        if let Some((retry_after, model)) = rate_hold {
            runtime.enter_rate_hold(sid, model, retry_after).await;
        }
        // A reserved input whose first message did not commit remains pending.
        if let Some(input_id) = input_id {
            tolerate(id, "releasing the input", runtime.inputs.unclaim(&input_id));
        }
        // Steers that arrived at the terminal boundary did not reach the model.
        let steers = tolerate(id, "listing steers", runtime.inputs.list(Some(sid), Some("steer"))).unwrap_or_default();
        for item in steers {
            let input = item["id"].as_str().unwrap_or_default().to_owned();
            if runtime.inputs.is_reserved(&input) {
                continue; // an interrupt is about to start it
            }
            tolerate(id, "queuing a steer", runtime.inputs.requeue(&input));
            if let Some(item) = tolerate(id, "reading a steer", runtime.inputs.get(sid, &input)) {
                runtime.publish_session(sid, "input.updated", item);
            }
        }
        let pending =
            || tolerate(id, "listing inputs", runtime.inputs.list(Some(sid), None)).is_some_and(|l| !l.is_empty());
        if (interrupted || !closed) && pending() {
            runtime.hold_inputs(sid, true);
        }
        // A move queued during the turn lands here if no later call boundary did.
        tolerate(id, "moving the directory", runtime.apply_pending_directory(sid));
        runtime.cancel_approvals(sid);
        runtime.close_questions(Some(&HashSet::from([sid.to_owned()])), "the turn ended without an answer");
        let mut leftover = runtime.state().inboxes.remove(sid).unwrap_or_default();
        let watcher = runtime.state().notify.get(sid).cloned();
        if !handed_off && runtime.state().notify.contains_key(sid) {
            tolerate(id, "delivering the report", runtime.deliver(sid).await);
        }
        if handed_off {
            tolerate(
                id,
                "moving inputs to the continuation",
                runtime.move_to_continuation(sid, std::mem::take(&mut leftover)),
            );
        }
        let session = tolerate(id, "reading the session", db().session(sid)).flatten();
        let queued = tolerate(id, "reading the queue", runtime.inputs.queued(sid)).unwrap_or_default();
        if runtime.is_rate_held(sid) {
            // A held session still saves what arrived while the failed turn ran, but starts nothing.
            if !leftover.is_empty() && session.is_some() {
                let notices: Vec<Notice> = leftover.into_iter().map(notice_of).collect();
                let text = notices.iter().map(|n| n.text.as_str()).collect::<Vec<_>>().join("\n\n");
                let metadata = notices.into_iter().filter_map(|n| n.metadata).collect();
                tolerate(id, "appending the held notices", runtime.notify_session(sid, &text, metadata, false));
            }
        } else if let Some(next) = queued.first()
            && session.is_some()
            && diskspace::critical()
            && !completed
        {
            let _ = next;
            runtime.hold_inputs(sid, true);
        } else if let Some(next) = queued.first()
            && session.is_some()
        {
            if !leftover.is_empty() {
                runtime.state().inboxes.entry(sid.to_owned()).or_default().extend(leftover);
            }
            tolerate(id, "starting the queued input", runtime.start_input(sid, next, true));
            if let Some(watcher) = watcher.as_ref()
                && db().session(watcher).ok().flatten().is_some()
            {
                tolerate(id, "routing the queued report", runtime.route_report(sid, watcher));
            }
        } else if !leftover.is_empty() && session.is_some() {
            // Notices that arrived as the turn ended.
            let notices: Vec<Notice> = leftover.into_iter().map(notice_of).collect();
            let text = notices.iter().map(|n| n.text.as_str()).collect::<Vec<_>>().join("\n\n");
            let metadata = notices.into_iter().filter_map(|n| n.metadata).collect();
            if let Some(watcher) = watcher.as_ref() {
                tolerate(id, "routing the report", runtime.route_report(sid, watcher));
            }
            if session.as_ref().is_some_and(|s| s.kind == "manager") {
                tolerate(id, "appending the notices", runtime.notify_session(sid, &text, metadata, false));
            } else {
                tolerate(id, "prompting with the notices", runtime.prompt_notice(sid, &text, metadata));
            }
        } else {
            let busy = session
                .as_ref()
                .is_some_and(|s| tolerate(id, "reading busy state", runtime.session_busy(s)).unwrap_or(false));
            let mut idle = json!({"status": if busy { "busy" } else { "idle" }, "turn_id": id, "origin": start.origin});
            if start.ticket_notice {
                idle["ticket_notice"] = true.into();
            }
            if busy {
                idle["turn_finished"] = true.into();
            }
            if let Some(continuation) = &start.continuation {
                idle["continuation"] = continuation.clone();
                if !continuation["reconciliation"].is_null() {
                    idle["reconciled"] = continuation["reconciliation"].clone();
                }
            }
            runtime.publish_session(sid, "session.status", idle);
            if let Some(session) = session.as_ref().filter(|s| s.parent_id.is_none()) {
                let snapshot = tolerate(id, "reading the snapshot", db().snapshot(sid)).flatten();
                let request = snapshot.as_ref().map(|s| &s["start_in_worktree"]);
                if request.is_some_and(|r| !r.is_null() && r["entered"].is_null()) {
                    // The worktree request's state changes from `requested` to `not_entered` with the first turn.
                    tolerate(id, "announcing the session", runtime.publish_updated(&session.id));
                }
            }
            if completed
                && runtime.background_requests.load(std::sync::atomic::Ordering::Relaxed)
                && session.as_ref().is_some_and(|s| s.parent_id.is_none())
                && !mock_model
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let background = runtime.shared();
                let session_id = sid.to_owned();
                let task = handle.spawn(async move {
                    let _ = background.auto_handoff(&session_id).await;
                });
                let mut state = runtime.state();
                state.background.retain(|handle| !handle.is_finished());
                state.background.push(task);
            }
        }
        if completed {
            tolerate(id, "checking the ticket notice", crate::ticket_notice::after_turn(runtime, sid));
        }
        if let Some(services) = runtime.services() {
            services.turn_settled(sid);
        }
        let session = tolerate(id, "reading the session", db().session(sid)).flatten();
        if let Some(parent) = session.and_then(|s| s.parent_id)
            && let Some(parent) = tolerate(id, "reading the parent", db().session(&parent)).flatten()
            && !runtime.session_busy(&parent).unwrap_or(true)
        {
            runtime.publish_session(&parent.id, "session.status", json!({"status": "idle"}));
        }
        if closed && tolerate(id, "closing recovery", db().set_turn_recovery(id, "none", true)).is_some() {
            runtime.state().disk_full_turns.remove(id);
        }
        let resolved = db().resolve_mutations_for_turn(id, Some(runtime.mutation_lifetime));
        tolerate(id, "resolving mutations", resolved);
        runtime.retention.note_terminal();
    }
}

async fn run_turn(run: Arc<TurnRun>, start: TurnStart, cancel: CancellationToken) {
    let turn_cancel = cancel.clone();
    let driven = AssertUnwindSafe(run.drive(&start, cancel)).catch_unwind().await;
    let outcome = driven.unwrap_or_else(|panic| Err(Failure::Internal(format!("panic: {}", panic_text(&*panic)))));
    let (mut completed, mut interrupted, mut closed) = (false, false, false);
    let mut rate_hold: Option<(Option<f64>, String)> = None;
    let recorded = std::panic::catch_unwind(AssertUnwindSafe(|| match outcome {
        Ok(()) => {
            run.runtime.state().rate_hold_carry.remove(&run.session_id);
            let step = lock(&run.progress).step;
            let done = run.runtime.store.db().finish_turn(&run.turn_id, "completed", step, None);
            match done {
                Ok(_) => (true, false, true),
                Err(error) => {
                    let failure = failure_of_host(error.to_string());
                    (false, true, run.fail(failure, &start))
                }
            }
        }
        Err(failure) => {
            // Queued inputs wait after an interrupt or a crash, not after a provider's refusal.
            let hold = matches!(failure, Failure::Interrupted | Failure::DiskFull | Failure::Internal(_));
            let rate = match &failure {
                Failure::Provider { error, retry_after } if error["status"].as_u64() == Some(429) => {
                    Some((*retry_after, lock(&run.progress).model_ref.clone()))
                }
                _ => None,
            };
            let closed = run.fail(failure, &start);
            match rate {
                Some((retry_after, model)) => rate_hold = Some((retry_after, model)),
                None => {
                    run.runtime.state().rate_hold_carry.remove(&run.session_id);
                }
            }
            (false, hold, closed)
        }
    }));
    if let Ok(result) = recorded {
        (completed, interrupted, closed) = result;
    }
    if AssertUnwindSafe(run.finish(closed, completed, interrupted, &start, &turn_cancel, rate_hold))
        .catch_unwind()
        .await
        .is_err()
    {
        // Last resort: the turn must not stay running.
        let error = json!({"kind": "internal", "message": "the turn ended without a recorded outcome"});
        let done = run.runtime.store.db().finish_turn(&run.turn_id, "interrupted", 0, Some(&error));
        tolerate(&run.turn_id, "finishing turn", done);
    }
}

impl Runtime {
    /// Start the task of a turn whose row is already committed.
    pub(crate) fn start_task(self: &Arc<Self>, session_id: &str, turn_id: &str, start: TurnStart) {
        let mut progress = Progress::new();
        progress.input_id = start.input_id.clone();
        progress.via = start.via.clone();
        let run = Arc::new(TurnRun {
            runtime: self.clone(),
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            progress: Mutex::new(progress),
            live: Arc::default(),
        });
        self.spawn_turn(session_id, move |_, cancel| run_turn(run, start, cancel));
    }

    pub(crate) fn publish_session(&self, session_id: &str, kind: &str, data: Value) {
        if let Err(error) = self.bus.publish(kind, data, Publish::session(session_id)) {
            tracing::warn!("publishing {kind} for {session_id} failed: {error}");
        }
    }

    pub(crate) fn publish_updated(&self, session_id: &str) -> Result<(), CoreError> {
        let session = self.session(session_id)?;
        let data = self.session_json(&session)?;
        self.publish_session(session_id, "session.updated", data);
        Ok(())
    }

    pub(crate) fn hold_inputs(&self, session_id: &str, held: bool) {
        match self.inputs.hold(session_id, held) {
            Ok(()) => self.publish_session(session_id, "input.held", json!({"session_id": session_id, "held": held})),
            Err(error) => tracing::warn!("holding the queue of {session_id} failed: {error}"),
        }
    }

    /// Announce a saved message once; keep its durable event id for recovery.
    pub(crate) fn publish_message(&self, session_id: &str, stored: &StoredMessage) -> Result<(), CoreError> {
        let data = crate::common::message_json(stored);
        let event = self.bus.publish("message.added", data, Publish::session(session_id))?;
        if let Some(event) = event["id"].as_i64() {
            self.store.db().link_message_event(&stored.id, event)?;
        }
        Ok(())
    }

    pub(crate) async fn apublish_message(&self, session_id: &str, stored: &StoredMessage) -> Result<(), CoreError> {
        let data = crate::common::message_json(stored);
        let event = self.bus.apublish("message.added", data, Publish::session(session_id)).await?;
        if let Some(event) = event["id"].as_i64() {
            let id = stored.id.clone();
            self.store.w(move |db| db.link_message_event(&id, event)).await?;
        }
        Ok(())
    }

    pub(crate) fn fail_session(&self, session_id: &str, error: &Value) {
        {
            let mut state = self.state();
            let message = error["message"].as_str().unwrap_or_default().to_owned();
            state.errors.insert(session_id.to_owned(), message);
            state.error_details.insert(session_id.to_owned(), error.clone());
        }
        self.publish_session(session_id, "session.error", error.clone());
        if let Some(services) = self.services() {
            services.run_failed(session_id, error);
        }
    }

    pub(crate) fn flush_disk_full_prompt(&self, session_id: &str) -> Result<(), CoreError> {
        let Some(pending) = self.state().disk_full_prompts.remove(session_id) else { return Ok(()) };
        let stored = self.store.db().append_message(session_id, &pending.0, pending.1.as_deref(), &[]);
        match stored {
            Ok(stored) => self.publish_message(session_id, &stored),
            Err(error) => {
                self.state().disk_full_prompts.insert(session_id.to_owned(), pending);
                Err(error.into())
            }
        }
    }

    /// Calls still waiting for a user decision when a turn was cancelled. The durable `permission.asked` and
    /// `permission.replied` records are the evidence: the in-memory wait is already unwound.
    pub(crate) fn pending_approval_calls(&self, session_id: &str) -> Result<HashSet<String>, CoreError> {
        let db = self.store.db();
        let since = db.messages(session_id)?.last().map(|m| m.created);
        let lifecycle = db.wait_lifecycle(session_id, since)?;
        drop(db);
        Ok(crate::recovery::open_approvals(&lifecycle)
            .into_iter()
            .filter(|(_, r)| !r["replied"].as_bool().unwrap_or(false) || r["outcome"] == "cancelled")
            .map(|(call_id, _)| call_id)
            .collect())
    }

    /// Give every call of the last assistant message a result, so the next request is provider-valid.
    /// `failure` is set when Nexus itself failed rather than the user interrupting.
    pub(crate) fn close_dangling_calls(
        &self,
        session_id: &str,
        started: &[String],
        finished: &HashMap<String, ToolResult>,
        turn_id: &str,
        waiting: &HashSet<String>,
        failure: Option<&str>,
    ) -> Result<(), CoreError> {
        let messages = self.store.db().messages(session_id)?;
        let Some(last) = messages.last().filter(|m| m.message.role == Role::Assistant) else { return Ok(()) };
        let calls: Vec<&ToolCall> = last
            .message
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            return Ok(());
        }
        let cause = match failure {
            Some(failure) => format!("Nexus failed during this turn ({failure})"),
            None => "interrupted by the user".to_owned(),
        };
        let mut parts = Vec::with_capacity(calls.len());
        for call in calls {
            let error = |output: String| ToolResult {
                call_id: call.id.clone(),
                output,
                is_error: true,
                ..ToolResult::default()
            };
            let part = if let Some(result) = finished.get(&call.id) {
                result.clone()
            } else if waiting.contains(&call.id) {
                error(format!("{cause} while this call was waiting for approval; it did not run"))
            } else if started.contains(&call.id)
                && matches!(call.name.as_str(), "session" | "fork")
                && let Some(child) = self.child_for_call(session_id, &call.id)?
            {
                let kept = failure.is_none() && self.state().kept_interrupts.contains(session_id);
                let outcome = if failure.is_some() {
                    "the sub agent was not stopped and may still be working"
                } else if kept {
                    "the sub agent was not stopped and is still working. Its result will arrive as a sub agent report"
                } else {
                    "the sub agent was interrupted too and may have changed the workspace. On continue this \
                     session resumes it and its result will arrive as a sub agent report"
                };
                error(format!(
                    "{cause} while sub agent {} ({}) was working; {outcome}.{}{}",
                    child.id,
                    Self::child_label(&child),
                    self.resume_hint(Some(session_id), &child.id)?,
                    self.child_size(&child.id)?
                ))
            } else if started.contains(&call.id) {
                error(format!(
                    "{cause} while this tool was running; its result is unknown and it may have changed \
                     the workspace"
                ))
            } else {
                error(format!("{cause} before this tool ran"))
            };
            parts.push(Part::ToolResult(part));
        }
        let message = Message { role: Role::Tool, parts };
        let stored = self.store.db().save_tool_message(session_id, &message, Some(turn_id))?;
        self.publish_message(session_id, &stored)
    }

    /// Announce a closed turn's summary: the same entry `GET /api/session/{id}/turn` returns.
    pub(crate) async fn publish_turn_summary(
        &self,
        session_id: &str,
        turn_id: &str,
        closed: bool,
    ) -> Result<(), CoreError> {
        let (sid, tid) = (session_id.to_owned(), turn_id.to_owned());
        let summary =
            self.store.r(move |db| Ok(if db.session(&sid)?.is_some() { db.turn_summary(&tid)? } else { None })).await?;
        let Some(mut summary) = summary else { return Ok(()) };
        if closed {
            summary["recovery"] = "none".into();
        }
        let checks = self.checks();
        checks.turn_finished(session_id, turn_id).await;
        checks.attach(session_id, std::slice::from_mut(&mut summary)).await;
        self.bus.apublish("turn.summary", summary, Publish::session(session_id)).await?;
        Ok(())
    }

    /// Stop the session's turn and those of every descendant, except that a user interrupt of the
    /// orchestrator stops only its own turn and leaves its sub agents running.
    pub async fn interrupt(&self, session_id: &str, reason: Option<&str>) -> Result<bool, CoreError> {
        // Stop ends a rate hold: its reports land in the timeline, nothing starts.
        if reason.is_none()
            && self.is_rate_held(session_id)
            && let Err(error) = self.end_rate_hold(session_id)
        {
            tracing::warn!("clearing the rate hold of {session_id} failed: {error}");
        }
        let descendants = self.store.db().descendants(session_id)?;
        let agent = self.store.db().session(session_id)?.map(|session| session.agent).unwrap_or_default();
        let keep = keeps_descendants(&agent, reason);
        let tree: HashSet<String> = if keep {
            HashSet::from([session_id.to_owned()])
        } else {
            std::iter::once(session_id.to_owned()).chain(descendants.iter().map(|c| c.id.clone())).collect()
        };
        let _mark = if keep {
            self.state().kept_interrupts.insert(session_id.to_owned());
            Some(KeptInterrupt { runtime: self, session_id: session_id.to_owned() })
        } else {
            None
        };
        if !keep && reason.is_none() {
            for child in &descendants {
                if !self.has_turn(&child.id) {
                    continue;
                }
                let db = self.store.db();
                let Some(current) = db.session(&child.id)? else { continue };
                if Runtime::resume_marker(&current).is_some() {
                    continue;
                }
                let route = self
                    .state()
                    .notify
                    .get(&child.id)
                    .cloned()
                    .or_else(|| {
                        (current.report_pending != 0 || current.report_to.is_some())
                            .then(|| current.report_to.clone())
                            .flatten()
                    })
                    .or_else(|| current.parent_id.clone());
                db.set_resume_marker(&child.id, session_id, route.as_deref())?;
            }
        }
        // Closing a pending question before cancelling its turn publishes one cancellation outcome, so a
        // reply racing with the interrupt cannot also resolve it.
        self.close_questions(Some(&tree), reason.unwrap_or("the turn was interrupted"));
        if !keep {
            for child in &descendants {
                self.state().notify.shift_remove(&child.id); // an interrupted parent is not woken by its children
                self.store.db().set_report_pending(&child.id, None)?;
            }
        }
        // The session stops first. Cancelling a waiting child first would hand the parent the child's
        // "interrupted" report as an ordinary result.
        let mut stopped = self.stop_turn(session_id).await;
        if !keep {
            for child in &descendants {
                stopped = self.stop_turn(&child.id).await || stopped;
            }
        }
        for target in &tree {
            self.stop_cache_warmer(target).await;
        }
        Ok(stopped)
    }

    /// The message as a provider should see it: each stored image carries its bytes. A model without image
    /// input, or an artifact whose bytes are gone, gets the text with a line saying the image was not sent.
    pub fn render_media(&self, message: &Message, model: &str) -> Message {
        self.render_media_owned(message.clone(), model)
    }

    pub(crate) fn render_media_owned(&self, mut message: Message, model: &str) -> Message {
        let sendable = self.state().vision.get(model).copied().unwrap_or(true);
        let load = |artifact: &str, mime: &str| -> Option<String> {
            let record = self.store.db().artifact(artifact).ok()??;
            let mime = if mime.is_empty() { record.get("mime")?.as_str()? } else { mime };
            self.data_url(record.get("sha")?.as_str()?, mime)
        };
        for part in &mut message.parts {
            match part {
                Part::Image(image) if message.role == Role::User && image.data_url.is_none() => {
                    let url = image.artifact.as_deref().and_then(|a| load(a, image.mime.as_deref().unwrap_or("")));
                    if let Some(url) = url {
                        image.data_url = Some(url);
                    } else {
                        *part = text_part(format!("[image {} not sent: its bytes are no longer stored]", image.name));
                    }
                }
                Part::ToolResult(result) if message.role == Role::Tool && !result.media.is_empty() => {
                    let total = result.media.len();
                    result.media.retain_mut(|item| {
                        let Some(url) = sendable.then(|| load(&item.artifact, &item.mime)).flatten() else {
                            return false;
                        };
                        item.data_url = Some(url);
                        true
                    });
                    let missed = total - result.media.len();
                    if missed > 0 {
                        let why =
                            if sendable { "its bytes are no longer stored" } else { "this model takes no image input" };
                        let plural = if missed == 1 { "" } else { "s" };
                        result.output.push_str(&format!("\n[{missed} image{plural} not sent: {why}]"));
                    }
                }
                _ => {}
            }
        }
        message
    }

    /// An artifact as a data URL, kept because every request repeats the history's images.
    fn data_url(&self, sha: &str, mime: &str) -> Option<String> {
        const CACHE_CHARS: usize = 64_000_000;
        let key = (sha.to_owned(), mime.to_owned());
        let cached = self.state().data_urls.shift_remove(&key);
        let present = nx_store::artifacts::blob_path(sha).ok()?.exists();
        let url = match cached.filter(|_| present) {
            Some(url) => url,
            None => {
                let bytes = nx_store::artifacts::read_blob(sha).ok()?;
                use base64::Engine as _;
                format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
            }
        };
        let mut state = self.state();
        state.data_urls.insert(key, url.clone());
        let mut total: usize = state.data_urls.values().map(String::len).sum();
        while total > CACHE_CHARS && state.data_urls.len() > 1 {
            total -= state.data_urls.shift_remove_index(0).map_or(0, |(_, v)| v.len());
        }
        Some(url)
    }
}
