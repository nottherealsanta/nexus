//! Duplex voice adapter tests with fake service/client sockets and host (ported from test_manager_duplex.py).

use super::*;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_tungstenite::{accept_async, connect_async, tungstenite::Message};

struct Inbox<T> {
    items: Mutex<VecDeque<T>>,
    notify: Notify,
}
impl<T> Inbox<T> {
    fn new() -> Self {
        Self { items: Mutex::new(VecDeque::new()), notify: Notify::new() }
    }
    fn push(&self, item: T) {
        lock_mutex(&self.items).push_back(item);
        self.notify.notify_waiters();
    }
    async fn pop(&self) -> Option<T> {
        loop {
            if let Some(item) = lock_mutex(&self.items).pop_front() {
                return Some(item);
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(item) = lock_mutex(&self.items).pop_front() {
                return Some(item);
            }
            notified.await;
        }
    }
}

async fn until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !condition() {
        if Instant::now() > deadline {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

enum ServiceItem {
    Message(DuplexMessage),
    Eof,
    Error(String),
}
struct ServiceState {
    sent: Vec<Vec<u8>>,
    sent_text: Vec<String>,
    results: Vec<Value>,
    closed: bool,
    close_calls: usize,
    send_error: Option<String>,
}
struct FakeServiceSocket {
    inbox: Inbox<ServiceItem>,
    state: Mutex<ServiceState>,
}
impl FakeServiceSocket {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inbox: Inbox::new(),
            state: Mutex::new(ServiceState {
                sent: Vec::new(),
                sent_text: Vec::new(),
                results: Vec::new(),
                closed: false,
                close_calls: 0,
                send_error: None,
            }),
        })
    }
    fn feed_json(&self, event: Value) {
        self.inbox.push(ServiceItem::Message(DuplexMessage::Text(event.to_string())));
    }
    fn feed_text(&self, text: &str) {
        self.inbox.push(ServiceItem::Message(DuplexMessage::Text(text.to_owned())));
    }
    fn feed_binary(&self, data: Vec<u8>) {
        self.inbox.push(ServiceItem::Message(DuplexMessage::Binary(data)));
    }
    fn feed_eof(&self) {
        self.inbox.push(ServiceItem::Eof);
    }
    fn fail_sends(&self, error: &str) {
        lock_mutex(&self.state).send_error = Some(error.to_owned());
    }
    fn sent(&self) -> Vec<Vec<u8>> {
        lock_mutex(&self.state).sent.clone()
    }
    fn sent_text(&self) -> Vec<String> {
        lock_mutex(&self.state).sent_text.clone()
    }
    fn results(&self) -> Vec<Value> {
        lock_mutex(&self.state).results.clone()
    }
    fn closed(&self) -> bool {
        lock_mutex(&self.state).closed
    }
}
#[async_trait]
impl DuplexSocket for FakeServiceSocket {
    async fn recv(&self) -> Result<Option<DuplexMessage>, String> {
        match self.inbox.pop().await {
            Some(ServiceItem::Message(message)) => Ok(Some(message)),
            Some(ServiceItem::Eof) => Err("EOF: service closed".into()),
            Some(ServiceItem::Error(error)) => Err(error),
            None => Ok(None),
        }
    }
    async fn send(&self, message: DuplexMessage) -> Result<(), String> {
        {
            let mut state = lock_mutex(&self.state);
            if state.closed {
                return Err("closed".into());
            }
            if let Some(error) = state.send_error.clone() {
                return Err(error);
            }
            match message {
                DuplexMessage::Binary(data) => state.sent.push(data),
                DuplexMessage::Text(text) => {
                    if let Ok(payload) = serde_json::from_str::<Value>(&text) {
                        if let Some(result) = payload.get("result") {
                            state.results.push(result.clone());
                        }
                    }
                    state.sent_text.push(text);
                }
            }
        }
        Ok(())
    }
    async fn close(&self) -> Result<(), String> {
        let mut state = lock_mutex(&self.state);
        state.closed = true;
        state.close_calls += 1;
        Ok(())
    }
}

enum ClientItem {
    Message(DuplexMessage),
    Disconnect,
    Error(String),
}
struct ClientState {
    sent_bytes: Vec<Vec<u8>>,
    sent_text: Vec<String>,
    closed: Option<u16>,
}
struct FakeSocket {
    inbox: Inbox<ClientItem>,
    state: Mutex<ClientState>,
    gate: Option<Arc<Event>>,
    first_started: Event,
    first: AtomicBool,
}
impl FakeSocket {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inbox: Inbox::new(),
            state: Mutex::new(ClientState { sent_bytes: Vec::new(), sent_text: Vec::new(), closed: None }),
            gate: None,
            first_started: Event::new(false),
            first: AtomicBool::new(true),
        })
    }
    fn gated(gate: Arc<Event>) -> Arc<Self> {
        Arc::new(Self {
            inbox: Inbox::new(),
            state: Mutex::new(ClientState { sent_bytes: Vec::new(), sent_text: Vec::new(), closed: None }),
            gate: Some(gate),
            first_started: Event::new(false),
            first: AtomicBool::new(true),
        })
    }
    fn feed_bytes(&self, data: Vec<u8>) {
        self.inbox.push(ClientItem::Message(DuplexMessage::Binary(data)));
    }
    fn feed_text(&self, text: &str) {
        self.inbox.push(ClientItem::Message(DuplexMessage::Text(text.to_owned())));
    }
    fn feed_disconnect(&self) {
        self.inbox.push(ClientItem::Disconnect);
    }
    fn sent_bytes(&self) -> Vec<Vec<u8>> {
        lock_mutex(&self.state).sent_bytes.clone()
    }
    fn sent_text(&self) -> Vec<String> {
        lock_mutex(&self.state).sent_text.clone()
    }
    fn closed_code(&self) -> Option<u16> {
        lock_mutex(&self.state).closed
    }
}
#[async_trait]
impl DuplexClient for FakeSocket {
    async fn receive(&self) -> Result<Option<DuplexMessage>, String> {
        match self.inbox.pop().await {
            Some(ClientItem::Message(message)) => Ok(Some(message)),
            Some(ClientItem::Disconnect) => Ok(None),
            Some(ClientItem::Error(error)) => Err(error),
            None => Ok(None),
        }
    }
    async fn send(&self, message: DuplexMessage) -> Result<(), String> {
        if self.first.swap(false, Ordering::SeqCst) && self.gate.is_some() {
            self.first_started.set();
            if let Some(gate) = &self.gate {
                gate.wait().await;
            }
        }
        let mut state = lock_mutex(&self.state);
        match message {
            DuplexMessage::Binary(data) => state.sent_bytes.push(data),
            DuplexMessage::Text(text) => state.sent_text.push(text),
        }
        Ok(())
    }
    async fn close(&self, code: u16) -> Result<(), String> {
        lock_mutex(&self.state).closed = Some(code);
        Ok(())
    }
}

