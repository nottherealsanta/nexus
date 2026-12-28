//! Cascade Manager voice: Core-side turn detection, STT and TTS with a remote LLM.
//!
//! The client audio socket is the same one duplex and GPT-Live use (`/api/manager/live/audio`, PCM16 mono 24 kHz both
//! ways). Inbound mic audio is resampled to 16 kHz and fed to the detector; an utterance is transcribed by the speech
//! service, answered by the brain and streamed back clause by clause through TTS. Delegated requests go through the
//! host seam; Manager hooks (`speak`, `turn_done`) feed results back to the brain, which announces them when quiet.
//! The host owns session authorization and maps delegation completions back via `add_result`.

use crate::live::backchannel::{BACKCHANNEL_MAX_OVERLAP_S, BackchannelDecision, is_backchannel_text};
use crate::live::cascade_brain::{CascadeBrain, Clause, Delegated, FAILED_DELEGATION_TEXT, LlmConfig, ReplyItem};
use crate::live::cascade_prompt::SYSTEM_PROMPT;
use crate::live::duplex::StreamResampler;
use crate::live::echo::{EchoAction, EchoHistory, estimated_playback_end};
use crate::live::prompt::{context_fields, with_context};
use crate::live::recorder::Recorder;
use crate::live::turn::{TurnDetector, TurnEvent};
use crate::live::voice::redact;
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub const CASCADE_MAX_PAUSE_MS: u64 = 800;
pub const OUTPUT_RATE: u32 = 24_000;
pub const INPUT_RATE: u32 = 16_000;
pub const OUT_FRAME_SAMPLES: usize = 960;
pub const BARGE_IN_SPEECH_S: f64 = 0.25;
pub const MERGE_WINDOW_S: f64 = 1.5;
pub const MERGE_SPEECH_S: f64 = 0.15;
pub const TICKER_S: f64 = 0.1;
pub const MAX_RESULT_CHARS: usize = 2_000;
pub const ACK_PHRASES: [&str; 4] = ["Sure, let me check on that.", "Got it, one sec.", "Okay, checking.", "On it."];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CascadeErrorKind {
    Closed,
    InvalidAudio,
    Host,
    Speech,
    Brain,
}
#[derive(Clone, Debug)]
pub struct CascadeVoiceError {
    pub kind: CascadeErrorKind,
    pub message: String,
}
impl CascadeVoiceError {
    pub fn new(kind: CascadeErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
}
impl std::fmt::Display for CascadeVoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CascadeVoiceError {}
impl From<crate::live::cascade_brain::CascadeError> for CascadeVoiceError {
    fn from(e: crate::live::cascade_brain::CascadeError) -> Self {
        Self { kind: CascadeErrorKind::Brain, message: e.to_string() }
    }
}

/// Adapter for the Manager and workspace services. All manager-owned behavior crosses this boundary.
#[async_trait]
pub trait CascadeHost: Send + Sync {
    fn settings(&self) -> Value;
    fn call_id(&self) -> &str;
    async fn dispatch(&self, delegation_id: &str, verbatim: &str, hint: &str) -> Result<(), String>;
    async fn voice_context(&self) -> Result<(String, String), String> {
        Ok((String::new(), String::new()))
    }
    /// The exact instructions this call started with, for the Manager context view.
    async fn voice_instructions(&self, _instructions: &str) {}
    async fn record(&self, _kind: &str, _text: &str) -> Result<(), String> {
        Ok(())
    }
    /// Reset the call's idle clock (Python `svc.note_activity`).
    fn note_activity(&self) {}
    /// Record the user caption in the Manager transcript (Python `svc.voice_transcript`).
    fn voice_transcript(&self, _text: &str) {}
    /// Mirror the Manager call's listening flag.
    fn set_listening(&self, _listening: bool) {}
    /// Mirror the Manager call's speaking flag.
    fn set_speaking(&self, _speaking: bool) {}
    /// Whether call recording is enabled for this call (Python `recording_enabled(svc.settings())`).
    fn recording_enabled(&self) -> bool {
        crate::live::recorder::recording_enabled(&self.settings(), None)
    }
}

/// Local speech and turn-recognition boundary. Implementations normally wrap the shared voice model workers.
#[async_trait]
pub trait CascadeSpeech: Send + Sync {
    /// Transcribe PCM16 mono WAV (normally 16 kHz) and return the text.
    async fn transcribe(&self, wav: &[u8]) -> Result<String, String>;
    /// Synthesize text as the speech service's WAV byte stream (header followed by PCM).
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String>;
    /// Load/prepare the STT model if needed.
    async fn prepare(&self) -> Result<(), String> {
        Ok(())
    }
    /// Stop any synthesis in progress (barge-in or merge); true when accepted.
    async fn stop(&self) -> bool {
        true
    }
    /// Release an owned speech service on close.
    fn unload(&self) {}
}

/// VAD/turn detector adapter. Times are seconds from the detector's monotonic clock.
#[async_trait]
pub trait CascadeDetector: Send + Sync {
    /// Load the models; audio is kept until this is done. A failure leaves the call without turns.
    async fn load(&mut self) -> Result<(), String> {
        Ok(())
    }
    async fn feed(&mut self, samples: &[f32]) -> Result<Vec<CascadeTurnEvent>, String>;
    fn in_speech(&self) -> bool;
    fn speech_prob(&self) -> f32;
}
#[derive(Clone, Debug, PartialEq)]
pub enum CascadeTurnEvent {
    SpeechStarted { t: f64 },
    SpeechProgress { t: f64, audio: Vec<f32> },
    SpeechPaused { t: f64, audio: Vec<f32> },
    TurnEnded { t: f64, audio: Vec<f32>, p_complete: f64, reason: String },
}

/// Streaming backchannel detector (Python `BackchannelModel`).
#[async_trait]
pub trait CascadeBackchannel: Send + Sync {
    /// Load the model. Without it the short word list still recognizes a backchannel.
    async fn load(&mut self) -> Result<(), String> {
        Ok(())
    }
    async fn feed(&mut self, samples: &[f32], bot_state: [f32; 8]) -> Result<Option<BackchannelDecision>, String>;
    async fn reset(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// Snapshot of the brain counters a reply timing needs.
#[derive(Clone, Debug, Default)]
pub struct BrainSnapshot {
    pub last_prefill_ms: Option<f64>,
    pub last_waited_for_prefill_ms: f64,
    pub last_prompt_n: Option<i64>,
}

/// Streaming reply/announcement used by the adapter (implemented by `cascade_brain::Reply`).
#[async_trait]
pub trait CascadeReplyStream: Send {
    async fn next(&mut self) -> Result<Option<ReplyItem>, String>;
}

/// Dropping a reply closes it (Python `agen.aclose()`).
#[async_trait]
impl CascadeReplyStream for crate::live::cascade_brain::Reply {
    async fn next(&mut self) -> Result<Option<ReplyItem>, String> {
        crate::live::cascade_brain::Reply::next(self).await.map_err(|e| e.to_string())
    }
}

/// The CascadeBrain surface the voice adapter drives; tests can inject a fake.
#[async_trait]
pub trait CascadeBrainDriver: Send + Sync {
    async fn warm(&self) -> Result<(), String> {
        Ok(())
    }
    fn prefill(&self, text: &str);
    fn reply(&self, user_text: &str) -> Box<dyn CascadeReplyStream>;
    fn announce(&self) -> Box<dyn CascadeReplyStream>;
    fn add_result(&self, delegation_id: &str, text: &str);
    fn retract_last_turn(&self);
    fn should_announce(&self, user_speech_prob: f32, bot_speaking: bool) -> bool;
    fn spoken(&self, text: &str, interrupted: bool);
    fn brain_stats(&self) -> BrainSnapshot;
}

#[async_trait]
impl CascadeBrainDriver for CascadeBrain {
    async fn warm(&self) -> Result<(), String> {
        CascadeBrain::warm(self).await;
        Ok(())
    }
    fn prefill(&self, text: &str) {
        CascadeBrain::prefill(self, text);
    }
    fn reply(&self, user_text: &str) -> Box<dyn CascadeReplyStream> {
        Box::new(CascadeBrain::reply(self, user_text))
    }
    fn announce(&self) -> Box<dyn CascadeReplyStream> {
        Box::new(CascadeBrain::announce(self))
    }
    fn add_result(&self, delegation_id: &str, text: &str) {
        CascadeBrain::add_result(self, delegation_id, text);
    }
    fn retract_last_turn(&self) {
        CascadeBrain::retract_last_turn(self);
    }
    fn should_announce(&self, user_speech_prob: f32, bot_speaking: bool) -> bool {
        CascadeBrain::should_announce(self, user_speech_prob, bot_speaking)
    }
    fn spoken(&self, text: &str, interrupted: bool) {
        CascadeBrain::spoken(self, text, interrupted);
    }
    fn brain_stats(&self) -> BrainSnapshot {
        let stats = CascadeBrain::stats(self);
        BrainSnapshot {
            last_prefill_ms: stats.last_prefill_ms,
            last_waited_for_prefill_ms: stats.last_waited_for_prefill_ms,
            last_prompt_n: stats.last_prompt_n,
        }
    }
}

#[async_trait]
impl CascadeDetector for TurnDetector {
    async fn feed(&mut self, samples: &[f32]) -> Result<Vec<CascadeTurnEvent>, String> {
        let events = TurnDetector::feed(self, samples).await.map_err(|e| e.0)?;
        Ok(events
            .into_iter()
            .map(|event| match event {
                TurnEvent::SpeechStarted { t } => CascadeTurnEvent::SpeechStarted { t },
                TurnEvent::SpeechProgress { t, audio } => CascadeTurnEvent::SpeechProgress { t, audio },
                TurnEvent::SpeechPaused { t, audio } => CascadeTurnEvent::SpeechPaused { t, audio },
                TurnEvent::TurnEnded { t, audio, p_complete, reason } => {
                    CascadeTurnEvent::TurnEnded { t, audio, p_complete, reason }
                }
            })
            .collect())
    }
    fn in_speech(&self) -> bool {
        TurnDetector::in_speech(self)
    }
    fn speech_prob(&self) -> f32 {
        TurnDetector::speech_prob(self)
    }
}

#[async_trait]
impl CascadeBackchannel for crate::live::backchannel::BackchannelModel {
    async fn feed(&mut self, samples: &[f32], bot_state: [f32; 8]) -> Result<Option<BackchannelDecision>, String> {
        crate::live::backchannel::BackchannelModel::feed(self, samples, bot_state).await.map_err(|e| e.0)
    }
    async fn reset(&mut self) -> Result<(), String> {
        crate::live::backchannel::BackchannelModel::reset(self).await.map_err(|e| e.0)
    }
}

/// One client audio socket, as the Python adapter's websocket exposes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CascadeSocketMessage {
    Text(String),
    Binary(Vec<u8>),
}

#[async_trait]
pub trait CascadeSocket: Send + Sync {
    async fn recv(&self) -> Result<Option<CascadeSocketMessage>, String>;
    async fn send(&self, message: CascadeSocketMessage) -> Result<(), String>;
    async fn close(&self, code: u16) -> Result<(), String>;
}

struct WsSocket<S> {
    sink: tokio::sync::Mutex<futures::stream::SplitSink<WebSocketStream<S>, Message>>,
    stream: tokio::sync::Mutex<futures::stream::SplitStream<WebSocketStream<S>>>,
}

#[async_trait]
impl<S> CascadeSocket for WsSocket<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    async fn recv(&self) -> Result<Option<CascadeSocketMessage>, String> {
        let mut stream = self.stream.lock().await;
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(text))) => return Ok(Some(CascadeSocketMessage::Text(text.to_string()))),
                Some(Ok(Message::Binary(bytes))) => return Ok(Some(CascadeSocketMessage::Binary(bytes.to_vec()))),
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.to_string()),
            }
        }
    }
    async fn send(&self, message: CascadeSocketMessage) -> Result<(), String> {
        let frame = match message {
            CascadeSocketMessage::Text(text) => Message::Text(text.into()),
            CascadeSocketMessage::Binary(bytes) => Message::Binary(bytes.into()),
        };
        self.sink.lock().await.send(frame).await.map_err(|e| e.to_string())
    }
    async fn close(&self, code: u16) -> Result<(), String> {
        let frame = tokio_tungstenite::tungstenite::protocol::CloseFrame {
            code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::from(code),
            reason: "".into(),
        };
        self.sink.lock().await.send(Message::Close(Some(frame))).await.map_err(|e| e.to_string())
    }
}

