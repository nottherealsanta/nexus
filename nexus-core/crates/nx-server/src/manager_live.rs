//! The Manager's live voice: `nx-voice`'s three modes as `nx-manager`'s [`VoiceFront`], what they need from the call,
//! and the client's audio socket (`manager_live_audio` in `server.py`).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use async_trait::async_trait;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use nx_llm::auth::HeaderSource;
use nx_manager::digest::DigestWatcher;
use nx_manager::service::{Call, ManagerService, ManagerSettings, VoiceError, VoiceFront};
use nx_voice::live::cascade::{
    CascadeHost, CascadeOptions, CascadeSocket, CascadeSocketMessage, CascadeSpeech, CascadeVoice,
};
use nx_voice::live::cascade_brain::LlmConfig;
use nx_voice::live::duplex::{DuplexClient, DuplexHost, DuplexMessage, DuplexOptions, DuplexVoice};
use nx_voice::live::media::{Peer, PeerCallbacks, WebrtcPeer};
use nx_voice::live::models::{Sidecar, SidecarBackchannel, SidecarDetector};
use nx_voice::live::protocol::LiveError;
use nx_voice::live::transport::{CodexLiveTransport, LiveAuth, signaling_client};
use nx_voice::live::voice::{CallInfo, LiveHost, LiveVoice, PcmSink, PeerFactory, TransportFactory, VoiceContext};
use nx_voice::live::warm::{WarmHost, WarmPeer, WarmPeerPool, WarmSettings};
use nx_voice::speech::SpeechService;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_util::sync::CancellationToken;

use crate::app::App;
use crate::http::{HttpResponse, Query};

/// What tests replace: the connections that leave the machine and the models.
#[derive(Clone)]
pub struct Seams {
    pub peer: PeerFactory,
    pub transport: TransportFactory,
    pub duplex: Arc<dyn Fn() -> DuplexOptions + Send + Sync>,
    pub cascade: Arc<dyn Fn(LlmConfig) -> CascadeParts + Send + Sync>,
    pub transcribe: Transcribe,
}

pub type Transcribe = Arc<dyn Fn(Vec<u8>) -> futures::future::BoxFuture<'static, Result<String, String>> + Send + Sync>;

pub struct CascadeParts {
    pub speech: Arc<dyn CascadeSpeech>,
    pub detector: Box<dyn nx_voice::live::cascade::CascadeDetector>,
    pub options: CascadeOptions,
}

struct CodexLiveAuth;

#[async_trait]
impl LiveAuth for CodexLiveAuth {
    async fn headers(&self) -> Result<Vec<(String, String)>, LiveError> {
        let auth = nx_llm::auth::CodexAuth::new(None);
        auth.headers().await.map_err(|error| LiveError::new("live_auth", error.to_string()))
    }
}

impl Seams {
    fn production(app: &Weak<App>) -> Self {
        let (speech, transcriber) = (app.clone(), app.clone());
        Self {
            peer: Arc::new(|| Ok(Box::new(WebrtcPeer::new()) as Box<dyn Peer>)),
            transport: Arc::new(|| Box::new(CodexLiveTransport::new(Arc::new(CodexLiveAuth), signaling_client()))),
            duplex: Arc::new(DuplexOptions::default),
            cascade: Arc::new(move |config| {
                let sidecar = Sidecar { interpreter: crate::voice::interpreter(), endpoint: crate::voice::endpoint() };
                CascadeParts {
                    speech: Arc::new(LocalSpeech { app: speech.clone(), tts: call_speech() }),
                    detector: Box::new(SidecarDetector::new(sidecar.clone())),
                    options: CascadeOptions {
                        backchannel: Some(Box::new(SidecarBackchannel::new(sidecar))),
                        owns_speech: true,
                        ..CascadeOptions::with_config(config)
                    },
                }
            }),
            transcribe: Arc::new(move |wav| {
                let app = transcriber.clone();
                Box::pin(async move {
                    let app = app.upgrade().ok_or("the daemon is shutting down")?;
                    app.voice().transcribe(wav, false).await.map(|found| found.text).map_err(|error| error.message)
                })
            }),
        }
    }
}

