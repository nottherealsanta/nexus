//! Cascade voice adapter tests with in-process fake detector, speech, brain, host and socket.

use super::*;
use crate::live::backchannel::BackchannelDecision;
use crate::live::cascade_brain::{Clause, Delegated, LlmConfig};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicBool;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

struct Latch {
    flag: AtomicBool,
    notify: Notify,
}
impl Latch {
    fn new() -> Self {
        Self { flag: AtomicBool::new(false), notify: Notify::new() }
    }
    fn set(&self) {
        self.flag.store(true, Ordering::Release);
        self.notify.notify_waiters();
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

#[derive(Clone)]
struct FakeDetector {
    state: Arc<Mutex<FakeDetectorState>>,
}
#[derive(Default)]
struct FakeDetectorState {
    prob: f32,
    in_speech: bool,
    started: bool,
    chunks: Vec<Vec<f32>>,
    progressed: bool,
}
impl FakeDetector {
    fn new() -> Self {
        Self { state: Arc::new(Mutex::new(FakeDetectorState::default())) }
    }
    fn set_prob(&self, prob: f32) {
        lock_mutex(&self.state).prob = prob;
    }
    fn set_in_speech(&self, in_speech: bool) {
        lock_mutex(&self.state).in_speech = in_speech;
    }
}
#[async_trait]
impl CascadeDetector for FakeDetector {
    async fn feed(&mut self, samples: &[f32]) -> Result<Vec<CascadeTurnEvent>, String> {
        let loud = if samples.is_empty() {
            false
        } else {
            samples.iter().map(|sample| f64::from(sample.abs())).sum::<f64>() / samples.len() as f64 > 0.05
        };
        let mut state = lock_mutex(&self.state);
        let mut events = Vec::new();
        if loud {
            state.prob = 0.95;
            state.in_speech = true;
            if !state.started {
                state.started = true;
                events.push(CascadeTurnEvent::SpeechStarted { t: 0.0 });
            }
            state.chunks.push(samples.to_vec());
            if !state.progressed && state.chunks.len() >= 3 {
                state.progressed = true;
                let audio: Vec<f32> = state.chunks.iter().flat_map(|chunk| chunk.iter().copied()).collect();
                events.push(CascadeTurnEvent::SpeechProgress { t: 0.0, audio });
            }
        } else {
            state.prob = 0.0;
            state.in_speech = false;
            if state.started && !state.chunks.is_empty() {
                let audio: Vec<f32> = state.chunks.iter().flat_map(|chunk| chunk.iter().copied()).collect();
                state.started = false;
                state.chunks.clear();
                state.progressed = false;
                events.push(CascadeTurnEvent::TurnEnded { t: 0.0, audio, p_complete: 0.9, reason: "timeout".into() });
            }
        }
        Ok(events)
    }
    fn in_speech(&self) -> bool {
        lock_mutex(&self.state).in_speech
    }
    fn speech_prob(&self) -> f32 {
        lock_mutex(&self.state).prob
    }
}

#[derive(Clone)]
struct FakeSpeech {
    data: Arc<Mutex<FakeSpeechData>>,
}
struct FakeSpeechData {
    rate: u32,
    default_duration: f64,
    durations: HashMap<String, f64>,
    calls: Vec<String>,
    stopped: u32,
    unloaded: u32,
    prepared: u32,
    texts: VecDeque<String>,
    queue_mode: bool,
    default_text: String,
    transcribe_calls: Vec<Vec<u8>>,
}
impl FakeSpeech {
    fn new(default_text: &str, texts: Option<Vec<&str>>) -> Self {
        Self {
            data: Arc::new(Mutex::new(FakeSpeechData {
                rate: 24_000,
                default_duration: 0.04,
                durations: HashMap::new(),
                calls: Vec::new(),
                stopped: 0,
                unloaded: 0,
                prepared: 0,
                texts: texts.map(|items| items.into_iter().map(str::to_owned).collect()).unwrap_or_default(),
                queue_mode: false,
                default_text: default_text.to_owned(),
                transcribe_calls: Vec::new(),
            })),
        }
    }
    fn queued(texts: Vec<&str>) -> Self {
        let speech = Self::new("", Some(texts));
        lock_mutex(&speech.data).queue_mode = true;
        speech
    }
    fn set_duration(&self, text: &str, seconds: f64) {
        lock_mutex(&self.data).durations.insert(text.to_owned(), seconds);
    }
    fn calls(&self) -> Vec<String> {
        lock_mutex(&self.data).calls.clone()
    }
    fn stopped(&self) -> u32 {
        lock_mutex(&self.data).stopped
    }
    fn prepared(&self) -> u32 {
        lock_mutex(&self.data).prepared
    }
    fn transcribe_calls(&self) -> usize {
        lock_mutex(&self.data).transcribe_calls.len()
    }
}
#[async_trait]
impl CascadeSpeech for FakeSpeech {
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        let (rate, samples) = {
            let mut data = lock_mutex(&self.data);
            data.calls.push(text.to_owned());
            let seconds = data.durations.get(text).copied().unwrap_or(data.default_duration);
            let samples = ((f64::from(data.rate) * seconds) as isize).max(1) as usize;
            (data.rate, samples)
        };
        let mut out = crate::speech::wav_header(rate);
        for _ in 0..samples {
            out.extend_from_slice(&1200i16.to_le_bytes());
        }
        Ok(out)
    }
    async fn transcribe(&self, wav: &[u8]) -> Result<String, String> {
        let mut data = lock_mutex(&self.data);
        data.transcribe_calls.push(wav.to_vec());
        if data.queue_mode { Ok(data.texts.pop_front().unwrap_or_default()) } else { Ok(data.default_text.clone()) }
    }
    async fn prepare(&self) -> Result<(), String> {
        lock_mutex(&self.data).prepared += 1;
        Ok(())
    }
    async fn stop(&self) -> bool {
        lock_mutex(&self.data).stopped += 1;
        true
    }
    fn unload(&self) {
        lock_mutex(&self.data).unloaded += 1;
    }
}

#[derive(Clone)]
struct FakeBrain {
    state: Arc<Mutex<FakeBrainData>>,
    first_started: Arc<Latch>,
    first_gate: Arc<Latch>,
    block_first: bool,
}
struct FakeBrainData {
    replies: VecDeque<Vec<ReplyItem>>,
    reply_texts: Vec<String>,
    prefills: Vec<String>,
    warmed: u32,
    spoken_calls: Vec<(String, bool)>,
    added: Vec<(String, String)>,
    pending_announce: Vec<Clause>,
    announce_count: u32,
    retract_calls: u32,
}
impl FakeBrain {
    fn new(replies: Vec<Vec<ReplyItem>>, block_first: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeBrainData {
                replies: replies.into(),
                reply_texts: Vec::new(),
                prefills: Vec::new(),
                warmed: 0,
                spoken_calls: Vec::new(),
                added: Vec::new(),
                pending_announce: Vec::new(),
                announce_count: 0,
                retract_calls: 0,
            })),
            first_started: Arc::new(Latch::new()),
            first_gate: Arc::new(Latch::new()),
            block_first,
        }
    }
    fn reply_texts(&self) -> Vec<String> {
        lock_mutex(&self.state).reply_texts.clone()
    }
    fn warmed(&self) -> u32 {
        lock_mutex(&self.state).warmed
    }
    fn spoken_calls(&self) -> Vec<(String, bool)> {
        lock_mutex(&self.state).spoken_calls.clone()
    }
    fn added(&self) -> Vec<(String, String)> {
        lock_mutex(&self.state).added.clone()
    }
    fn announce_count(&self) -> u32 {
        lock_mutex(&self.state).announce_count
    }
    fn retract_calls(&self) -> u32 {
        lock_mutex(&self.state).retract_calls
    }
    fn prefills(&self) -> Vec<String> {
        lock_mutex(&self.state).prefills.clone()
    }
    fn open_gate(&self) {
        self.first_gate.set();
    }
}
struct FakeReplyStream {
    items: VecDeque<ReplyItem>,
    block: bool,
    started: Arc<Latch>,
    gate: Arc<Latch>,
}
#[async_trait]
impl CascadeReplyStream for FakeReplyStream {
    async fn next(&mut self) -> Result<Option<ReplyItem>, String> {
        if self.block {
            self.block = false;
            self.started.set();
            self.gate.wait().await;
        }
        Ok(self.items.pop_front())
    }
}
#[async_trait]
impl CascadeBrainDriver for FakeBrain {
    async fn warm(&self) -> Result<(), String> {
        lock_mutex(&self.state).warmed += 1;
        Ok(())
    }
    fn prefill(&self, text: &str) {
        lock_mutex(&self.state).prefills.push(text.to_owned());
    }
    fn reply(&self, user_text: &str) -> Box<dyn CascadeReplyStream> {
        let items = {
            let mut state = lock_mutex(&self.state);
            state.reply_texts.push(user_text.to_owned());
            state.replies.pop_front().unwrap_or_default()
        };
        let first = self.reply_texts().len() == 1;
        Box::new(FakeReplyStream {
            items: items.into(),
            block: first && self.block_first,
            started: self.first_started.clone(),
            gate: self.first_gate.clone(),
        })
    }
    fn announce(&self) -> Box<dyn CascadeReplyStream> {
        let items = {
            let mut state = lock_mutex(&self.state);
            state.announce_count += 1;
            std::mem::take(&mut state.pending_announce)
        };
        Box::new(FakeReplyStream {
            items: items.into_iter().map(ReplyItem::Clause).collect(),
            block: false,
            started: Arc::new(Latch::new()),
            gate: Arc::new(Latch::new()),
        })
    }
    fn add_result(&self, delegation_id: &str, text: &str) {
        let mut state = lock_mutex(&self.state);
        state.added.push((delegation_id.to_owned(), text.to_owned()));
        state.pending_announce.push(Clause { text: format!("Result: {text}") });
    }
    fn retract_last_turn(&self) {
        lock_mutex(&self.state).retract_calls += 1;
    }
    fn should_announce(&self, user_speech_prob: f32, bot_speaking: bool) -> bool {
        let state = lock_mutex(&self.state);
        !state.pending_announce.is_empty() && !bot_speaking && user_speech_prob < 0.5
    }
    fn spoken(&self, text: &str, interrupted: bool) {
        lock_mutex(&self.state).spoken_calls.push((text.to_owned(), interrupted));
    }
    fn brain_stats(&self) -> BrainSnapshot {
        BrainSnapshot::default()
    }
}

