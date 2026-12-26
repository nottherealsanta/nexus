//! Full-duplex voice over an outbound WebSocket to an independent duplex service.
//!
//! Core owns the call: the client sends PCM16 mono 24 kHz on `/api/manager/live/audio` and receives PCM16 mono 24 kHz
//! back. This adapter opens an outbound WebSocket to `manager.duplex_url` (default
//! `ws://127.0.0.1:8765/voice`). The service sends one text `{"ready": true}`, then text `{"clear": true}` on a
//! yield or raw PCM16 mono 24 kHz binary audio. Core sends raw PCM16 mono 16 kHz binary in fixed 80 ms chunks
//! (1280 samples, 2560 bytes). There are no credentials in the URL, status or logs, and no retry or fallback: a failed
//! start, timeout, EOF or write error ends the voice and leaves the Manager call (and its typed path) open.

use super::protocol::LiveError;
use crate::live::voice::redact;
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::{connect_async, tungstenite::Message};

pub use super::protocol::LiveError as DuplexLiveError;

pub const DUPLEX_URL_DEFAULT: &str = "ws://127.0.0.1:8765/voice";
pub const INPUT_RATE: u32 = 16_000;
pub const INPUT_FRAME_SAMPLES: usize = 1_280;
pub const INPUT_FRAME_MS: u64 = 80;
pub const INPUT_FRAME_BYTES: usize = INPUT_FRAME_SAMPLES * 2;
pub const OUTPUT_RATE: u32 = 24_000;
pub const READY_TIMEOUT: Duration = Duration::from_secs(45);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub const STOP_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_MESSAGE_BYTES: usize = 1_048_576;
pub const MAX_OUT_QUEUE: usize = 375;
pub const MAX_INPUT_BYTES: usize = INPUT_RATE as usize * 2 * 2;
pub const CHAR_MS: f64 = INPUT_FRAME_MS as f64 / 1000.0;
pub const FRAME_RING_FRAMES: usize = 750;
pub const MAX_SPEECH_SPANS: usize = 256;
pub const SPEECH_GAP_SAMPLES: usize = 24_000;
pub const SPEECH_PADDING_SAMPLES: usize = 4_800;
pub const MAX_DELEGATE_SAMPLES: usize = 30 * INPUT_RATE as usize;
pub const MAX_PENDING_DELEGATIONS: usize = 4;
pub const MAX_SEEN_DELEGATIONS: usize = 256;
pub const MAX_RESULT_CHARS: usize = 2_000;
pub const NO_CATCH_TEXT: &str = "I did not catch that request. Ask the user to repeat it.";
pub const TOO_MANY_TEXT: &str = "Too many requests are waiting. Ask the user to try again in a moment.";
pub const VAD_NOISE_FACTOR: f64 = 3.0;
pub const VAD_MIN_RMS: f64 = 120.0;
pub const VAD_NOISE_CAP: f64 = 500.0;
pub const VAD_NOISE_UPDATE: f64 = 0.05;
pub const VAD_HANGOVER_MS: f64 = 400.0;
pub const VAD_MIN_SPAN_MS: f64 = 200.0;
const FRAME_RING_SECONDS: f64 = 60.0;
const SPEECH_GAP_S: f64 = 1.5;
const SPEECH_PADDING_S: f64 = 0.3;
const MAX_DELEGATE_AUDIO_S: f64 = 30.0;

/// The manager-facing seam. Its implementation can refer to manager types, while this crate cannot.
#[async_trait]
pub trait DuplexHost: Send + Sync {
    fn call_active(&self) -> bool;
    fn is_current(&self) -> bool;
    fn note_activity(&self);
    fn set_error(&self, code: &str, message: &str, fix: &str);
    fn live_ended(&self);
    async fn transcribe(&self, wav: Vec<u8>) -> Result<String, String>;
    /// Hand a delegated utterance to the Manager (as Python's `svc.live_utterance`). False when the call ended.
    async fn live_utterance(&self, transcript: &str, delegation_id: &str) -> bool;
}

#[async_trait]
pub trait DuplexClient: Send + Sync {
    async fn receive(&self) -> Result<Option<DuplexMessage>, String>;
    async fn send(&self, message: DuplexMessage) -> Result<(), String>;
    async fn close(&self, code: u16) -> Result<(), String>;
}

#[async_trait]
pub trait DuplexSocket: Send + Sync {
    async fn recv(&self) -> Result<Option<DuplexMessage>, String>;
    async fn send(&self, message: DuplexMessage) -> Result<(), String>;
    async fn close(&self) -> Result<(), String>;
}

#[async_trait]
pub trait DuplexConnector: Send + Sync {
    async fn connect(&self, url: &str) -> Result<Arc<dyn DuplexSocket>, LiveError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DuplexMessage {
    Text(String),
    Binary(Vec<u8>),
}

/// Options for [`DuplexVoice::open_with_options`].
#[derive(Default)]
pub struct DuplexOptions {
    pub input_interval_s: Option<f64>,
    pub connector: Option<Arc<dyn DuplexConnector>>,
}

struct DefaultConnector;
#[async_trait]
impl DuplexConnector for DefaultConnector {
    async fn connect(&self, url: &str) -> Result<Arc<dyn DuplexSocket>, LiveError> {
        connect_duplex(url).await
    }
}

type WsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
struct TungsteniteSocket {
    sink: AsyncMutex<futures::stream::SplitSink<WsStream, Message>>,
    stream: AsyncMutex<futures::stream::SplitStream<WsStream>>,
}

/// A ws/wss URL with a host and port, no userinfo credentials and no fragment.
pub fn valid_duplex_url(value: &str) -> bool {
    if value.is_empty() || value.chars().count() > 2_048 || value.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if scheme != "ws" && scheme != "wss" {
        return false;
    }
    if rest.contains('#') {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port_text) = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return false;
        };
        let host = &authority[1..end];
        if host.is_empty() || !host.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return false;
        }
        let suffix = &authority[end + 1..];
        if suffix.is_empty() {
            (host, None)
        } else {
            let Some(port) = suffix.strip_prefix(':') else {
                return false;
            };
            (host, Some(port))
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host, Some(port)),
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => (host, Some(port)),
            _ => (authority, None),
        }
    };
    if host.is_empty() {
        return false;
    }
    let host_ok =
        host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) || authority.starts_with('[');
    if !host_ok {
        return false;
    }
    match port_text {
        Some(port) => port.parse::<u16>().is_ok_and(|port| port >= 1),
        None => true,
    }
}
fn require_url(url: &str) -> Result<(), LiveError> {
    if valid_duplex_url(url) {
        Ok(())
    } else {
        Err(LiveError::new("duplex_config", "The duplex service URL must be a ws:// or wss:// URL without credentials"))
    }
}