/// Give the Manager its voices. The pool prepares a WebRTC offer ahead of a GPT-Live call.
pub fn install(app: &Arc<App>, seams: Option<Seams>) -> Result<(), nx_types::CoreError> {
    let service = crate::manager::service(&app.runtime)?;
    let seams = seams.unwrap_or_else(|| Seams::production(&Arc::downgrade(app)));
    let host = PoolHost { service: Arc::downgrade(&service), peer: seams.peer.clone() };
    let pool = Arc::new(WarmPeerPool::new(Arc::new(host)));
    let _ = app.live_pool.set(pool.clone());
    service.set_live_factory(Arc::new(move |service, call, settings| front(service, call, settings, &seams, &pool)));
    Ok(())
}

// -- the prepared WebRTC peer ------------------------------------------------------------------------

struct SharedPeer(Box<dyn Peer>);
struct TakenPeer(Arc<SharedPeer>);

#[async_trait]
impl WarmPeer for SharedPeer {
    async fn offer(&self) -> Result<String, String> {
        self.0.offer().await.map_err(|error| error.message)
    }

    async fn close(&self) {
        let _ = self.0.close().await;
    }

    fn into_peer(self: Arc<Self>) -> Box<dyn Peer> {
        Box::new(TakenPeer(self))
    }
}

#[async_trait]
impl Peer for TakenPeer {
    fn set_callbacks(&self, callbacks: PeerCallbacks) {
        self.0.0.set_callbacks(callbacks);
    }

    async fn offer(&self) -> Result<String, LiveError> {
        self.0.0.offer().await
    }

    async fn accept(&self, answer_sdp: &str) -> Result<(), LiveError> {
        self.0.0.accept(answer_sdp).await
    }

    fn push(&self, pcm: &[u8]) {
        self.0.0.push(pcm);
    }

    fn set_muted(&self, muted: bool) {
        self.0.0.set_muted(muted);
    }

    async fn close(&self) -> Result<(), LiveError> {
        self.0.0.close().await
    }
}

struct PoolHost {
    service: Weak<ManagerService>,
    peer: PeerFactory,
}

impl WarmHost for PoolHost {
    fn settings(&self) -> WarmSettings {
        let Some(service) = self.service.upgrade() else { return WarmSettings::default() };
        let settings = service.settings();
        WarmSettings { enabled: settings.enabled, live_mode: settings.mode == "live", live_warm: settings.live_warm }
    }

    fn call_active(&self) -> bool {
        self.service.upgrade().and_then(|service| service.current_call()).is_some_and(|call| call.active)
    }

    fn make_peer(&self) -> Result<Arc<dyn WarmPeer>, String> {
        Ok(Arc::new(SharedPeer((self.peer)().map_err(|error| error.message)?)))
    }
}

// -- the call as a voice sees it -----------------------------------------------------------------------