#[derive(Clone)]
struct FakeHost {
    data: Arc<Mutex<HostData>>,
    settings: Value,
    call_id: String,
}
#[derive(Default)]
struct HostData {
    transcripts: Vec<String>,
    utterances: Vec<(String, String, String)>,
    activity: Vec<String>,
    recorded: Vec<(String, String)>,
    listening: Vec<bool>,
    speaking: Vec<bool>,
    memory: String,
    soul: String,
    instructions: Vec<String>,
}
impl FakeHost {
    fn new(settings: Value) -> Self {
        let mut map = settings.as_object().cloned().unwrap_or_default();
        map.entry("record_calls").or_insert(json!(false));
        Self {
            data: Arc::new(Mutex::new(HostData::default())),
            settings: Value::Object(map),
            call_id: "call_test".to_owned(),
        }
    }
    fn transcripts(&self) -> Vec<String> {
        lock_mutex(&self.data).transcripts.clone()
    }
    fn utterances(&self) -> Vec<(String, String, String)> {
        lock_mutex(&self.data).utterances.clone()
    }
    fn activity(&self) -> Vec<String> {
        lock_mutex(&self.data).activity.clone()
    }
    fn set_context(&self, memory: &str, soul: &str) {
        let mut data = lock_mutex(&self.data);
        data.memory = memory.to_owned();
        data.soul = soul.to_owned();
    }
    fn instructions(&self) -> Vec<String> {
        lock_mutex(&self.data).instructions.clone()
    }
}
#[async_trait]
impl CascadeHost for FakeHost {
    fn settings(&self) -> Value {
        self.settings.clone()
    }
    fn call_id(&self) -> &str {
        &self.call_id
    }
    async fn dispatch(&self, delegation_id: &str, verbatim: &str, hint: &str) -> Result<(), String> {
        lock_mutex(&self.data).utterances.push((delegation_id.to_owned(), verbatim.to_owned(), hint.to_owned()));
        Ok(())
    }
    async fn voice_context(&self) -> Result<(String, String), String> {
        let data = lock_mutex(&self.data);
        Ok((data.memory.clone(), data.soul.clone()))
    }
    async fn voice_instructions(&self, instructions: &str) {
        lock_mutex(&self.data).instructions.push(instructions.to_owned());
    }
    async fn record(&self, kind: &str, text: &str) -> Result<(), String> {
        lock_mutex(&self.data).recorded.push((kind.to_owned(), text.to_owned()));
        Ok(())
    }
    fn note_activity(&self) {
        lock_mutex(&self.data).activity.push(self.call_id.clone());
    }
    fn voice_transcript(&self, text: &str) {
        lock_mutex(&self.data).transcripts.push(text.to_owned());
    }
    fn set_listening(&self, listening: bool) {
        lock_mutex(&self.data).listening.push(listening);
    }
    fn set_speaking(&self, speaking: bool) {
        lock_mutex(&self.data).speaking.push(speaking);
    }
}