struct FakeHost {
    call_active: AtomicBool,
    is_current: AtomicBool,
    notes: AtomicUsize,
    live_ended: AtomicUsize,
    errors: Mutex<Vec<(String, String, String)>>,
    transcribe_calls: Mutex<Vec<Vec<u8>>>,
    transcribe_results: Mutex<VecDeque<Result<String, String>>>,
    utterances: Mutex<Vec<(String, String)>>,
    utterance_ok: AtomicBool,
    transcribe_gate: Option<Arc<Event>>,
    transcribe_started: AtomicUsize,
    transcribe_cancelled: Arc<AtomicUsize>,
}
impl FakeHost {
    fn raw() -> Self {
        Self {
            call_active: AtomicBool::new(true),
            is_current: AtomicBool::new(true),
            notes: AtomicUsize::new(0),
            live_ended: AtomicUsize::new(0),
            errors: Mutex::new(Vec::new()),
            transcribe_calls: Mutex::new(Vec::new()),
            transcribe_results: Mutex::new(VecDeque::new()),
            utterances: Mutex::new(Vec::new()),
            utterance_ok: AtomicBool::new(true),
            transcribe_gate: None,
            transcribe_started: AtomicUsize::new(0),
            transcribe_cancelled: Arc::new(AtomicUsize::new(0)),
        }
    }
    fn new() -> Arc<Self> {
        Arc::new(Self::raw())
    }
    fn with_gate(gate: Arc<Event>) -> Arc<Self> {
        Arc::new(Self { transcribe_gate: Some(gate), ..Self::raw() })
    }
    fn with_transcripts(results: Vec<Result<String, String>>) -> Arc<Self> {
        Arc::new(Self { transcribe_results: Mutex::new(results.into()), ..Self::raw() })
    }
    fn set_call_active(&self, active: bool) {
        self.call_active.store(active, Ordering::SeqCst);
    }
    fn set_utterance_ok(&self, ok: bool) {
        self.utterance_ok.store(ok, Ordering::SeqCst);
    }
    fn notes(&self) -> usize {
        self.notes.load(Ordering::SeqCst)
    }
    fn live_ended(&self) -> usize {
        self.live_ended.load(Ordering::SeqCst)
    }
    fn errors(&self) -> Vec<(String, String, String)> {
        lock_mutex(&self.errors).clone()
    }
    fn transcribe_calls(&self) -> Vec<Vec<u8>> {
        lock_mutex(&self.transcribe_calls).clone()
    }
    fn utterances(&self) -> Vec<(String, String)> {
        lock_mutex(&self.utterances).clone()
    }
    fn transcribe_started(&self) -> usize {
        self.transcribe_started.load(Ordering::SeqCst)
    }
    fn transcribe_cancelled(&self) -> usize {
        self.transcribe_cancelled.load(Ordering::SeqCst)
    }
}
struct CancelGuard {
    armed: bool,
    counter: Arc<AtomicUsize>,
}
impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.armed {
            self.counter.fetch_add(1, Ordering::SeqCst);
        }
    }
}
#[async_trait]
impl DuplexHost for FakeHost {
    fn call_active(&self) -> bool {
        self.call_active.load(Ordering::SeqCst)
    }
    fn is_current(&self) -> bool {
        self.is_current.load(Ordering::SeqCst)
    }
    fn note_activity(&self) {
        self.notes.fetch_add(1, Ordering::SeqCst);
    }
    fn set_error(&self, code: &str, message: &str, fix: &str) {
        lock_mutex(&self.errors).push((code.to_owned(), message.to_owned(), fix.to_owned()));
    }
    fn live_ended(&self) {
        self.live_ended.fetch_add(1, Ordering::SeqCst);
    }
    async fn transcribe(&self, wav: Vec<u8>) -> Result<String, String> {
        self.transcribe_started.fetch_add(1, Ordering::SeqCst);
        let mut guard = self
            .transcribe_gate
            .as_ref()
            .map(|_| CancelGuard { armed: true, counter: self.transcribe_cancelled.clone() });
        if let Some(gate) = &self.transcribe_gate {
            gate.wait().await;
        }
        if let Some(guard) = &mut guard {
            guard.armed = false;
        }
        lock_mutex(&self.transcribe_calls).push(wav);
        lock_mutex(&self.transcribe_results).pop_front().unwrap_or_else(|| Ok("transcript".into()))
    }
    async fn live_utterance(&self, transcript: &str, delegation_id: &str) -> bool {
        lock_mutex(&self.utterances).push((transcript.to_owned(), delegation_id.to_owned()));
        self.utterance_ok.load(Ordering::SeqCst) && self.call_active.load(Ordering::SeqCst)
    }
}

struct FakeConnector {
    service: Arc<FakeServiceSocket>,
    auto_ready: bool,
    gate: Option<Arc<Event>>,
    started: Option<Arc<Event>>,
    urls: Mutex<Vec<String>>,
    fail: Mutex<Option<LiveError>>,
}
impl FakeConnector {
    fn new(service: &Arc<FakeServiceSocket>) -> Arc<Self> {
        Arc::new(Self {
            service: service.clone(),
            auto_ready: true,
            gate: None,
            started: None,
            urls: Mutex::new(Vec::new()),
            fail: Mutex::new(None),
        })
    }
    fn auto_ready(service: &Arc<FakeServiceSocket>, ready: bool) -> Arc<Self> {
        Arc::new(Self {
            service: service.clone(),
            auto_ready: ready,
            gate: None,
            started: None,
            urls: Mutex::new(Vec::new()),
            fail: Mutex::new(None),
        })
    }
    fn gated(service: &Arc<FakeServiceSocket>, gate: Arc<Event>, started: Arc<Event>) -> Arc<Self> {
        Arc::new(Self {
            service: service.clone(),
            auto_ready: true,
            gate: Some(gate),
            started: Some(started),
            urls: Mutex::new(Vec::new()),
            fail: Mutex::new(None),
        })
    }
    fn failing(service: &Arc<FakeServiceSocket>, code: &str, message: &str) -> Arc<Self> {
        Arc::new(Self {
            service: service.clone(),
            auto_ready: true,
            gate: None,
            started: None,
            urls: Mutex::new(Vec::new()),
            fail: Mutex::new(Some(LiveError::new(code, message))),
        })
    }
    fn urls(&self) -> Vec<String> {
        lock_mutex(&self.urls).clone()
    }
}
#[async_trait]
impl DuplexConnector for FakeConnector {
    async fn connect(&self, url: &str) -> Result<Arc<dyn DuplexSocket>, LiveError> {
        lock_mutex(&self.urls).push(url.to_owned());
        if let Some(started) = &self.started {
            started.set();
        }
        if let Some(gate) = &self.gate {
            gate.wait().await;
        }
        if let Some(error) = lock_mutex(&self.fail).take() {
            return Err(error);
        }
        if self.auto_ready {
            self.service.feed_json(json!({"ready": true}));
        }
        Ok(self.service.clone() as Arc<dyn DuplexSocket>)
    }
}