struct CallHost {
    service: Weak<ManagerService>,
    call: Call,
    transcribe: Transcribe,
    front: OnceLock<Weak<LiveFront>>,
    /// The digest the voice was started with, and the watcher that sends changes to it.
    digest: Mutex<Option<String>>,
    watcher: Mutex<Option<Arc<DigestWatcher>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CallHost {
    fn update(&self, change: impl FnOnce(&mut Call)) {
        if let Some(service) = self.service.upgrade() {
            service.with_state(|state| {
                if let Some(call) = state.call.as_mut().filter(|call| call.call_id == self.call.call_id) {
                    change(call);
                }
            });
        }
    }

    fn current(&self) -> Option<Call> {
        self.service.upgrade()?.current_call().filter(|call| call.call_id == self.call.call_id)
    }

    fn active(&self) -> bool {
        self.current().is_some_and(|call| call.active)
    }

    fn set_error(&self, error: Option<Map<String, Value>>) {
        if let Some(service) = self.service.upgrade() {
            service.set_call_error(&self.call.call_id, error);
        }
    }

    fn ended(&self) {
        let front = self.front.get().and_then(Weak::upgrade);
        if let (Some(service), Some(front)) = (self.service.upgrade(), front) {
            service.live_ended(&(front as Arc<dyn VoiceFront>));
        }
    }

    fn utterance(&self, text: &str, delegation_id: &str) -> bool {
        let Some(service) = self.service.upgrade().filter(|_| self.active()) else { return false };
        service.live_utterance(&self.call, text, Some(delegation_id));
        true
    }

    /// `(memory, soul)`; the files are small but not read on an async thread.
    async fn shared_context(&self) -> Result<(String, String), String> {
        let service = self.service.upgrade().ok_or("the Manager is shutting down")?;
        let context = tokio::task::spawn_blocking(move || service.voice_context())
            .await
            .map_err(|error| format!("could not load general/nex/memory.md or general/nex/agent.md: {error}"))?;
        let text = |key: &str| context[key].as_str().unwrap_or("").to_owned();
        Ok((text("memory"), text("soul")))
    }

    fn values(&self) -> Value {
        self.service.upgrade().map(|service| service.settings_value()).unwrap_or(Value::Null)
    }

    async fn stop_watcher(&self) {
        let watcher = lock(&self.watcher).take();
        if let Some(watcher) = watcher {
            watcher.stop().await;
        }
    }
}

#[async_trait]
impl LiveHost for CallHost {
    fn call_info(&self) -> CallInfo {
        let has_error = self.current().is_some_and(|call| call.error.is_some());
        CallInfo { call_id: Some(self.call.call_id.clone()), has_error }
    }

    fn settings(&self) -> Value {
        self.values()
    }

    async fn voice_context(&self) -> Result<VoiceContext, String> {
        let service = self.service.upgrade().ok_or("the Manager is shutting down")?;
        let digest = tokio::task::spawn_blocking(move || service.digest()).await.unwrap_or_default();
        *lock(&self.digest) = Some(digest.clone());
        let (memory, soul) = self.shared_context().await?;
        Ok(VoiceContext { digest, memory, soul })
    }

    async fn voice_instructions(&self, instructions: &str) {
        if let Some(service) = self.service.upgrade() {
            service.set_voice_instructions(instructions);
        }
    }

    async fn status_updates(&self) -> Option<mpsc::Receiver<String>> {
        let service = self.service.upgrade()?;
        let (sender, receiver) = mpsc::channel(8);
        let send: nx_manager::digest::WatcherSend = Arc::new(move |text, _| {
            let sender = sender.clone();
            Box::pin(async move {
                let _ = sender.send(text).await;
            })
        });
        let watcher = service.digest_watcher(send, lock(&self.digest).clone(), None, false);
        watcher.start();
        *lock(&self.watcher) = Some(watcher);
        Some(receiver)
    }

    fn redact(&self, text: &str) -> String {
        nx_manager::redact::redact(text)
    }

    fn set_error(&self, error: Option<Value>) {
        CallHost::set_error(self, error.and_then(|error| error.as_object().cloned()));
    }

    fn set_listening(&self, listening: bool) {
        self.update(|call| call.listening = listening);
    }

    fn set_speaking(&self, speaking: bool) {
        self.update(|call| call.speaking = speaking);
    }

    fn note_activity(&self, call_id: Option<&str>) {
        if let Some(service) = self.service.upgrade() {
            service.note_activity(call_id);
        }
    }

    async fn voice_transcript(&self, text: &str) {
        if let Some(service) = self.service.upgrade() {
            service.voice_transcript(&self.call, text);
        }
    }

