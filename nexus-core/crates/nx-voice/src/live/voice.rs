//! GPT-Live voice call orchestration. The Manager boundary is injected through [`LiveHost`].
//!
//! The voice service supplies audio transport only: the user's transcript is the authority for
//! delegations, Manager sentences are appended to the Manager timeline, and voice-model speech is
//! never published as Manager speech.

use super::media::{AudioCallback, Peer, PeerCallbacks, StateCallback};
use super::prompt::{with_context, with_status, INSTRUCTIONS, RECONNECT_NOTICE};
use super::protocol::{outbound, resolve_voice, LiveError, LiveEvent, LiveSession};
use super::recorder::{recording_enabled, Recorder};
use super::transport::{
    CallAnswer, ClosedHandler, CodexLiveTransport, EventHandler, LiveAuth, safe_detail,
};
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;

pub const MAX_HEARD_CHARS: usize = 4000;
pub const MAX_TURNS_KEPT: usize = 16;
pub const MAX_PENDING: usize = 8;
pub const MAX_APPEND_CHARS: usize = 8000;
const MAX_CLIENT_AUDIO_QUEUE: usize = 100;
const START_TIMEOUT_SECS: u64 = 60;

/// The manager-owned call fields needed by the voice session.
#[derive(Clone, Debug, Default)]
pub struct CallInfo {
    pub call_id: Option<String>,
    pub has_error: bool,
}

/// The three string inputs used to prepare a live session.
#[derive(Clone, Debug, Default)]
pub struct VoiceContext {
    pub digest: String,
    pub memory: String,
    pub soul: String,
}

/// Every operation that crosses from nx-voice into Manager is injected here. nx-voice has no
/// dependency on the Manager crate; implementations own call state, timeline and delegation policy.
#[async_trait]
pub trait LiveHost: Send + Sync {
    fn call_info(&self) -> CallInfo;
    fn settings(&self) -> Value;
    async fn voice_context(&self) -> Result<VoiceContext, String>;
    /// A receiver of changed status digests, or `None` when live updates are unavailable.
    async fn status_updates(&self) -> Option<tokio::sync::mpsc::Receiver<String>>;
    fn redact(&self, text: &str) -> String;
    fn set_error(&self, error: Option<Value>);
    fn set_listening(&self, listening: bool);
    fn set_speaking(&self, speaking: bool);
    fn note_activity(&self, call_id: Option<&str>);
    async fn voice_transcript(&self, text: &str);
    async fn record_voice(&self, role: &str, text: &str);
    async fn append_timeline(&self, text: &str, kind: &str, delegation_id: Option<&str>);
    async fn deliver_delegation(&self, user_text: &str, delegation_id: &str);
    async fn live_ended(&self);
}

/// PCM16 output destination. Incoming client audio is supplied separately to `push_audio`.
#[async_trait]
pub trait PcmSink: Send + Sync {
    async fn send_pcm16(&self, pcm: Vec<u8>) -> Result<(), String>;
    async fn close(&self, code: u16);
}

/// Injectable transport seam; production calls use [`CodexLiveTransport`].
#[async_trait]
pub trait LiveTransport: Send + Sync {
    async fn start(
        &mut self,
        offer_sdp: &str,
        session: &LiveSession,
        on_event: EventHandler,
        on_closed: ClosedHandler,
    ) -> Result<CallAnswer, LiveError>;
    async fn send(&self, message: &Value) -> Result<(), LiveError>;
    async fn close(&mut self, reason: &str);
}

#[async_trait]
impl LiveTransport for CodexLiveTransport {
    async fn start(&mut self, offer_sdp: &str, session: &LiveSession, on_event: EventHandler,
                   on_closed: ClosedHandler) -> Result<CallAnswer, LiveError> {
        CodexLiveTransport::start(self, offer_sdp, session, on_event, on_closed).await
    }
    async fn send(&self, message: &Value) -> Result<(), LiveError> {
        CodexLiveTransport::send(self, message).await
    }
    async fn close(&mut self, reason: &str) { CodexLiveTransport::close(self, reason).await; }
}

pub type TransportFactory = Arc<dyn Fn() -> Box<dyn LiveTransport> + Send + Sync>;
pub type PeerFactory = Arc<dyn Fn() -> Result<Box<dyn Peer>, LiveError> + Send + Sync>;

#[derive(Default)]
struct AudioQueue {
    items: Mutex<VecDeque<Vec<u8>>>,
    ready: Notify,
}