fn options(connector: Arc<dyn DuplexConnector>) -> DuplexOptions {
    DuplexOptions { input_interval_s: Some(0.01), connector: Some(connector) }
}
async fn open_voice(host: &Arc<FakeHost>, connector: &Arc<FakeConnector>) -> Arc<DuplexVoice> {
    DuplexVoice::open_with_options(
        host.clone() as Arc<dyn DuplexHost>,
        DUPLEX_URL_DEFAULT,
        options(connector.clone() as Arc<dyn DuplexConnector>),
    )
    .await
    .unwrap()
}
fn pcm16(samples: impl IntoIterator<Item = i16>) -> Vec<u8> {
    let mut out = Vec::new();
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}
fn wav_pcm(wav: &[u8]) -> Vec<u8> {
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), INPUT_RATE);
    let data = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
    assert_eq!(wav.len(), 44 + data);
    wav[44..].to_vec()
}
fn tone_frame(amplitude: f64, frequency: f64) -> Vec<u8> {
    let samples = (0..INPUT_FRAME_SAMPLES).map(|i| {
        (amplitude * (2.0 * std::f64::consts::PI * frequency * i as f64 / f64::from(INPUT_RATE)).sin()) as i16
    });
    pcm16(samples)
}
fn noise_frame(amplitude: i16) -> Vec<u8> {
    pcm16((0..INPUT_FRAME_SAMPLES).map(|i| if i % 2 == 0 { amplitude } else { -amplitude }))
}
fn silence_frame() -> Vec<u8> {
    vec![0u8; INPUT_FRAME_BYTES]
}
fn stats_get(voice: &Arc<DuplexVoice>, key: &str) -> u64 {
    voice.stats().get(key)
}

#[tokio::test]
async fn bad_url_fails_before_connecting() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let error = DuplexVoice::open_with_options(
        host as Arc<dyn DuplexHost>,
        "ws://user:secret@127.0.0.1:8765/voice",
        options(connector.clone() as Arc<dyn DuplexConnector>),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.code, "duplex_config");
    assert!(!error.message.contains("secret"));
    assert!(connector.urls().is_empty());
    assert!(!service.closed());
}

#[tokio::test]
async fn open_failure_codes_close_the_socket() {
    for (event, expected) in [
        (ServiceItem::Message(DuplexMessage::Text("not json".into())), "duplex_protocol"),
        (ServiceItem::Message(DuplexMessage::Text(json!({"ready": false}).to_string())), "duplex_protocol"),
        (ServiceItem::Message(DuplexMessage::Binary(vec![0, 0])), "duplex_protocol"),
        (ServiceItem::Eof, "duplex_closed"),
    ] {
        let service = FakeServiceSocket::new();
        match event {
            ServiceItem::Message(message) => {
                service.inbox.push(ServiceItem::Message(message));
            }
            ServiceItem::Eof => service.feed_eof(),
            ServiceItem::Error(error) => service.inbox.push(ServiceItem::Error(error)),
        }
        let connector = FakeConnector::auto_ready(&service, false);
        let host = FakeHost::new();
        let error = DuplexVoice::open_with_options(
            host as Arc<dyn DuplexHost>,
            DUPLEX_URL_DEFAULT,
            options(connector as Arc<dyn DuplexConnector>),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.code, expected, "{}", error.message);
        assert!(service.closed(), "{expected}");
    }
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::failing(&service, "duplex_start", "Could not connect to the duplex voice");
    let host = FakeHost::new();
    let error = DuplexVoice::open_with_options(
        host as Arc<dyn DuplexHost>,
        DUPLEX_URL_DEFAULT,
        options(connector as Arc<dyn DuplexConnector>),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.code, "duplex_start");
    assert!(!service.closed());
}

#[tokio::test]
async fn stop_while_connect_is_pending_cannot_leak_the_socket() {
    let service = FakeServiceSocket::new();
    let gate = Arc::new(Event::new(false));
    let started = Arc::new(Event::new(false));
    let connector = FakeConnector::gated(&service, gate.clone(), started.clone());
    let host = FakeHost::new();
    let voice = DuplexVoice::prepare(
        host.clone() as Arc<dyn DuplexHost>,
        DUPLEX_URL_DEFAULT,
        options(connector as Arc<dyn DuplexConnector>),
    )
    .unwrap();
    let opening = {
        let voice = voice.clone();
        tokio::spawn(async move { voice.open_prepared().await })
    };
    started.wait().await;
    voice.close("stop").await;
    gate.set();
    let error = timeout(Duration::from_secs(2), opening).await.unwrap().unwrap().err().unwrap();
    assert_eq!(error.code, "duplex_cancelled");
    assert!(service.closed());
    assert_eq!(host.live_ended(), 0);
}

#[tokio::test]
async fn stop_while_readiness_is_pending_tears_down_the_socket() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::auto_ready(&service, false);
    let host = FakeHost::new();
    let voice = DuplexVoice::prepare(
        host.clone() as Arc<dyn DuplexHost>,
        DUPLEX_URL_DEFAULT,
        options(connector as Arc<dyn DuplexConnector>),
    )
    .unwrap();
    let opening = {
        let voice = voice.clone();
        tokio::spawn(async move { voice.open_prepared().await })
    };
    until(|| voice.lock().ws.is_some(), "the voice to wait for ready").await;
    voice.close("stop").await;
    let error = timeout(Duration::from_secs(2), opening).await.unwrap().unwrap().err().unwrap();
    assert_eq!(error.code, "duplex_cancelled");
    assert!(service.closed());
    assert_eq!(host.live_ended(), 0);
}

#[tokio::test]
async fn audio_is_24k_both_ways_and_input_resamples_to_16k_80ms_frames() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let socket = FakeSocket::new();
    let attach = voice.attach_client(socket.clone());
    until(|| voice.lock().client.is_some(), "the client to attach").await;
    let pcm24 = pcm16((0..1920).map(|i| if i % 2 == 0 { -1000 } else { 1000 }));
    for chunk in pcm24.chunks(960) {
        socket.feed_bytes(chunk.to_vec());
    }
    until(|| !service.sent().is_empty(), "one 16 kHz frame on the service socket").await;
    let frame = service.sent()[0].clone();
    assert_eq!(frame.len(), INPUT_FRAME_BYTES);
    let samples: Vec<i16> = frame.chunks_exact(2).map(|p| i16::from_le_bytes([p[0], p[1]])).collect();
    assert_eq!(samples.len(), 1280);
    assert!(samples.iter().any(|sample| sample.unsigned_abs() > 100));
    let voice_pcm = pcm16([900i16, -900].repeat(480));
    service.feed_binary(voice_pcm.clone());
    until(|| !socket.sent_bytes().is_empty(), "24 kHz PCM to the client").await;
    assert_eq!(socket.sent_bytes()[0], voice_pcm);
    assert!(host.utterances().is_empty());
    socket.feed_disconnect();
    timeout(Duration::from_secs(2), attach).await.unwrap().unwrap();
    voice.close("done").await;
}