#[derive(Clone)]
struct FakeBackchannel {
    resets: Arc<Mutex<u32>>,
}
impl FakeBackchannel {
    fn new() -> Self {
        Self { resets: Arc::new(Mutex::new(0)) }
    }
    fn resets(&self) -> u32 {
        *lock_mutex(&self.resets)
    }
}
#[async_trait]
impl CascadeBackchannel for FakeBackchannel {
    async fn feed(&mut self, _samples: &[f32], _bot_state: [f32; 8]) -> Result<Option<BackchannelDecision>, String> {
        Ok(Some(BackchannelDecision { backchannel: Some(0.9), floor: Some(0.1), vad: Some(0.9) }))
    }
    async fn reset(&mut self) -> Result<(), String> {
        *lock_mutex(&self.resets) += 1;
        Ok(())
    }
}

enum SocketEvent {
    Message(CascadeSocketMessage),
    Disconnect,
}
#[derive(Clone)]
struct FakeSocket {
    inner: Arc<FakeSocketInner>,
}
struct FakeSocketInner {
    inbox: tokio::sync::Mutex<UnboundedReceiver<SocketEvent>>,
    sender: UnboundedSender<SocketEvent>,
    sent_bytes: Mutex<Vec<Vec<u8>>>,
    sent_text: Mutex<Vec<String>>,
    closed: Mutex<Option<u16>>,
}
impl FakeSocket {
    fn new() -> Self {
        let (sender, receiver) = unbounded_channel();
        Self {
            inner: Arc::new(FakeSocketInner {
                inbox: tokio::sync::Mutex::new(receiver),
                sender,
                sent_bytes: Mutex::new(Vec::new()),
                sent_text: Mutex::new(Vec::new()),
                closed: Mutex::new(None),
            }),
        }
    }
    fn feed_audio(&self, pcm: Vec<u8>) {
        let _ = self.inner.sender.send(SocketEvent::Message(CascadeSocketMessage::Binary(pcm)));
    }
    fn disconnect(&self) {
        let _ = self.inner.sender.send(SocketEvent::Disconnect);
    }
    fn sent_bytes(&self) -> Vec<Vec<u8>> {
        lock_mutex(&self.inner.sent_bytes).clone()
    }
    fn sent_text(&self) -> Vec<String> {
        lock_mutex(&self.inner.sent_text).clone()
    }
    fn closed(&self) -> Option<u16> {
        *lock_mutex(&self.inner.closed)
    }
}
#[async_trait]
impl CascadeSocket for FakeSocket {
    async fn recv(&self) -> Result<Option<CascadeSocketMessage>, String> {
        let mut inbox = self.inner.inbox.lock().await;
        match inbox.recv().await {
            Some(SocketEvent::Message(message)) => Ok(Some(message)),
            Some(SocketEvent::Disconnect) | None => Ok(None),
        }
    }
    async fn send(&self, message: CascadeSocketMessage) -> Result<(), String> {
        match message {
            CascadeSocketMessage::Binary(bytes) => lock_mutex(&self.inner.sent_bytes).push(bytes),
            CascadeSocketMessage::Text(text) => lock_mutex(&self.inner.sent_text).push(text),
        }
        Ok(())
    }
    async fn close(&self, code: u16) -> Result<(), String> {
        *lock_mutex(&self.inner.closed) = Some(code);
        Ok(())
    }
}