    async fn record_voice(&self, role: &str, text: &str) {
        if let Some(service) = self.service.upgrade() {
            service.record_voice(&self.call, role, text);
        }
    }

    /// The Manager's own words are already in its session.
    async fn append_timeline(&self, _text: &str, _kind: &str, _delegation_id: Option<&str>) {}

    async fn deliver_delegation(&self, user_text: &str, delegation_id: &str) {
        self.utterance(user_text, delegation_id);
    }

    async fn live_ended(&self) {
        self.stop_watcher().await;
        self.ended();
    }
}

#[async_trait]
impl DuplexHost for CallHost {
    fn call_active(&self) -> bool {
        self.active()
    }

    fn is_current(&self) -> bool {
        let (Some(service), Some(front)) = (self.service.upgrade(), self.front.get()) else { return false };
        service.with_state(|state| {
            state.live.as_ref().is_some_and(|live| std::ptr::addr_eq(Arc::as_ptr(live), front.as_ptr()))
        })
    }

    fn note_activity(&self) {
        LiveHost::note_activity(self, Some(&self.call.call_id));
    }

    fn set_error(&self, code: &str, message: &str, fix: &str) {
        CallHost::set_error(self, json!({"code": code, "message": message, "fix": fix}).as_object().cloned());
    }

    fn live_ended(&self) {
        self.ended();
    }

    async fn transcribe(&self, wav: Vec<u8>) -> Result<String, String> {
        (self.transcribe)(wav).await
    }

    async fn live_utterance(&self, transcript: &str, delegation_id: &str) -> bool {
        self.utterance(transcript, delegation_id)
    }
}

#[async_trait]
impl CascadeHost for CallHost {
    fn settings(&self) -> Value {
        self.values()
    }

    fn call_id(&self) -> &str {
        &self.call.call_id
    }

    async fn dispatch(&self, delegation_id: &str, verbatim: &str, hint: &str) -> Result<(), String> {
        if let Some(service) = self.service.upgrade().filter(|_| self.active()) {
            service.live_cascade_utterance(&self.call, verbatim, Some(delegation_id), Some(hint));
        }
        Ok(())
    }

    async fn voice_context(&self) -> Result<(String, String), String> {
        self.shared_context().await
    }

    async fn voice_instructions(&self, instructions: &str) {
        if let Some(service) = self.service.upgrade() {
            service.set_voice_instructions(instructions);
        }
    }

    async fn record(&self, kind: &str, text: &str) -> Result<(), String> {
        LiveHost::record_voice(self, kind, text).await;
        Ok(())
    }

    fn note_activity(&self) {
        LiveHost::note_activity(self, Some(&self.call.call_id));
    }

    fn voice_transcript(&self, text: &str) {
        if let Some(service) = self.service.upgrade() {
            service.voice_transcript(&self.call, text);
        }
    }

    fn set_listening(&self, listening: bool) {
        LiveHost::set_listening(self, listening);
    }

    fn set_speaking(&self, speaking: bool) {
        LiveHost::set_speaking(self, speaking);
    }
}

/// Cascade's local speech: the daemon's speech to text, and a text-to-speech worker of the call's own.
struct LocalSpeech {
    app: Weak<App>,
    tts: SpeechService,
}

fn call_speech() -> SpeechService {
    let values = nx_config::ConfigFile::user().and_then(|file| file.read()).unwrap_or_default();
    let speech = &values["values"]["speech"];
    let repo = speech["tts_model"].as_str().unwrap_or(nx_voice::status::TTS_REPO);
    crate::voice::speech().with_defaults(repo, speech["voice"].as_str().unwrap_or("default"))
}

#[async_trait]
impl CascadeSpeech for LocalSpeech {
    async fn transcribe(&self, wav: &[u8]) -> Result<String, String> {
        let app = self.app.upgrade().ok_or("the daemon is shutting down")?;
        app.voice().transcribe(wav.to_vec(), false).await.map(|found| found.text).map_err(|error| error.message)
    }

    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        let mut frames = self.tts.speak(text, None, None).await.map_err(|error| error.to_string())?;
        let mut wav = Vec::new();
        while let Some(frame) = frames.next().await {
            wav.extend(frame);
        }
        Ok(wav)
    }