impl AudioQueue {
    fn push(&self, pcm: Vec<u8>) {
        if pcm.is_empty() { return; }
        let mut items = self.items.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if items.len() >= MAX_CLIENT_AUDIO_QUEUE { items.pop_front(); }
        items.push_back(pcm);
        drop(items);
        self.ready.notify_one();
    }
    async fn next(&self) -> Option<Vec<u8>> {
        loop {
            let notified = self.ready.notified();
            if let Some(item) = self.items.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pop_front() {
                return Some(item);
            }
            notified.await;
        }
    }
}

#[derive(Default)]
struct State {
    heard: Vec<String>,
    partial: String,
    pending: usize,
    ending: bool,
    style: String,
    peer_state: String,
    accepting_input: bool,
    response_open: bool,
    stats: BTreeMap<String, u64>,
    sink: Option<Arc<dyn PcmSink>>,
    audio_queue: Option<Arc<AudioQueue>>,
    farewell: bool,
}

/// One live voice session. Construct it with injected Manager, peer and transport factories.
pub struct LiveVoice {
    host: Arc<dyn LiveHost>,
    peer_factory: PeerFactory,
    transport_factory: TransportFactory,
    prepared_offer: Mutex<Option<String>>,
    peer: AsyncMutex<Option<Box<dyn Peer>>>,
    transport: AsyncMutex<Option<Box<dyn LiveTransport>>>,
    recorder: AsyncMutex<Option<Arc<Recorder>>>,
    state: Mutex<State>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    send_lock: AsyncMutex<()>,
    weak_self: Mutex<Option<Weak<LiveVoice>>>,
    farewell_notify: Notify,
}

impl LiveVoice {
    pub fn new(host: Arc<dyn LiveHost>, auth: Arc<dyn LiveAuth>, peer_factory: PeerFactory) -> Arc<Self> {
        let auth_for_factory = Arc::clone(&auth);
        let factory: TransportFactory = Arc::new(move || {
            let client = reqwest::Client::new();
            Box::new(CodexLiveTransport::new(Arc::clone(&auth_for_factory), client))
        });
        Self::with_factories(host, auth, peer_factory, factory, None)
    }