fn loud_frame() -> Vec<u8> {
    let mut out = Vec::with_capacity(960 * 2);
    for index in 0..960i32 {
        let value = if index % 2 == 0 { -8000i16 } else { 8000i16 };
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}
fn quiet_frame() -> Vec<u8> {
    vec![0u8; 960 * 2]
}

struct VoiceSetup {
    voice: CascadeVoice,
    host: FakeHost,
    brain: FakeBrain,
    speech: FakeSpeech,
    socket: FakeSocket,
    detector: FakeDetector,
    attached: Option<tokio::task::JoinHandle<Result<(), CascadeVoiceError>>>,
    _temp: Option<tempfile::TempDir>,
}

async fn make_voice(
    replies: Vec<Vec<ReplyItem>>,
    block_first: bool,
    texts: Option<Vec<&str>>,
    default_text: &str,
    pace_s: f64,
    settings: Value,
    recorder_root: Option<PathBuf>,
    backchannel: Option<FakeBackchannel>,
) -> VoiceSetup {
    let host = FakeHost::new(settings);
    let detector = FakeDetector::new();
    let speech = match texts {
        Some(texts) => FakeSpeech::queued(texts),
        None => FakeSpeech::new(default_text, None),
    };
    let brain = FakeBrain::new(replies, block_first);
    let options = CascadeOptions {
        config: LlmConfig::default(),
        pace_s,
        recorder_root,
        brain: Some(Box::new(brain.clone())),
        backchannel: backchannel.map(|backchannel| Box::new(backchannel) as Box<dyn CascadeBackchannel>),
        ..CascadeOptions::default()
    };
    let voice = CascadeVoice::with_options(
        Arc::new(host.clone()),
        Arc::new(speech.clone()),
        Box::new(detector.clone()),
        options,
    )
    .await
    .unwrap();
    voice.open().await.unwrap();
    let packed = voice.wait_prepared();
    let wait_prepared = tokio::time::timeout(Duration::from_secs(2), packed).await;
    assert!(wait_prepared.is_ok(), "prepare did not finish");
    let socket = FakeSocket::new();
    let voice_for_attach = voice.clone();
    let socket_for_attach = socket.clone();
    let attached = tokio::spawn(async move { voice_for_attach.attach_socket(Arc::new(socket_for_attach)).await });
    VoiceSetup { voice, host, brain, speech, socket, detector, attached: Some(attached), _temp: None }
}

async fn make_recording_voice(
    replies: Vec<Vec<ReplyItem>>,
    texts: Option<Vec<&str>>,
    default_text: &str,
) -> VoiceSetup {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut setup = make_voice(
        replies,
        false,
        texts,
        default_text,
        0.001,
        json!({"record_calls": true}),
        Some(temp.path().join("recordings")),
        None,
    )
    .await;
    setup._temp = Some(temp);
    setup
}

fn send_speech_sync(socket: &FakeSocket, frames: usize) {
    for _ in 0..frames {
        socket.feed_audio(loud_frame());
    }
    socket.feed_audio(quiet_frame());
}

async fn until<F: Fn() -> bool>(timeout: Duration, what: &str, condition: F) {
    let result = tokio::time::timeout(timeout, async {
        loop {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    if result.is_err() {
        panic!("timed out waiting for {what}");
    }
}

async fn shutdown(mut setup: VoiceSetup) {
    setup.socket.disconnect();
    if let Some(task) = setup.attached.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    setup.voice.close("test").await;
}

#[tokio::test]
async fn speech_caption_reply_clauses_to_24k_pcm() {
    let setup = make_voice(
        vec![vec![
            ReplyItem::Clause(Clause { text: "Hello there.".into() }),
            ReplyItem::Clause(Clause { text: "Second part.".into() }),
        ]],
        false,
        None,
        "hello manager",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "brain reply", || setup.brain.reply_texts() == vec!["hello manager"]).await;
    until(Duration::from_secs(2), "turn timing", || setup.voice.lock().turn_timings.len() == 1).await;
    until(Duration::from_secs(2), "PCM out", || setup.socket.sent_bytes().len() >= 2).await;
    assert_eq!(setup.host.transcripts(), vec!["hello manager"]);
    assert_eq!(setup.voice.lock().captions, vec!["hello manager"]);
    assert_eq!(setup.brain.spoken_calls().last().cloned(), Some(("Hello there. Second part.".to_owned(), false)));
    assert!(setup.socket.sent_bytes().iter().any(|chunk| !chunk.is_empty()));
    let total: usize = setup.socket.sent_bytes().iter().map(Vec::len).sum();
    assert_eq!(total, 2 * (24_000.0 * 0.04) as usize * 2);
    let timing = setup.voice.lock().turn_timings[0].clone();
    let t0 = timing["t_turn_end"].as_f64().unwrap();
    let t1 = timing["t_stt_done"].as_f64().unwrap();
    let t2 = timing["t_first_token"].as_f64().unwrap();
    let t3 = timing["t_first_audio_sent"].as_f64().unwrap();
    assert!(t2 >= t1 && t1 >= t0);
    assert!(t3 >= t2);
    assert_eq!(setup.brain.warmed(), 1);
    assert_eq!(setup.speech.prepared(), 1);
    shutdown(setup).await;
}

#[tokio::test]
async fn delegated_ack_plays_clip_and_calls_host() {
    let setup = make_voice(
        vec![vec![ReplyItem::Delegated(Delegated {
            id: "d1".into(),
            text: "check the weather".into(),
            verbatim: "what is the weather".into(),
            ack: true,
        })]],
        false,
        None,
        "what is the weather",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "host delegation", || {
        setup.host.utterances()
            == vec![("d1".to_owned(), "what is the weather".to_owned(), "check the weather".to_owned())]
    })
    .await;
    until(Duration::from_secs(2), "cached ack clip", || !setup.socket.sent_bytes().is_empty()).await;
    until(Duration::from_secs(2), "ack playback", || {
        setup.brain.spoken_calls().iter().any(|(_, interrupted)| !interrupted)
    })
    .await;
    assert_eq!(setup.speech.calls().len(), ACK_PHRASES.len());
    assert_eq!(setup.brain.spoken_calls().last().cloned(), Some((String::new(), false)));
    until(Duration::from_secs(3), "tool-only turn timing", || setup.voice.lock().turn_timings.len() == 1).await;
    let timing = setup.voice.lock().turn_timings[0].clone();
    assert!(timing["t_first_token"].as_f64().is_some());
    assert!(timing["t_first_audio_sent"].as_f64().is_some());
    assert!(timing["t_first_audio_sent"].as_f64().unwrap() >= timing["t_first_token"].as_f64().unwrap());
    shutdown(setup).await;
}

#[tokio::test]
async fn a_delegation_without_user_words_does_not_reach_the_host() {
    let setup = make_voice(
        vec![vec![ReplyItem::Delegated(Delegated {
            id: "d1".into(),
            text: "do something".into(),
            verbatim: String::new(),
            ack: true,
        })]],
        false,
        None,
        "hello there",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "failed result", || {
        setup.brain.added() == vec![("d1".to_owned(), crate::live::cascade_brain::FAILED_DELEGATION_TEXT.to_owned())]
    })
    .await;
    assert!(setup.host.utterances().is_empty());
    shutdown(setup).await;
}

#[tokio::test]
async fn two_pending_delegations_keep_their_own_words_and_hints() {
    let setup = make_voice(
        vec![vec![
            ReplyItem::Delegated(Delegated {
                id: "d1".into(),
                text: "first hint".into(),
                verbatim: "first words".into(),
                ack: false,
            }),
            ReplyItem::Delegated(Delegated {
                id: "d2".into(),
                text: "second hint".into(),
                verbatim: "second words".into(),
                ack: false,
            }),
        ]],
        false,
        None,
        "both requests",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "both delegations", || setup.host.utterances().len() == 2).await;
    let mut got = setup.host.utterances();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("d1".to_owned(), "first words".to_owned(), "first hint".to_owned()),
            ("d2".to_owned(), "second words".to_owned(), "second hint".to_owned()),
        ]
    );
    shutdown(setup).await;
}

#[tokio::test]
async fn manager_completion_adds_result_and_announces_when_quiet() {
    let setup = make_voice(
        vec![vec![ReplyItem::Delegated(Delegated {
            id: "d1".into(),
            text: "check the weather".into(),
            verbatim: "what is the weather".into(),
            ack: true,
        })]],
        false,
        None,
        "what is the weather",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "delegation", || !setup.host.utterances().is_empty()).await;
    until(Duration::from_secs(2), "ack playback done", || !setup.voice.bot_speaking()).await;
    setup.detector.set_prob(0.9);
    setup.voice.speak("It is sunny.", Some("d1"));
    setup.voice.turn_done(Some("d1"), true, None);
    assert_eq!(setup.brain.added(), vec![("d1".to_owned(), "It is sunny.".to_owned())]);
    assert!(!setup.brain.should_announce(0.9, false));
    setup.detector.set_prob(0.0);
    until(Duration::from_secs(2), "announcement", || setup.brain.announce_count() == 1).await;
    until(Duration::from_secs(2), "announcement TTS", || {
        setup.speech.calls().iter().any(|call| call == "Result: It is sunny.")
    })
    .await;
    until(Duration::from_secs(2), "announcement playback", || {
        setup.voice.lock().replies == vec!["Result: It is sunny.".to_owned()]
    })
    .await;
    assert_eq!(setup.brain.spoken_calls().last().cloned(), Some(("Result: It is sunny.".to_owned(), false)));
    shutdown(setup).await;
}

#[tokio::test]
async fn barge_in_clears_output_and_reports_played_text() {
    let text = "This is a very long reply that keeps going for a while.";
    let setup = make_voice(
        vec![vec![ReplyItem::Clause(Clause { text: text.into() })]],
        false,
        None,
        "what is the weather",
        0.01,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(text, 2.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "reply started", || !setup.brain.reply_texts().is_empty()).await;
    until(Duration::from_secs(3), "half the clause played", || setup.socket.sent_bytes().len() >= 26).await;
    for _ in 0..22 {
        setup.socket.feed_audio(loud_frame());
    }
    until(Duration::from_secs(3), "barge-in spoken report", || {
        setup.brain.spoken_calls().iter().any(|(_, interrupted)| *interrupted)
    })
    .await;
    until(Duration::from_secs(2), "client clear", || setup.socket.sent_text().iter().any(|text| text == "clear")).await;
    let (played, interrupted) = setup.brain.spoken_calls().last().cloned().unwrap();
    assert!(interrupted);
    assert_eq!(played, text);
    assert!(!setup.voice.bot_speaking());
    assert!(setup.speech.stopped() >= 1);
    shutdown(setup).await;
}

#[tokio::test]
async fn barge_stops_on_vad_onset_without_smart_turn_end() {
    let text = "This is a very long reply that keeps going for a while.";
    let setup = make_voice(
        vec![vec![ReplyItem::Clause(Clause { text: text.into() })]],
        false,
        None,
        "what is the weather",
        0.01,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(text, 2.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "reply started", || !setup.brain.reply_texts().is_empty()).await;
    until(Duration::from_secs(2), "reply audio playing", || !setup.socket.sent_bytes().is_empty()).await;
    for _ in 0..7 {
        setup.socket.feed_audio(loud_frame());
        tokio::task::yield_now().await;
    }
    until(Duration::from_secs(3), "barge clear at VAD onset", || {
        setup.socket.sent_text().iter().any(|text| text == "clear")
    })
    .await;
    until(Duration::from_secs(2), "reply cancelled", || !setup.voice.bot_speaking()).await;
    assert!(setup.brain.spoken_calls().last().is_some_and(|(_, interrupted)| *interrupted));
    assert!(setup.speech.stopped() >= 1);
    assert!(setup.voice.stats().get("stop_speaking") >= 1);
    shutdown(setup).await;
}

#[tokio::test]
async fn backchannel_overlap_does_not_barge_and_turn_end_is_ignored() {
    let text = "This is a very long reply that keeps going for a while.";
    let mut texts = vec!["what is the weather"];
    texts.extend(std::iter::repeat_n("mm-hm", 8));
    let backchannel = FakeBackchannel::new();
    let setup = make_voice(
        vec![vec![ReplyItem::Clause(Clause { text: text.into() })]],
        false,
        Some(texts),
        "",
        0.01,
        json!({}),
        None,
        Some(backchannel.clone()),
    )
    .await;
    setup.speech.set_duration(text, 2.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "reply started", || !setup.brain.reply_texts().is_empty()).await;
    for _ in 0..20 {
        setup.socket.feed_audio(loud_frame());
        tokio::task::yield_now().await;
    }
    until(Duration::from_secs(2), "backchannel overlap", || setup.voice.stats().get("backchannel.overlap") >= 1).await;
    assert!(!setup.socket.sent_text().iter().any(|text| text == "clear"));
    assert!(setup.brain.spoken_calls().is_empty());
    until(Duration::from_secs(2), "resume", || setup.socket.sent_text().iter().any(|text| text == "resume")).await;
    assert!(setup.voice.bot_speaking());
    setup.socket.feed_audio(quiet_frame());
    until(Duration::from_secs(3), "backchannel turn ignored", || setup.voice.stats().get("backchannel.turn") >= 1)
        .await;
    assert!(!setup.socket.sent_text().iter().any(|text| text == "clear"));
    assert_eq!(setup.brain.reply_texts(), vec!["what is the weather"]);
    assert!(setup.voice.bot_speaking());
    assert!(backchannel.resets() >= 1 || setup.voice.stats().get("backchannel.overlap") >= 1);
    shutdown(setup).await;
}

#[tokio::test]
async fn fragments_resume_before_audio_merges_and_replies_to_joined_text() {
    let brain = FakeBrain::new(
        vec![
            vec![ReplyItem::Clause(Clause { text: "first reply".into() })],
            vec![ReplyItem::Clause(Clause { text: "Merged reply.".into() })],
        ],
        true,
    );
    let setup = make_voice_with_brain(
        vec![],
        brain.clone(),
        Some(vec!["Can you tell me what's the", "weather in Bangalore?"]),
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "first fragment reply", || {
        setup.brain.reply_texts() == vec!["Can you tell me what's the"]
    })
    .await;
    until(Duration::from_secs(2), "reply in flight", || setup.brain.first_started.is_set()).await;
    assert!(setup.socket.sent_bytes().is_empty());
    assert!(setup.voice.lock().captions.is_empty());
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "merged reply", || setup.brain.reply_texts().len() == 2).await;
    let joined = "Can you tell me what's the weather in Bangalore?";
    assert_eq!(setup.brain.reply_texts()[1], joined);
    assert_eq!(setup.brain.retract_calls(), 1);
    until(Duration::from_secs(3), "merged reply played", || {
        setup.voice.lock().replies == vec!["Merged reply.".to_owned()]
    })
    .await;
    until(Duration::from_secs(3), "one turn timing", || setup.voice.lock().turn_timings.len() == 1).await;
    assert_eq!(setup.voice.lock().captions, vec![joined.to_owned()]);
    assert_eq!(setup.host.transcripts(), vec![joined.to_owned()]);
    assert!(!setup.speech.calls().iter().any(|call| call == "first reply"));
    assert_eq!(setup.brain.spoken_calls().last().cloned(), Some(("Merged reply.".to_owned(), false)));
    assert_eq!(setup.voice.lock().turn_timings[0]["caption"], joined);
    assert!(setup.voice.stats().get("turn.merge") >= 1);
    shutdown(setup).await;
}

async fn make_voice_with_brain(
    replies: Vec<Vec<ReplyItem>>,
    brain: FakeBrain,
    texts: Option<Vec<&str>>,
    pace_s: f64,
    settings: Value,
    recorder_root: Option<PathBuf>,
    backchannel: Option<FakeBackchannel>,
) -> VoiceSetup {
    let host = FakeHost::new(settings);
    let detector = FakeDetector::new();
    let speech = match texts {
        Some(texts) => FakeSpeech::queued(texts),
        None => FakeSpeech::new("what is the weather", None),
    };
    let _ = replies;
    let options = CascadeOptions {
        config: LlmConfig::default(),
        pace_s,
        recorder_root,
        brain: Some(Box::new(brain.clone())),
        backchannel: backchannel.map(|backchannel| Box::new(backchannel) as Box<dyn CascadeBackchannel>),
        ..CascadeOptions::default()
    };
    let voice = CascadeVoice::with_options(
        Arc::new(host.clone()),
        Arc::new(speech.clone()),
        Box::new(detector.clone()),
        options,
    )
    .await
    .unwrap();
    voice.open().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), voice.wait_prepared()).await.unwrap();
    let socket = FakeSocket::new();
    let voice_for_attach = voice.clone();
    let socket_for_attach = socket.clone();
    let attached = tokio::spawn(async move { voice_for_attach.attach_socket(Arc::new(socket_for_attach)).await });
    VoiceSetup { voice, host, brain, speech, socket, detector, attached: Some(attached), _temp: None }
}

#[tokio::test]
async fn resume_after_audio_started_takes_normal_barge_path() {
    let text = "A long first reply that is playing.";
    let setup = make_voice(
        vec![vec![ReplyItem::Clause(Clause { text: text.into() })]],
        false,
        None,
        "what is the weather",
        0.01,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(text, 2.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "reply started", || !setup.brain.reply_texts().is_empty()).await;
    until(Duration::from_secs(3), "half the clause played", || setup.socket.sent_bytes().len() >= 26).await;
    assert_eq!(setup.voice.lock().captions, vec!["what is the weather".to_owned()]);
    assert!(setup.voice.lock().last_turn.is_none());
    for _ in 0..22 {
        setup.socket.feed_audio(loud_frame());
    }
    until(Duration::from_secs(3), "barge-in", || {
        setup.brain.spoken_calls().iter().any(|(_, interrupted)| *interrupted)
    })
    .await;
    assert_eq!(setup.brain.retract_calls(), 0);
    assert_eq!(setup.voice.stats().get("turn.merge"), 0);
    assert_eq!(setup.brain.spoken_calls().last().cloned(), Some((text.to_owned(), true)));
    shutdown(setup).await;
}

#[tokio::test]
async fn delegated_handoff_held_then_sent_once_with_joined_text() {
    let brain = FakeBrain::new(
        vec![
            vec![ReplyItem::Delegated(Delegated {
                id: "d_old".into(),
                text: "partial weather question".into(),
                verbatim: "Can you tell me what's the".into(),
                ack: true,
            })],
            vec![ReplyItem::Delegated(Delegated {
                id: "d1".into(),
                text: "What is the weather in Bangalore?".into(),
                verbatim: "Can you tell me what's the weather in Bangalore?".into(),
                ack: true,
            })],
        ],
        true,
    );
    let setup = make_voice_with_brain(
        vec![],
        brain.clone(),
        Some(vec!["Can you tell me what's the", "weather in Bangalore?"]),
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "first reply in flight", || setup.brain.first_started.is_set()).await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "second fragment reply", || setup.brain.reply_texts().len() == 2).await;
    let joined = "Can you tell me what's the weather in Bangalore?";
    assert_eq!(setup.brain.reply_texts()[1], joined);
    assert_eq!(setup.brain.retract_calls(), 1);
    until(Duration::from_secs(2), "delegation registered", || {
        setup.voice.lock().pending_delegations == HashSet::from(["d1".to_owned()])
    })
    .await;
    assert!(setup.host.utterances().is_empty());
    assert!(setup.voice.lock().captions.is_empty());
    until(Duration::from_secs(4), "held handoff released", || !setup.host.utterances().is_empty()).await;
    assert_eq!(
        setup.host.utterances(),
        vec![(
            "d1".to_owned(),
            "Can you tell me what's the weather in Bangalore?".to_owned(),
            "What is the weather in Bangalore?".to_owned(),
        )]
    );
    assert_eq!(setup.voice.lock().captions, vec![joined.to_owned()]);
    assert_eq!(setup.host.transcripts(), vec![joined.to_owned()]);
    assert!(setup.host.utterances().iter().all(|(id, _, _)| id != "d_old"));
    until(Duration::from_secs(3), "turn timing", || setup.voice.lock().turn_timings.len() == 1).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(setup.host.utterances().len(), 1);
    shutdown(setup).await;
}

#[tokio::test]
async fn recording_records_one_voice_context_event_with_counts_and_hashes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let host = FakeHost::new(json!({"record_calls": true}));
    host.set_context("Likes tea.", "Warm soul.");
    let detector = FakeDetector::new();
    let speech = FakeSpeech::new("hello", None);
    let brain = FakeBrain::new(Vec::new(), false);
    let options = CascadeOptions {
        pace_s: 0.001,
        recorder_root: Some(temp.path().join("recordings")),
        brain: Some(Box::new(brain)),
        ..CascadeOptions::default()
    };
    let voice = CascadeVoice::with_options(
        Arc::new(host.clone()),
        Arc::new(speech),
        Box::new(detector),
        options,
    )
    .await
    .unwrap();
    voice.open().await.unwrap();
    voice.close("done").await;
    let root = temp.path().join("recordings");
    let dirs: Vec<_> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(dirs.len(), 1);
    let text = std::fs::read_to_string(dirs[0].join("events.jsonl")).unwrap();
    let events: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let contexts: Vec<&Value> = events.iter().filter(|event| event["event"] == "voice.context").collect();
    assert_eq!(contexts.len(), 1, "{events:?}");
    let context = contexts[0];
    assert_eq!(context["soul_chars"], json!("Warm soul.".chars().count()), "{context}");
    assert_eq!(context["memory_chars"], json!("Likes tea.".chars().count()), "{context}");
    assert_eq!(
        context["soul_sha256"],
        json!(crate::live::prompt::sha256_hex(b"Warm soul.")),
        "{context}"
    );
    assert_eq!(
        context["memory_sha256"],
        json!(crate::live::prompt::sha256_hex(b"Likes tea.")),
        "{context}"
    );
    assert!(host.instructions().is_empty());
}