    async fn prepare(&self) -> Result<(), String> {
        let app = self.app.upgrade().ok_or("the daemon is shutting down")?;
        app.voice().prepare().await.map_err(|error| error.message)
    }

    async fn stop(&self) -> bool {
        self.tts.stop().await
    }

    fn unload(&self) {
        self.tts.unload();
    }
}

// -- the voices as the Manager sees them -----------------------------------------------------------------

enum Words {
    Speak(String, Option<String>),
    Done(Option<String>, bool, Option<String>),
}

enum Mode {
    /// GPT-Live. `LiveVoice` takes words asynchronously, so they pass one queue in the order they were said.
    Live(Arc<LiveVoice>, mpsc::UnboundedSender<Words>, CancellationToken),
    Duplex(Result<Arc<DuplexVoice>, LiveError>),
    /// Built when the call opens.
    Cascade(OnceLock<CascadeVoice>, Mutex<Option<Box<CascadeParts>>>),
}

struct LiveFront {
    host: Arc<CallHost>,
    mode: Mode,
}

fn front(
    service: &Arc<ManagerService>,
    call: &Call,
    settings: &ManagerSettings,
    seams: &Seams,
    pool: &Arc<WarmPeerPool>,
) -> Arc<dyn VoiceFront> {
    let host = Arc::new(CallHost {
        service: Arc::downgrade(service),
        call: call.clone(),
        transcribe: seams.transcribe.clone(),
        front: OnceLock::new(),
        digest: Mutex::default(),
        watcher: Mutex::default(),
    });
    let mode = match settings.mode.as_str() {
        "live" => live_mode(&host, settings, seams, pool),
        "cascade" => {
            let values = host.values();
            let text = |key: &str| values[key].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
            let mut config = LlmConfig {
                url: settings.cascade_url.clone(),
                model: settings.cascade_model.clone(),
                ..Default::default()
            };
            if let Some(backend) = text("cascade_backend") {
                config.backend = backend;
            }
            if let Some(effort) = text("cascade_reasoning_effort") {
                config.reasoning_effort = effort;
            }
            if values["cascade_extra_body"].is_object() {
                config.extra_body = values["cascade_extra_body"].clone();
            }
            Mode::Cascade(OnceLock::new(), Mutex::new(Some(Box::new((seams.cascade)(config)))))
        }
        _ => Mode::Duplex(DuplexVoice::prepare(host.clone(), settings.duplex_url.clone(), (seams.duplex)())),
    };
    let front = Arc::new(LiveFront { host: host.clone(), mode });
    let _ = host.front.set(Arc::downgrade(&front));
    front
}

fn live_mode(host: &Arc<CallHost>, settings: &ManagerSettings, seams: &Seams, pool: &Arc<WarmPeerPool>) -> Mode {
    let prepared = if settings.live_warm { pool.take() } else { None };
    let (peer, offer) = match prepared {
        Some((peer, offer)) => {
            let peer = Mutex::new(Some(peer));
            let make = seams.peer.clone();
            let factory: PeerFactory =
                Arc::new(move || lock(&peer).take().map_or_else(|| make(), |peer| Ok(peer.into_peer())));
            (factory, Some(offer))
        }
        None => (seams.peer.clone(), None),
    };
    let voice = LiveVoice::with_factories(host.clone(), Arc::new(CodexLiveAuth), peer, seams.transport.clone(), offer);
    let (words, mut queue) = mpsc::unbounded_channel();
    let (speaker, closed) = (voice.clone(), CancellationToken::new());
    let done = closed.clone();
    tokio::spawn(async move {
        loop {
            // Closing drops what is still waiting, as a cancelled append does in Python.
            let next = tokio::select! { biased; () = done.cancelled() => None, next = queue.recv() => next };
            match next {
                Some(Words::Speak(text, id)) => speaker.speak(&text, id.as_deref()).await,
                Some(Words::Done(id, spoke, error)) => speaker.turn_done(id.as_deref(), spoke, error.as_deref()).await,
                None => break,
            }
        }
    });
    Mode::Live(voice, words, closed)
}