    pub fn with_factories(host: Arc<dyn LiveHost>, _auth: Arc<dyn LiveAuth>, peer_factory: PeerFactory,
                          transport_factory: TransportFactory, prepared_offer: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            host, peer_factory, transport_factory, prepared_offer: Mutex::new(prepared_offer),
            peer: AsyncMutex::new(None), transport: AsyncMutex::new(None),
            recorder: AsyncMutex::new(None),
            state: Mutex::new(State { style: "codex".to_owned(), peer_state: "new".to_owned(),
                accepting_input: true, ..State::default() }),
            tasks: Mutex::new(Vec::new()), send_lock: AsyncMutex::new(()),
            weak_self: Mutex::new(None), farewell_notify: Notify::new(),
        }).also_self()
    }

    /// Signaling and sideband setup. The peer produces Core's SDP offer; credentials never reach the client.
    pub async fn open(self: &Arc<Self>) -> Result<(), LiveError> {
        self.make_recorder().await;
        let voice_setting = self.host.settings().get("live_voice").and_then(Value::as_str).unwrap_or("").to_owned();
        let voice = resolve_voice(&voice_setting).map_err(|error| LiveError::new("live_voice", error))?;
        let mut peer = (self.peer_factory)().map_err(|error| {
            if error.code == "live_unsupported" { error }
            else { LiveError::new("live_unsupported", "GPT-Live audio needs the aiortc package; reinstall Nexus.") }
        })?;
        self.install_peer_callbacks(&mut *peer);
        let context = self.host.voice_context().await.unwrap_or_default();
        let base = if context.digest.is_empty() { INSTRUCTIONS.to_owned() } else { with_status(&context.digest) };
        let instructions = with_context(&base, &context.memory, &context.soul);
        let prepared = self.prepared_offer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let offer = match prepared { Some(value) => value, None => peer.offer().await.map_err(|error|
            LiveError::new("live_signaling", safe_detail(&error.to_string(), 300)))? };
        let mut transport = (self.transport_factory)();
        let weak = Arc::downgrade(self);
        let on_event: EventHandler = Arc::new(move |event| {
            let weak = weak.clone();
            Box::pin(async move { if let Some(call) = weak.upgrade() { call.on_event(event).await; } })
        });
        let weak = Arc::downgrade(self);
        let on_closed: ClosedHandler = Arc::new(move |reason, error| {
            let weak = weak.clone();
            Box::pin(async move { if let Some(call) = weak.upgrade() { call.on_closed(&reason, error.as_deref()).await; } })
        });
        let answer = match tokio::time::timeout(std::time::Duration::from_secs(START_TIMEOUT_SECS),
            transport.start(&offer, &LiveSession { instructions, voice, ..LiveSession::default() }, on_event, on_closed)).await {
            Err(_) => {
                self.fail("Timed out starting the call", "live_timeout", "Start the call again.");
                transport.close("startup_failed").await;
                let _ = peer.close().await;
                self.finish_recording("startup_failed").await;
                return Err(LiveError::new("live_timeout", "Timed out starting the call"));
            }
            Ok(Err(error)) => {
                let message = safe_detail(&error.message, 300);
                self.fail(&message, &error.code, "Start the call again.");
                transport.close("startup_failed").await;
                let _ = peer.close().await;
                self.finish_recording("startup_failed").await;
                return Err(LiveError::new(error.code, message));
            }
            Ok(Ok(answer)) => answer,
        };
        if let Err(error) = peer.accept(&answer.answer_sdp).await {
            let _ = transport.close("startup_failed").await;
            let _ = peer.close().await;
            self.finish_recording("startup_failed").await;
            return Err(LiveError::new("live_signaling", safe_detail(&error.to_string(), 300)));
        }
        *self.peer.lock().await = Some(peer);
        *self.transport.lock().await = Some(transport);
        if !context.digest.is_empty() { self.start_status_updates().await; }
        Ok(())
    }

    fn install_peer_callbacks(self: &Arc<Self>, peer: &mut dyn Peer) {
        let weak = Arc::downgrade(self);
        let on_audio: Option<AudioCallback> = Some(Arc::new(move |pcm| {
            if let Some(call) = weak.upgrade() { call.on_audio(pcm); }
        }));
        let weak = Arc::downgrade(self);
        let on_lost: Option<StateCallback> = Some(Arc::new(move |why: String| {
            if let Some(call) = weak.upgrade() {
                let weak_again = Arc::downgrade(&call);
                call.spawn(async move { if let Some(call) = weak_again.upgrade() { call.on_closed("peer_lost", Some(&why)).await; } });
            }
        }));
        let weak = Arc::downgrade(self);
        let on_state: Option<StateCallback> = Some(Arc::new(move |state: String| {
            if let Some(call) = weak.upgrade() {
                call.state().peer_state = state;
            }
        }));
        peer.set_callbacks(PeerCallbacks { on_audio, on_lost, on_state });
    }

    async fn make_recorder(&self) {
        let settings = self.host.settings();
        if recording_enabled(&settings, None) {
            match Recorder::new(None).await {
                Ok(recorder) => *self.recorder.lock().await = Some(Arc::new(recorder)),
                Err(error) => tracing::error!(%error, "could not start GPT-Live call recording"),
            }
        }
    }

    async fn start_status_updates(self: &Arc<Self>) {
        if let Some(mut updates) = self.host.status_updates().await {
            let weak = Arc::downgrade(self);
            self.spawn(async move {
                while let Some(text) = updates.recv().await {
                    let Some(call) = weak.upgrade() else { break };
                    call.append(&format!("Status update: {text}"), "quiet", None).await;
                }
            });
        }
    }

    /// Attach or replace the PCM sink. Client disconnect does not end the call.
    pub async fn attach_client(self: &Arc<Self>, sink: Arc<dyn PcmSink>) {
        let queue = Arc::new(AudioQueue::default());
        let previous = {
            let mut state = self.state();
            let old = state.sink.replace(Arc::clone(&sink));
            state.audio_queue = Some(Arc::clone(&queue));
            state.stats.entry("client.attach".into()).and_modify(|n| *n += 1).or_insert(1);
            old
        };
        if let Some(old) = previous { old.close(4409).await; }
        let weak = Arc::downgrade(self);
        self.spawn(async move {
            while let Some(pcm) = queue.next().await {
                let Some(call) = weak.upgrade() else { break };
                let current = call.state().sink.clone();
                let Some(current) = current else { break };
                if current.send_pcm16(pcm).await.is_err() { break; }
            }
        });
    }

    /// Forward one PCM16 microphone packet. Audio is ignored after a spoken farewell.
    pub async fn push_audio(&self, pcm: &[u8]) {
        if pcm.is_empty() || !self.state().accepting_input { return; }
        self.bump("audio.from_client");
        if let Some(recorder) = self.recorder.lock().await.as_ref() { recorder.audio_in(pcm).await; }
        if let Some(peer) = self.peer.lock().await.as_mut() { peer.push(pcm); }
    }

    pub async fn set_muted(&self, muted: bool) {
        if let Some(peer) = self.peer.lock().await.as_mut() { peer.set_muted(muted); }
        self.record_event(if muted { "client.mute" } else { "client.unmute" }, Map::new()).await;
    }

    pub fn stop_input(&self) { self.state().accepting_input = false; }
    pub async fn wait_farewell(&self) {
        loop {
            let ready = self.state().farewell;
            if ready { return; }
            self.farewell_notify.notified().await;
        }
    }

    /// Close audio and sideband resources exactly once; task cancellation never cancels Manager work.
    pub async fn close(&self, reason: &str) {
        {
            let mut state = self.state();
            if state.ending { return; }
            state.ending = true;
            state.farewell = true;
        }
        self.farewell_notify.notify_waiters();
        self.finish_recording(reason).await;
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for task in tasks { task.abort(); }
        let sink = { self.state().sink.take() };
        if let Some(sink) = sink { sink.close(1000).await; }
        if let Some(peer) = self.peer.lock().await.take() { let _ = peer.close().await; }
        if let Some(mut transport) = self.transport.lock().await.take() { transport.close(reason).await; }
    }

    async fn on_closed(&self, reason: &str, error: Option<&str>) {
        if self.state().ending { return; }
        let message = match reason {
            "remote_closed" => "The voice service ended the call.",
            "sideband_lost" => "The connection to GPT-Live was lost.",
            _ => "The voice call ended.",
        };
        self.fail(error.unwrap_or(message), "live_closed", "Start the call again.");
        { let mut state = self.state(); state.ending = true; state.farewell = true; }
        self.farewell_notify.notify_waiters();
        let weak = self.weak_self.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(weak) = weak { self.spawn(async move { if let Some(call) = weak.upgrade() { call.drop_resources().await; } }); }
    }

    async fn drop_resources(&self) {
        self.finish_recording("ended").await;
        if let Some(peer) = self.peer.lock().await.take() { let _ = peer.close().await; }
        if let Some(mut transport) = self.transport.lock().await.take() { transport.close("ended").await; }
        self.host.live_ended().await;
    }

    async fn on_event(&self, event: LiveEvent) {
        self.bump(&format!("event.{}", event_name(&event)));
        if let LiveEvent::Unknown { raw_type } = &event { self.bump(&format!("unknown.{}", if raw_type.is_empty() { "untyped" } else { raw_type })); }
        self.record_live_event(&event).await;
        if self.state().ending { return; }
        let activity = matches!(&event, LiveEvent::ResponseStarted { .. } | LiveEvent::DelegationCreated { .. });
        match event {
            LiveEvent::SidebandOpen | LiveEvent::SessionStarted { .. } => {
                if self.host.call_info().has_error { self.host.set_error(None); }
            }
            LiveEvent::SidebandReconnected { gap_s } => {
                self.spawn_append(RECONNECT_NOTICE, "say", None);
                self.fail(&format!("The voice connection dropped for about {gap_s:.1}s and came back; something may have been missed."), "live_reconnected", "Say it again if it matters.");
            }
            LiveEvent::SessionClosed { reason } => self.on_closed("remote_closed", if reason.is_empty() { None } else { Some(&reason) }).await,
            LiveEvent::TranscriptDelta { role, delta } if role == "user" => {
                let mut state = self.state();
                state.partial.push_str(&delta);
                state.partial = tail_chars(&state.partial, MAX_HEARD_CHARS);
                drop(state);
                self.host.set_listening(true);
            }
            LiveEvent::TranscriptAdded { role, text } if role == "user" => {
                let mut state = self.state();
                if text.starts_with(&state.partial) { state.partial = text; } else { state.partial.push_str(&text); }
                state.partial = tail_chars(&state.partial, MAX_HEARD_CHARS);
            }
            LiveEvent::TurnDone { role, transcript } if role == "user" => {
                let text = {
                    let mut state = self.state();
                    let text = if transcript.is_empty() { state.partial.clone() } else { transcript };
                    state.partial.clear();
                    state.heard.push(text.trim().to_owned());
                    let excess = state.heard.len().saturating_sub(MAX_TURNS_KEPT);
                    if excess > 0 { state.heard.drain(..excess); }
                    state.heard.last().cloned().unwrap_or_default()
                };
                self.host.set_listening(false);
                if !text.is_empty() { self.host.voice_transcript(&text).await; }
            }
            LiveEvent::TurnDone { role, transcript } if role == "assistant" => {
                self.host.set_speaking(false);
                { self.state().farewell = true; }
                self.farewell_notify.notify_waiters();
                let text = transcript.trim().to_owned();
                if !text.is_empty() { self.host.record_voice("assistant", &text).await; }
            }
            LiveEvent::DelegationCreated { id, text } => self.delegated(&id, &text).await,
            LiveEvent::ErrorEvent { message, status, fatal, .. } => {
                self.fail(&message, "live_error", if fatal { "Start the call again." } else { "" });
                if fatal || matches!(status, Some(401 | 403)) { self.on_closed("error", Some(&message)).await; }
            }
            LiveEvent::Unknown { raw_type } if raw_type == "oversize" => self.fail("A message from the voice service was too large to read; a request may have been lost.", "live_oversize", "Say it again."),
            LiveEvent::ResponseStarted { .. } | LiveEvent::TranscriptDelta { .. } | LiveEvent::TranscriptAdded { .. }
            | LiveEvent::TurnDone { .. } | LiveEvent::SpeechStarted
            | LiveEvent::SpeechStopped | LiveEvent::ResponseEnded { .. } => {}
            LiveEvent::Unknown { .. } => {}
        }
        if activity { self.note_activity(); }
    }

    async fn delegated(&self, id: &str, _ignored_text: &str) {
        let heard = {
            let mut state = self.state();
            let mut parts = std::mem::take(&mut state.heard);
            let partial = std::mem::take(&mut state.partial);
            if !partial.trim().is_empty() { parts.push(partial.trim().to_owned()); }
            parts.join(" ").trim().to_owned()
        };
        self.record_event("delegation.request", fields([("id", json!(id)), ("user_text", json!(heard))])).await;
        if self.state().pending >= MAX_PENDING {
            self.spawn_append("Too many requests are waiting, so this one was not sent. Tell the user briefly and ask them to try again in a moment.", "say", Some(id));
        } else if heard.is_empty() {
            self.spawn_append("Nothing was heard from the user for this request, so the Manager was not asked. Ask the user to repeat it.", "say", Some(id));
        } else {
            let heard = if heard.chars().count() > MAX_HEARD_CHARS { format!("[earlier speech omitted] {}", tail_chars(&heard, MAX_HEARD_CHARS)) } else { heard };
            self.state().pending += 1;
            self.host.deliver_delegation(&heard, id).await;
        }
    }

    pub async fn speak(&self, text: &str, delegation_id: Option<&str>) {
        if self.state().ending || text.trim().is_empty() { return; }
        self.record_event("manager.say", fields([("delegation_id", optional_json(delegation_id)), ("text", json!(text))])).await;
        self.host.append_timeline(text, "commentary", delegation_id).await;
        self.host.set_speaking(true);
        self.note_activity();
        self.spawn_append(text, "say", delegation_id);
    }

    pub async fn note(&self, text: &str, delegation_id: Option<&str>) {
        if text.trim().is_empty() { return; }
        self.record_event("manager.note", fields([("delegation_id", optional_json(delegation_id)), ("text", json!(text))])).await;
        if !self.state().ending { self.spawn_append(text, "quiet", delegation_id); }
    }

    pub async fn turn_done(&self, delegation_id: Option<&str>, spoke: bool, error: Option<&str>) {
        if let Some(id) = delegation_id {
            { let mut state = self.state(); state.pending = state.pending.saturating_sub(1); }
            if let Some(recorder) = self.recorder.lock().await.as_ref() { recorder.delegation_result(Some(id), spoke, error).await; }
        }
        if self.state().ending { return; }
        if let Some(id) = delegation_id {
            if let Some(error) = error {
                self.spawn_append(&format!("The Manager could not finish this request: {error}. Tell the user plainly."), "say", Some(id));
            } else if !spoke { self.spawn_append("The Manager has nothing to add to this request.", "quiet", Some(id)); }
        }
    }

    pub async fn stop_speaking(&self) {
        if !self.state().ending {
            self.record_event("interrupt", fields([("source", json!("stop_speaking"))])).await;
            self.spawn_append("Stop speaking about that now and wait for the user.", "instruct", None);
        }
    }

    fn spawn_append(&self, text: &str, kind: &str, delegation_id: Option<&str>) {
        let text = text.to_owned(); let kind = kind.to_owned(); let id = delegation_id.map(str::to_owned);
        let weak = self.weak_self.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(weak) = weak { self.spawn(async move { if let Some(call) = weak.upgrade() { call.append(&text, &kind, id.as_deref()).await; } }); }
    }

    async fn append(&self, text: &str, kind: &str, delegation_id: Option<&str>) {
        if self.state().ending { return; }
        let redacted = self.host.redact(text);
        let bounded = take_chars(&redacted, MAX_APPEND_CHARS);
        let messages = match outbound(kind, &bounded, delegation_id, &self.state().style) {
            Ok(messages) => messages,
            Err(error) => { self.fail(&error, "live_protocol", "Start the call again."); return; }
        };
        self.bump(&format!("append.{kind}"));
        let _guard = self.send_lock.lock().await;
        let mut sent = 0;
        for message in &messages {
            if self.state().ending { return; }
            let result = {
                let transport = self.transport.lock().await;
                match transport.as_ref() { Some(transport) => transport.send(message).await, None => return }
            };
            match result {
                Ok(()) => sent += 1,
                Err(error) if matches!(error.code.as_str(), "live_not_connected" | "live_send_ambiguous") => {
                    self.fail(&format!("A message to the voice was interrupted after {sent} of {} parts and was not retried.", messages.len()), &error.code, "Ask again if the answer was cut off.");
                    return;
                }
                Err(error) => { self.fail(&error.message, &error.code, "Start the call again."); self.on_closed("transport_error", Some(&error.message)).await; return; }
            }
        }
    }

    fn on_audio(&self, pcm: Vec<u8>) {
        self.bump("audio.to_client");
        if !pcm.is_empty() {
            self.note_activity();
            if let Some(queue) = self.state().audio_queue.clone() { queue.push(pcm.clone()); }
            let weak = self.weak_self.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            if let Some(weak) = weak { self.spawn(async move { if let Some(call) = weak.upgrade() && let Some(recorder) = call.recorder.lock().await.as_ref() { recorder.audio_out(&pcm).await; } }); }
        }
    }

    async fn record_live_event(&self, event: &LiveEvent) {
        let (kind, event_fields) = match event {
            LiveEvent::TranscriptDelta { role, delta } => {
                if role == "assistant" && !delta.is_empty() { self.response_start(None, true).await; }
                (if role == "user" { "user.transcript" } else { "model.transcript" }, fields([("phase", json!("delta")), ("text", json!(delta))]))
            }
            LiveEvent::TranscriptAdded { role, text } => {
                if role == "assistant" && !text.is_empty() { self.response_start(None, true).await; }
                (if role == "user" { "user.transcript" } else { "model.transcript" }, fields([("phase", json!("added")), ("text", json!(text))]))
            }
            LiveEvent::TurnDone { role, transcript } if role == "user" => ("user.transcript", fields([("phase", json!("done")), ("text", json!(transcript))])),
            LiveEvent::TurnDone { role: _, transcript } => {
                let was_open = self.state().response_open;
                if was_open { self.state().response_open = false; }
                let result = ("model.transcript", fields([("phase", json!("done")), ("text", json!(transcript))]));
                if was_open { self.record_event("response.end", fields([("inferred", json!(true))])).await; }
                result
            }
            LiveEvent::SpeechStarted => ("speech.started", Map::new()),
            LiveEvent::SpeechStopped => ("speech.stopped", Map::new()),
            LiveEvent::ResponseStarted { id } => { self.response_start(Some(id), false).await; return; }
            LiveEvent::ResponseEnded { id, status } => ("response.end", fields([("id", json!(id)), ("status", json!(status))])),
            LiveEvent::DelegationCreated { id, text } => ("delegation.created", fields([("id", json!(id)), ("text", json!(text))])),
            LiveEvent::ErrorEvent { message, code, status, fatal } => ("error", fields([("message", json!(message)), ("code", json!(code)), ("status", optional_json(*status)), ("fatal", json!(fatal))])),
            LiveEvent::SessionClosed { reason } => ("session.closed", fields([("reason", json!(reason))])),
            LiveEvent::SidebandOpen => ("sideband.open", Map::new()),
            LiveEvent::SidebandReconnected { gap_s } => ("sideband.reconnected", fields([("gap_s", json!(gap_s))])),
            _ => return,
        };
        self.record_event(kind, event_fields).await;
        if let LiveEvent::TurnDone { role, transcript } = event
            && role == "user" && !transcript.trim().is_empty() {
                self.record_event("user.caption", fields([("text", json!(transcript.trim()))])).await;
            }
        if let LiveEvent::ResponseEnded { .. } = event { self.state().response_open = false; }
    }

    async fn response_start(&self, ident: Option<&str>, inferred: bool) {
        if self.state().response_open { return; }
        self.state().response_open = true;
        self.record_event("response.start", if inferred { fields([("inferred", json!(true))]) } else { fields([("id", optional_json(ident))]) }).await;
    }

    async fn record_event(&self, kind: &str, fields: Map<String, Value>) {
        if let Some(recorder) = self.recorder.lock().await.as_ref() { recorder.event(kind, fields).await; }
    }

    async fn finish_recording(&self, reason: &str) {
        if let Some(recorder) = self.recorder.lock().await.take() { recorder.close(reason).await; }
    }

    fn fail(&self, message: &str, code: &str, fix: &str) {
        self.host.set_error(Some(json!({"code": code, "message": self.host.redact(&safe_detail(message, 300)), "fix": fix})));
    }

    /// Status snapshot with Python's insertion order: style, peer, client_attached, pending, counts.
    pub fn info(&self) -> Map<String, Value> {
        let state = self.state();
        let mut info = Map::new();
        info.insert("style".into(), json!(state.style));
        info.insert("peer".into(), json!(state.peer_state));
        info.insert("client_attached".into(), json!(state.sink.is_some()));
        info.insert("pending".into(), json!(state.pending));
        info.insert("counts".into(), json!(state.stats));
        info
    }

    fn note_activity(&self) { let info = self.host.call_info(); self.host.note_activity(info.call_id.as_deref()); }
    fn bump(&self, key: &str) { *self.state().stats.entry(key.to_owned()).or_default() += 1; }
    fn spawn<F>(&self, future: F) where F: Future<Output = ()> + Send + 'static {
        let task = tokio::spawn(future);
        self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(task);
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> { self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }
}