/// Options for [`CascadeVoice::with_options`].
pub struct CascadeOptions {
    pub config: LlmConfig,
    pub pace_s: f64,
    pub recorder_root: Option<PathBuf>,
    pub clock: crate::live::cascade_brain::Clock,
    pub brain: Option<Box<dyn CascadeBrainDriver>>,
    pub backchannel: Option<Box<dyn CascadeBackchannel>>,
    pub owns_speech: bool,
}
impl Default for CascadeOptions {
    fn default() -> Self {
        Self {
            config: LlmConfig::default(),
            pace_s: 0.02,
            recorder_root: None,
            clock: crate::live::cascade_brain::system_clock(),
            brain: None,
            backchannel: None,
            owns_speech: false,
        }
    }
}
impl CascadeOptions {
    pub fn with_config(config: LlmConfig) -> Self {
        Self { config, ..Self::default() }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CascadeStats {
    counts: Vec<(String, u64)>,
}
impl CascadeStats {
    fn inc(&mut self, key: impl Into<String>) {
        let key = key.into();
        if let Some((_, count)) = self.counts.iter_mut().find(|(name, _)| *name == key) {
            *count += 1;
        } else {
            self.counts.push((key, 1));
        }
    }
    pub fn get(&self, key: &str) -> u64 {
        self.counts.iter().find(|(name, _)| name == key).map_or(0, |(_, count)| *count)
    }
    pub fn entries(&self) -> &[(String, u64)] {
        &self.counts
    }
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        for (name, count) in &self.counts {
            map.insert(name.clone(), json!(count));
        }
        Value::Object(map)
    }
}

#[derive(Clone)]
struct Signal {
    inner: Arc<SignalInner>,
}
struct SignalInner {
    flag: AtomicBool,
    notify: Notify,
}
impl Signal {
    fn new() -> Self {
        Self { inner: Arc::new(SignalInner { flag: AtomicBool::new(false), notify: Notify::new() }) }
    }
    fn is_set(&self) -> bool {
        self.inner.flag.load(Ordering::Acquire)
    }
    fn set(&self) {
        self.inner.flag.store(true, Ordering::Release);
        self.inner.notify.notify_waiters();
    }
    async fn wait(&self) {
        loop {
            if self.is_set() {
                return;
            }
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_set() {
                return;
            }
            notified.await;
        }
    }
}

struct Event {
    flag: AtomicBool,
    notify: Notify,
}
impl Event {
    fn new(initial: bool) -> Self {
        Self { flag: AtomicBool::new(initial), notify: Notify::new() }
    }
    fn set(&self) {
        self.flag.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
    fn clear(&self) {
        self.flag.store(false, Ordering::Release);
    }
    fn is_set(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
    async fn wait(&self) {
        loop {
            if self.is_set() {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_set() {
                return;
            }
            notified.await;
        }
    }
}

struct DoneOnDrop(Signal);
impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        self.0.set();
    }
}

struct TaskWait {
    done: Signal,
    abort: AbortHandle,
}
impl TaskWait {
    fn is_done(&self) -> bool {
        self.done.is_set()
    }
    fn abort(&self) {
        self.abort.abort();
    }
    async fn wait(&self) {
        self.done.wait().await;
    }
}

struct PlaybackToken {
    text: Option<String>,
    echo_text: Option<String>,
    total: usize,
    sent: AtomicUsize,
    echo_started: AtomicBool,
}
impl PlaybackToken {
    fn complete(&self) -> bool {
        self.sent.load(Ordering::Acquire) >= self.total
    }
    fn half(&self) -> bool {
        self.total > 0 && self.sent.load(Ordering::Acquire).saturating_mul(2) >= self.total
    }
}

#[derive(Clone, Default)]
struct Timing {
    t_turn_end: Option<f64>,
    t_stt_done: Option<f64>,
    t_first_token: Option<f64>,
    t_first_audio_sent: Option<f64>,
    finalized: bool,
    caption: String,
    reply: String,
    prefill_ms: Option<f64>,
    waited_for_prefill_ms: Option<f64>,
    prompt_n: Option<i64>,
}

#[derive(Default)]
struct TurnState {
    commit_task: Option<Arc<TaskWait>>,
    handoff_tasks: Vec<Arc<TaskWait>>,
    delegation_ids: Vec<String>,
    audio_started: bool,
    committed: bool,
    merged: bool,
    caption_published: bool,
    timing_ready: bool,
    output_id: Option<u64>,
}

struct Turn {
    text: String,
    t_ended: f64,
    timing: Option<Arc<Mutex<Timing>>>,
    committed_event: Signal,
    state: Mutex<TurnState>,
}

struct OutChunk {
    pcm: Vec<u8>,
    token: Option<Arc<PlaybackToken>>,
    timing: Option<Arc<Mutex<Timing>>>,
}
enum OutItem {
    Audio(OutChunk),
    Clear,
}
struct ConnQueue {
    out: VecDeque<OutItem>,
    controls: VecDeque<String>,
    generation: u64,
}

struct Connection {
    socket: Arc<dyn CascadeSocket>,
    queue: Mutex<ConnQueue>,
    notify: Notify,
    sender: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

struct OutputTask {
    id: u64,
    cancel: CancellationToken,
    task: Arc<TaskWait>,
}

struct VoiceState {
    ending: bool,
    accept_input: bool,
    muted: bool,
    client: Option<Arc<Connection>>,
    detector_ready: bool,
    pending_input: VecDeque<Vec<f32>>,
    barge_s: f64,
    overlap_s: f64,
    client_ducked: bool,
    bot_onset: Option<f64>,
    bot_stop: Option<f64>,
    bot_was_playing: bool,
    ack_clips: Vec<(String, Vec<u8>)>,
    ack_index: usize,
    interim_task: Option<Arc<TaskWait>>,
    interim_audio_key: Option<Vec<u8>>,
    interim_text_key: Option<Vec<u8>>,
    interim_text: Option<String>,
    output: Option<OutputTask>,
    next_output_id: u64,
    playback_tokens: Vec<Arc<PlaybackToken>>,
    interrupt_played: String,
    echo: EchoHistory,
    speech_onset: Option<f64>,
    pending_delegations: HashSet<String>,
    answers: HashMap<String, Vec<String>>,
    recorder: Option<Arc<Recorder>>,
    voice_context_recorded: bool,
    prepared: bool,
    last_turn: Option<Arc<Turn>>,
    merge_text: Option<String>,
    merge_speech_s: f64,
    stats: CascadeStats,
    turn_timings: Vec<Value>,
    captions: Vec<String>,
    replies: Vec<String>,
    ticker_task: Option<Arc<TaskWait>>,
    prepare_task: Option<Arc<TaskWait>>,
}

struct Inner {
    /// Recorder events in the order they happened.
    pending_recorder: crate::live::ordered::Ordered,
    voice_context_event: Map<String, Value>,
    host: Arc<dyn CascadeHost>,
    speech: Arc<dyn CascadeSpeech>,
    detector: tokio::sync::Mutex<Box<dyn CascadeDetector>>,
    backchannel: tokio::sync::Mutex<Option<Box<dyn CascadeBackchannel>>>,
    brain: Arc<dyn CascadeBrainDriver>,
    clock: crate::live::cascade_brain::Clock,
    pace_s: f64,
    recorder_root: Option<PathBuf>,
    owns_speech: bool,
    state: Mutex<VoiceState>,
    input_resampler: Mutex<StreamResampler>,
    speech_lock: tokio::sync::Mutex<()>,
    playback_event: Event,
    prepared_signal: Signal,
    farewell_signal: Signal,
    shutdown: CancellationToken,
    tracker: TaskTracker,
}

#[derive(Clone)]
pub struct CascadeVoice {
    inner: Arc<Inner>,
}

impl CascadeVoice {
    pub const SPEAKS_FOR_MANAGER: bool = false;
    pub const STYLE: &'static str = "cascade";
    pub const TIER1: bool = false;