fn voice_error(error: LiveError) -> VoiceError {
    VoiceError { code: error.code, message: error.message }
}

#[async_trait]
impl VoiceFront for LiveFront {
    async fn open(&self) -> Result<(), VoiceError> {
        match &self.mode {
            Mode::Live(voice, ..) => voice.open().await.map_err(voice_error),
            Mode::Duplex(voice) => voice.clone().map_err(voice_error)?.open_prepared().await.map_err(voice_error),
            Mode::Cascade(built, parts) => {
                let failed = |message: String| VoiceError { code: "live_signaling".into(), message };
                let parts = lock(parts).take().ok_or_else(|| failed("the voice was already opened".into()))?;
                let voice = CascadeVoice::with_options(self.host.clone(), parts.speech, parts.detector, parts.options);
                let voice = voice.await.map_err(|error| failed(error.message))?;
                voice.open().await.map_err(|error| failed(error.message))?;
                let _ = built.set(voice);
                Ok(())
            }
        }
    }

    fn info(&self) -> Value {
        match &self.mode {
            Mode::Live(voice, ..) => Value::Object(voice.info()),
            Mode::Duplex(voice) => voice.as_ref().map(|voice| voice.info()).unwrap_or(Value::Null),
            Mode::Cascade(voice, _) => voice.get().map(CascadeVoice::info).unwrap_or(Value::Null),
        }
    }

    fn speak(&self, text: &str, delegation_id: Option<&str>) {
        match &self.mode {
            Mode::Live(_, words, _) => {
                let _ = words.send(Words::Speak(text.to_owned(), delegation_id.map(str::to_owned)));
            }
            Mode::Duplex(Ok(voice)) => voice.speak(text, delegation_id),
            Mode::Duplex(Err(_)) => {}
            Mode::Cascade(voice, _) => {
                if let Some(voice) = voice.get() {
                    voice.speak(text, delegation_id);
                }
            }
        }
    }

    async fn stop_speaking(&self) {
        match &self.mode {
            Mode::Live(voice, ..) => voice.stop_speaking().await,
            Mode::Duplex(Ok(voice)) => voice.stop_speaking().await,
            Mode::Duplex(Err(_)) => {}
            Mode::Cascade(voice, _) => {
                if let Some(voice) = voice.get() {
                    voice.stop_speaking().await;
                }
            }
        }
    }

    async fn close(&self, reason: &str) {
        self.host.stop_watcher().await;
        match &self.mode {
            Mode::Live(voice, _, closed) => {
                closed.cancel();
                voice.close(reason).await;
            }
            Mode::Duplex(Ok(voice)) => voice.close(reason).await,
            Mode::Duplex(Err(_)) => {}
            Mode::Cascade(voice, _) => {
                if let Some(voice) = voice.get() {
                    voice.close(reason).await;
                }
            }
        }
    }

    fn turn_done(&self, delegation_id: Option<&str>, spoken: bool, error: Option<&str>) {
        match &self.mode {
            Mode::Live(_, words, _) => {
                let (id, error) = (delegation_id.map(str::to_owned), error.map(str::to_owned));
                let _ = words.send(Words::Done(id, spoken, error));
            }
            Mode::Duplex(Ok(voice)) => voice.turn_done(delegation_id, spoken, error),
            Mode::Duplex(Err(_)) => {}
            Mode::Cascade(voice, _) => {
                if let Some(voice) = voice.get() {
                    voice.turn_done(delegation_id, spoken, error);
                }
            }
        }
    }