// Set once by `with_self`; used only to create weak callback handles without cycles.
impl LiveVoice {
    fn also_self(self: Arc<Self>) -> Arc<Self> {
        *self.weak_self.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&self));
        self
    }

    pub fn with_self(host: Arc<dyn LiveHost>, auth: Arc<dyn LiveAuth>, peer_factory: PeerFactory) -> Arc<Self> {
        let call = Self::new(host, auth, peer_factory);
        *call.weak_self.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&call));
        call
    }
}

fn fields<const N: usize>(values: [(&str, Value); N]) -> Map<String, Value> {
    values.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}
fn optional_json<T: Into<Value>>(value: Option<T>) -> Value { value.map_or(Value::Null, Into::into) }
fn take_chars(text: &str, limit: usize) -> String { text.chars().take(limit).collect() }
fn tail_chars(text: &str, limit: usize) -> String { let count = text.chars().count(); text.chars().skip(count.saturating_sub(limit)).collect() }
fn event_name(event: &LiveEvent) -> &'static str {
    match event {
        LiveEvent::SidebandOpen => "SidebandOpen", LiveEvent::SidebandReconnected { .. } => "SidebandReconnected",
        LiveEvent::SessionStarted { .. } => "SessionStarted", LiveEvent::SessionClosed { .. } => "SessionClosed",
        LiveEvent::TranscriptDelta { .. } => "TranscriptDelta", LiveEvent::TranscriptAdded { .. } => "TranscriptAdded",
        LiveEvent::TurnDone { .. } => "TurnDone", LiveEvent::DelegationCreated { .. } => "DelegationCreated",
        LiveEvent::SpeechStarted => "SpeechStarted", LiveEvent::SpeechStopped => "SpeechStopped",
        LiveEvent::ResponseStarted { .. } => "ResponseStarted", LiveEvent::ResponseEnded { .. } => "ResponseEnded",
        LiveEvent::ErrorEvent { .. } => "ErrorEvent", LiveEvent::Unknown { .. } => "Unknown",
    }
}