#[tokio::test]
async fn mute_sends_time_paced_silence_then_resumes_audio() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let socket = FakeSocket::new();
    let attach = voice.attach_client(socket.clone());
    socket.feed_text("mute");
    until(|| service.sent().len() >= 3, "paced silence frames").await;
    let silence = silence_frame();
    assert!(service.sent().iter().all(|frame| frame == &silence));
    let count = service.sent().len();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(service.sent().len() <= count + 7);
    socket.feed_text("unmute");
    let pcm24 = pcm16(std::iter::repeat_n(1200i16, 1920));
    for chunk in pcm24.chunks(960) {
        socket.feed_bytes(chunk.to_vec());
    }
    until(|| service.sent().iter().any(|frame| frame != &silence), "audio after unmute").await;
    socket.feed_disconnect();
    timeout(Duration::from_secs(2), attach).await.unwrap().unwrap();
    voice.close("done").await;
}

#[tokio::test]
async fn clear_flushes_core_buffer_and_orders_clear_before_later_audio() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let gate = Arc::new(Event::new(false));
    let socket = FakeSocket::gated(gate.clone());
    let attach = voice.attach_client(socket.clone());
    until(|| voice.lock().client.is_some(), "the socket to attach").await;
    let (a1, a2, a3, a4) = (vec![1u8; 320], vec![2u8; 320], vec![3u8; 320], vec![4u8; 320]);
    service.feed_binary(a1.clone());
    socket.first_started.wait().await;
    service.feed_binary(a2);
    service.feed_binary(a3);
    service.feed_json(json!({"clear": true}));
    service.feed_binary(a4.clone());
    until(
        || stats_get(&voice, "event.clear") == 1 && stats_get(&voice, "audio.to_client") == 4,
        "the yield and later audio",
    )
    .await;
    gate.set();
    until(
        || socket.sent_bytes() == vec![a1.clone(), a4.clone()] && socket.sent_text() == vec!["clear".to_owned()],
        "clear then later audio",
    )
    .await;
    assert_eq!(socket.sent_bytes(), vec![a1, a4]);
    assert_eq!(socket.sent_text(), vec!["clear".to_owned()]);
    socket.feed_disconnect();
    timeout(Duration::from_secs(2), attach).await.unwrap().unwrap();
    voice.close("done").await;
}

#[tokio::test]
async fn stop_speaking_sends_clear_and_flushes_buffered_audio() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let gate = Arc::new(Event::new(false));
    let socket = FakeSocket::gated(gate.clone());
    let attach = voice.attach_client(socket.clone());
    until(|| voice.lock().client.is_some(), "the socket to attach").await;
    let (a1, a2) = (vec![1u8; 320], vec![2u8; 320]);
    service.feed_binary(a1.clone());
    socket.first_started.wait().await;
    service.feed_binary(a2);
    until(|| stats_get(&voice, "audio.to_client") == 2, "second audio delivered").await;
    voice.stop_speaking().await;
    gate.set();
    until(|| socket.sent_text() == vec!["clear".to_owned()], "the clear text").await;
    assert_eq!(socket.sent_bytes(), vec![a1]);
    assert_eq!(stats_get(&voice, "stop_speaking"), 1);
    socket.feed_disconnect();
    timeout(Duration::from_secs(2), attach).await.unwrap().unwrap();
    voice.close("done").await;
}

#[tokio::test]
async fn service_eof_tears_down_and_marks_call_error() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    service.feed_eof();
    until(|| host.live_ended() == 1, "the voice to end on EOF").await;
    let errors = host.errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "duplex_eof");
    assert_eq!(stats_get(&voice, "lost.duplex_eof"), 1);
    assert!(host.call_active.load(Ordering::SeqCst));
    assert!(service.closed());
    assert!(lock_mutex(&voice.inner.state).cleanup_ran);
}

#[tokio::test]
async fn live_stop_tears_down_without_setting_a_call_error() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    voice.close("stop").await;
    assert!(service.closed());
    assert!(host.errors().is_empty());
    assert_eq!(host.live_ended(), 0);
    assert!(host.call_active.load(Ordering::SeqCst));
    assert_eq!(stats_get(&voice, "close.stop"), 1);
}

#[tokio::test]
async fn malformed_audio_and_malformed_event_are_protocol_losses() {
    for (feed_odd, expected_text) in [(true, "malformed audio"), (false, "malformed event")] {
        let service = FakeServiceSocket::new();
        let connector = FakeConnector::new(&service);
        let host = FakeHost::new();
        let _voice = open_voice(&host, &connector).await;
        if feed_odd {
            service.feed_binary(vec![1, 2, 3]);
        } else {
            service.feed_text("not json");
        }
        until(|| host.live_ended() == 1, "protocol loss").await;
        let errors = host.errors();
        assert_eq!(errors[0].0, "duplex_protocol");
        assert!(errors[0].1.contains(expected_text), "{}", errors[0].1);
        assert!(service.closed());
    }
}

#[tokio::test]
async fn service_write_errors_mark_the_voice_lost() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let gate = Arc::new(Event::new(false));
    let socket = FakeSocket::gated(gate.clone());
    let attach = voice.attach_client(socket.clone());
    service.fail_sends("broken pipe");
    voice.send_frame(&silence_frame()).await;
    until(|| host.live_ended() == 1, "write failure loss").await;
    assert_eq!(host.errors()[0].0, "duplex_failed");
    gate.set();
    socket.feed_disconnect();
    timeout(Duration::from_secs(2), attach).await.ok();
}

#[tokio::test]
async fn duplex_url_does_not_leak_in_info_or_stats() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let secret_url = "ws://127.0.0.1:8765/voice?token=secret-token";
    let voice = DuplexVoice::open_with_options(
        host as Arc<dyn DuplexHost>,
        secret_url,
        options(connector as Arc<dyn DuplexConnector>),
    )
    .await
    .unwrap();
    let info = voice.info().to_string();
    assert!(!info.contains("secret-token") && !info.contains(secret_url));
    assert!(!voice.info().to_string().contains("secret"));
    assert_eq!(voice.style(), "duplex");
    voice.close("done").await;
}

#[tokio::test]
async fn real_loopback_fake_service_round_trip() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let audio = pcm16([700i16, -700].repeat(480));
    let audio_server = audio.clone();
    let received = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let proceed = Arc::new(Event::new(false));
    let received_server = received.clone();
    let proceed_server = proceed.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.send(Message::Text(json!({"ready": true}).to_string().into())).await.unwrap();
        let mut sent_audio = false;
        loop {
            let message = ws.next().await;
            match message {
                Some(Ok(Message::Binary(data))) => {
                    lock_mutex(&received_server).push(data.to_vec());
                    if !sent_audio {
                        sent_audio = true;
                        ws.send(Message::Text(json!({"clear": true}).to_string().into())).await.unwrap();
                        ws.send(Message::Binary(audio_server.clone().into())).await.unwrap();
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    let _ = ws.close(None).await;
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            }
        }
        let _ = proceed_server.wait().await;
    });
    let host = FakeHost::new();
    let voice = DuplexVoice::open_with_options(
        host as Arc<dyn DuplexHost>,
        format!("ws://127.0.0.1:{port}/voice"),
        DuplexOptions { input_interval_s: Some(0.01), connector: None },
    )
    .await
    .unwrap();
    let socket = FakeSocket::new();
    let attach = voice.attach_client(socket.clone());
    until(|| voice.lock().client.is_some(), "the client socket to attach").await;
    let pcm24 = pcm16(std::iter::repeat_n(1100i16, 1920));
    for chunk in pcm24.chunks(960) {
        socket.feed_bytes(chunk.to_vec());
    }
    until(|| !lock_mutex(&received).is_empty(), "the loopback service to receive one frame").await;
    assert_eq!(lock_mutex(&received)[0].len(), INPUT_FRAME_BYTES);
    until(
        || socket.sent_bytes() == vec![audio.clone()] && socket.sent_text() == vec!["clear".to_owned()],
        "service audio and clear to reach the client",
    )
    .await;
    socket.feed_disconnect();
    timeout(Duration::from_secs(2), attach).await.unwrap().unwrap();
    voice.close("done").await;
    proceed.set();
    timeout(Duration::from_secs(2), server).await.unwrap().unwrap();
}