    pub async fn new(
        host: Arc<dyn CascadeHost>,
        speech: Arc<dyn CascadeSpeech>,
        detector: Box<dyn CascadeDetector>,
        config: LlmConfig,
    ) -> Result<Self, CascadeVoiceError> {
        Self::with_options(host, speech, detector, CascadeOptions::with_config(config)).await
    }

    pub async fn with_options(
        host: Arc<dyn CascadeHost>,
        speech: Arc<dyn CascadeSpeech>,
        detector: Box<dyn CascadeDetector>,
        options: CascadeOptions,
    ) -> Result<Self, CascadeVoiceError> {
        let (memory, soul) = match host.voice_context().await {
            Ok((memory, soul)) => (memory, soul),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "could not load manager/memory.md or manager/soul.md for the cascade voice; starting with neither"
                );
                (String::new(), String::new())
            }
        };
        let voice_context_event = context_fields(&memory, &soul);
        let brain: Arc<dyn CascadeBrainDriver> = match options.brain {
            Some(brain) => Arc::from(brain),
            None => {
                let system_prompt = with_context(SYSTEM_PROMPT, &memory, &soul);
                host.voice_instructions(&system_prompt).await;
                let settings = host.settings();
                let context_tokens = settings
                    .get("cascade_context_tokens")
                    .and_then(Value::as_i64)
                    .and_then(|value| usize::try_from(value).ok())
                    .filter(|value| *value != 0)
                    .unwrap_or(16_384);
                let brain = CascadeBrain::with_prompt(
                    options.config,
                    Arc::new(|_: &str, _: &str| {}),
                    &system_prompt,
                    context_tokens,
                    Vec::new(),
                )?;
                Arc::new(brain)
            }
        };
        let state = VoiceState {
            ending: false,
            accept_input: true,
            muted: false,
            client: None,
            detector_ready: false,
            pending_input: VecDeque::new(),
            barge_s: 0.0,
            overlap_s: 0.0,
            client_ducked: false,
            bot_onset: None,
            bot_stop: None,
            bot_was_playing: false,
            ack_clips: Vec::new(),
            ack_index: 0,
            interim_task: None,
            interim_audio_key: None,
            interim_text_key: None,
            interim_text: None,
            output: None,
            next_output_id: 0,
            playback_tokens: Vec::new(),
            interrupt_played: String::new(),
            echo: EchoHistory::default(),
            speech_onset: None,
            pending_delegations: HashSet::new(),
            answers: HashMap::new(),
            recorder: None,
            voice_context_recorded: false,
            prepared: false,
            last_turn: None,
            merge_text: None,
            merge_speech_s: 0.0,
            stats: CascadeStats::default(),
            turn_timings: Vec::new(),
            captions: Vec::new(),
            replies: Vec::new(),
            ticker_task: None,
            prepare_task: None,
        };
        let inner = Arc::new(Inner {
            pending_recorder: Default::default(),
            voice_context_event,
            host,
            speech,
            detector: tokio::sync::Mutex::new(detector),
            backchannel: tokio::sync::Mutex::new(options.backchannel),
            brain,
            clock: options.clock,
            pace_s: options.pace_s,
            recorder_root: options.recorder_root,
            owns_speech: options.owns_speech,
            state: Mutex::new(state),
            input_resampler: Mutex::new(
                StreamResampler::new(OUTPUT_RATE, INPUT_RATE)
                    .map_err(|e| CascadeVoiceError::new(CascadeErrorKind::InvalidAudio, e))?,
            ),
            speech_lock: tokio::sync::Mutex::new(()),
            playback_event: Event::new(true),
            prepared_signal: Signal::new(),
            farewell_signal: Signal::new(),
            shutdown: CancellationToken::new(),
            tracker: TaskTracker::new(),
        });
        Ok(Self { inner })
    }

    fn lock(&self) -> MutexGuard<'_, VoiceState> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> f64 {
        (self.inner.clock)()
    }

    fn is_ending(&self) -> bool {
        self.lock().ending
    }

    fn call_id_text(&self) -> String {
        let id = self.inner.host.call_id();
        if id.is_empty() { "-".to_owned() } else { id.to_owned() }
    }