// The standalone voice redactor mirrors nexus/manager/redact.py; it intentionally stays local
// to nx-voice so session-derived text is scrubbed before it is sent to the model or client.
pub fn redact(text: &str) -> String {
    use regex::Regex;
    let patterns = [
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        r"\bsk-[A-Za-z0-9_\-]{16,}", r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}",
        r"\bgithub_pat_[A-Za-z0-9_]{20,}", r"\bAKIA[0-9A-Z]{16}\b", r"\bxox[abprs]-[A-Za-z0-9\-]{10,}",
        r"\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
        r"(?i)\bbearer\s+[A-Za-z0-9._~+/\-]{16,}=*",
    ];
    let mut value = text.to_owned();
    for pattern in patterns {
        if let Ok(re) = Regex::new(pattern) { value = re.replace_all(&value, "[redacted]").into_owned(); }
    }
    if let Ok(assign) = Regex::new(r#"(?i)\b([a-z0-9_.\-]*(?:api[_-]?key|secret|token|passwd|password|credential)s?[a-z0-9_.\-]*)([\"']?\s*[:=]\s*)(?:\"(?:\\[^\n]|[^\"\\\n]){4,}\"|'(?:\\[^\n]|[^'\\\n]){4,}'|[^\s\"',;]{6,})"#) {
        value = assign.replace_all(&value, "$1$2[redacted]").into_owned();
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_preserves_python_key_order_and_shape() {
        let map = LiveVoice::new_for_test();
        let keys = map.info().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys, ["style", "peer", "client_attached", "pending", "counts"]);
    }

    #[test]
    fn redacts_common_tokens_and_assignment_values() {
        assert_eq!(redact("token=abcdefghijk"), "token=[redacted]");
        assert_eq!(redact("sk-abcdefghijklmnop"), "[redacted]");
    }

    impl LiveVoice {
            fn new_for_test() -> Arc<Self> {
            Self::with_factories(Arc::new(TestHost), Arc::new(TestAuth),
                Arc::new(|| Ok(Box::new(FakePeer::default()))), Arc::new(|| Box::new(FakeTransport)), None)
        }
    }
    struct TestHost;
    #[async_trait] impl LiveHost for TestHost {
        fn call_info(&self) -> CallInfo { CallInfo::default() }
        fn settings(&self) -> Value { Value::Null }
        async fn voice_context(&self) -> Result<VoiceContext, String> { Ok(VoiceContext::default()) }
        async fn status_updates(&self) -> Option<tokio::sync::mpsc::Receiver<String>> { None }
        fn redact(&self, text: &str) -> String { super::redact(text) }
        fn set_error(&self, _: Option<Value>) {} fn set_listening(&self, _: bool) {} fn set_speaking(&self, _: bool) {}
        fn note_activity(&self, _: Option<&str>) {}
        async fn voice_transcript(&self, _: &str) {} async fn record_voice(&self, _: &str, _: &str) {}
        async fn append_timeline(&self, _: &str, _: &str, _: Option<&str>) {}
        async fn deliver_delegation(&self, _: &str, _: &str) {} async fn live_ended(&self) {}
    }
    struct TestAuth;
    #[async_trait] impl LiveAuth for TestAuth { async fn headers(&self) -> Result<Vec<(String, String)>, LiveError> { Ok(vec![]) } }

    #[derive(Default)]
    struct FakePeer {
        callbacks: std::sync::Mutex<Option<PeerCallbacks>>,
    }
    #[async_trait]
    impl Peer for FakePeer {
        fn set_callbacks(&self, callbacks: PeerCallbacks) {
            *self.callbacks.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(callbacks);
        }
        async fn offer(&self) -> Result<String, LiveError> { Ok("offer".into()) }
        async fn accept(&self, _: &str) -> Result<(), LiveError> { Ok(()) }
        fn push(&self, _: &[u8]) {}
        fn set_muted(&self, _: bool) {}
        async fn close(&self) -> Result<(), LiveError> { Ok(()) }
    }

    struct FakeTransport;
    #[async_trait]
    impl LiveTransport for FakeTransport {
        async fn start(&mut self, _: &str, _: &LiveSession, on_event: EventHandler,
                       _: ClosedHandler) -> Result<CallAnswer, LiveError> {
            on_event(LiveEvent::SidebandOpen).await;
            Ok(CallAnswer { call_id: "call".into(), answer_sdp: "answer".into() })
        }
        async fn send(&self, _: &Value) -> Result<(), LiveError> { Ok(()) }
        async fn close(&mut self, _: &str) {}
    }

    #[tokio::test]
    async fn opens_with_fake_peer_and_fake_transport() {
        let call = LiveVoice::new_for_test();
        call.open().await.expect("fake signaling should work");
        assert_eq!(call.info().get("peer"), Some(&json!("new")));
        call.close("test").await;
    }
}