/// Open the single outbound WebSocket connection. No shell, subprocess or retry.
pub async fn connect_duplex(url: &str) -> Result<Arc<dyn DuplexSocket>, LiveError> {
    require_url(url)?;
    let (ws, _) = timeout(READY_TIMEOUT, connect_async(url))
        .await
        .map_err(|_| LiveError::new("duplex_timeout", "Timed out connecting to the duplex voice"))?
        .map_err(|_| LiveError::new("duplex_start", "Could not connect to the duplex voice"))?;
    let (sink, stream) = ws.split();
    Ok(Arc::new(TungsteniteSocket { sink: AsyncMutex::new(sink), stream: AsyncMutex::new(stream) }))
}

#[async_trait]
impl DuplexSocket for TungsteniteSocket {
    async fn recv(&self) -> Result<Option<DuplexMessage>, String> {
        let mut ws = self.stream.lock().await;
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(s))) => return Ok(Some(DuplexMessage::Text(s.to_string()))),
                Some(Ok(Message::Binary(b))) => return Ok(Some(DuplexMessage::Binary(b.to_vec()))),
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.to_string()),
            }
        }
    }
    async fn send(&self, message: DuplexMessage) -> Result<(), String> {
        let frame = match message {
            DuplexMessage::Text(s) => Message::Text(s.into()),
            DuplexMessage::Binary(b) => Message::Binary(b.into()),
        };
        self.sink.lock().await.send(frame).await.map_err(|e| e.to_string())
    }
    async fn close(&self) -> Result<(), String> {
        self.sink.lock().await.close().await.map_err(|e| e.to_string())
    }
}