#[tokio::test]
async fn delegate_uses_service_text_without_stt_and_returns_result() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    for i in 0..10u8 {
        voice.send_frame(&vec![i; INPUT_FRAME_BYTES]).await;
    }
    assert_eq!(voice.lock().next_frame, 10);
    assert_eq!(service.sent().len(), 10);
    service.feed_json(json!({"speech": {"start": 4, "end": 6}}));
    let service_text = "  No, no, I mean, tell me in Kumbaloor as well.  ";
    service.feed_json(json!({"delegate": {"id": "d1", "frame": 6, "text": service_text}}));
    until(|| !host.utterances().is_empty(), "the delegated utterance").await;
    assert_eq!(host.utterances(), vec![(service_text.trim().to_owned(), "d1".to_owned())]);
    assert!(host.transcribe_calls().is_empty());
    assert_eq!(stats_get(&voice, "delegate.text_source.service"), 1);
    assert_eq!(stats_get(&voice, "delegate.accepted"), 1);
    voice.speak("Here are the checkout sessions.", Some("d1"));
    voice.turn_done(Some("d1"), true, None);
    until(|| service.results().len() == 1, "the delegated result").await;
    assert_eq!(
        service.results()[0],
        json!({"id": "d1", "status": "done",
        "text": "Here are the checkout sessions."})
    );
    service.feed_json(json!({"delegate": {"id": "d1", "frame": 6, "text": "another text"}}));
    service.feed_json(json!({"delegate": {"id": "d2", "frame": 6, "text": "next"}}));
    until(|| host.utterances().len() == 2, "the duplicate to be ignored and d2 accepted").await;
    assert_eq!(host.utterances()[0].1, "d1");
    assert_eq!(host.utterances()[1].1, "d2");
    assert_eq!(stats_get(&voice, "delegate.accepted"), 2);
    voice.turn_done(Some("d2"), true, None);
    until(|| service.results().len() == 2, "the second result").await;
    assert_eq!(service.results()[0]["id"], "d1");
    assert_eq!(service.results()[1]["id"], "d2");
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_without_service_text_falls_back_to_stt() {
    for payload in [json!({"id": "no-text-1", "frame": 6}), json!({"id": "no-text-2", "frame": 6, "text": "   "})] {
        let service = FakeServiceSocket::new();
        let connector = FakeConnector::new(&service);
        let host = FakeHost::with_transcripts(vec![Ok("list checkout".into())]);
        let voice = open_voice(&host, &connector).await;
        for i in 0..10u8 {
            voice.send_frame(&vec![i; INPUT_FRAME_BYTES]).await;
        }
        service.feed_json(json!({"speech": {"start": 4, "end": 6}}));
        service.feed_json(json!({"delegate": payload.clone()}));
        until(|| !host.utterances().is_empty(), "the STT delegate utterance").await;
        let id = payload["id"].as_str().unwrap();
        assert_eq!(host.utterances(), vec![("list checkout".to_owned(), id.to_owned())]);
        assert_eq!(host.transcribe_calls().len(), 1);
        assert_eq!(stats_get(&voice, "delegate.text_source.stt"), 1);
        voice.speak("ok", Some(id));
        voice.turn_done(Some(id), true, None);
        until(|| service.results().len() == 1, "the STT delegate result").await;
        assert_eq!(service.results()[0], json!({"id": id, "status": "done", "text": "ok"}));
        voice.close("done").await;
    }
}

#[tokio::test]
async fn empty_or_failed_stt_fails_closed_without_manager() {
    for (failure, no_transcript) in [("empty", 1), ("error", 0)] {
        let service = FakeServiceSocket::new();
        let connector = FakeConnector::new(&service);
        let result = if failure == "error" { Err("stt failed".to_owned()) } else { Ok("   ".to_owned()) };
        let host = FakeHost::with_transcripts(vec![result]);
        let voice = open_voice(&host, &connector).await;
        voice.send_frame(&vec![1u8; INPUT_FRAME_BYTES]).await;
        voice.record_speech(&json!({"start": 0, "end": 1}));
        service.feed_json(json!({"delegate": {"id": "fail-1", "frame": 1, "text": "   "}}));
        until(|| service.results().len() == 1, "a failed result").await;
        assert_eq!(
            service.results()[0],
            json!({"id": "fail-1", "status": "failed",
            "text": NO_CATCH_TEXT})
        );
        assert!(host.utterances().is_empty());
        assert!(lock_mutex(&voice.inner.state).pending.is_empty());
        assert!(lock_mutex(&voice.inner.state).answers.is_empty());
        assert!(host.call_active.load(Ordering::SeqCst));
        assert_eq!(stats_get(&voice, "delegate.no_transcript"), no_transcript);
        voice.close("done").await;
    }
}