#[tokio::test]
async fn recorder_writes_cascade_events() {
    let mut setup = make_recording_voice(
        vec![vec![
            ReplyItem::Clause(Clause { text: "Sure.".into() }),
            ReplyItem::Delegated(Delegated {
                id: "d7".into(),
                text: "do the thing".into(),
                verbatim: "please do the thing".into(),
                ack: false,
            }),
        ]],
        None,
        "please do the thing",
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "delegation", || !setup.host.utterances().is_empty()).await;
    until(Duration::from_secs(3), "reply played", || !setup.voice.bot_speaking()).await;
    setup.voice.speak("Done.", Some("d7"));
    setup.voice.turn_done(Some("d7"), true, None);
    until(Duration::from_secs(3), "announcement", || setup.brain.announce_count() == 1 && !setup.voice.bot_speaking())
        .await;
    setup.socket.disconnect();
    if let Some(task) = setup.attached.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    setup.voice.close("done").await;
    let root = setup._temp.as_ref().unwrap().path().join("recordings");
    let dirs: Vec<_> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(dirs.len(), 1);
    let dir = &dirs[0];
    assert!(dir.file_name().unwrap().to_string_lossy().ends_with("-cascade"));
    for name in ["input.wav", "output.wav", "events.jsonl"] {
        assert!(dir.join(name).exists(), "missing {name}");
    }
    let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let events: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let names: Vec<&str> = events.iter().map(|event| event["event"].as_str().unwrap()).collect();
    for required in [
        "call.start",
        "user.caption",
        "model.transcript",
        "delegation.request",
        "manager.say",
        "delegation.result",
        "turn.timing",
        "call.end",
    ] {
        assert!(names.contains(&required), "missing {required}");
    }
    assert_eq!(*names.last().unwrap(), "call.end");
    for name in ["input.wav", "output.wav"] {
        let bytes = std::fs::read(dir.join(name)).unwrap();
        let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
        let frames = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) / 2;
        assert_eq!(rate, 24_000);
        assert!(frames > 0);
    }
    let caption = events.iter().find(|event| event["event"] == "user.caption").unwrap();
    assert_eq!(caption["text"], "please do the thing");
    let request = events.iter().find(|event| event["event"] == "delegation.request").unwrap();
    assert_eq!(request["user_text"], "please do the thing");
    assert_eq!(request["hint"], "do the thing");
    let timing = events.iter().find(|event| event["event"] == "turn.timing").unwrap();
    assert!(timing["t_turn_end"].as_f64().unwrap() <= timing["t_stt_done"].as_f64().unwrap());
    assert!(timing["t_stt_done"].as_f64().unwrap() <= timing["t_first_token"].as_f64().unwrap());
    assert!(timing["t_first_token"].as_f64().unwrap() <= timing["t_first_audio_sent"].as_f64().unwrap());
}