    pub fn call_id(&self) -> &str {
        self.inner.host.call_id()
    }
    pub fn brain(&self) -> &Arc<dyn CascadeBrainDriver> {
        &self.inner.brain
    }
    pub fn style(&self) -> &'static str {
        Self::STYLE
    }
    pub fn speaks_for_manager(&self) -> bool {
        Self::SPEAKS_FOR_MANAGER
    }
    pub fn tier1(&self) -> bool {
        Self::TIER1
    }
    pub fn stats(&self) -> CascadeStats {
        self.lock().stats.clone()
    }
    pub fn is_prepared(&self) -> bool {
        self.lock().prepared
    }
    pub async fn wait_prepared(&self) {
        self.inner.prepared_signal.wait().await;
    }
    pub fn pending_delegations(&self) -> usize {
        self.lock().pending_delegations.len()
    }
    pub fn pending(&self) -> usize {
        self.lock().pending_delegations.len()
    }

    fn spawn_wait<F>(&self, fut: F) -> Arc<TaskWait>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let done = Signal::new();
        let guard = done.clone();
        let shutdown = self.inner.shutdown.clone();
        let handle = self.inner.tracker.spawn(async move {
            let _done = DoneOnDrop(guard);
            tokio::select! {
                _ = shutdown.cancelled() => {}
                _ = fut => {}
            }
        });
        Arc::new(TaskWait { done, abort: handle.abort_handle() })
    }

    fn spawn_pending<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.inner.pending_recorder.push(fut);
    }

    fn recorder(&self) -> Option<Arc<Recorder>> {
        self.lock().recorder.clone()
    }

    // -- lifecycle -----------------------------------------------------------

    pub async fn open(&self) -> Result<(), CascadeVoiceError> {
        let recorder = if self.inner.host.recording_enabled() {
            match Recorder::for_cascade(self.inner.recorder_root.clone()).await {
                Ok(recorder) => Some(Arc::new(recorder)),
                Err(error) => {
                    tracing::error!(%error, "could not start cascade call recording");
                    None
                }
            }
        } else {
            None
        };
        let recorder = {
            let mut st = self.lock();
            if st.recorder.is_none() {
                st.recorder = recorder;
            }
            st.stats.inc("open");
            if !st.voice_context_recorded && st.recorder.is_some() {
                st.voice_context_recorded = true;
                st.recorder.clone()
            } else {
                None
            }
        };
        if let Some(recorder) = recorder {
            recorder.event("voice.context", self.inner.voice_context_event.clone()).await;
        }
        let voice = self.clone();
        let ticker = self.spawn_wait(async move { voice.ticker_loop().await });
        let voice = self.clone();
        let prepare = self.spawn_wait(async move { voice.prepare().await });
        let mut st = self.lock();
        st.ticker_task = Some(ticker);
        st.prepare_task = Some(prepare);
        Ok(())
    }

    async fn prepare(&self) {
        let started = self.now();
        let loaded = self.inner.detector.lock().await.load().await;
        if self.is_ending() {
            return;
        }
        match loaded {
            Ok(()) => {
                let buffered: Vec<Vec<f32>> = {
                    let mut st = self.lock();
                    st.detector_ready = true;
                    st.pending_input.drain(..).collect()
                };
                for chunk in buffered {
                    self.feed_samples(&chunk).await;
                }
            }
            Err(error) => {
                tracing::error!(%error, "could not load cascade turn models");
                self.lock().stats.inc("prepare.models_failed");
            }
        }
        let models_ms = round_1((self.now() - started) * 1000.0).max(0.0);
        let step = self.now();
        {
            let mut backchannel = self.inner.backchannel.lock().await;
            if let Some(model) = backchannel.as_mut()
                && let Err(error) = model.load().await
            {
                tracing::warn!(%error, "cascade backchannel model failed");
                *backchannel = None;
                self.lock().stats.inc("backchannel.load_failed");
            }
        }
        let backchannel_ms = round_1((self.now() - step) * 1000.0).max(0.0);
        let step = self.now();
        if let Err(error) = self.inner.brain.warm().await {
            tracing::warn!(%error, "cascade brain warm failed");
        }
        let brain_ms = round_1((self.now() - step) * 1000.0);
        let step = self.now();
        if let Err(error) = self.inner.speech.prepare().await {
            tracing::warn!(%error, "cascade STT prepare failed");
        }
        let stt_ms = round_1((self.now() - step) * 1000.0);
        let step = self.now();
        self.prepare_acks().await;
        let acks_ms = round_1((self.now() - step) * 1000.0);
        let total_ms = round_1((self.now() - started) * 1000.0);
        {
            let mut st = self.lock();
            st.prepared = true;
        }
        self.inner.prepared_signal.set();
        tracing::info!(
            "cascade prepare call={} models_ms={} backchannel_ms={} brain_ms={} stt_ms={} acks_ms={} total_ms={}",
            self.call_id_text(),
            fmt_opt(models_ms),
            fmt_opt(backchannel_ms),
            fmt_opt(brain_ms),
            fmt_opt(stt_ms),
            fmt_opt(acks_ms),
            fmt_opt(total_ms)
        );
    }

    async fn prepare_acks(&self) {
        let mut clips = Vec::new();
        for phrase in ACK_PHRASES {
            if self.is_ending() {
                return;
            }
            match self.synthesize(phrase).await {
                Ok(clip) => {
                    if !clip.is_empty() {
                        clips.push((phrase.to_owned(), clip));
                    }
                }
                Err(error) => tracing::warn!(%error, "cascade ack clip failed"),
            }
        }
        if !self.is_ending() {
            let mut st = self.lock();
            st.ack_clips = clips;
        }
    }

    pub async fn close(&self, reason: &str) {
        {
            let mut st = self.lock();
            if st.ending {
                return;
            }
            st.ending = true;
            st.stats.inc(format!("close.{reason}"));
        }
        self.inner.farewell_signal.set();
        self.inner.pending_recorder.flush().await;
        let recorder = {
            let mut st = self.lock();
            st.recorder.take()
        };
        if let Some(recorder) = recorder {
            recorder.close(reason).await;
        }
        if let Some(task) = {
            let mut st = self.lock();
            st.output.take()
        } {
            task.cancel.cancel();
            task.task.wait().await;
        }
        self.inner.shutdown.cancel();
        self.inner.tracker.close();
        let client = {
            let mut st = self.lock();
            st.client.take()
        };
        if let Some(connection) = client {
            {
                let mut queue = lock_mutex(&connection.queue);
                queue.out.clear();
                queue.controls.clear();
            }
            connection.notify.notify_waiters();
            let sender = lock_mutex(&connection.sender).take();
            if let Some(handle) = sender {
                handle.abort();
                let _ = handle.await;
            }
            let _ = connection.socket.close(1000).await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), self.inner.tracker.wait()).await;
        {
            let mut st = self.lock();
            st.interim_task = None;
        }
        if self.inner.owns_speech {
            self.inner.speech.unload();
        }
    }

    pub fn stop_input(&self) {
        self.lock().accept_input = false;
    }

    pub async fn wait_farewell(&self) {
        loop {
            let task = {
                let st = self.lock();
                st.output.as_ref().map(|output| output.task.clone())
            };
            let Some(task) = task else {
                return;
            };
            if task.is_done() {
                return;
            }
            task.wait().await;
        }
    }

    pub async fn stop_speaking(&self) {
        self.stop_bot().await;
    }

    pub fn info(&self) -> Value {
        let (client_attached, counts) = {
            let st = self.lock();
            (st.client.is_some(), st.stats.to_value())
        };
        json!({"style": Self::STYLE, "client_attached": client_attached, "counts": counts})
    }

    // -- client socket -------------------------------------------------------

    pub async fn attach_client<S>(&self, socket: WebSocketStream<S>) -> Result<(), CascadeVoiceError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (sink, stream) = socket.split();
        let wrapped = WsSocket { sink: tokio::sync::Mutex::new(sink), stream: tokio::sync::Mutex::new(stream) };
        self.attach_socket(Arc::new(wrapped)).await
    }

    pub async fn attach_socket(&self, socket: Arc<dyn CascadeSocket>) -> Result<(), CascadeVoiceError> {
        let connection = Arc::new(Connection {
            socket: socket.clone(),
            queue: Mutex::new(ConnQueue { out: VecDeque::new(), controls: VecDeque::new(), generation: 0 }),
            notify: Notify::new(),
            sender: Mutex::new(None),
        });
        let previous = {
            let mut st = self.lock();
            st.client.replace(connection.clone())
        };
        if let Some(previous) = previous {
            {
                let mut queue = lock_mutex(&previous.queue);
                queue.out.clear();
                queue.controls.clear();
            }
            previous.notify.notify_waiters();
            let sender = lock_mutex(&previous.sender).take();
            if let Some(handle) = sender {
                handle.abort();
                let _ = handle.await;
            }
            let _ = previous.socket.close(4409).await;
        }
        if self.is_ending() {
            {
                let mut st = self.lock();
                st.client = None;
            }
            let _ = socket.close(4404).await;
            return Ok(());
        }
        let voice = self.clone();
        let conn = connection.clone();
        let handle = tokio::spawn(async move { voice.send_loop(conn).await });
        *lock_mutex(&connection.sender) = Some(handle);
        let result: Result<(), CascadeVoiceError> = async {
            loop {
                let message = match socket.recv().await {
                    Ok(Some(message)) => message,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::debug!(%error, "cascade client receive failed");
                        break;
                    }
                };
                match message {
                    CascadeSocketMessage::Binary(data) => {
                        if data.is_empty() {
                            continue;
                        }
                        let (accept, muted) = {
                            let st = self.lock();
                            (st.accept_input, st.muted)
                        };
                        if !accept || muted {
                            continue;
                        }
                        {
                            let mut st = self.lock();
                            st.stats.inc("audio.from_client");
                        }
                        if let Some(recorder) = self.recorder() {
                            recorder.audio_in(&data).await;
                        }
                        let resampled = {
                            let mut resampler = lock_mutex(&self.inner.input_resampler);
                            resampler.feed(&data)
                        };
                        if !resampled.is_empty() {
                            self.feed_bytes(&resampled).await;
                        }
                    }
                    CascadeSocketMessage::Text(text) if text == "mute" => {
                        let mut st = self.lock();
                        st.muted = true;
                        st.stats.inc("client.mute");
                    }
                    CascadeSocketMessage::Text(text) if text == "unmute" => {
                        let mut st = self.lock();
                        st.muted = false;
                        st.stats.inc("client.unmute");
                    }
                    CascadeSocketMessage::Text(_) => {}
                }
            }
            Ok(())
        }
        .await;
        {
            let mut st = self.lock();
            if st.client.as_ref().is_some_and(|current| Arc::ptr_eq(current, &connection)) {
                st.client = None;
            }
        }
        {
            let mut queue = lock_mutex(&connection.queue);
            queue.out.clear();
            queue.controls.clear();
        }
        connection.notify.notify_waiters();
        let sender = lock_mutex(&connection.sender).take();
        if let Some(handle) = sender {
            handle.abort();
            let _ = handle.await;
        }
        result
    }

    async fn send_loop(&self, connection: Arc<Connection>) {
        loop {
            loop {
                let control = {
                    let mut queue = lock_mutex(&connection.queue);
                    queue.controls.pop_front()
                };
                let Some(text) = control else {
                    break;
                };
                if connection.socket.send(CascadeSocketMessage::Text(text)).await.is_err() {
                    return;
                }
            }
            let item = {
                let mut queue = lock_mutex(&connection.queue);
                queue.out.pop_front()
            };
            match item {
                Some(OutItem::Clear) => {
                    {
                        let mut queue = lock_mutex(&connection.queue);
                        queue.controls.clear();
                    }
                    if connection.socket.send(CascadeSocketMessage::Text("clear".into())).await.is_err() {
                        return;
                    }
                }
                Some(OutItem::Audio(chunk)) => {
                    let generation = { lock_mutex(&connection.queue).generation };
                    let frame_bytes = OUT_FRAME_SAMPLES * 2;
                    for offset in (0..chunk.pcm.len()).step_by(frame_bytes) {
                        if self.is_ending() || lock_mutex(&connection.queue).generation != generation {
                            break;
                        }
                        loop {
                            let control = {
                                let mut queue = lock_mutex(&connection.queue);
                                queue.controls.pop_front()
                            };
                            let Some(text) = control else {
                                break;
                            };
                            if connection.socket.send(CascadeSocketMessage::Text(text)).await.is_err() {
                                return;
                            }
                        }
                        let end = (offset + frame_bytes).min(chunk.pcm.len());
                        let frame = chunk.pcm[offset..end].to_vec();
                        if connection.socket.send(CascadeSocketMessage::Binary(frame.clone())).await.is_err() {
                            return;
                        }
                        if lock_mutex(&connection.queue).generation != generation {
                            break;
                        }
                        {
                            let mut st = self.lock();
                            st.stats.inc("audio.to_client");
                        }
                        if let Some(recorder) = self.recorder() {
                            recorder.audio_out(&frame).await;
                        }
                        if let Some(token) = &chunk.token {
                            self.on_samples_sent(token, frame.len() / 2, chunk.timing.as_ref());
                        } else if chunk.timing.is_some() {
                            self.note_first_audio(chunk.timing.as_ref());
                        }
                        if self.inner.pace_s > 0.0 {
                            tokio::time::sleep(Duration::from_secs_f64(self.inner.pace_s)).await;
                        }
                    }
                }
                None => {}
            }
            let notified = connection.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let empty = {
                let queue = lock_mutex(&connection.queue);
                queue.out.is_empty() && queue.controls.is_empty()
            };
            if empty {
                notified.await;
            }
        }
    }

    fn deliver_audio(&self, pcm: &[u8], token: Option<&Arc<PlaybackToken>>, timing: Option<&Arc<Mutex<Timing>>>) {
        if pcm.is_empty() {
            if let Some(token) = token {
                token.sent.store(token.total, Ordering::Release);
                self.update_playback_event();
            }
            if timing.is_some() {
                self.note_first_audio(timing);
            }
            return;
        }
        self.note_activity();
        let client = { self.lock().client.clone() };
        let Some(connection) = client else {
            if let Some(token) = token {
                token.sent.store(token.total, Ordering::Release);
                self.update_playback_event();
            }
            if timing.is_some() {
                self.note_first_audio(timing);
            }
            return;
        };
        {
            let mut queue = lock_mutex(&connection.queue);
            queue.out.push_back(OutItem::Audio(OutChunk {
                pcm: pcm.to_vec(),
                token: token.cloned(),
                timing: timing.cloned(),
            }));
        }
        connection.notify.notify_waiters();
    }

    fn clear_outbound(&self) {
        let client = { self.lock().client.clone() };
        let Some(connection) = client else {
            return;
        };
        {
            let mut queue = lock_mutex(&connection.queue);
            queue.generation = queue.generation.wrapping_add(1);
            queue.out.clear();
            queue.controls.clear();
            queue.out.push_back(OutItem::Clear);
        }
        connection.notify.notify_waiters();
    }

    fn send_control(&self, text: &str) {
        let client = { self.lock().client.clone() };
        let Some(connection) = client else {
            return;
        };
        {
            let mut queue = lock_mutex(&connection.queue);
            if queue.controls.back().map(String::as_str) != Some(text) {
                queue.controls.push_back(text.to_owned());
            }
        }
        connection.notify.notify_waiters();
    }

    fn resume_client(&self) {
        let ducked = {
            let mut st = self.lock();
            let ducked = st.client_ducked;
            st.client_ducked = false;
            ducked
        };
        if ducked {
            self.send_control("resume");
        }
    }

    fn note_activity(&self) {
        self.inner.host.note_activity();
    }

    fn note_first_audio(&self, timing: Option<&Arc<Mutex<Timing>>>) {
        let Some(timing) = timing else {
            return;
        };
        let now = self.now();
        let mut timing = lock_mutex(timing);
        if timing.t_first_audio_sent.is_none() {
            timing.t_first_audio_sent = Some(now);
        }
    }

    fn on_samples_sent(&self, token: &Arc<PlaybackToken>, samples: usize, timing: Option<&Arc<Mutex<Timing>>>) {
        let now = self.now();
        if timing.is_some() {
            self.note_first_audio(timing);
        }
        if !token.echo_started.swap(true, Ordering::AcqRel)
            && let Some(text) = &token.echo_text
        {
            let end = estimated_playback_end(now, token.total, OUTPUT_RATE, self.inner.pace_s, OUT_FRAME_SAMPLES);
            let mut st = self.lock();
            st.echo.record(text.clone(), token.text.is_some(), now, end, now);
        }
        token.sent.fetch_add(samples, Ordering::AcqRel);
        self.update_playback_event();
    }

    fn update_playback_event(&self) {
        let tokens = { self.lock().playback_tokens.clone() };
        if tokens.is_empty() || tokens.iter().all(|token| token.complete()) {
            self.inner.playback_event.set();
        } else {
            self.inner.playback_event.clear();
        }
    }

    async fn wait_playback(&self) {
        let tokens = { self.lock().playback_tokens.clone() };
        if !tokens.is_empty() && !tokens.iter().all(|token| token.complete()) {
            self.inner.playback_event.clear();
            self.inner.playback_event.wait().await;
        }
    }

    fn bot_speaking(&self) -> bool {
        let st = self.lock();
        st.output.as_ref().is_some_and(|output| !output.task.is_done())
    }

    fn bot_playing(&self) -> bool {
        let st = self.lock();
        let speaking = st.output.as_ref().is_some_and(|output| !output.task.is_done());
        speaking && !st.playback_tokens.is_empty()
    }

    fn played_text(&self) -> String {
        let tokens = { self.lock().playback_tokens.clone() };
        let mut parts = Vec::new();
        for token in tokens {
            let Some(text) = &token.text else {
                continue;
            };
            if token.complete() {
                parts.push(text.clone());
                continue;
            }
            if token.half() {
                parts.push(text.clone());
            }
            break;
        }
        parts
            .into_iter()
            .map(|part| part.trim().to_owned())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_owned()
    }

    fn bot_state_row(&self, now: f64) -> [f32; 8] {
        let playing = self.bot_playing();
        let mut st = self.lock();
        let (since_onset, since_pause, since_stop) = if playing {
            if st.bot_onset.is_none() {
                st.bot_onset = Some(now);
                st.bot_stop = None;
            }
            let onset = st.bot_onset.unwrap_or(now);
            let since_onset = (now - onset).min(5.0) / 5.0;
            let since_pause = since_onset;
            let since_stop = match st.bot_stop {
                None => 1.0,
                Some(stop) => (now - stop).min(5.0) / 5.0,
            };
            (since_onset, since_pause, since_stop)
        } else {
            if st.bot_onset.is_some() && st.bot_stop.is_none() {
                st.bot_stop = Some(now);
            }
            let since_stop = match st.bot_stop {
                None => 0.0,
                Some(stop) => (now - stop).min(5.0) / 5.0,
            };
            (0.0, 0.0, since_stop)
        };
        [
            if playing { 1.0_f32 } else { 0.0_f32 },
            since_onset as f32,
            since_pause as f32,
            since_stop as f32,
            0.0,
            0.0,
            0.0,
            0.0,
        ]
    }

    async fn is_backchannel(&self, samples: &[f32], speaking: bool) -> bool {
        if !speaking {
            return false;
        }
        let mut guard = self.inner.backchannel.lock().await;
        let Some(model) = guard.as_mut() else {
            return false;
        };
        let row = self.bot_state_row(self.now());
        match model.feed(samples, row).await {
            Ok(Some(decision)) => decision.is_backchannel(),
            Ok(None) => false,
            Err(error) => {
                tracing::debug!(%error, "cascade backchannel feed failed");
                false
            }
        }
    }

    async fn feed_bytes(&self, pcm16: &[u8]) {
        let usable = if pcm16.len().is_multiple_of(2) { pcm16 } else { &pcm16[..pcm16.len() - 1] };
        if usable.is_empty() {
            return;
        }
        let samples: Vec<f32> =
            usable.as_chunks::<2>().0.iter().map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.0).collect();
        self.feed_samples(&samples).await;
    }

    async fn feed_samples(&self, samples: &[f32]) {
        {
            let mut st = self.lock();
            if !st.detector_ready {
                if st.pending_input.len() >= 64 {
                    st.pending_input.pop_front();
                }
                st.pending_input.push_back(samples.to_vec());
                return;
            }
        }
        let (events, in_speech) = {
            let mut detector = self.inner.detector.lock().await;
            let events = match detector.feed(samples).await {
                Ok(events) => events,
                Err(error) => {
                    tracing::warn!(%error, "cascade turn detector failed");
                    Vec::new()
                }
            };
            (events, detector.in_speech())
        };
        let duration = samples.len() as f64 / f64::from(INPUT_RATE);
        let now = self.now();
        let (bot_playing, reset_backchannel) = {
            let mut st = self.lock();
            let speaking = st.output.as_ref().is_some_and(|output| !output.task.is_done());
            let playing = speaking && !st.playback_tokens.is_empty();
            if !playing {
                let was_playing = st.bot_was_playing;
                if was_playing {
                    st.bot_stop = Some(now);
                }
                st.bot_was_playing = false;
                st.overlap_s = 0.0;
                st.barge_s = 0.0;
                (playing, was_playing)
            } else {
                st.bot_was_playing = true;
                (playing, false)
            }
        };
        if reset_backchannel {
            let mut backchannel = self.inner.backchannel.lock().await;
            if let Some(model) = backchannel.as_mut() {
                if let Err(error) = model.reset().await {
                    tracing::debug!(%error, "cascade backchannel reset failed");
                }
            }
        }
        if !bot_playing {
            self.resume_client();
        }
        let backchannel = if bot_playing { self.is_backchannel(samples, true).await } else { false };
        let can_merge = self.can_merge();
        let merge_now = if can_merge && in_speech {
            let started = events.iter().any(|event| matches!(event, CascadeTurnEvent::SpeechStarted { .. }));
            let mut st = self.lock();
            if !backchannel {
                st.merge_speech_s += duration;
            }
            let merge_now = started || st.merge_speech_s >= MERGE_SPEECH_S;
            if merge_now {
                st.merge_speech_s = 0.0;
            }
            merge_now
        } else {
            self.lock().merge_speech_s = 0.0;
            false
        };
        if merge_now {
            self.begin_merge().await;
        }
        let mut stop = false;
        let mut resume = false;
        {
            let mut st = self.lock();
            if bot_playing && in_speech {
                st.overlap_s += duration;
                if !st.client_ducked {
                    st.client_ducked = true;
                }
                if backchannel && st.overlap_s < f64::from(BACKCHANNEL_MAX_OVERLAP_S) {
                    st.barge_s = 0.0;
                    st.stats.inc("backchannel.overlap");
                    resume = true;
                } else {
                    st.barge_s += duration;
                    if st.barge_s >= BARGE_IN_SPEECH_S {
                        st.barge_s = 0.0;
                        st.overlap_s = 0.0;
                        stop = true;
                    }
                }
            } else if !in_speech {
                st.overlap_s = 0.0;
                st.barge_s = 0.0;
                if bot_playing {
                    resume = true;
                }
            }
        }
        if resume {
            self.resume_client();
        }
        if stop {
            self.stop_bot().await;
        }
        for event in events {
            match event {
                CascadeTurnEvent::SpeechStarted { .. } => {
                    self.inner.host.set_listening(true);
                    let onset = self.now();
                    let mut st = self.lock();
                    st.merge_speech_s = 0.0;
                    st.speech_onset = Some(onset);
                    st.stats.inc("vad.speech_started");
                    drop(st);
                    self.note_activity();
                }
                CascadeTurnEvent::SpeechProgress { audio, .. } | CascadeTurnEvent::SpeechPaused { audio, .. } => {
                    self.start_interim(&audio);
                }
                CascadeTurnEvent::TurnEnded { audio, .. } => {
                    self.lock().merge_speech_s = 0.0;
                    let speech_onset = self.lock().speech_onset.take();
                    let voice = self.clone();
                    self.spawn_wait(async move { voice.handle_turn_end(audio, speech_onset).await });
                }
            }
        }
    }

    // -- turn merging --------------------------------------------------------

    fn can_merge(&self) -> bool {
        let turn = { self.lock().last_turn.clone() };
        let Some(turn) = turn else {
            return false;
        };
        {
            let state = lock_mutex(&turn.state);
            if state.merged || state.committed || state.audio_started {
                return false;
            }
        }
        self.now() - turn.t_ended <= MERGE_WINDOW_S
    }

    async fn commit_turn(&self, turn: Arc<Turn>, from_timer: bool) {
        if self.is_ending() {
            return;
        }
        let (publish, timing_ready) = {
            let mut state = lock_mutex(&turn.state);
            if state.committed || state.merged {
                return;
            }
            state.committed = true;
            let publish = !state.caption_published;
            state.caption_published = true;
            (publish, state.timing_ready)
        };
        if !from_timer {
            let task = { lock_mutex(&turn.state).commit_task.take() };
            if let Some(task) = task {
                task.abort();
            }
        }
        {
            let mut st = self.lock();
            if st.last_turn.as_ref().is_some_and(|last| Arc::ptr_eq(last, &turn)) {
                st.last_turn = None;
            }
        }
        if publish {
            self.note_activity();
            let text = turn.text.clone();
            {
                self.lock().captions.push(text.clone());
            }
            if let Some(recorder) = self.recorder() {
                recorder.event("user.caption", fields([("text", json!(text)), ("phase", json!("done"))])).await;
            }
            self.inner.host.voice_transcript(&text);
        }
        turn.committed_event.set();
        if timing_ready {
            if let Some(timing) = &turn.timing {
                self.finalize_timing(Some(timing)).await;
            }
        }
    }

    fn schedule_commit(&self, turn: Arc<Turn>) {
        let voice = self.clone();
        let delay = turn.t_ended + MERGE_WINDOW_S - self.now();
        let task_turn = turn.clone();
        let task = self.spawn_wait(async move {
            if delay > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
            }
            if voice.is_ending() {
                return;
            }
            {
                let st = voice.lock();
                if !st.last_turn.as_ref().is_some_and(|last| Arc::ptr_eq(last, &task_turn)) {
                    return;
                }
            }
            {
                let state = lock_mutex(&task_turn.state);
                if state.merged || state.committed {
                    return;
                }
            }
            voice.commit_turn(task_turn, true).await;
        });
        lock_mutex(&turn.state).commit_task = Some(task);
    }

    async fn begin_merge(&self) {
        let turn = { self.lock().last_turn.clone() };
        let Some(turn) = turn else {
            return;
        };
        let merge_text = {
            let mut state = lock_mutex(&turn.state);
            if state.merged || state.committed || state.audio_started {
                return;
            }
            if self.now() - turn.t_ended > MERGE_WINDOW_S {
                return;
            }
            state.merged = true;
            turn.text.clone()
        };
        {
            let mut st = self.lock();
            st.stats.inc("turn.merge");
            st.merge_text = Some(merge_text);
            if st.last_turn.as_ref().is_some_and(|last| Arc::ptr_eq(last, &turn)) {
                st.last_turn = None;
            }
            st.merge_speech_s = 0.0;
            st.barge_s = 0.0;
        }
        let commit = { lock_mutex(&turn.state).commit_task.take() };
        if let Some(task) = commit {
            task.abort();
            task.wait().await;
        }
        let handoffs = { std::mem::take(&mut lock_mutex(&turn.state).handoff_tasks) };
        for task in handoffs {
            task.abort();
            task.wait().await;
        }
        let ids = lock_mutex(&turn.state).delegation_ids.clone();
        {
            let mut st = self.lock();
            for id in &ids {
                st.pending_delegations.remove(id);
                st.answers.remove(id);
            }
            st.echo.interrupt(self.now());
            st.interrupt_played.clear();
            st.playback_tokens.clear();
        }
        let output = self.take_output(lock_mutex(&turn.state).output_id);
        self.clear_outbound();
        self.inner.playback_event.set();
        let _ = self.inner.speech.stop().await;
        if let Some(task) = output {
            task.cancel.cancel();
            task.task.wait().await;
        } else {
            tokio::task::yield_now().await;
        }
        self.inner.brain.retract_last_turn();
        self.reset_interim();
    }

    fn take_output(&self, turn_output_id: Option<u64>) -> Option<OutputTask> {
        let mut st = self.lock();
        let matches = match (st.output.as_ref(), turn_output_id) {
            (Some(output), Some(id)) => output.id == id,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if matches { st.output.take() } else { None }
    }

    async fn stop_bot(&self) {
        if self.is_ending() {
            return;
        }
        let has_tokens = { !self.lock().playback_tokens.is_empty() };
        let speaking = self.bot_speaking();
        if !speaking && !has_tokens {
            return;
        }
        {
            let mut st = self.lock();
            st.stats.inc("stop_speaking");
            st.client_ducked = false;
            st.overlap_s = 0.0;
            st.barge_s = 0.0;
            st.echo.interrupt(self.now());
            st.interrupt_played = self.played_text_locked(&st);
            st.playback_tokens.clear();
        }
        self.inner.playback_event.set();
        self.clear_outbound();
        let _ = self.inner.speech.stop().await;
        let task = { self.lock().output.take() };
        if let Some(task) = task {
            task.cancel.cancel();
            task.task.wait().await;
        }
    }

    fn played_text_locked(&self, st: &VoiceState) -> String {
        let mut parts = Vec::new();
        for token in &st.playback_tokens {
            let Some(text) = &token.text else {
                continue;
            };
            if token.complete() {
                parts.push(text.clone());
                continue;
            }
            if token.half() {
                parts.push(text.clone());
            }
            break;
        }
        parts
            .into_iter()
            .map(|part| part.trim().to_owned())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_owned()
    }

    // -- speech-to-text ------------------------------------------------------

    async fn transcribe_audio(&self, audio: &[f32]) -> Result<String, String> {
        let wav = pcm16_wav(audio, INPUT_RATE);
        let raw = self.inner.speech.transcribe(&wav).await?;
        Ok(raw.trim().to_owned())
    }

    fn start_interim(&self, audio: &[f32]) {
        {
            let st = self.lock();
            if st.interim_task.as_ref().is_some_and(|task| !task.is_done()) {
                return;
            }
        }
        let arr = audio.to_vec();
        let key = sample_key(&arr);
        let speech_onset = {
            let mut st = self.lock();
            st.interim_audio_key = Some(key.clone());
            st.speech_onset
        };
        let voice = self.clone();
        let task = self.spawn_wait(async move {
            match voice.transcribe_audio(&arr).await {
                Ok(text) if !text.is_empty() => {
                    let key = key.clone();
                    {
                        let mut st = voice.lock();
                        st.interim_text_key = Some(key.clone());
                        st.interim_text = Some(text.clone());
                    }
                    let prefill = match speech_onset {
                        Some(onset) => {
                            let st = voice.lock();
                            match st.echo.check(&text, onset, voice.now()) {
                                Some(EchoAction::Drop { .. }) => None,
                                Some(EchoAction::Strip { text: rest, .. }) => Some(rest),
                                None => Some(text.clone()),
                            }
                        }
                        None => Some(text.clone()),
                    };
                    if let Some(prefill) = prefill
                        && !prefill.is_empty()
                    {
                        voice.inner.brain.prefill(&prefill);
                    }
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(%error, "cascade interim transcription failed"),
            }
        });
        self.lock().interim_task = Some(task);
    }

    async fn final_text(&self, audio: &[f32]) -> Result<String, String> {
        let arr = audio.to_vec();
        let key = sample_key(&arr);
        {
            let st = self.lock();
            if st.interim_text.is_some() && st.interim_text_key.as_ref() == Some(&key) {
                let text = st.interim_text.clone().unwrap_or_default();
                drop(st);
                self.reset_interim();
                return Ok(text);
            }
        }
        let task = {
            let st = self.lock();
            st.interim_task.clone().filter(|task| !task.is_done())
        };
        if let Some(task) = task {
            let same_audio = self.lock().interim_audio_key.as_ref() == Some(&key);
            if same_audio {
                task.wait().await;
                let st = self.lock();
                if st.interim_text.is_some() && st.interim_text_key.as_ref() == Some(&key) {
                    let text = st.interim_text.clone().unwrap_or_default();
                    drop(st);
                    self.reset_interim();
                    return Ok(text);
                }
            } else {
                task.abort();
                task.wait().await;
            }
        }
        self.reset_interim();
        self.transcribe_audio(&arr).await
    }

    fn reset_interim(&self) {
        let mut st = self.lock();
        st.interim_task = None;
        st.interim_audio_key = None;
        st.interim_text_key = None;
        st.interim_text = None;
    }

    async fn handle_turn_end(&self, audio: Vec<f32>, speech_onset: Option<f64>) {
        let t_turn_end = self.now();
        let audio_s = audio.len() as f64 / f64::from(INPUT_RATE);
        self.inner.host.set_listening(false);
        self.lock().stats.inc("turn");
        let text = match self.final_text(&audio).await {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(%error, "cascade STT failed");
                String::new()
            }
        };
        let t_stt_done = self.now();
        if self.is_ending() || text.is_empty() {
            return;
        }
        let speech_start = speech_onset.unwrap_or(t_turn_end - audio_s);
        let action = {
            let st = self.lock();
            st.echo.check(&text, speech_start, self.now())
        };
        let mut text = text;
        match action {
            Some(EchoAction::Drop { matched, delay }) => {
                self.record_echo_dropped(&text, &matched, delay).await;
                self.lock().stats.inc("echo.dropped");
                self.reset_interim();
                self.resume_client();
                return;
            }
            Some(EchoAction::Strip { text: rest, matched, delay }) => {
                self.record_echo_dropped(&text, &matched, delay).await;
                self.lock().stats.inc("echo.stripped");
                text = rest;
            }
            None => {}
        }
        if self.bot_speaking() {
            let merge_none = self.lock().merge_text.is_none();
            if merge_none && is_backchannel_text(&text) {
                let asking = {
                    let now = self.now();
                    let st = self.lock();
                    st.echo.last_clause_asks_question(now)
                };
                if !asking {
                    self.lock().stats.inc("backchannel.turn");
                    self.reset_interim();
                    self.resume_client();
                    return;
                }
            }
        }
        let joined = {
            let mut st = self.lock();
            if let Some(merge_text) = st.merge_text.take() {
                st.stats.inc("turn.merged_fragment");
                format!("{merge_text} {text}").trim().to_owned()
            } else {
                text
            }
        };
        if self.bot_speaking() {
            self.stop_bot().await;
        }
        let timing = Arc::new(Mutex::new(Timing {
            t_turn_end: Some(t_turn_end),
            t_stt_done: Some(t_stt_done),
            caption: joined.clone(),
            ..Timing::default()
        }));
        let turn = Arc::new(Turn {
            text: joined.clone(),
            t_ended: t_turn_end,
            timing: Some(timing.clone()),
            committed_event: Signal::new(),
            state: Mutex::new(TurnState::default()),
        });
        self.lock().last_turn = Some(turn.clone());
        self.schedule_commit(turn.clone());
        self.start_output("reply", Some(joined), Some(timing), Some(turn));
    }

    // -- brain output / TTS --------------------------------------------------

    fn start_output(
        &self,
        kind: &'static str,
        user_text: Option<String>,
        timing: Option<Arc<Mutex<Timing>>>,
        turn: Option<Arc<Turn>>,
    ) {
        if self.is_ending() {
            return;
        }
        let mut st = self.lock();
        st.playback_tokens.clear();
        st.next_output_id += 1;
        let id = st.next_output_id;
        let cancel = CancellationToken::new();
        if let Some(turn) = &turn {
            lock_mutex(&turn.state).output_id = Some(id);
        }
        let voice = self.clone();
        let task_cancel = cancel.clone();
        let task = self.spawn_wait(async move {
            voice.run_output(id, kind, user_text, timing, turn, task_cancel).await;
        });
        st.output = Some(OutputTask { id, cancel, task });
        drop(st);
        self.inner.playback_event.set();
    }

    async fn run_output(
        &self,
        id: u64,
        kind: &'static str,
        user_text: Option<String>,
        timing: Option<Arc<Mutex<Timing>>>,
        turn: Option<Arc<Turn>>,
        cancel: CancellationToken,
    ) {
        let mut agen = if kind == "reply" {
            self.inner.brain.reply(user_text.as_deref().unwrap_or(""))
        } else {
            self.inner.brain.announce()
        };
        let clause_texts = Mutex::new(Vec::<String>::new());
        let body = async {
            loop {
                let next = agen.next().await;
                match next {
                    Ok(Some(item)) => {
                        if let Some(timing) = &timing {
                            let mut lock = lock_mutex(timing);
                            if lock.t_first_token.is_none() {
                                let now = self.now();
                                let stats = self.inner.brain.brain_stats();
                                lock.t_first_token = Some(now);
                                lock.prefill_ms = stats.last_prefill_ms;
                                lock.waited_for_prefill_ms = Some(stats.last_waited_for_prefill_ms);
                                lock.prompt_n = stats.last_prompt_n;
                            }
                        }
                        match item {
                            ReplyItem::Clause(Clause { text }) => {
                                lock_mutex(&clause_texts).push(text.clone());
                                self.play_clause(&text, timing.as_ref(), turn.as_ref()).await;
                            }
                            ReplyItem::Delegated(item) => {
                                self.handle_delegated(item, timing.as_ref(), turn.as_ref()).await;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(error) => return Err(error),
                }
            }
            self.wait_playback().await;
            let full = {
                let texts = lock_mutex(&clause_texts);
                texts.join(" ").trim().to_owned()
            };
            if !full.is_empty() {
                self.lock().replies.push(full.clone());
                self.record_voice("assistant", &full).await;
                if let Some(timing) = &timing {
                    lock_mutex(timing).reply = full.clone();
                }
            }
            self.inner.brain.spoken(&full, false);
            if let Some(recorder) = self.recorder() {
                if !full.is_empty() {
                    recorder.event("model.transcript", fields([("phase", json!("done")), ("text", json!(full))])).await;
                }
            }
            self.finish_timing(turn.as_ref(), timing.as_ref()).await;
            Ok(())
        };
        let result: Option<Result<(), String>> = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = body => Some(result),
        };
        drop(agen);
        match result {
            None => {
                let merged = turn.as_ref().is_some_and(|turn| lock_mutex(&turn.state).merged);
                if !merged {
                    let played = {
                        let mut st = self.lock();
                        std::mem::take(&mut st.interrupt_played)
                    };
                    self.inner.brain.spoken(&played, true);
                    if let Some(recorder) = self.recorder() {
                        if !played.is_empty() {
                            recorder
                                .event(
                                    "model.transcript",
                                    fields([
                                        ("phase", json!("done")),
                                        ("text", json!(played)),
                                        ("interrupted", json!(true)),
                                    ]),
                                )
                                .await;
                        }
                    }
                    self.finish_timing(turn.as_ref(), timing.as_ref()).await;
                }
            }
            Some(Ok(())) => {}
            Some(Err(error)) => {
                tracing::warn!(%error, "cascade brain output failed");
                self.finish_timing(turn.as_ref(), timing.as_ref()).await;
            }
        }
        let mut st = self.lock();
        if st.output.as_ref().is_some_and(|output| output.id == id) {
            st.output = None;
        }
        drop(st);
        self.inner.host.set_speaking(false);
    }

    async fn handle_delegated(&self, item: Delegated, timing: Option<&Arc<Mutex<Timing>>>, turn: Option<&Arc<Turn>>) {
        let verbatim = if turn.is_some() { item.verbatim.trim().to_owned() } else { String::new() };
        if verbatim.is_empty() {
            self.inner.brain.add_result(&item.id, FAILED_DELEGATION_TEXT);
            return;
        }
        {
            let mut st = self.lock();
            st.stats.inc("delegate");
            st.pending_delegations.insert(item.id.clone());
            st.answers.entry(item.id.clone()).or_default();
        }
        if let Some(turn) = turn {
            lock_mutex(&turn.state).delegation_ids.push(item.id.clone());
        }
        self.note_activity();
        if item.ack {
            self.play_ack(timing).await;
        }
        let Some(turn) = turn else {
            self.handoff(&item, &verbatim).await;
            return;
        };
        let committed = lock_mutex(&turn.state).committed;
        if committed {
            self.handoff(&item, &verbatim).await;
            return;
        }
        let voice = self.clone();
        let item = item.clone();
        let turn_clone = turn.clone();
        let verbatim = verbatim.clone();
        let task = self.spawn_wait(async move {
            turn_clone.committed_event.wait().await;
            if !voice.is_ending() {
                voice.handoff(&item, &verbatim).await;
            }
        });
        lock_mutex(&turn.state).handoff_tasks.push(task);
    }

    async fn handoff(&self, item: &Delegated, verbatim: &str) {
        if self.is_ending() {
            return;
        }
        if let Some(recorder) = self.recorder() {
            recorder
                .event(
                    "delegation.request",
                    fields([("id", json!(item.id)), ("user_text", json!(verbatim)), ("hint", json!(item.text))]),
                )
                .await;
        }
        self.record_voice("delegation", &item.text).await;
        if let Err(error) = self.inner.host.dispatch(&item.id, verbatim, &item.text).await {
            tracing::debug!(%error, "cascade delegation dispatch failed");
        }
    }

    async fn record_voice(&self, kind: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Err(error) = self.inner.host.record(kind, text).await {
            tracing::debug!(%error, "cascade record_voice failed");
        }
    }

    async fn record_echo_dropped(&self, text: &str, matched: &str, delay: f64) {
        tracing::info!(
            "cascade echo dropped call={} matched={:?} delay={:.3}s text={:?}",
            self.call_id_text(),
            matched,
            delay,
            text
        );
        if let Some(recorder) = self.recorder() {
            recorder
                .event(
                    "echo.dropped",
                    fields([
                        ("text", json!(text)),
                        ("matched_text", json!(matched)),
                        ("delay", json!(py_round(delay, 4))),
                    ]),
                )
                .await;
        }
    }

    async fn play_ack(&self, timing: Option<&Arc<Mutex<Timing>>>) {
        let mut clip = Vec::new();
        let mut phrase: Option<String> = None;
        let cached = { self.lock().ack_clips.clone() };
        if !cached.is_empty() {
            let index = {
                let mut st = self.lock();
                let index = st.ack_index % cached.len();
                st.ack_index += 1;
                index
            };
            phrase = Some(cached[index].0.clone());
            clip = cached[index].1.clone();
        }
        if clip.is_empty() {
            let phrase_index = { self.lock().ack_index % ACK_PHRASES.len() };
            let text = ACK_PHRASES[phrase_index];
            match self.synthesize(text).await {
                Ok(synthesized) => {
                    clip = synthesized;
                    phrase = Some(text.to_owned());
                    self.lock().ack_index += 1;
                }
                Err(error) => {
                    tracing::warn!(%error, "cascade ack synthesis failed");
                    return;
                }
            }
        }
        if clip.is_empty() {
            return;
        }
        let token = Arc::new(PlaybackToken {
            text: None,
            echo_text: phrase,
            total: clip.len() / 2,
            sent: AtomicUsize::new(0),
            echo_started: AtomicBool::new(false),
        });
        let mut st = self.lock();
        st.playback_tokens.push(token.clone());
        drop(st);
        self.update_playback_event();
        self.deliver_audio(&clip, Some(&token), timing);
    }

    async fn play_clause(&self, text: &str, timing: Option<&Arc<Mutex<Timing>>>, turn: Option<&Arc<Turn>>) {
        let pcm = match self.synthesize(text).await {
            Ok(pcm) => pcm,
            Err(error) => {
                tracing::warn!(%error, "cascade TTS failed");
                return;
            }
        };
        if let Some(turn) = turn {
            let first = {
                let mut state = lock_mutex(&turn.state);
                let first = !state.audio_started;
                state.audio_started = true;
                first
            };
            if first {
                self.commit_turn(turn.clone(), false).await;
            }
        }
        let token = Arc::new(PlaybackToken {
            text: Some(text.to_owned()),
            echo_text: Some(text.to_owned()),
            total: pcm.len() / 2,
            sent: AtomicUsize::new(0),
            echo_started: AtomicBool::new(false),
        });
        self.lock().playback_tokens.push(token.clone());
        self.update_playback_event();
        self.deliver_audio(&pcm, Some(&token), timing);
    }

    async fn finish_timing(&self, turn: Option<&Arc<Turn>>, timing: Option<&Arc<Mutex<Timing>>>) {
        if let Some(turn) = turn {
            let mut state = lock_mutex(&turn.state);
            if !state.committed && !state.merged {
                state.timing_ready = true;
                return;
            }
        }
        self.finalize_timing(timing).await;
    }

    async fn finalize_timing(&self, timing: Option<&Arc<Mutex<Timing>>>) {
        let Some(timing) = timing else {
            return;
        };
        let snapshot = {
            let mut lock = lock_mutex(timing);
            if lock.finalized {
                return;
            }
            lock.finalized = true;
            lock.clone()
        };
        let stats = self.inner.brain.brain_stats();
        let prefill_ms = snapshot.prefill_ms.or(stats.last_prefill_ms);
        let waited_for_prefill_ms = snapshot.waited_for_prefill_ms.or(Some(stats.last_waited_for_prefill_ms));
        let prompt_n = snapshot.prompt_n.or(stats.last_prompt_n);
        let now = self.now();
        let t0 = snapshot.t_turn_end;
        let t1 = snapshot.t_stt_done;
        let t2 = snapshot.t_first_token;
        let t3 = snapshot.t_first_audio_sent;
        let span_ms = |start: Option<f64>, end: Option<f64>| match (start, end) {
            (Some(start), Some(end)) => Some(py_round((end - start) * 1000.0, 1)),
            _ => None,
        };
        let span_s = |start: Option<f64>, end: Option<f64>| match (start, end) {
            (Some(start), Some(end)) => Some(py_round(end - start, 4)),
            _ => None,
        };
        let endpoint_ms = span_ms(t1, t2);
        let stt_ms = span_ms(t0, t1);
        let first_clause_ms = span_ms(t0, t2);
        let tts_first_ms = span_ms(t2, t3);
        let base = t0.unwrap_or(now);
        let total_ms = py_round((now - base) * 1000.0, 1);
        let record = fields([
            ("t_turn_end", json!(t0)),
            ("t_stt_done", json!(t1)),
            ("t_first_token", json!(t2)),
            ("t_first_audio_sent", json!(t3)),
            ("stt_s", json!(span_s(t0, t1))),
            ("first_token_s", json!(span_s(t0, t2))),
            ("first_audio_s", json!(span_s(t0, t3))),
            ("endpoint_ms", json!(endpoint_ms)),
            ("stt_ms", json!(stt_ms)),
            ("first_clause_ms", json!(first_clause_ms)),
            ("tts_first_ms", json!(tts_first_ms)),
            ("total_ms", json!(total_ms)),
            ("prefill_ms", json!(prefill_ms)),
            ("waited_for_prefill_ms", json!(waited_for_prefill_ms)),
            ("prompt_n", json!(prompt_n)),
            ("caption", json!(snapshot.caption)),
            ("reply", json!(snapshot.reply)),
        ]);
        if let Some(recorder) = self.recorder() {
            recorder.event("turn.timing", record.clone()).await;
        }
        self.lock().turn_timings.push(Value::Object(record));
        tracing::info!(
            "cascade turn timing call={} endpoint_ms={} stt_ms={} first_clause_ms={} tts_first_ms={} total_ms={}",
            self.call_id_text(),
            fmt_opt(endpoint_ms),
            fmt_opt(stt_ms),
            fmt_opt(first_clause_ms),
            fmt_opt(tts_first_ms),
            fmt_opt(Some(total_ms))
        );
    }

    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        let _guard = self.inner.speech_lock.lock().await;
        if self.is_ending() {
            return Ok(Vec::new());
        }
        let bytes = self.inner.speech.synthesize(text).await?;
        let Some(index) = find_bytes(&bytes, b"data") else {
            return Ok(bytes);
        };
        if bytes.len() < index + 8 {
            return Ok(bytes);
        }
        let rate = parse_wav_rate(&bytes);
        let payload = &bytes[index + 8..];
        if rate == OUTPUT_RATE {
            Ok(payload.to_vec())
        } else {
            let mut resampler = StreamResampler::new(rate, OUTPUT_RATE)?;
            Ok(resampler.feed(payload))
        }
    }

    // -- announcements -------------------------------------------------------

    async fn ticker_loop(&self) {
        while !self.is_ending() {
            tokio::time::sleep(Duration::from_secs_f64(TICKER_S)).await;
            if self.is_ending() {
                continue;
            }
            let ready = self.lock().detector_ready;
            if !ready {
                continue;
            }
            if self.bot_speaking() {
                continue;
            }
            let prob = { self.inner.detector.lock().await.speech_prob() };
            let bot_speaking = self.bot_speaking();
            if self.inner.brain.should_announce(prob, bot_speaking) {
                self.start_output("announce", None, None, None);
            }
        }
    }

    // -- Manager voice hooks -------------------------------------------------

    pub fn speak(&self, text: &str, delegation_id: Option<&str>) {
        if self.is_ending() {
            return;
        }
        let cleaned = redact(text).trim().to_owned();
        if cleaned.is_empty() {
            return;
        }
        if let Some(recorder) = self.recorder() {
            let id = delegation_id.map_or(Value::Null, |id| json!(id));
            let text_value = cleaned.clone();
            self.spawn_pending(async move {
                recorder.event("manager.say", fields([("delegation_id", id), ("text", json!(text_value))])).await;
            });
        }
        let Some(delegation_id) = delegation_id else {
            return;
        };
        let mut st = self.lock();
        if !st.pending_delegations.contains(delegation_id) {
            return;
        }
        st.answers.entry(delegation_id.to_owned()).or_default().push(cleaned);
    }

    pub fn progress(&self, _text: &str, _delegation_id: &str) -> bool {
        false
    }

    pub fn note(&self, text: &str, delegation_id: Option<&str>) {
        if text.trim().is_empty() {
            return;
        }
        if let Some(recorder) = self.recorder() {
            let id = delegation_id.map_or(Value::Null, |id| json!(id));
            let text_value = text.to_owned();
            self.spawn_pending(async move {
                recorder.event("manager.note", fields([("delegation_id", id), ("text", json!(text_value))])).await;
            });
        }
    }

    pub fn turn_done(&self, delegation_id: Option<&str>, spoke: bool, error: Option<&str>) {
        let Some(delegation_id) = delegation_id else {
            return;
        };
        let id = delegation_id.to_owned();
        let (was_pending, parts) = {
            let mut st = self.lock();
            let was_pending = st.pending_delegations.remove(&id);
            let parts = st.answers.remove(&id).unwrap_or_default();
            (was_pending, parts)
        };
        let mut text = parts.join(" ").trim().to_owned();
        let has_error = error.is_some_and(|value| !value.is_empty());
        if has_error && text.is_empty() {
            text = redact(error.unwrap_or(""));
        }
        let text: String = redact(&text).chars().take(MAX_RESULT_CHARS).collect();
        if let Some(recorder) = self.recorder() {
            let error_owned = error.map(str::to_owned);
            let id_for_record = id.clone();
            self.spawn_pending(async move {
                recorder.delegation_result(Some(&id_for_record), spoke, error_owned.as_deref()).await;
            });
        }
        if self.is_ending() || !was_pending {
            return;
        }
        let final_text = if text.is_empty() {
            if has_error {
                "The Manager could not finish this request.".to_owned()
            } else {
                "The Manager had nothing to add to this request.".to_owned()
            }
        } else {
            text
        };
        let text_for_host = final_text.clone();
        let voice = self.clone();
        self.spawn_pending(async move {
            if let Err(error) = voice.inner.host.record("result", &text_for_host).await {
                tracing::debug!(%error, "cascade record_voice failed");
            }
        });
        self.inner.brain.add_result(&id, &final_text);
    }

    pub fn add_result(&self, delegation_id: &str, text: &str) {
        self.inner.brain.add_result(delegation_id, text);
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fields<const N: usize>(values: [(&str, Value); N]) -> Map<String, Value> {
    values.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn sample_key(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn parse_wav_rate(header: &[u8]) -> u32 {
    if header.len() < 28 {
        return OUTPUT_RATE;
    }
    let rate = u32::from_le_bytes([header[24], header[25], header[26], header[27]]);
    if rate == 0 { OUTPUT_RATE } else { rate }
}

fn pcm16_wav(audio: &[f32], rate: u32) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(audio.len() * 2);
    for &sample in audio {
        let clipped = sample.clamp(-1.0, 1.0);
        let value = (clipped * 32767.0) as i16;
        pcm.extend_from_slice(&value.to_le_bytes());
    }
    let size = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(size)).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&pcm);
    out
}

fn py_round(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round_ties_even() / factor
}

fn round_1(value: f64) -> f64 {
    py_round(value, 1)
}

fn fmt_opt(value: impl Into<Option<f64>>) -> String {
    match value.into() {
        Some(value) => value.to_string(),
        None => "None".to_owned(),
    }
}

#[cfg(test)]
#[path = "cascade_tests.rs"]
mod tests;