#[tokio::test]
async fn farewell_waiter_wakes_when_delegated_result_finishes() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    voice.lock().pending.insert("bye-1".into());
    voice.stop_input();
    assert!(voice.lock().farewell_pending);
    let waiter = {
        let voice = voice.clone();
        tokio::spawn(async move { voice.wait_farewell().await })
    };
    assert!(!voice.inner.farewell.is_set());
    voice.speak("Bye.", Some("bye-1"));
    voice.turn_done(Some("bye-1"), true, None);
    timeout(Duration::from_millis(500), waiter).await.unwrap().unwrap();
    until(|| service.results().len() == 1, "the farewell result").await;
    assert_eq!(service.results()[0], json!({"id": "bye-1", "status": "done", "text": "Bye."}));
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_media_orders_merges_pads_span_windows_and_results() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("first".into()), Ok("second".into())]);
    let voice = open_voice(&host, &connector).await;
    let frames: Vec<Vec<u8>> = (0..45).map(|i| pcm16(std::iter::repeat_n(i as i16, INPUT_FRAME_SAMPLES))).collect();
    for frame in &frames {
        voice.send_frame(frame).await;
    }
    for span in [json!({"start": 30, "end": 32}), json!({"start": 6, "end": 7}), json!({"start": 3, "end": 5})] {
        service.feed_json(json!({"speech": span}));
    }
    service.feed_json(json!({"delegate": {"id": "order-1", "frame": 32, "text": ""}}));
    until(|| host.utterances().len() == 1, "the first delegate").await;
    let joined: Vec<u8> = frames.iter().flatten().copied().collect();
    let first_wav = &host.transcribe_calls()[0];
    let expected_first = joined[(30 * INPUT_FRAME_SAMPLES - 4800) * 2..(32 * INPUT_FRAME_SAMPLES + 4800) * 2].to_vec();
    assert_eq!(wav_pcm(first_wav), expected_first);
    voice.speak("Manager heard: first", Some("order-1"));
    voice.turn_done(Some("order-1"), true, None);
    until(|| service.results().len() == 1, "the first result").await;
    service.feed_json(json!({"speech": {"start": 35, "end": 37}}));
    service.feed_json(json!({"delegate": {"id": "order-2", "frame": 37, "text": ""}}));
    until(|| host.utterances().len() == 2, "the second delegate").await;
    let second_wav = &host.transcribe_calls()[1];
    let expected_second = joined[(32 * INPUT_FRAME_SAMPLES) * 2..(37 * INPUT_FRAME_SAMPLES + 4800) * 2].to_vec();
    assert_eq!(wav_pcm(second_wav), expected_second);
    voice.speak("Manager heard: second", Some("order-2"));
    voice.turn_done(Some("order-2"), true, None);
    until(|| service.results().len() == 2, "the second result").await;
    let results = service.results();
    assert_eq!(results[0], json!({"id": "order-1", "status": "done", "text": "Manager heard: first"}));
    assert_eq!(results[1], json!({"id": "order-2", "status": "done", "text": "Manager heard: second"}));
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_audio_is_capped_to_30_seconds() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("capped".into())]);
    let voice = open_voice(&host, &connector).await;
    for i in 0..450u16 {
        let bytes = i.to_le_bytes().repeat(INPUT_FRAME_SAMPLES);
        voice.send_frame(&bytes).await;
    }
    voice.record_speech(&json!({"start": 0, "end": 450}));
    service.feed_json(json!({"delegate": {"id": "long-1", "frame": 450, "text": ""}}));
    until(|| host.utterances().len() == 1, "the capped delegate").await;
    let pcm = wav_pcm(&host.transcribe_calls()[0]);
    assert!(pcm.len() <= MAX_DELEGATE_SAMPLES * 2);
    assert!(!pcm.is_empty());
    voice.close("done").await;
}

#[tokio::test]
async fn manager_sentences_accumulate_redacted_and_clipped_into_result() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    {
        let mut state = voice.lock();
        state.pending.extend(["d1".to_owned(), "d2".to_owned(), "d3".to_owned()]);
    }
    voice.speak("First sentence.", Some("d1"));
    voice.speak("token = supersecretvalue", Some("d1"));
    voice.turn_done(Some("d1"), true, None);
    until(|| service.results().len() == 1, "the redacted result").await;
    assert_eq!(
        service.results()[0],
        json!({"id": "d1", "status": "done",
        "text": "First sentence. token = [redacted]"})
    );
    voice.speak(&"x".repeat(2500), Some("d2"));
    voice.turn_done(Some("d2"), true, None);
    until(|| service.results().len() == 2, "the clipped result").await;
    let second = &service.results()[1];
    assert_eq!(second["id"], "d2");
    assert_eq!(second["status"], "done");
    assert_eq!(second["text"].as_str().unwrap().chars().count(), MAX_RESULT_CHARS);
    voice.turn_done(Some("d3"), false, Some("boom"));
    until(|| service.results().len() == 3, "the failed result").await;
    assert_eq!(service.results()[2], json!({"id": "d3", "status": "failed", "text": "boom"}));
    assert_eq!(stats_get(&voice, "result.done"), 2);
    assert_eq!(stats_get(&voice, "result.failed"), 1);
    voice.close("done").await;
}

#[tokio::test]
async fn progress_sends_working_and_keeps_final_result_separate() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    voice.lock().pending.insert("d1".into());
    assert!(!voice.progress("   ", Some("d1")));
    assert!(!voice.progress("no id", None));
    assert!(!voice.progress("unknown", Some("nope")));
    assert!(voice.progress("I found the session; token = supersecretvalue", Some("d1")));
    until(|| service.results().len() == 1, "the working progress result").await;
    assert_eq!(
        service.results()[0],
        json!({"id": "d1", "status": "working",
        "text": "I found the session; token = [redacted]"})
    );
    assert!(lock_mutex(&voice.inner.state).pending.contains("d1"));
    voice.speak("Final answer.", Some("d1"));
    voice.turn_done(Some("d1"), true, None);
    until(|| service.results().len() == 2, "the final done result").await;
    assert_eq!(service.results()[1], json!({"id": "d1", "status": "done", "text": "Final answer."}));
    assert!(!lock_mutex(&voice.inner.state).pending.contains("d1"));
    assert!(!voice.progress("Late stale update.", Some("d1")));
    tokio::task::yield_now().await;
    assert_eq!(service.results().len(), 2);
    assert_eq!(stats_get(&voice, "result.working"), 1);
    assert_eq!(stats_get(&voice, "result.done"), 1);
    voice.close("done").await;
}

#[tokio::test]
async fn pending_delegate_cap_and_close_cancels_mid_pending_cleanly() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let gate = Arc::new(Event::new(false));
    let host = FakeHost::with_gate(gate.clone());
    let voice = open_voice(&host, &connector).await;
    for i in 0..50u8 {
        voice.send_frame(&vec![i; INPUT_FRAME_BYTES]).await;
    }
    for i in 0..4usize {
        service.feed_json(json!({"speech": {"start": i * 10, "end": (i + 1) * 10}}));
        service.feed_json(json!({"delegate": {"id": format!("p{i}"), "frame": (i + 1) * 10, "text": ""}}));
    }
    until(|| host.transcribe_started() == 4, "four pending transcriptions").await;
    service.feed_json(json!({"speech": {"start": 40, "end": 50}}));
    service.feed_json(json!({"delegate": {"id": "p4", "frame": 50, "text": ""}}));
    until(|| service.results().len() == 1, "the pending-cap refusal").await;
    assert_eq!(service.results()[0], json!({"id": "p4", "status": "failed", "text": TOO_MANY_TEXT}));
    assert_eq!(host.transcribe_started(), 4);
    assert!(host.utterances().is_empty());
    voice.close("stop").await;
    until(|| host.transcribe_cancelled() == 4, "pending tasks cancelled on close").await;
    assert!(service.closed());
    assert!(lock_mutex(&voice.inner.state).pending.is_empty());
    assert!(lock_mutex(&voice.inner.state).delegate_tasks.is_empty());
    assert!(lock_mutex(&voice.inner.state).cleanup_ran);
    gate.set();
    tokio::task::yield_now().await;
    assert!(host.utterances().is_empty());
    let ids: Vec<Value> = service.results().into_iter().map(|result| result["id"].clone()).collect();
    assert_eq!(ids, vec![json!("p4")]);
}

