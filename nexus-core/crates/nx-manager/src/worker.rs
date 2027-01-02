//! The call's owned tasks: the worker that runs queued utterances, the idle watch, and ending a call
//! (stop, cancel, a closed stream, shutdown). Every task ends by itself or by its token; none is detached
//! while a call lives.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use serde_json::{Map, Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::service::{Call, Forbidden, ManagerService, MessageKey, Utterance, VoiceFront, lock_state};
use crate::turn::{TurnState, USER_SOURCES};

pub(crate) struct Worker {
    pub(crate) wake: Arc<Notify>,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// What `retire` takes from a call for `teardown`, which does the slow part outside the Manager lock.
pub(crate) struct Retired {
    voice: Option<Arc<dyn VoiceFront>>,
    worker: Option<Worker>,
    /// `(episode, turn id)` of the turn this call stopped.
    interrupt: Option<(String, String)>,
}

/// The end of a turn, run even when the worker drops the turn's future.
struct TurnGuard<'a> {
    service: &'a ManagerService,
    call_id: String,
    turn_id: String,
    delegation_id: Option<String>,
    message: Option<MessageKey>,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        let (turn, live, error) = {
            let mut state = lock_state(self.service);
            let turn = match &state.turn {
                Some(turn) if turn.turn_id == self.turn_id => state.turn.take(),
                _ => None,
            };
            if let Some(delegation) = &self.delegation_id {
                state.voice_work.remove(&format!("{}:{delegation}", self.call_id));
            }
            let error = state.call.as_ref().filter(|c| c.call_id == self.call_id).and_then(|c| c.error.clone());
            (turn, state.live.clone(), error)
        };
        if let Some(turn) = &turn {
            crate::peers::complete_asked_turn(self.service, turn, error.as_ref());
        }
        if let Some(message) = &self.message {
            self.service.finish_message(message, "interrupted", None, None);
        }
        self.service.note_activity(Some(&self.call_id));
        if let Some(live) = live {
            let spoke = turn.as_ref().is_some_and(|t| !t.spoken.is_empty());
            let error = error.as_ref().and_then(|e| e.get("message")).and_then(Value::as_str);
            live.turn_done(self.delegation_id.as_deref(), spoke, if spoke { None } else { error });
        }
        if !self.service.set_phase(&self.call_id, "idle") {
            let call = lock_state(self.service).call.clone().filter(|c| c.call_id == self.call_id);
            if let Some(call) = call {
                self.service.publish_state(&call);
            }
        }
        self.service.publish_agent_state();
    }
}

impl ManagerService {
    /// Start the call's worker. The caller stores it in the state.
    pub(crate) fn spawn_worker(self: Arc<Self>, call_id: &str) -> Worker {
        let wake = Arc::new(Notify::new());
        let cancel = CancellationToken::new();
        let handle = tokio::spawn(self.work(call_id.to_owned(), wake.clone(), cancel.clone()));
        Worker { wake, cancel, handle }
    }