    fn stop_input(&self) {
        match &self.mode {
            Mode::Live(voice, ..) => voice.stop_input(),
            Mode::Duplex(Ok(voice)) => voice.stop_input(),
            Mode::Duplex(Err(_)) => {}
            Mode::Cascade(voice, _) => {
                if let Some(voice) = voice.get() {
                    voice.stop_input();
                }
            }
        }
    }

    async fn wait_farewell(&self) {
        match &self.mode {
            Mode::Live(voice, ..) => voice.wait_farewell().await,
            Mode::Duplex(Ok(voice)) => voice.wait_farewell().await,
            Mode::Duplex(Err(_)) => {}
            Mode::Cascade(voice, _) => {
                if let Some(voice) = voice.get() {
                    voice.wait_farewell().await;
                }
            }
        }
    }

    fn pending(&self) -> usize {
        match &self.mode {
            Mode::Live(voice, ..) => voice.info()["pending"].as_u64().unwrap_or(0) as usize,
            Mode::Duplex(voice) => voice.as_ref().map_or(0, |voice| voice.pending()),
            Mode::Cascade(voice, _) => voice.get().map_or(0, CascadeVoice::pending),
        }
    }

    fn progress(&self, text: &str, delegation_id: &str) -> bool {
        match &self.mode {
            Mode::Duplex(Ok(voice)) => voice.progress(text, Some(delegation_id)),
            Mode::Duplex(Err(_)) => false,
            // Only duplex keeps progress apart from its answer.
            _ => {
                self.speak(text, Some(delegation_id));
                true
            }
        }
    }

    fn speaks_undelegated(&self) -> bool {
        !matches!(self.mode, Mode::Duplex(_))
    }

    fn as_any(&self) -> Option<&(dyn std::any::Any + Send + Sync)> {
        Some(self)
    }
}

impl LiveFront {
    /// Serve the client's audio socket until it closes.
    async fn attach(&self, socket: Arc<ClientSocket>) {
        match &self.mode {
            Mode::Live(voice, ..) => {
                if !voice.has_peer().await {
                    socket.close(4404).await;
                    return;
                }
                let sink: Arc<dyn PcmSink> = socket.clone();
                voice.attach_client(sink.clone()).await;
                loop {
                    match socket.receive().await {
                        Some(DuplexMessage::Binary(pcm)) => voice.push_audio(&pcm).await,
                        Some(DuplexMessage::Text(text)) if text == "mute" => voice.set_muted(true).await,
                        Some(DuplexMessage::Text(text)) if text == "unmute" => voice.set_muted(false).await,
                        Some(DuplexMessage::Text(_)) => {}
                        None => break,
                    }
                }
                voice.detach_client(&sink);
            }
            Mode::Duplex(Ok(voice)) => {
                let _ = voice.attach_client(socket).await;
            }
            Mode::Duplex(Err(_)) => socket.close(4404).await,
            Mode::Cascade(voice, _) => match voice.get() {
                Some(voice) => {
                    let _ = voice.attach_socket(socket).await;
                }
                None => socket.close(4404).await,
            },
        }
    }
}

// -- the audio socket ------------------------------------------------------------------------------------

/// The client's WebSocket: PCM16 mono 24 kHz both ways, `mute` and `unmute` as text.
struct ClientSocket {
    sink: AsyncMutex<futures::stream::SplitSink<WebSocket, Message>>,
    stream: AsyncMutex<futures::stream::SplitStream<WebSocket>>,
    /// The server is stopping, or the socket was closed here.
    closed: CancellationToken,
}

impl ClientSocket {
    async fn receive(&self) -> Option<DuplexMessage> {
        let mut stream = self.stream.lock().await;
        loop {
            let message = tokio::select! {
                () = self.closed.cancelled() => return None,
                message = stream.next() => message,
            };
            match message {
                Some(Ok(Message::Binary(data))) => return Some(DuplexMessage::Binary(data.to_vec())),
                Some(Ok(Message::Text(text))) => return Some(DuplexMessage::Text(text.to_string())),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => return None,
            }
        }
    }