#[tokio::test]
async fn delegate_for_previous_call_is_ignored() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    voice.close("stop").await;
    voice.send_frame(&vec![1u8; INPUT_FRAME_BYTES]).await;
    voice.record_speech(&json!({"start": 0, "end": 1}));
    voice.handle_delegate(&json!({"id": "stale-1", "frame": 1, "text": "forged"}));
    tokio::task::yield_now().await;
    assert!(host.utterances().is_empty());
    assert!(service.results().is_empty());
    assert!(host.transcribe_calls().is_empty());
    assert_eq!(stats_get(&voice, "frames.to_voice"), 0);
}

#[test]
fn energy_vad_finds_tone_and_ignores_silence() {
    let silence = silence_frame();
    let tone = tone_frame(5000.0, 440.0);
    let mut frames = vec![silence.clone(); 3];
    frames.extend(std::iter::repeat_n(tone.clone(), 5));
    frames.extend(std::iter::repeat_n(silence.clone(), 8));
    assert!(frame_rms(&tone) > 1000.0 && frame_rms(&silence) == 0.0);
    assert_eq!(
        detect_speech_spans(
            &frames,
            10,
            INPUT_FRAME_MS as f64,
            VAD_NOISE_FACTOR,
            VAD_MIN_RMS,
            VAD_HANGOVER_MS,
            VAD_MIN_SPAN_MS
        ),
        vec![(13, 23)]
    );
    assert!(
        detect_speech_spans(
            &vec![silence.clone(); 6],
            0,
            INPUT_FRAME_MS as f64,
            VAD_NOISE_FACTOR,
            VAD_MIN_RMS,
            VAD_HANGOVER_MS,
            VAD_MIN_SPAN_MS
        )
        .is_empty()
    );
    assert!(
        detect_speech_spans(
            &vec![noise_frame(300); 8],
            0,
            INPUT_FRAME_MS as f64,
            VAD_NOISE_FACTOR,
            VAD_MIN_RMS,
            VAD_HANGOVER_MS,
            VAD_MIN_SPAN_MS
        )
        .is_empty()
    );
    let short = [vec![silence.clone(); 2], vec![tone; 2], vec![silence; 6]].concat();
    assert!(
        detect_speech_spans(
            &short,
            0,
            INPUT_FRAME_MS as f64,
            VAD_NOISE_FACTOR,
            VAD_MIN_RMS,
            VAD_HANGOVER_MS,
            VAD_MIN_SPAN_MS
        )
        .is_empty()
    );
}

#[test]
fn energy_vad_adapts_to_noise_floor_and_keeps_real_tone() {
    let noise = noise_frame(600);
    let tone = tone_frame(5000.0, 440.0);
    let frames = [vec![noise; 5], vec![tone; 5], vec![noise_frame(600); 8]].concat();
    let spans = detect_speech_spans(
        &frames,
        0,
        INPUT_FRAME_MS as f64,
        VAD_NOISE_FACTOR,
        VAD_MIN_RMS,
        VAD_HANGOVER_MS,
        VAD_MIN_SPAN_MS,
    );
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].0, 5);
    assert!(spans[0].1 >= 10);
}

#[tokio::test]
async fn delegate_without_service_speech_spans_uses_vad_audio() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("list checkout".into())]);
    let voice = open_voice(&host, &connector).await;
    let frames = [vec![silence_frame(); 2], vec![tone_frame(5000.0, 440.0); 6], vec![silence_frame(); 4]].concat();
    for frame in &frames {
        voice.send_frame(frame).await;
    }
    assert!(lock_mutex(&voice.inner.state).spans.is_empty());
    service.feed_json(json!({"delegate": {"id": "vad-1", "frame": 10, "text": ""}}));
    until(|| host.utterances().len() == 1, "the VAD-derived delegate utterance").await;
    assert_eq!(host.utterances(), vec![("list checkout".to_owned(), "vad-1".to_owned())]);
    let calls = host.transcribe_calls();
    assert_eq!(calls.len(), 1);
    assert!(wav_pcm(&calls[0]).len() > 6 * INPUT_FRAME_BYTES);
    voice.speak("VAD handled.", Some("vad-1"));
    voice.turn_done(Some("vad-1"), true, None);
    until(|| service.results().len() == 1, "the VAD delegate result").await;
    assert_eq!(service.results()[0], json!({"id": "vad-1", "status": "done", "text": "VAD handled."}));
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_with_no_vad_speech_fails_closed() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    for _ in 0..6 {
        voice.send_frame(&silence_frame()).await;
    }
    service.feed_json(json!({"delegate": {"id": "vad-empty", "frame": 6, "text": ""}}));
    until(|| service.results().len() == 1, "the fail-closed result").await;
    assert_eq!(
        service.results()[0],
        json!({"id": "vad-empty", "status": "failed",
        "text": NO_CATCH_TEXT})
    );
    assert!(host.transcribe_calls().is_empty());
    assert!(host.utterances().is_empty());
    assert_eq!(stats_get(&voice, "delegate.empty"), 1);
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_window_last_cluster_drops_greeting_before_3s_gap() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("the request".into())]);
    let voice = open_voice(&host, &connector).await;
    let frames =
        [vec![tone_frame(3000.0, 440.0); 5], vec![silence_frame(); 38], vec![tone_frame(5000.0, 880.0); 5]].concat();
    for frame in &frames {
        voice.send_frame(frame).await;
    }
    service.feed_json(json!({"delegate": {"id": "cluster-1", "frame": frames.len(), "text": ""}}));
    until(|| host.utterances().len() == 1, "the request-only delegate").await;
    let joined: Vec<u8> = frames.iter().flatten().copied().collect();
    let start_sample = (5 + 38) * INPUT_FRAME_SAMPLES - 4800;
    let end_sample = frames.len() * INPUT_FRAME_SAMPLES;
    let pcm = wav_pcm(&host.transcribe_calls()[0]);
    assert_eq!(pcm, joined[start_sample * 2..end_sample * 2]);
    assert_eq!(pcm.len(), (end_sample - start_sample) * 2);
    assert_eq!(pcm.len(), 11200 * 2);
    assert_ne!(pcm, joined);
    voice.speak("ok", Some("cluster-1"));
    voice.turn_done(Some("cluster-1"), true, None);
    until(|| service.results().len() == 1, "the request-only result").await;
    assert_eq!(service.results()[0]["text"], "ok");
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_window_keeps_two_sentences_one_second_apart() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("both sentences".into())]);
    let voice = open_voice(&host, &connector).await;
    let frames = [
        vec![tone_frame(3000.0, 440.0); 5],
        vec![silence_frame(); 12],
        vec![tone_frame(5000.0, 880.0); 5],
        vec![silence_frame(); 3],
    ]
    .concat();
    for frame in &frames {
        voice.send_frame(frame).await;
    }
    service.feed_json(json!({"delegate": {"id": "cluster-2", "frame": frames.len(), "text": ""}}));
    until(|| host.utterances().len() == 1, "the merged-sentences delegate").await;
    let joined: Vec<u8> = frames.iter().flatten().copied().collect();
    assert_eq!(wav_pcm(&host.transcribe_calls()[0]), joined);
    voice.speak("ok", Some("cluster-2"));
    voice.turn_done(Some("cluster-2"), true, None);
    until(|| service.results().len() == 1, "the merged-sentences result").await;
    assert_eq!(service.results()[0]["status"], "done");
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_window_drops_sentence_before_2s_gap() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("second sentence".into())]);
    let voice = open_voice(&host, &connector).await;
    let frames =
        [vec![tone_frame(3000.0, 440.0); 5], vec![silence_frame(); 25], vec![tone_frame(5000.0, 880.0); 5]].concat();
    for frame in &frames {
        voice.send_frame(frame).await;
    }
    service.feed_json(json!({"delegate": {"id": "cluster-3", "frame": frames.len(), "text": ""}}));
    until(|| host.utterances().len() == 1, "the second-sentence delegate").await;
    let joined: Vec<u8> = frames.iter().flatten().copied().collect();
    let start_sample = 30 * INPUT_FRAME_SAMPLES - 4800;
    let end_sample = frames.len() * INPUT_FRAME_SAMPLES;
    let pcm = wav_pcm(&host.transcribe_calls()[0]);
    assert_eq!(pcm, joined[start_sample * 2..end_sample * 2]);
    assert!(pcm.len() < joined.len());
    voice.close("done").await;
}