/// Stateful streaming linear PCM16 resampler. Partial samples and interpolation phase survive feeds.
#[derive(Clone, Debug)]
pub struct StreamResampler {
    step: f64,
    next_pos: f64,
    count: usize,
    prev: Option<i16>,
    tail: Option<u8>,
}
impl StreamResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Result<Self, &'static str> {
        if in_rate == 0 || out_rate == 0 {
            return Err("sample rates must be positive");
        }
        Ok(Self { step: f64::from(in_rate) / f64::from(out_rate), next_pos: 0.0, count: 0, prev: None, tail: None })
    }
    pub fn feed(&mut self, pcm: &[u8]) -> Vec<u8> {
        if pcm.is_empty() {
            return Vec::new();
        }
        let mut data = Vec::with_capacity(pcm.len() + usize::from(self.tail.is_some()));
        if let Some(b) = self.tail.take() {
            data.push(b);
        }
        data.extend_from_slice(pcm);
        if data.len() % 2 != 0 {
            self.tail = data.pop();
        }
        let values: Vec<i16> = data.as_chunks::<2>().0.iter().map(|p| i16::from_le_bytes([p[0], p[1]])).collect();
        if values.is_empty() {
            return Vec::new();
        }
        let n = values.len();
        let data_start = if self.prev.is_some() { self.count.saturating_sub(1) } else { self.count };
        let mut samples = Vec::with_capacity(n + 1);
        if let Some(prev) = self.prev {
            samples.push(prev);
        }
        samples.extend_from_slice(&values);
        let last_index = self.count + n - 1;
        let mut pos = self.next_pos;
        let mut output = Vec::new();
        while pos < last_index as f64 {
            let index = pos as usize;
            let Some(&a) = index.checked_sub(data_start).and_then(|i| samples.get(i)) else {
                break;
            };
            let Some(&b) = index.checked_add(1).and_then(|i| i.checked_sub(data_start)).and_then(|i| samples.get(i))
            else {
                break;
            };
            let frac = pos - index as f64;
            let x = if frac == 0.0 { f64::from(a) } else { f64::from(a) * (1.0 - frac) + f64::from(b) * frac };
            output.extend_from_slice(&(x.round_ties_even().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
            pos += self.step;
        }
        self.next_pos = pos;
        self.count += n;
        self.prev = values.last().copied();
        output
    }
}
impl Default for StreamResampler {
    fn default() -> Self {
        Self::new(OUTPUT_RATE, INPUT_RATE).unwrap_or(Self {
            step: 1.5,
            next_pos: 0.0,
            count: 0,
            prev: None,
            tail: None,
        })
    }
}

/// RMS amplitude of little-endian PCM16 audio, ignoring an odd final byte.
pub fn frame_rms(frame: &[u8]) -> f64 {
    let samples = frame.chunks_exact(2);
    let count = samples.len();
    if count == 0 {
        return 0.0;
    }
    let sum: f64 = samples
        .map(|p| {
            let n = f64::from(i16::from_le_bytes([p[0], p[1]]));
            n * n
        })
        .sum();
    (sum / count as f64).sqrt()
}

/// Energy VAD over fixed-size PCM16 frames: adaptive noise floor, hangover and minimum span.
/// Returns inclusive-start/exclusive-end frame spans offset by `start_frame`.
pub fn detect_speech_spans(
    frames: &[Vec<u8>],
    start_frame: usize,
    frame_ms: f64,
    noise_factor: f64,
    min_rms: f64,
    hangover_ms: f64,
    min_span_ms: f64,
) -> Vec<(usize, usize)> {
    if frames.is_empty() || frame_ms <= 0.0 {
        return Vec::new();
    }
    let energies: Vec<f64> = frames.iter().map(|f| frame_rms(f)).collect();
    let mut noise = energies[0].min(VAD_NOISE_CAP);
    let mut active = Vec::new();
    for (i, energy) in energies.iter().copied().enumerate() {
        if energy > min_rms.max(noise * noise_factor) {
            active.push(i);
        } else {
            noise = (noise + (energy.min(VAD_NOISE_CAP * 1.5) - noise) * VAD_NOISE_UPDATE).max(0.0);
        }
    }
    if active.is_empty() {
        return Vec::new();
    }
    let hang = (hangover_ms / frame_ms).round_ties_even().max(0.0) as usize;
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in active {
        if let Some(group) = groups.last_mut().filter(|g| i.saturating_sub(*g.last().unwrap_or(&i)) <= hang + 1) {
            group.push(i);
        } else {
            groups.push(vec![i]);
        }
    }
    groups
        .into_iter()
        .filter_map(|g| {
            let first = *g.first()?;
            let last = *g.last()?;
            if (last - first + 1) as f64 * frame_ms < min_span_ms {
                return None;
            }
            Some((start_frame + first, start_frame + frames.len().min(last + 1 + hang)))
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct DuplexStats {
    counts: BTreeMap<String, u64>,
}
impl DuplexStats {
    fn inc(&mut self, k: &str) {
        *self.counts.entry(k.to_owned()).or_default() += 1;
    }
    pub fn counts(&self) -> &BTreeMap<String, u64> {
        &self.counts
    }
    pub fn get(&self, key: &str) -> u64 {
        self.counts.get(key).copied().unwrap_or(0)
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

enum OutItem {
    Audio(Vec<u8>),
    Clear,
}
struct Connection {
    client: Arc<dyn DuplexClient>,
    out: Mutex<VecDeque<OutItem>>,
    notify: Notify,
    sender: Mutex<Option<JoinHandle<()>>>,
}

struct State {
    ws: Option<Arc<dyn DuplexSocket>>,
    ending: bool,
    cleanup_ran: bool,
    lost_code: Option<String>,
    reader_task: Option<JoinHandle<()>>,
    input_task: Option<JoinHandle<()>>,
    delegate_tasks: Vec<JoinHandle<()>>,
    frames: VecDeque<(usize, Vec<u8>)>,
    next_frame: usize,
    spans: VecDeque<(usize, usize)>,
    last_delegate_frame: isize,
    seen: VecDeque<String>,
    seen_set: HashSet<String>,
    pending: HashSet<String>,
    answers: BTreeMap<String, Vec<String>>,
    result_state: BTreeMap<String, String>,
    pcm: Vec<u8>,
    muted: bool,
    accept_input: bool,
    noise: Option<f64>,
    farewell_pending: bool,
    client: Option<Arc<Connection>>,
    stats: DuplexStats,
}

struct Inner {
    host: Arc<dyn DuplexHost>,
    url: String,
    connector: Arc<dyn DuplexConnector>,
    input_interval_s: f64,
    state: Mutex<State>,
    resampler: Mutex<StreamResampler>,
    send_lock: AsyncMutex<()>,
    closing: Event,
    farewell: Event,
    cleanup_done: Event,
    frame_ready: Event,
}

#[derive(Clone)]
pub struct DuplexVoice {
    inner: Arc<Inner>,
}

impl DuplexVoice {
    pub async fn open(host: Arc<dyn DuplexHost>, url: impl Into<String>) -> Result<Arc<Self>, LiveError> {
        Self::open_with_options(host, url, DuplexOptions::default()).await
    }

    pub async fn open_with_options(
        host: Arc<dyn DuplexHost>,
        url: impl Into<String>,
        options: DuplexOptions,
    ) -> Result<Arc<Self>, LiveError> {
        let voice = Self::prepare(host, url, options)?;
        voice.open_prepared().await?;
        Ok(voice)
    }

    /// Validate the URL and build the voice without connecting, so a call can close it while it is still starting.
    pub fn prepare(
        host: Arc<dyn DuplexHost>,
        url: impl Into<String>,
        options: DuplexOptions,
    ) -> Result<Arc<Self>, LiveError> {
        let url = url.into();
        require_url(&url)?;
        let connector = options.connector.unwrap_or_else(|| Arc::new(DefaultConnector));
        let resampler =
            StreamResampler::new(OUTPUT_RATE, INPUT_RATE).map_err(|e| LiveError::new("duplex_config", e))?;
        let inner = Arc::new(Inner {
            host,
            url,
            connector,
            input_interval_s: options.input_interval_s.unwrap_or(CHAR_MS),
            state: Mutex::new(State {
                ws: None,
                ending: false,
                cleanup_ran: false,
                lost_code: None,
                reader_task: None,
                input_task: None,
                delegate_tasks: Vec::new(),
                frames: VecDeque::new(),
                next_frame: 0,
                spans: VecDeque::new(),
                last_delegate_frame: -1,
                seen: VecDeque::new(),
                seen_set: HashSet::new(),
                pending: HashSet::new(),
                answers: BTreeMap::new(),
                result_state: BTreeMap::new(),
                pcm: Vec::new(),
                muted: false,
                accept_input: true,
                noise: None,
                farewell_pending: false,
                client: None,
                stats: DuplexStats::default(),
            }),
            resampler: Mutex::new(resampler),
            send_lock: AsyncMutex::new(()),
            closing: Event::new(false),
            farewell: Event::new(false),
            cleanup_done: Event::new(false),
            frame_ready: Event::new(false),
        });
        Ok(Arc::new(Self { inner }))
    }

    /// Connect to the duplex service and wait for its readiness event, then start the reader and input loops.
    pub async fn open_prepared(&self) -> Result<(), LiveError> {
        require_url(&self.inner.url)?;
        self.lock().stats.inc("open");
        let deadline = Instant::now() + READY_TIMEOUT;
        let remaining =
            || -> Duration { deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)) };
        let connector = self.inner.connector.clone();
        let socket = match timeout(remaining(), connector.connect(&self.inner.url)).await {
            Err(_) => {
                self.cleanup(false).await;
                return Err(LiveError::new("duplex_timeout", "Timed out connecting to the duplex voice"));
            }
            Ok(Err(error)) => {
                self.cleanup(false).await;
                return Err(error);
            }
            Ok(Ok(socket)) => socket,
        };
        let ending = {
            let mut state = self.lock();
            if state.ending {
                true
            } else {
                state.ws = Some(socket.clone());
                false
            }
        };
        if ending {
            let _ = socket.close().await;
            self.cleanup(false).await;
            return Err(LiveError::new(
                "duplex_cancelled",
                "The Manager call ended while the duplex voice was starting",
            ));
        }
        let ready = {
            let closing = &self.inner.closing;
            let receive = socket.recv();
            tokio::pin!(receive);
            tokio::select! {
                _ = closing.wait() => None,
                result = timeout(remaining(), &mut receive) => Some(result),
            }
        };
        let Some(ready) = ready else {
            self.cleanup(false).await;
            return Err(LiveError::new(
                "duplex_cancelled",
                "The Manager call ended while the duplex voice was starting",
            ));
        };
        match ready {
            Err(_) => {
                self.cleanup(false).await;
                return Err(LiveError::new("duplex_timeout", "Timed out waiting for the duplex voice to become ready"));
            }
            Ok(Err(_)) | Ok(Ok(None)) => {
                let ending = self.is_ending();
                self.cleanup(false).await;
                if ending {
                    return Err(LiveError::new(
                        "duplex_cancelled",
                        "The Manager call ended while the duplex voice was starting",
                    ));
                }
                return Err(LiveError::new("duplex_closed", "The duplex voice ended before it was ready"));
            }
            Ok(Ok(Some(DuplexMessage::Binary(_)))) => {
                self.cleanup(false).await;
                return Err(LiveError::new("duplex_protocol", "The duplex voice did not send a readiness event"));
            }
            Ok(Ok(Some(DuplexMessage::Text(text)))) => match parse_text(&text) {
                Err(error) => {
                    self.cleanup(false).await;
                    return Err(error);
                }
                Ok(event) => {
                    if event.get("ready").and_then(Value::as_bool) != Some(true) {
                        self.cleanup(false).await;
                        return Err(LiveError::new(
                            "duplex_protocol",
                            "The duplex voice did not send a readiness event",
                        ));
                    }
                }
            },
        }
        {
            if self.is_ending() {
                self.cleanup(false).await;
                return Err(LiveError::new(
                    "duplex_cancelled",
                    "The Manager call ended while the duplex voice was starting",
                ));
            }
            self.lock().stats.inc("ready");
        }
        let voice_for_reader = self.clone();
        let reader = tokio::spawn(async move { voice_for_reader.read_loop().await });
        let voice_for_input = self.clone();
        let input = tokio::spawn(async move { voice_for_input.input_loop().await });
        {
            let mut state = self.lock();
            state.reader_task = Some(reader);
            state.input_task = Some(input);
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn is_ending(&self) -> bool {
        self.lock().ending
    }
    pub fn url(&self) -> &str {
        &self.inner.url
    }
    /// Delegated requests without an answer yet.
    pub fn pending(&self) -> usize {
        self.lock().pending.len()
    }
    pub fn stats(&self) -> DuplexStats {
        self.lock().stats.clone()
    }
    pub fn info(&self) -> Value {
        let state = self.lock();
        let counts: serde_json::Map<String, Value> =
            state.stats.counts.iter().map(|(key, value)| (key.clone(), json!(value))).collect();
        json!({"style": "duplex", "client_attached": state.client.is_some(), "counts": counts})
    }
    pub fn style(&self) -> &'static str {
        "duplex"
    }

    fn wake_loops(&self) {
        self.inner.frame_ready.set();
        self.inner.farewell.set();
    }

    pub async fn close(&self, reason: &str) {
        let started = {
            let mut state = self.lock();
            if state.ending {
                false
            } else {
                state.ending = true;
                state.stats.inc(&format!("close.{reason}"));
                true
            }
        };
        if !started {
            self.inner.cleanup_done.wait().await;
            return;
        }
        self.inner.closing.set();
        self.wake_loops();
        self.cleanup(false).await;
    }

    /// Stop forwarding microphone audio to the voice model; keep the service fed with paced silence.
    pub fn stop_input(&self) {
        let mut state = self.lock();
        state.accept_input = false;
        state.farewell_pending = true;
        drop(state);
        self.inner.frame_ready.set();
    }

    pub async fn wait_farewell(&self) {
        self.inner.farewell.wait().await;
    }

    fn lost(&self, message: &str, code: &str) {
        {
            let mut state = self.lock();
            if state.ending {
                return;
            }
            state.ending = true;
            state.lost_code = Some(code.to_owned());
            state.stats.inc(&format!("lost.{code}"));
        }
        self.inner.closing.set();
        if self.inner.host.call_active() {
            self.inner.host.set_error(code, &redact(message), "Start the call again.");
        }
        self.wake_loops();
        let voice = self.clone();
        tokio::spawn(async move { voice.cleanup(true).await });
    }

    async fn close_ws(&self, ws: &Arc<dyn DuplexSocket>) {
        let _ = timeout(STOP_TIMEOUT, ws.close()).await;
    }

    async fn cleanup(&self, notify: bool) {
        {
            let mut state = self.lock();
            if state.cleanup_ran {
                return;
            }
            state.cleanup_ran = true;
            state.pending.clear();
            state.answers.clear();
            state.result_state.clear();
        }
        self.inner.closing.set();
        let (reader, input, delegates) = {
            let mut state = self.lock();
            (state.reader_task.take(), state.input_task.take(), std::mem::take(&mut state.delegate_tasks))
        };
        if let Some(task) = reader {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = input {
            task.abort();
            let _ = task.await;
        }
        for task in delegates {
            task.abort();
            let _ = task.await;
        }
        let connection = {
            let mut state = self.lock();
            state.client.take()
        };
        if let Some(connection) = connection {
            {
                let mut out = lock_mutex(&connection.out);
                out.clear();
            }
            connection.notify.notify_waiters();
            let sender = lock_mutex(&connection.sender).take();
            if let Some(sender) = sender {
                sender.abort();
                let _ = sender.await;
            }
            let _ = connection.client.close(1000).await;
        }
        let ws = {
            let mut state = self.lock();
            state.ws.take()
        };
        if let Some(ws) = ws {
            self.close_ws(&ws).await;
        }
        if notify {
            self.inner.host.live_ended();
        }
        self.inner.cleanup_done.set();
    }

    async fn read_loop(&self) {
        loop {
            if self.is_ending() {
                return;
            }
            let ws = { self.lock().ws.clone() };
            let Some(ws) = ws else {
                return;
            };
            let message = ws.recv().await;
            if self.is_ending() {
                return;
            }
            match message {
                Ok(Some(DuplexMessage::Binary(bytes))) => {
                    if bytes.len() % 2 != 0 {
                        self.lost("The duplex voice sent malformed audio", "duplex_protocol");
                        return;
                    }
                    if !bytes.is_empty() {
                        self.lock().stats.inc("audio.to_client");
                        self.deliver_audio(bytes);
                        self.inner.host.note_activity();
                    }
                }
                Ok(Some(DuplexMessage::Text(text))) => match parse_text(&text) {
                    Err(error) => {
                        self.lost(&error.message, &error.code);
                        return;
                    }
                    Ok(event) => self.handle_event(event),
                },
                Ok(None) => {
                    self.lost("The duplex voice ended the call.", "duplex_eof");
                    return;
                }
                Err(error) => {
                    if is_closed_error(&error) {
                        self.lost("The duplex voice ended the call.", "duplex_eof");
                    } else {
                        tracing::warn!(%error, "duplex voice reader failed");
                        self.lost("The duplex voice connection failed.", "duplex_failed");
                    }
                    return;
                }
            }
        }
    }

    fn handle_event(&self, event: Value) {
        if event.get("clear").is_some_and(truthy) {
            self.lock().stats.inc("event.clear");
            self.clear_outbound();
        }
        if let Some(payload) = event.get("speech") {
            self.record_speech(payload);
        }
        if let Some(payload) = event.get("delegate") {
            self.handle_delegate(payload);
        }
    }

    fn record_speech(&self, payload: &Value) {
        let Some(map) = payload.as_object() else {
            return;
        };
        let index = |key: &str| -> Option<usize> {
            map.get(key).and_then(Value::as_u64).and_then(|value| usize::try_from(value).ok())
        };
        let (Some(start), Some(end)) = (index("start"), index("end")) else {
            return;
        };
        if end <= start {
            return;
        }
        {
            let mut state = self.lock();
            if state.spans.len() == MAX_SPEECH_SPANS {
                state.spans.pop_front();
            }
            state.spans.push_back((start, end));
            state.stats.inc("speech.spans");
        }
        self.inner.host.note_activity();
    }

    fn detect_uplink_speech(&self, frame: &[u8]) {
        let rms = frame_rms(frame);
        let loud = {
            let mut state = self.lock();
            let noise = match state.noise {
                Some(noise) => noise,
                None => rms.min(VAD_NOISE_CAP),
            };
            let threshold = VAD_MIN_RMS.max(noise * VAD_NOISE_FACTOR);
            if rms > threshold {
                state.noise = Some(noise);
                true
            } else {
                let mut updated = noise + (rms.min(VAD_NOISE_CAP * 1.5) - noise) * VAD_NOISE_UPDATE;
                if updated < 0.0 {
                    updated = 0.0;
                }
                state.noise = Some(updated);
                false
            }
        };
        if loud {
            self.inner.host.note_activity();
        }
    }

    fn call_current(&self) -> bool {
        !self.is_ending() && self.inner.host.call_active() && self.inner.host.is_current()
    }

    async fn send_frame(&self, frame: &[u8]) {
        let ws = {
            let state = self.lock();
            if state.ending { None } else { state.ws.clone() }
        };
        let Some(ws) = ws else {
            return;
        };
        let _guard = self.inner.send_lock.lock().await;
        if self.is_ending() || self.lock().ws.is_none() {
            return;
        }
        match timeout(WRITE_TIMEOUT, ws.send(DuplexMessage::Binary(frame.to_vec()))).await {
            Err(_) => self.lost("The duplex voice stopped accepting audio.", "duplex_write_timeout"),
            Ok(Err(error)) => {
                if !self.is_ending() {
                    if is_closed_error(&error) {
                        self.lost("The duplex voice ended the call.", "duplex_eof");
                    } else {
                        self.lost("The duplex voice connection failed.", "duplex_failed");
                    }
                }
            }
            Ok(Ok(())) => {
                let mut state = self.lock();
                let index = state.next_frame;
                state.next_frame += 1;
                if state.frames.len() == FRAME_RING_FRAMES {
                    state.frames.pop_front();
                }
                state.frames.push_back((index, frame.to_vec()));
                state.stats.inc("frames.to_voice");
            }
        }
    }

    async fn input_loop(&self) {
        let interval = Duration::from_secs_f64(self.inner.input_interval_s);
        let mut next_at = Instant::now();
        while !self.is_ending() {
            let (muted, accept_input) = {
                let state = self.lock();
                (state.muted, state.accept_input)
            };
            if muted || !accept_input {
                let now = Instant::now();
                if next_at > now {
                    tokio::time::sleep(next_at - now).await;
                }
                if self.is_ending() {
                    return;
                }
                let (muted, accept_input) = {
                    let state = self.lock();
                    (state.muted, state.accept_input)
                };
                if !(muted || !accept_input) {
                    continue;
                }
                self.send_frame(&vec![0u8; INPUT_FRAME_BYTES]).await;
                next_at += interval;
                let now = Instant::now();
                if next_at < now {
                    next_at = now;
                }
                continue;
            }
            loop {
                let (enough, ending, muted, accept_input) = {
                    let state = self.lock();
                    (state.pcm.len() >= INPUT_FRAME_BYTES, state.ending, state.muted, state.accept_input)
                };
                if enough || ending || muted || !accept_input {
                    break;
                }
                self.inner.frame_ready.clear();
                let (enough, ending, muted, accept_input) = {
                    let state = self.lock();
                    (state.pcm.len() >= INPUT_FRAME_BYTES, state.ending, state.muted, state.accept_input)
                };
                if enough || ending || muted || !accept_input {
                    break;
                }
                self.inner.frame_ready.wait().await;
            }
            if self.is_ending() {
                return;
            }
            let (muted, accept_input) = {
                let state = self.lock();
                (state.muted, state.accept_input)
            };
            if muted || !accept_input {
                continue;
            }
            let frame = {
                let mut state = self.lock();
                if state.pcm.len() < INPUT_FRAME_BYTES {
                    None
                } else {
                    Some(state.pcm.drain(..INPUT_FRAME_BYTES).collect::<Vec<u8>>())
                }
            };
            let Some(frame) = frame else {
                continue;
            };
            let now = Instant::now();
            if next_at > now {
                tokio::time::sleep(next_at - now).await;
            }
            if self.is_ending() {
                return;
            }
            let (muted, accept_input) = {
                let state = self.lock();
                (state.muted, state.accept_input)
            };
            if muted || !accept_input {
                continue;
            }
            self.detect_uplink_speech(&frame);
            self.send_frame(&frame).await;
            next_at += interval;
            let now = Instant::now();
            if next_at < now {
                next_at = now;
            }
        }
    }

    pub fn attach_client(self: &Arc<Self>, client: Arc<dyn DuplexClient>) -> JoinHandle<()> {
        let voice = Arc::clone(self);
        tokio::spawn(async move { voice.attach_client_loop(client).await })
    }

    async fn attach_client_loop(&self, client: Arc<dyn DuplexClient>) {
        let connection = Arc::new(Connection {
            client: client.clone(),
            out: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
            sender: Mutex::new(None),
        });
        let previous = {
            let mut state = self.lock();
            state.client.replace(connection.clone())
        };
        if let Some(previous) = previous {
            {
                let mut out = lock_mutex(&previous.out);
                out.clear();
            }
            previous.notify.notify_waiters();
            let sender = lock_mutex(&previous.sender).take();
            if let Some(sender) = sender {
                sender.abort();
                let _ = sender.await;
            }
            let _ = previous.client.close(4409).await;
        }
        let unavailable = {
            let state = self.lock();
            state.ending || state.ws.is_none()
        };
        if unavailable {
            {
                let mut state = self.lock();
                if state.client.as_ref().is_some_and(|current| Arc::ptr_eq(current, &connection)) {
                    state.client = None;
                }
            }
            let _ = client.close(4404).await;
            return;
        }
        let voice = self.clone();
        let sender_connection = connection.clone();
        let sender = tokio::spawn(async move { voice.send_loop(sender_connection).await });
        *lock_mutex(&connection.sender) = Some(sender);
        loop {
            let message = match client.receive().await {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(_) => break,
            };
            match message {
                DuplexMessage::Binary(data) => {
                    if data.is_empty() {
                        continue;
                    }
                    let (accept, muted) = {
                        let state = self.lock();
                        (state.accept_input, state.muted)
                    };
                    if !accept || muted {
                        continue;
                    }
                    self.lock().stats.inc("audio.from_client");
                    let resampled = {
                        let mut resampler = lock_mutex(&self.inner.resampler);
                        resampler.feed(&data)
                    };
                    if !resampled.is_empty() {
                        let mut state = self.lock();
                        state.pcm.extend_from_slice(&resampled);
                        if state.pcm.len() > MAX_INPUT_BYTES {
                            let mut excess = state.pcm.len() - MAX_INPUT_BYTES;
                            if !excess.is_multiple_of(2) {
                                excess += 1;
                            }
                            let take = excess.min(state.pcm.len());
                            state.pcm.drain(..take);
                            state.stats.inc("audio.dropped_oldest");
                        }
                        if state.pcm.len() >= INPUT_FRAME_BYTES {
                            self.inner.frame_ready.set();
                        }
                    }
                }
                DuplexMessage::Text(text) if text == "mute" => {
                    let mut state = self.lock();
                    state.muted = true;
                    state.stats.inc("client.mute");
                    drop(state);
                    self.inner.frame_ready.set();
                }
                DuplexMessage::Text(text) if text == "unmute" => {
                    let mut state = self.lock();
                    state.muted = false;
                    state.stats.inc("client.unmute");
                    drop(state);
                    self.inner.frame_ready.set();
                }
                DuplexMessage::Text(_) => {}
            }
        }
        {
            let mut state = self.lock();
            if state.client.as_ref().is_some_and(|current| Arc::ptr_eq(current, &connection)) {
                state.client = None;
            }
        }
        {
            let mut out = lock_mutex(&connection.out);
            out.clear();
        }
        connection.notify.notify_waiters();
        let sender = lock_mutex(&connection.sender).take();
        if let Some(sender) = sender {
            sender.abort();
            let _ = sender.await;
        }
    }

    async fn send_loop(&self, connection: Arc<Connection>) {
        loop {
            let item = {
                let mut out = lock_mutex(&connection.out);
                out.pop_front()
            };
            match item {
                Some(OutItem::Clear) => {
                    if connection.client.send(DuplexMessage::Text("clear".into())).await.is_err() {
                        return;
                    }
                }
                Some(OutItem::Audio(pcm)) => {
                    if connection.client.send(DuplexMessage::Binary(pcm)).await.is_err() {
                        return;
                    }
                }
                None => {
                    let notified = connection.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    let empty = { lock_mutex(&connection.out).is_empty() };
                    if empty {
                        notified.await;
                    }
                }
            }
        }
    }

    fn deliver_audio(&self, pcm: Vec<u8>) {
        let Some(connection) = self.lock().client.clone() else {
            return;
        };
        {
            let mut out = lock_mutex(&connection.out);
            if out.len() >= MAX_OUT_QUEUE {
                if let Some(position) = out.iter().position(|item| !matches!(item, OutItem::Clear)) {
                    out.remove(position);
                } else {
                    out.pop_front();
                }
                self.lock().stats.inc("audio.dropped_oldest");
            }
            out.push_back(OutItem::Audio(pcm));
        }
        connection.notify.notify_waiters();
    }

    fn clear_outbound(&self) {
        let Some(connection) = self.lock().client.clone() else {
            return;
        };
        {
            let mut out = lock_mutex(&connection.out);
            out.clear();
            out.push_back(OutItem::Clear);
        }
        connection.notify.notify_waiters();
    }

    fn is_index(value: Option<&Value>) -> Option<usize> {
        let value = value?;
        if value.is_boolean() {
            return None;
        }
        value.as_u64().and_then(|value| usize::try_from(value).ok())
    }

    fn remember_delegation(&self, delegation_id: &str) -> bool {
        let mut state = self.lock();
        if state.seen_set.contains(delegation_id) {
            return false;
        }
        state.seen_set.insert(delegation_id.to_owned());
        state.seen.push_back(delegation_id.to_owned());
        while state.seen.len() > MAX_SEEN_DELEGATIONS {
            if let Some(old) = state.seen.pop_front() {
                state.seen_set.remove(&old);
                state.result_state.remove(&old);
            }
        }
        true
    }

    fn spawn_delegate(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        let voice = self.clone();
        let handle = tokio::spawn(async move {
            let _ = voice;
            future.await;
        });
        let mut state = self.lock();
        state.delegate_tasks.retain(|handle| !handle.is_finished());
        state.delegate_tasks.push(handle);
    }

    fn frame_slice(frames: &VecDeque<(usize, Vec<u8>)>, start_sample: usize, end_sample: usize) -> Vec<u8> {
        let (Some(first), Some(last)) = (frames.front().map(|(i, _)| *i), frames.back().map(|(i, _)| *i)) else {
            return Vec::new();
        };
        if end_sample <= start_sample {
            return Vec::new();
        }
        let available_start = first * INPUT_FRAME_SAMPLES;
        let available_end = (last + 1) * INPUT_FRAME_SAMPLES;
        let start = start_sample.max(available_start);
        let end = end_sample.min(available_end);
        if end <= start {
            return Vec::new();
        }
        let mut out = Vec::new();
        let first_frame = start / INPUT_FRAME_SAMPLES;
        let last_frame = (end - 1) / INPUT_FRAME_SAMPLES;
        for index in first_frame..=last_frame {
            let offset = index as isize - first as isize;
            if offset < 0 || offset as usize >= frames.len() {
                continue;
            }
            let Some((_, data)) = frames.get(offset as usize) else {
                continue;
            };
            let frame_start = index * INPUT_FRAME_SAMPLES;
            let local_start = start.saturating_sub(frame_start).min(INPUT_FRAME_SAMPLES);
            let local_end = (end - frame_start).min(INPUT_FRAME_SAMPLES);
            if local_end > local_start {
                let byte_start = local_start * 2;
                let byte_end = (local_end * 2).min(data.len());
                if byte_start < byte_end {
                    out.extend_from_slice(&data[byte_start..byte_end]);
                }
            }
        }
        out
    }

    fn delegate_wav_from(
        frames: &VecDeque<(usize, Vec<u8>)>,
        spans: &[(usize, usize)],
        lower_frame: usize,
        sample_rate: usize,
    ) -> Vec<u8> {
        if sample_rate == 0 {
            return Vec::new();
        }
        let lower_sample = lower_frame * INPUT_FRAME_SAMPLES;
        let gap_samples = (SPEECH_GAP_S * sample_rate as f64) as usize;
        let mut normalized: Vec<(usize, usize)> = spans
            .iter()
            .map(|(start, end)| ((start * INPUT_FRAME_SAMPLES).max(lower_sample), end * INPUT_FRAME_SAMPLES))
            .filter(|(start, end)| end > start)
            .collect();
        normalized.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in normalized {
            if let Some(last) = merged.last_mut().filter(|last| start.saturating_sub(last.1) < gap_samples) {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        let Some((mut start, mut end)) = merged.last().copied() else {
            return Vec::new();
        };
        let padding = (SPEECH_PADDING_S * sample_rate as f64).round() as usize;
        start = lower_sample.max(start.saturating_sub(padding));
        end = end.saturating_add(padding);
        let max_samples = (MAX_DELEGATE_AUDIO_S * sample_rate as f64) as usize;
        if end.saturating_sub(start) > max_samples {
            start = lower_sample.max(end.saturating_sub(max_samples));
        }
        let mut pcm = Self::frame_slice(frames, start, end);
        if pcm.len() % 2 != 0 {
            pcm.pop();
        }
        if pcm.is_empty() {
            return Vec::new();
        }
        let data_len = pcm.len() as u32;
        let mut wav = Vec::with_capacity(44 + pcm.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&(sample_rate as u32).to_le_bytes());
        wav.extend_from_slice(&((sample_rate * 2) as u32).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&pcm);
        wav
    }

    fn vad_spans(&self, start_frame: usize, end_frame: usize) -> Vec<(usize, usize)> {
        let state = self.lock();
        let end_frame = end_frame.min(state.next_frame);
        if end_frame <= start_frame {
            return Vec::new();
        }
        let window: Vec<Vec<u8>> = state
            .frames
            .iter()
            .filter(|(index, _)| *index >= start_frame && *index < end_frame)
            .map(|(_, data)| data.clone())
            .collect();
        let Some(first) =
            state.frames.iter().find(|(index, _)| *index >= start_frame && *index < end_frame).map(|(index, _)| *index)
        else {
            return Vec::new();
        };
        detect_speech_spans(
            &window,
            first,
            INPUT_FRAME_MS as f64,
            VAD_NOISE_FACTOR,
            VAD_MIN_RMS,
            VAD_HANGOVER_MS,
            VAD_MIN_SPAN_MS,
        )
    }

    fn handle_delegate(&self, payload: &Value) {
        if !self.call_current() {
            return;
        }
        let Some(map) = payload.as_object() else {
            return;
        };
        let delegation_id = map
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.chars().count() <= 200)
            .map(str::to_owned);
        let Some(delegation_id) = delegation_id else {
            return;
        };
        let Some(frame) = Self::is_index(map.get("frame")) else {
            return;
        };
        if !self.remember_delegation(&delegation_id) {
            return;
        }
        self.inner.host.note_activity();
        let pending_len = self.lock().pending.len();
        if pending_len >= MAX_PENDING_DELEGATIONS {
            self.spawn_result(delegation_id, "failed", TOO_MANY_TEXT.to_owned());
            return;
        }
        let (previous, raw_text) = {
            let mut state = self.lock();
            let previous = state.last_delegate_frame;
            state.last_delegate_frame = state.last_delegate_frame.max(frame as isize);
            let raw_text = map.get("text").and_then(Value::as_str).map(|text| text.trim().to_owned());
            (previous, raw_text)
        };
        let text = raw_text.unwrap_or_default();
        if !text.is_empty() {
            {
                let mut state = self.lock();
                state.pending.insert(delegation_id.clone());
                state.stats.inc("delegate.accepted");
                state.stats.inc("delegate.text_source.service");
            }
            let voice = self.clone();
            let id = delegation_id;
            self.spawn_delegate(async move { voice.run_delegate(id, Vec::new(), text).await });
            return;
        }
        let lower = previous.max(0) as usize;
        let spans: Vec<(usize, usize)> = {
            let state = self.lock();
            if !state.spans.is_empty() {
                state
                    .spans
                    .iter()
                    .copied()
                    .filter(|(start, end)| start < end && (*end as isize) > previous && *end <= frame)
                    .collect()
            } else {
                drop(state);
                self.vad_spans(lower, frame)
            }
        };
        let frames = self.lock().frames.clone();
        let wav = Self::delegate_wav_from(&frames, &spans, lower, INPUT_RATE as usize);
        if spans.is_empty() || wav.is_empty() {
            self.lock().stats.inc("delegate.empty");
            self.spawn_result(delegation_id, "failed", NO_CATCH_TEXT.to_owned());
            return;
        }
        {
            let mut state = self.lock();
            state.pending.insert(delegation_id.clone());
            state.stats.inc("delegate.accepted");
            state.stats.inc("delegate.text_source.stt");
        }
        let voice = self.clone();
        let id = delegation_id;
        self.spawn_delegate(async move { voice.run_delegate(id, wav, String::new()).await });
    }

    fn spawn_result(&self, delegation_id: String, status: &'static str, text: String) {
        let voice = self.clone();
        self.spawn_delegate(async move { voice.send_result(&delegation_id, status, &text).await });
    }

    async fn run_delegate(&self, delegation_id: String, wav: Vec<u8>, text: String) {
        let mut succeeded = false;
        if !self.call_current() {
            self.lock().pending.remove(&delegation_id);
            return;
        }
        let mut transcript = text;
        let mut transcribe_failed = false;
        if transcript.is_empty() {
            match self.inner.host.transcribe(wav).await {
                Ok(raw) => transcript = raw.trim().to_owned(),
                Err(error) => {
                    tracing::warn!(%error, "duplex delegate transcription failed");
                    transcribe_failed = true;
                }
            }
        }
        if self.is_ending() || !self.call_current() {
            self.lock().pending.remove(&delegation_id);
            return;
        }
        if transcript.is_empty() {
            if !transcribe_failed {
                self.lock().stats.inc("delegate.no_transcript");
            }
            self.lock().pending.remove(&delegation_id);
            self.send_result(&delegation_id, "failed", NO_CATCH_TEXT).await;
            return;
        }
        if self.inner.host.live_utterance(&transcript, &delegation_id).await {
            self.lock().stats.inc("delegate.transcribed");
            succeeded = true;
        }
        if !succeeded {
            {
                let mut state = self.lock();
                state.pending.remove(&delegation_id);
                state.answers.remove(&delegation_id);
            }
            if !self.is_ending() {
                self.send_result(&delegation_id, "failed", NO_CATCH_TEXT).await;
            }
        }
    }

    /// Barge-in: tell the client to flush queued playback and drop Core's buffered audio.
    pub async fn stop_speaking(&self) {
        if !self.is_ending() {
            self.lock().stats.inc("stop_speaking");
            self.clear_outbound();
        }
    }

    /// Accumulate one redacted Manager sentence for a delegated answer.
    pub fn speak(&self, text: &str, delegation_id: Option<&str>) {
        if self.is_ending() {
            return;
        }
        let Some(delegation_id) = delegation_id else {
            return;
        };
        let mut state = self.lock();
        if !state.pending.contains(delegation_id) {
            return;
        }
        let cleaned = redact(text).trim().to_owned();
        if !cleaned.is_empty() {
            state.answers.entry(delegation_id.to_owned()).or_default().push(cleaned);
        }
    }

    /// Send one redacted interim update as a working result without releasing the delegation.
    pub fn progress(&self, text: &str, delegation_id: Option<&str>) -> bool {
        if self.is_ending() {
            return false;
        }
        let Some(delegation_id) = delegation_id else {
            return false;
        };
        let cleaned: String = {
            let state = self.lock();
            if !state.pending.contains(delegation_id) {
                return false;
            }
            if state.result_state.get(delegation_id).is_some_and(|value| value == "terminal") {
                return false;
            }
            redact(text).trim().chars().take(MAX_RESULT_CHARS).collect()
        };
        if cleaned.is_empty() {
            return false;
        }
        self.lock().stats.inc("result.working");
        self.spawn_result(delegation_id.to_owned(), "working", cleaned);
        true
    }

    pub fn note(&self, _text: &str, _delegation_id: Option<&str>) {}

    pub fn turn_done(&self, delegation_id: Option<&str>, _spoke: bool, error: Option<&str>) {
        let Some(delegation_id) = delegation_id else {
            return;
        };
        let removed = self.lock().pending.remove(delegation_id);
        if !removed {
            return;
        }
        let parts = self.lock().answers.remove(delegation_id).unwrap_or_default();
        let has_error = error.is_some_and(|value| !value.is_empty());
        let status = if has_error { "failed" } else { "done" };
        let mut text = parts.join(" ").trim().to_owned();
        if has_error && text.is_empty() {
            text = redact(error.unwrap_or(""));
        }
        let text: String = redact(&text).chars().take(MAX_RESULT_CHARS).collect();
        {
            let mut state = self.lock();
            state.stats.inc(&format!("result.{status}"));
            if state.farewell_pending {
                self.inner.farewell.set();
            }
            if state.ending {
                return;
            }
        }
        self.spawn_result(delegation_id.to_owned(), status, text);
    }

    async fn send_result(&self, delegation_id: &str, status: &str, text: &str) {
        {
            let mut state = self.lock();
            if status == "working" && state.result_state.get(delegation_id).is_some_and(|value| value == "terminal") {
                return;
            }
            if status != "working" {
                state.result_state.insert(delegation_id.to_owned(), "terminal".to_owned());
            }
            if state.ending || state.ws.is_none() {
                return;
            }
        }
        let value: String = redact(text).chars().take(MAX_RESULT_CHARS).collect();
        let message = json!({"result": {"id": delegation_id, "status": status, "text": value}}).to_string();
        let _guard = self.inner.send_lock.lock().await;
        let ws = {
            let state = self.lock();
            if state.ending { None } else { state.ws.clone() }
        };
        let Some(ws) = ws else {
            return;
        };
        match timeout(WRITE_TIMEOUT, ws.send(DuplexMessage::Text(message))).await {
            Err(_) => self.lost("The duplex voice stopped accepting results.", "duplex_write_timeout"),
            Ok(Err(error)) => {
                if !self.is_ending() {
                    if is_closed_error(&error) {
                        self.lost("The duplex voice ended the call.", "duplex_eof");
                    } else {
                        self.lost("The duplex voice connection failed.", "duplex_failed");
                    }
                }
            }
            Ok(Ok(())) => {
                self.lock().stats.inc("results.sent");
                self.inner.host.note_activity();
            }
        }
    }

    /// Existing helper retained for callers that feed client audio directly (no pacing/queue).
    pub async fn feed_client_audio(&self, bytes: &[u8]) -> Result<(), LiveError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let (accept, muted) = {
            let state = self.lock();
            (state.accept_input, state.muted)
        };
        if !accept || muted || self.is_ending() {
            return Ok(());
        }
        self.lock().stats.inc("audio.from_client");
        let resampled = { lock_mutex(&self.inner.resampler).feed(bytes) };
        if resampled.is_empty() {
            return Ok(());
        }
        let mut state = self.lock();
        state.pcm.extend_from_slice(&resampled);
        if state.pcm.len() > MAX_INPUT_BYTES {
            let mut excess = state.pcm.len() - MAX_INPUT_BYTES;
            if !excess.is_multiple_of(2) {
                excess += 1;
            }
            let take = excess.min(state.pcm.len());
            state.pcm.drain(..take);
            state.stats.inc("audio.dropped_oldest");
        }
        if state.pcm.len() >= INPUT_FRAME_BYTES {
            self.inner.frame_ready.set();
        }
        Ok(())
    }

    pub fn set_muted(&self, muted: bool) {
        let mut state = self.lock();
        state.muted = muted;
        state.stats.inc(if muted { "client.mute" } else { "client.unmute" });
        drop(state);
        self.inner.frame_ready.set();
    }
}

fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn parse_text(raw: &str) -> Result<Value, LiveError> {
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err(LiveError::new("duplex_protocol", "The duplex voice sent a malformed event"));
    }
    let value: Value = serde_json::from_str(raw)
        .map_err(|_| LiveError::new("duplex_protocol", "The duplex voice sent a malformed event"))?;
    if !value.is_object() {
        return Err(LiveError::new("duplex_protocol", "The duplex voice sent a malformed event"));
    }
    Ok(value)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn is_closed_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.starts_with("closed")
        || lower.contains("connectionclosed")
        || lower.contains("eof")
        || lower.contains("connectionclosedok")
        || lower == "connection closed"
}

/// Build mono PCM16 little-endian RIFF/WAVE from speech spans, merging adjacent utterances and applying the Python limits.
pub fn delegate_wav(
    frames: &VecDeque<(usize, Vec<u8>)>,
    spans: &[(usize, usize)],
    lower_frame: usize,
    sample_rate: usize,
) -> Vec<u8> {
    DuplexVoice::delegate_wav_from(frames, spans, lower_frame, sample_rate)
}

#[cfg(test)]
#[path = "duplex_tests.rs"]
mod duplex_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn url_rules_match_python_contract() {
        for value in ["ws://host/voice", "wss://127.0.0.1:65535/x", "ws://[::1]:8", "ws://host/path?token=abc"] {
            assert!(valid_duplex_url(value), "{value}");
        }
        for value in [
            "http://host",
            "ws://user@host",
            "ws://host:0",
            "ws://host#frag",
            "ws://bad host",
            "ws://host:99999/voice",
            "ws:///voice",
            "",
        ] {
            assert!(!valid_duplex_url(value), "{value}");
        }
    }
    #[test]
    fn rms_and_vad_are_little_endian_and_bounded() {
        let loud = std::iter::repeat_n([0x40, 0x1f], INPUT_FRAME_SAMPLES).flatten().collect::<Vec<_>>();
        let silence = vec![0; INPUT_FRAME_BYTES];
        assert!(frame_rms(&loud) > 7_000.0);
        let spans = detect_speech_spans(
            &[silence.clone(), loud.clone(), loud.clone(), loud.clone(), loud, silence],
            0,
            80.0,
            VAD_NOISE_FACTOR,
            VAD_MIN_RMS,
            VAD_HANGOVER_MS,
            VAD_MIN_SPAN_MS,
        );
        assert_eq!(spans, vec![(1, 6)]);
    }
    #[test]
    fn wav_is_standard_pcm_and_clips_to_available_audio() {
        let frame = std::iter::repeat_n([0x01, 0], INPUT_FRAME_SAMPLES).flatten().collect::<Vec<_>>();
        let queue = VecDeque::from([(0, frame)]);
        let wav = delegate_wav(&queue, &[(0, 1)], 0, 16_000);
        assert!(wav.starts_with(b"RIFF"));
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[20..22], &1u16.to_le_bytes());
    }
    #[test]
    fn streaming_resampler_keeps_ratio_and_state_across_split_bytes() {
        let mut resampler = StreamResampler::new(24_000, 16_000).unwrap();
        let values: Vec<i16> = (0..1920).map(|i| (((i * 37) % 2000) - 1000) as i16).collect();
        let raw: Vec<u8> = values.iter().flat_map(|value| value.to_le_bytes()).collect();
        let mut out = Vec::new();
        for index in (0..raw.len()).step_by(777) {
            let end = (index + 777).min(raw.len());
            out.extend_from_slice(&resampler.feed(&raw[index..end]));
        }
        assert_eq!(out.len() / 2, 1280);
        let whole = StreamResampler::new(24_000, 16_000).unwrap().feed(&raw);
        assert_eq!(out, whole);
    }
}