    async fn work(self: Arc<Self>, call_id: String, wake: Arc<Notify>, cancel: CancellationToken) {
        while !cancel.is_cancelled() {
            let next = {
                let mut state = lock_state(&self);
                let Some(call) = state.call.clone().filter(|c| c.active && c.call_id == call_id) else { return };
                state.queue.pop_front().map(|utterance| (call, utterance))
            };
            let Some((call, utterance)) = next else {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = wake.notified() => continue,
                }
            };
            // The user's own message may have taken the late answer along already.
            let told = utterance.source == "late" && lock_state(&self).pending_results.is_empty();
            let message = utterance.message.clone();
            tokio::select! {
                () = cancel.cancelled() => {
                    if let Some(message) = &message {
                        self.finish_message(message, "interrupted", None, None);
                    }
                    return;
                }
                () = self.run_turn(&call, utterance), if !told => {}
                () = std::future::ready(()), if told => {}
            }
            if call.typed_only {
                let _lock = self.lock.lock().await;
                let mut state = lock_state(&self);
                if state.call.as_ref().is_some_and(|c| c.call_id == call_id) && state.queue.is_empty() {
                    if let Some(call) = state.call.as_mut() {
                        call.active = false;
                    }
                    state.call = None;
                    // Dropping the handle of the current task only detaches it; it returns here.
                    state.worker = None;
                    return;
                }
            }
        }
    }

    /// Run one queued utterance as the Manager's turn. The caller is the call's worker task.
    pub(crate) async fn run_turn(&self, call: &Call, utterance: Utterance) {
        let turn_id = utterance.turn_id.clone();
        let delegation_id = utterance.delegation_id.clone();
        let message_key = utterance.message.clone();
        let mut dropped_forwarded = Vec::new();
        let active = {
            let mut state = lock_state(self);
            let active = state.call.as_ref().is_some_and(|c| c.active && c.call_id == call.call_id);
            if active {
                let turns = {
                    let current = state.call.as_mut().filter(|c| c.active && c.call_id == call.call_id);
                    match current {
                        Some(current) => {
                            current.turns += 1;
                            current.turns
                        }
                        None => 0,
                    }
                };
                let from_user = USER_SOURCES.contains(&utterance.source.as_str());
                if from_user {
                    state.user_utterances += 1;
                    if crate::tools::ManagerTools::clear_no(&utterance.text) {
                        let previous = state.user_utterances.saturating_sub(1);
                        let removed = state.confirmations.discard_asked_at_pending(previous);
                        let ids: Vec<String> = removed.iter().map(|(id, _)| id.clone()).collect();
                        state.confirmation_order.retain(|key| !ids.contains(key));
                        dropped_forwarded = removed;
                    }
                }
                let utterance_number = state.user_utterances;
                let text_for_words = utterance.text.clone();
                let source_for_words = utterance.source.clone();
                let mut turn = TurnState::new(utterance.turn_id, utterance.source, utterance.text, turns);
                turn.utterance = utterance_number;
                turn.audience = utterance.audience;
                turn.chain = if utterance.chain.is_empty() {
                    vec![self.agent_id().to_owned()]
                } else {
                    utterance.chain.clone()
                };
                turn.granted = utterance.granted.unwrap_or(from_user);
                turn.user_words = utterance.user_words.clone().unwrap_or(text_for_words);
                turn.user_source = utterance.user_source.clone().unwrap_or(source_for_words);
                turn.asked_by = utterance.asked_by.clone();
                turn.ask_reply = utterance.ask_reply.clone();
                turn.delegation_id = utterance.delegation_id;
                turn.episode_id = utterance.episode_id;
                turn.voice_transcript = utterance.voice_transcript;
                turn.voice_hint = utterance.voice_hint;
                turn.local = utterance.local;
                let via = utterance.via.clone();
                turn.user_via = utterance.user_via.clone().or_else(|| {
                    (utterance.asked_by.is_none()).then(|| via.clone()).flatten()
                });
                turn.via = utterance.via;
                turn.quoted = utterance.quoted;
                turn.message = utterance.message;
                turn.images = utterance.images;
                turn.images_quoted = utterance.images_quoted;
                turn.voice_note = utterance.voice_note;
                turn.source_tainted = utterance.source_tainted;
                turn.taint_bypass = utterance.taint_bypass;
                state.turn = Some(turn);
            }
            active
        };
        if !dropped_forwarded.is_empty() {
            crate::peers::drop_removed(self, &dropped_forwarded);
        }
        if !active {
            if let Some(key) = &message_key {
                self.finish_message(key, "interrupted", None, None);
            }
            return;
        }
        let raced = {
            let mut state = lock_state(self);
            let raced = state
                .turn
                .as_ref()
                .is_some_and(|turn| {
                    turn.asked_by.is_some()
                        && turn.taint_bypass
                        && crate::taint::privileged_target(&self.toolboxes())
                });
            if raced { state.turn.take() } else { None }
        };
        if let Some(turn) = raced {
            let name = self.agent_name();
            if let Some(reply) = &turn.ask_reply {
                reply.complete(crate::peers::AskOutcome {
                    status: crate::peers::AskStatus::Failed,
                    answer: format!(
                        "{name} now has computer, sessions or connections access, and this ask came from a tainted conversation and was let through without the user's confirmation only because {name} did not have those toolboxes then; nothing ran. Ask the user again from the user's conversation."
                    ),
                    pending: Vec::new(),
                    tainted: true,
                });
            }
            return;
        }
        if let Some(key) = &message_key {
            self.set_message_running(key);
        }
        let _guard = TurnGuard {
            service: self,
            call_id: call.call_id.clone(),
            turn_id: turn_id.clone(),
            delegation_id,
            message: message_key.clone(),
        };
        self.publish_agent_state();
        self.set_phase(&call.call_id, "thinking");
        let message = match AssertUnwindSafe(self.execute(call, &turn_id)).catch_unwind().await {
            Ok(Ok(())) => return,
            Ok(Err(message)) => message,
            Err(_) => "the turn stopped on an internal error".to_owned(),
        };
        tracing::warn!(error = %crate::redact::redact(&message), "manager turn failed");
        let fix = "Try again; if it keeps failing, run nexus doctor.";
        self.fail(call, &turn_id, "manager_error", &message, fix);
        if let Some(key) = &message_key {
            self.finish_message(
                key,
                "failed",
                None,
                Some(json!({"code": "manager_error", "message": message, "fix": fix})),
            );
        }
    }

    /// Seconds of silence after which an idle call ends.
    pub fn set_call_idle_seconds(&self, seconds: f64) {
        *crate::retrieval::lock(&self.call_idle_seconds) = seconds;
    }

    pub(crate) async fn idle_watch(self: Arc<Self>, call_id: String, cancel: CancellationToken) {
        loop {
            let timeout = *crate::retrieval::lock(&self.call_idle_seconds);
            let (remaining, blocked, stream_id) = {
                let state = lock_state(&self);
                let Some(call) = state.call.as_ref().filter(|c| c.active && c.call_id == call_id) else { return };
                let blocked = state.turn.is_some()
                    || !state.voice_work.is_empty()
                    || call.speaking
                    || state.live.as_ref().is_some_and(|live| live.pending() > 0 || live.pending_delegations() > 0);
                (state.last_activity + timeout - (self.clock)(), blocked, call.stream_id.clone())
            };
            let wait = if remaining > 0.0 {
                remaining
            } else if blocked {
                timeout
            } else {
                if let Err(error) = self.stop(&stream_id, Some(&call_id)).await {
                    tracing::debug!(%error, "idle call was already taken over");
                }
                return;
            };
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs_f64(wait.clamp(0.001, 3600.0))) => {}
            }
        }
    }

    /// End the call. Never stops a session. True when a given `call_id` is stale and ignored.
    pub async fn stop(&self, stream_id: &str, call_id: Option<&str>) -> Result<bool, Forbidden> {
        let retired = {
            let _lock = self.lock.lock().await;
            let call = self.holder(stream_id)?;
            if call_id.is_some_and(|id| id != call.call_id) {
                return Ok(true);
            }
            self.retire(&call, true)
        };
        self.teardown(retired).await;
        Ok(false)
    }

    /// Mark the call ended and take its voice and worker. Synchronous.
    pub(crate) fn retire(&self, call: &Call, publish: bool) -> Retired {
        let episode = self.preferred_episode_id();
        let (retired, ended, dropped, turn_message) = {
            let mut state = lock_state(self);
            let ended = state.call.as_mut().filter(|c| c.call_id == call.call_id).map(|c| {
                c.active = false;
                c.phase = "idle".into();
                c.clone()
            });
            if let Some(cancel) = state.idle.take() {
                cancel.cancel();
            }
            Self::carry_voice_transcript(&mut state);
            state.live_starting = false;
            let dropped: Vec<Utterance> = state.queue.drain(..).collect();
            state.voice_work.clear();
            let mut turn_message = None;
            let interrupt = state.turn.as_mut().and_then(|turn| {
                turn.cancelled = true;
                turn_message = turn.message.clone();
                let episode = turn.episode_id.clone().or(episode)?;
                Some((episode, turn.turn_id.clone()))
            });
            (Retired { voice: state.live.take(), worker: state.worker.take(), interrupt }, ended, dropped, turn_message)
        };
        self.interrupt_utterances(&dropped);
        if let Some(message) = &turn_message {
            self.finish_message(message, "interrupted", None, None);
        }
        self.holder_view.reset();
        self.stage.forget_card();
        if publish && let Some(ended) = ended {
            self.publish_state(&ended);
        }
        retired
    }

    pub(crate) async fn teardown(&self, retired: Retired) {
        if let Some(voice) = retired.voice {
            voice.close("done").await;
        }
        // A new call may have started on the same episode meanwhile; only the turn this call stopped
        // is interrupted.
        if let Some((episode, turn_id)) = retired.interrupt {
            let same = lock_state(self).turn.as_ref().is_some_and(|t| t.turn_id == turn_id);
            if same && let Err(error) = self.runtime.interrupt(&episode, "the turn was interrupted").await {
                tracing::warn!(error = %crate::redact::redact(&error.to_string()), "interrupting the Manager turn failed");
            }
        }
        if let Some(worker) = retired.worker {
            worker.cancel.cancel();
            if tokio::task::try_id() != Some(worker.handle.id())
                && let Err(error) = worker.handle.await
            {
                tracing::warn!(%error, "the Manager worker ended abnormally");
            }
        }
    }

    /// Retire `call` if it is still the active one.
    pub(crate) async fn end_call(&self, call_id: &str) {
        let retired = {
            let _lock = self.lock.lock().await;
            let call = lock_state(self).call.clone().filter(|c| c.active && c.call_id == call_id);
            call.map(|call| self.retire(&call, true))
        };
        if let Some(retired) = retired {
            self.teardown(retired).await;
        }
    }

    /// Run `task` as one of the service's tasks; `shutdown` waits for it.
    pub(crate) fn background(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = crate::retrieval::lock(&self.tasks);
        tasks.retain(|task| !task.is_finished());
        tasks.push(tokio::spawn(task));
    }

    /// The holder's event stream closed: the call ends (a session is never touched).
    pub fn on_stream_closed(&self, stream_id: &str) {
        let call = lock_state(self).call.clone().filter(|c| c.active && c.stream_id == stream_id);
        if let (Some(call), Some(this)) = (call, self.self_arc()) {
            self.background(async move { this.end_call(&call.call_id).await });
        }
    }

    /// Barge-in: stop speech now; cancel the turn only if nothing has had side effects.
    pub async fn cancel(&self, stream_id: &str) -> Result<Value, Forbidden> {
        let call = self.holder(stream_id)?;
        let (turn_id, live, dropped, dropped_utterances) = {
            let mut state = lock_state(self);
            let dropped_utterances: Vec<Utterance> = state.queue.drain(..).collect();
            let dropped = dropped_utterances.len();
            if let Some(current) = state.call.as_mut() {
                current.speaking = false;
            }
            let live = state.live.clone();
            let turn_id = state.turn.as_mut().map(|turn| {
                turn.muted = true;
                turn.turn_id.clone()
            });
            (turn_id, live, dropped, dropped_utterances)
        };
        self.interrupt_utterances(&dropped_utterances);
        let Some(turn_id) = turn_id else {
            return Ok(json!({"cancelled": false, "muted": false, "dropped": dropped}));
        };
        if let Some(live) = live {
            live.stop_speaking().await;
        }
        let fallback = self.current_episode_id();
        let (episode, cancelled_message) = {
            let mut state = lock_state(self);
            match state.turn.as_mut().filter(|t| t.turn_id == turn_id) {
                Some(turn) if turn.acted => {
                    return Ok(json!({"cancelled": false, "muted": true, "dropped": dropped,
                                     "reason": "the turn already changed a session, so it keeps going"}));
                }
                Some(turn) => {
                    turn.cancelled = true;
                    (turn.episode_id.clone().or(fallback), turn.message.clone())
                }
                None => (None, None),
            }
        };
        if let Some(message) = &cancelled_message {
            self.finish_message(message, "interrupted", None, None);
        }
        if let Some(episode) = episode
            && let Err(error) = self.runtime.interrupt(&episode, "the turn was interrupted").await
        {
            tracing::warn!(error = %crate::redact::redact(&error.to_string()), "interrupting the Manager turn failed");
        }
        if let Some(current) = lock_state(self).call.as_mut().filter(|c| c.call_id == call.call_id) {
            current.speaking = false;
        }
        Ok(json!({"cancelled": true, "muted": true, "dropped": dropped}))
    }

    /// End the call without publishing, and wait for every task the service started.
    pub async fn shutdown(&self) {
        self.stopping.cancel();
        let retired = {
            let _lock = self.lock.lock().await;
            let call = lock_state(self).call.clone().filter(|c| c.active);
            call.map(|call| self.retire(&call, false))
        };
        if let Some(retired) = retired {
            self.teardown(retired).await;
        }
        let tasks = std::mem::take(&mut *crate::retrieval::lock(&self.tasks));
        for task in tasks {
            if let Err(error) = task.await {
                tracing::warn!(%error, "a Manager task ended abnormally");
            }
        }
        self.topics.drain().await;
    }

    /// Queue `utterance` for the current call's worker.
    pub(crate) fn queue_utterance(&self, utterance: Utterance) {
        let mut state = lock_state(self);
        state.queue.push_back(utterance);
        if let Some(worker) = &state.worker {
            worker.wake.notify_one();
        }
    }

    pub(crate) fn current_episode_id(&self) -> Option<String> {
        self.current_episode().map(|session| session.id)
    }

    pub(crate) fn new_typed_call(&self) -> Call {
        Call {
            call_id: format!("call_{}", nx_base::ids::token_hex(8)),
            client_id: "typed".into(),
            started: (self.clock)(),
            phase: "idle".into(),
            active: true,
            typed_only: true,
            ..Call::default()
        }
    }

    pub(crate) fn publish_caption(&self, turn_id: &str, role: &str, text: &str) {
        let mut data = Map::new();
        data.insert("turn_id".into(), turn_id.into());
        data.insert("role".into(), role.into());
        data.insert("text".into(), text.into());
        data.insert("final".into(), true.into());
        self.publish("manager.caption", data);
    }
}