#[tokio::test]
async fn delegate_window_never_reaches_before_previous_delegate_frame() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::with_transcripts(vec![Ok("first".into()), Ok("second".into())]);
    let voice = open_voice(&host, &connector).await;
    let frames = [
        vec![tone_frame(3000.0, 440.0); 5],
        vec![silence_frame(); 5],
        vec![tone_frame(5000.0, 880.0); 5],
        vec![silence_frame(); 10],
    ]
    .concat();
    for frame in &frames {
        voice.send_frame(frame).await;
    }
    service.feed_json(json!({"delegate": {"id": "prev-1", "frame": 10, "text": ""}}));
    until(|| host.utterances().len() == 1, "the first delegate").await;
    voice.speak("heard first", Some("prev-1"));
    voice.turn_done(Some("prev-1"), true, None);
    until(|| service.results().len() == 1, "the first delegate result").await;
    service.feed_json(json!({"delegate": {"id": "prev-2", "frame": frames.len(), "text": ""}}));
    until(|| host.utterances().len() == 2, "the second delegate").await;
    let joined: Vec<u8> = frames.iter().flatten().copied().collect();
    let lower_sample = 10 * INPUT_FRAME_SAMPLES;
    let start_sample = lower_sample;
    let end_sample = 20 * INPUT_FRAME_SAMPLES + 4800;
    let pcm = wav_pcm(&host.transcribe_calls()[1]);
    assert_eq!(pcm, joined[start_sample * 2..end_sample * 2]);
    assert!(!pcm.starts_with(&joined[..lower_sample * 2]));
    voice.speak("heard second", Some("prev-2"));
    voice.turn_done(Some("prev-2"), true, None);
    until(|| service.results().len() == 2, "the second delegate result").await;
    let texts: Vec<Value> = service.results().into_iter().map(|result| result["text"].clone()).collect();
    assert_eq!(texts, vec![json!("heard first"), json!("heard second")]);
    voice.close("done").await;
}

#[tokio::test]
async fn speech_audio_and_uplink_vad_reset_the_idle_clock() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let before = host.notes();
    service.feed_json(json!({"speech": {"start": 0, "end": 1}}));
    until(|| host.notes() > before, "the speech span activity").await;
    let before = host.notes();
    service.feed_binary(pcm16([1i16, -1].repeat(INPUT_FRAME_BYTES)));
    until(|| host.notes() > before, "the downlink audio activity").await;
    let before = host.notes();
    voice.detect_uplink_speech(&silence_frame());
    assert_eq!(host.notes(), before);
    let loud = pcm16((0..INPUT_FRAME_SAMPLES).map(|i| if i % 2 == 0 { -8000 } else { 8000 }));
    voice.detect_uplink_speech(&loud);
    assert!(host.notes() > before);
    voice.close("done").await;
}

type ServerWs = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;
struct WsClient {
    sink: AsyncMutex<futures::stream::SplitSink<ServerWs, Message>>,
    stream: AsyncMutex<futures::stream::SplitStream<ServerWs>>,
}
#[async_trait]
impl DuplexClient for WsClient {
    async fn receive(&self) -> Result<Option<DuplexMessage>, String> {
        loop {
            match self.stream.lock().await.next().await {
                Some(Ok(Message::Binary(data))) => return Ok(Some(DuplexMessage::Binary(data.to_vec()))),
                Some(Ok(Message::Text(text))) => return Ok(Some(DuplexMessage::Text(text.to_string()))),
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(error.to_string()),
            }
        }
    }
    async fn send(&self, message: DuplexMessage) -> Result<(), String> {
        let frame = match message {
            DuplexMessage::Binary(data) => Message::Binary(data.into()),
            DuplexMessage::Text(text) => Message::Text(text.into()),
        };
        self.sink.lock().await.send(frame).await.map_err(|error| error.to_string())
    }
    async fn close(&self, _code: u16) -> Result<(), String> {
        self.sink.lock().await.close().await.map_err(|error| error.to_string())
    }
}

#[tokio::test]
async fn client_audio_websocket_loopback_round_trip() {
    let service = FakeServiceSocket::new();
    let connector = FakeConnector::new(&service);
    let host = FakeHost::new();
    let voice = open_voice(&host, &connector).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server_voice = voice.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = accept_async(stream).await.unwrap();
        let (sink, stream) = ws.split();
        let client = Arc::new(WsClient { sink: AsyncMutex::new(sink), stream: AsyncMutex::new(stream) });
        server_voice.attach_client(client).await.unwrap();
    });
    let (mut client_ws, _) =
        connect_async(format!("ws://127.0.0.1:{port}/api/manager/live/audio?stream_id=s%2F1")).await.unwrap();
    until(|| voice.lock().client.is_some(), "the audio WebSocket client to attach").await;
    let pcm24 = pcm16((0..1920).map(|i| if i % 2 == 0 { -1000 } else { 1000 }));
    for chunk in pcm24.chunks(960) {
        client_ws.send(Message::Binary(chunk.to_vec().into())).await.unwrap();
    }
    until(|| !service.sent().is_empty(), "the 16 kHz frame to reach the service").await;
    assert_eq!(service.sent()[0].len(), INPUT_FRAME_BYTES);
    let voice_pcm = pcm16([900i16, -900].repeat(480));
    service.feed_binary(voice_pcm.clone());
    let received = timeout(Duration::from_secs(2), async {
        loop {
            match client_ws.next().await {
                Some(Ok(Message::Binary(data))) => return data.to_vec(),
                Some(Ok(_)) => continue,
                other => panic!("unexpected frame: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received, voice_pcm);
    client_ws.send(Message::Text("mute".into())).await.unwrap();
    until(|| voice.lock().muted, "mute from the client socket").await;
    client_ws.send(Message::Text("unmute".into())).await.unwrap();
    until(|| !voice.lock().muted, "unmute from the client socket").await;
    client_ws.close(None).await.unwrap();
    timeout(Duration::from_secs(2), server).await.unwrap().unwrap();
    voice.close("done").await;
}