    async fn send(&self, message: Message) -> Result<(), String> {
        self.sink.lock().await.send(message).await.map_err(|error| error.to_string())
    }

    async fn close(&self, code: u16) {
        let _ = self.send(Message::Close(Some(CloseFrame { code, reason: Utf8Bytes::default() }))).await;
        self.closed.cancel();
    }
}

fn frame(message: DuplexMessage) -> Message {
    match message {
        DuplexMessage::Text(text) => Message::Text(text.into()),
        DuplexMessage::Binary(data) => Message::Binary(data.into()),
    }
}

#[async_trait]
impl PcmSink for ClientSocket {
    async fn send_pcm16(&self, pcm: Vec<u8>) -> Result<(), String> {
        self.send(Message::Binary(pcm.into())).await
    }

    async fn close(&self, code: u16) {
        ClientSocket::close(self, code).await;
    }
}

#[async_trait]
impl DuplexClient for ClientSocket {
    async fn receive(&self) -> Result<Option<DuplexMessage>, String> {
        Ok(ClientSocket::receive(self).await)
    }

    async fn send(&self, message: DuplexMessage) -> Result<(), String> {
        ClientSocket::send(self, frame(message)).await
    }

    async fn close(&self, code: u16) -> Result<(), String> {
        ClientSocket::close(self, code).await;
        Ok(())
    }
}

#[async_trait]
impl CascadeSocket for ClientSocket {
    async fn recv(&self) -> Result<Option<CascadeSocketMessage>, String> {
        Ok(self.receive().await.map(|message| match message {
            DuplexMessage::Text(text) => CascadeSocketMessage::Text(text),
            DuplexMessage::Binary(data) => CascadeSocketMessage::Binary(data),
        }))
    }

    async fn send(&self, message: CascadeSocketMessage) -> Result<(), String> {
        let message = match message {
            CascadeSocketMessage::Text(text) => Message::Text(text.into()),
            CascadeSocketMessage::Binary(data) => Message::Binary(data.into()),
        };
        ClientSocket::send(self, message).await
    }

    async fn close(&self, code: u16) -> Result<(), String> {
        ClientSocket::close(self, code).await;
        Ok(())
    }
}

/// `WS /api/manager/live/audio?token=&stream_id=`: the call's holder only. The token is a query parameter because a
/// browser cannot set headers on a WebSocket. A refusal before the upgrade is a plain 403, as uvicorn answers it.
pub async fn audio(State(app): State<Arc<App>>, request: axum::extract::Request) -> axum::response::Response {
    let (mut parts, _) = request.into_parts();
    let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &app).await else {
        return HttpResponse::plain(404, "Not Found").into_axum();
    };
    let query = Query::parse(parts.uri.query().unwrap_or(""));
    let refused = || HttpResponse::empty(403).into_axum();
    if !app.token.is_empty() && !crate::app::constant_time_eq(query.get("token").unwrap_or(""), &app.token) {
        return refused();
    }
    let stream_id = query.get("stream_id").unwrap_or("");
    let voice = crate::routes::manager::manager(&app).ok().and_then(|manager| manager.live_voice(stream_id).ok());
    let Some(voice) = voice else { return refused() };
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(address)| *address);
    let closed = app.shutdown.child_token();
    upgrade
        .on_upgrade(move |socket| async move {
            tracing::debug!(?peer, "Manager audio attached");
            let (sink, stream) = socket.split();
            let socket =
                Arc::new(ClientSocket { sink: AsyncMutex::new(sink), stream: AsyncMutex::new(stream), closed });
            if let Some(front) = voice.as_any().and_then(|voice| voice.downcast_ref::<LiveFront>()) {
                front.attach(socket).await;
            }
        })
        .into_response()
}