#[tokio::test]
async fn vad_speech_and_tts_audio_reset_the_idle_clock() {
    let setup = make_voice(
        vec![vec![ReplyItem::Clause(Clause { text: "Hello there.".into() })]],
        false,
        None,
        "what is the weather",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "speech activity", || !setup.host.activity().is_empty()).await;
    assert!(setup.host.activity().iter().all(|call| call == "call_test"));
    until(Duration::from_secs(2), "reply audio", || !setup.voice.lock().replies.is_empty()).await;
    assert!(setup.host.activity().iter().filter(|call| *call == "call_test").count() >= 2);
    shutdown(setup).await;
}

#[tokio::test]
async fn echo_turn_during_playback_is_dropped_before_caption_reply_and_transcript() {
    let clause = "I'll check what's in your repos folder and see how things are set up there.";
    let setup = make_voice(
        vec![
            vec![ReplyItem::Clause(Clause { text: clause.into() })],
            vec![ReplyItem::Clause(Clause { text: "should never be spoken".into() })],
        ],
        false,
        Some(vec!["what time is it", "folder and see how things are set up there."]),
        "",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(clause, 5.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "reply started", || !setup.brain.reply_texts().is_empty()).await;
    until(Duration::from_secs(2), "reply audio sent", || !setup.voice.lock().echo.is_empty()).await;
    for _ in 0..3 {
        setup.socket.feed_audio(loud_frame());
    }
    setup.socket.feed_audio(quiet_frame());
    until(Duration::from_secs(3), "echo dropped", || setup.voice.stats().get("echo.dropped") >= 1).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(setup.brain.reply_texts(), vec!["what time is it".to_owned()]);
    assert!(setup.brain.prefills().is_empty());
    assert_eq!(setup.voice.lock().captions, vec!["what time is it".to_owned()]);
    assert_eq!(setup.host.transcripts(), vec!["what time is it".to_owned()]);
    assert!(setup.host.utterances().is_empty());
    assert_eq!(setup.brain.retract_calls(), 0);
    shutdown(setup).await;
}

#[tokio::test]
async fn echo_prefix_stripped_keeps_real_words_as_user_turn() {
    let clause = "I'll check what's in your repos folder and see how things are set up there.";
    let setup = make_voice(
        vec![
            vec![ReplyItem::Clause(Clause { text: clause.into() })],
            vec![ReplyItem::Clause(Clause { text: "Opening it now.".into() })],
        ],
        false,
        Some(vec!["what time is it", "folder and see how things are set up there, can you open it?"]),
        "",
        0.001,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(clause, 5.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "reply started", || !setup.brain.reply_texts().is_empty()).await;
    until(Duration::from_secs(2), "reply audio sent", || !setup.voice.lock().echo.is_empty()).await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "reply to remainder", || setup.brain.reply_texts().len() == 2).await;
    assert_eq!(setup.brain.reply_texts()[1], "can you open it?");
    until(Duration::from_secs(3), "remainder caption", || {
        setup.voice.lock().captions == vec!["what time is it".to_owned(), "can you open it?".to_owned()]
    })
    .await;
    assert_eq!(setup.host.transcripts(), vec!["what time is it".to_owned(), "can you open it?".to_owned()]);
    assert_eq!(setup.voice.stats().get("echo.stripped"), 1);
    assert_eq!(setup.voice.stats().get("echo.dropped"), 0);
    shutdown(setup).await;
}

#[tokio::test]
async fn echo_during_pending_delegation_leaves_it_intact_and_records_event() {
    let clause = "I'll check what's in your repos folder and see how things are set up there.";
    let echo_text = "folder and see how things are set up there.";
    let mut setup = make_recording_voice(
        vec![vec![
            ReplyItem::Clause(Clause { text: clause.into() }),
            ReplyItem::Delegated(Delegated {
                id: "d1".into(),
                text: "do the thing".into(),
                verbatim: "please do the thing".into(),
                ack: true,
            }),
        ]],
        Some(vec!["please do the thing", echo_text]),
        "",
    )
    .await;
    setup.speech.set_duration(clause, 5.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "delegation pending", || {
        setup.voice.pending_delegations() == 1 && setup.host.utterances().len() == 1
    })
    .await;
    until(Duration::from_secs(2), "reply playback entry", || !setup.voice.lock().echo.is_empty()).await;
    setup.voice.speak("It is sunny.", Some("d1"));
    assert_eq!(setup.voice.pending_delegations(), 1);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "echo dropped", || setup.voice.stats().get("echo.dropped") >= 1).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(setup.voice.pending_delegations(), 1);
    assert!(setup.brain.added().is_empty());
    assert_eq!(setup.brain.reply_texts(), vec!["please do the thing".to_owned()]);
    assert_eq!(setup.host.utterances().len(), 1);
    assert_eq!(setup.voice.lock().captions, vec!["please do the thing".to_owned()]);
    assert_eq!(setup.host.transcripts(), vec!["please do the thing".to_owned()]);
    setup.voice.turn_done(Some("d1"), true, None);
    until(Duration::from_secs(2), "pending result delivered", || setup.brain.added().len() == 1).await;
    assert_eq!(setup.brain.added(), vec![("d1".to_owned(), "It is sunny.".to_owned())]);
    setup.socket.disconnect();
    if let Some(task) = setup.attached.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    setup.voice.close("done").await;
    let root = setup._temp.as_ref().unwrap().path().join("recordings");
    let dirs: Vec<_> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(dirs.len(), 1);
    let text = std::fs::read_to_string(dirs[0].join("events.jsonl")).unwrap();
    let events: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let captions: Vec<_> = events.iter().filter(|event| event["event"] == "user.caption").collect();
    assert_eq!(captions.len(), 1);
    let echo = events.iter().find(|event| event["event"] == "echo.dropped").expect("echo.dropped event");
    assert_eq!(echo["text"], echo_text);
    assert!(echo["matched_text"].as_str().unwrap().contains("folder and see how things are set up there"));
    assert!(echo["delay"].as_f64().is_some());
}

#[tokio::test]
async fn short_yes_answer_during_playing_question_is_captioned_and_answered() {
    let question = "Delete the old file?";
    let setup = make_voice(
        vec![
            vec![ReplyItem::Clause(Clause { text: question.into() })],
            vec![ReplyItem::Clause(Clause { text: "Deleted.".into() })],
        ],
        false,
        Some(vec!["can you delete it", "yes"]),
        "",
        0.01,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(question, 2.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "question playing", || {
        setup.voice.bot_speaking() && setup.voice.lock().echo.last_clause_asks_question(setup.voice.now())
    })
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "answer reply", || setup.brain.reply_texts().len() == 2).await;
    assert_eq!(setup.brain.reply_texts()[1], "yes");
    until(Duration::from_secs(3), "yes caption", || {
        setup.voice.lock().captions == vec!["can you delete it".to_owned(), "yes".to_owned()]
    })
    .await;
    assert_eq!(setup.host.transcripts(), vec!["can you delete it".to_owned(), "yes".to_owned()]);
    assert_eq!(setup.voice.stats().get("backchannel.turn"), 0);
    shutdown(setup).await;
}

#[tokio::test]
async fn short_yeah_during_playing_statement_is_still_ignored_as_backchannel() {
    let statement = "I'll check what's in your repos folder.";
    let setup = make_voice(
        vec![
            vec![ReplyItem::Clause(Clause { text: statement.into() })],
            vec![ReplyItem::Clause(Clause { text: "should not be spoken".into() })],
        ],
        false,
        Some(vec!["what time is it", "yeah"]),
        "",
        0.01,
        json!({}),
        None,
        None,
    )
    .await;
    setup.speech.set_duration(statement, 2.0);
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(2), "statement playing", || {
        setup.voice.bot_speaking()
            && !setup.voice.lock().echo.is_empty()
            && !setup.voice.lock().echo.last_clause_asks_question(setup.voice.now())
    })
    .await;
    send_speech_sync(&setup.socket, 2);
    until(Duration::from_secs(3), "backchannel ignored", || setup.voice.stats().get("backchannel.turn") >= 1).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(setup.brain.reply_texts(), vec!["what time is it".to_owned()]);
    assert_eq!(setup.voice.lock().captions, vec!["what time is it".to_owned()]);
    assert_eq!(setup.host.transcripts(), vec!["what time is it".to_owned()]);
    shutdown(setup).await;
}
