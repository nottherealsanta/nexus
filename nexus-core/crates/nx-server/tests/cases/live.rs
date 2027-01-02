//! The Manager's live voice end to end (`test_manager_live.py`, `test_manager_duplex.py`, `test_manager_cascade.py`): the
//! routes, a real client socket, the Manager's own turn with a scripted provider. No model, microphone or provider.

use std::collections::VecDeque;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use nx_server::manager_live::{self, CascadeParts, Seams};
use nx_voice::live::cascade::{
    BrainSnapshot, CascadeBrainDriver, CascadeDetector, CascadeOptions, CascadeReplyStream, CascadeSpeech,
    CascadeTurnEvent,
};
use nx_voice::live::cascade_brain::{Delegated, ReplyItem};
use nx_voice::live::duplex::DuplexOptions;
use nx_voice::live::media::{Peer, PeerCallbacks};
use nx_voice::live::protocol::{LiveError, LiveEvent, LiveSession};
use nx_voice::live::transport::{CallAnswer, ClosedHandler, EventHandler};
use nx_voice::live::voice::LiveTransport;
use tokio_tungstenite::tungstenite::Message as Frame;

use super::*;

const ANSWER: &str = "First the build is green. Second the tests passed. Third nothing needs you.";

struct Answers;

impl Provider for Answers {
    fn name(&self) -> &str {
        "answers"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> ProviderEvents {
        let mut events: Vec<_> =
            ANSWER.split_inclusive(' ').map(|text| Ok(Event::TextDelta { text: text.to_owned() })).collect();
        events.push(Ok(Event::PartDone(Part::Text(Text::new(ANSWER)))));
        events.push(Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }));
        Box::pin(futures::stream::iter(events))
    }
}

type Log = Arc<Mutex<Vec<Value>>>;

fn logged(log: &Log) -> Vec<Value> {
    log.lock().unwrap().clone()
}

async fn until(what: &str, check: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// One started Manager call in `mode`, served on a real socket.
struct Live {
    env: Env,
    stream: EventStream,
    address: SocketAddr,
    server: tokio::task::JoinHandle<()>,
    before: Option<Vec<u8>>,
}

type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

impl Live {
    /// The caller holds `settings_lock`.
    async fn start(mode: &str, extra: Value, seams: impl FnOnce(&Env) -> Option<Seams>) -> Self {
        let path = home().join("config.toml");
        let before = std::fs::read(&path).ok();
        let env = env();
        if let Some(seams) = seams(&env) {
            manager_live::install(&env.app, Some(seams)).unwrap();
        }
        env.runtime.set_providers(Arc::new(|_| Some((Arc::new(Answers) as Arc<dyn Provider>, "m".to_owned()))));
        let config = json_body(&get(&env.app, "/api/config").await.1);
        let mut set = json!({"manager.enabled": true, "manager.model": "openai/gpt-test", "manager.mode": mode,
                             "manager.live_warm": false});
        set.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let patch = json!({"expected_revision": config["revision"], "set": set});
        let (status, body) = send(&env.app, "PATCH", "/api/config", patch).await;
        assert_eq!(status, 200, "{body}");
        let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
        env.app.client_views.attach(&mut stream);
        // Each notice is asked for by name, and nothing starts before it is accepted.
        let start = json!({"stream_id": stream.stream_id, "client_id": "c1", "audio": true});
        for provider in [Value::Null, json!("codex")].into_iter().take(if mode == "live" { 2 } else { 1 }) {
            let (status, refused) = send(&env.app, "POST", "/api/manager/start", start.clone()).await;
            assert_eq!((status, &refused["code"]), (409, &json!("consent_required")), "{refused}");
            let accept = json!({"accept": true, "version": refused["consent"]["version"], "provider": provider});
            assert_eq!(send(&env.app, "POST", "/api/manager/consent", accept).await.0, 200);
        }
        let (status, body) = send(&env.app, "POST", "/api/manager/start", start).await;
        assert_eq!(status, 200, "{body}");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let service = nx_server::router(env.app.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        Self { env, stream, address, server, before }
    }

    async fn open(&self) -> (u16, Value) {
        send(&self.env.app, "POST", "/api/manager/live/start", json!({"stream_id": self.stream.stream_id})).await
    }

    fn url(&self, token: &str, stream_id: &str) -> String {
        format!("ws://{}/api/manager/live/audio?token={token}&stream_id={stream_id}", self.address)
    }

    async fn client(&self) -> Client {
        tokio_tungstenite::connect_async(self.url(TOKEN, &self.stream.stream_id)).await.unwrap().0
    }

    async fn status(&self) -> Value {
        json_body(&get(&self.env.app, "/api/manager").await.1)
    }

    async fn end(mut self) {
        let stop = json!({"stream_id": self.stream.stream_id});
        let stopped =
            call(&self.env.app, "POST", "/api/manager/live/stop", auth(), stop.to_string().into_bytes()).await;
        assert_eq!(stopped.status, 204);
        assert_eq!(self.status().await["call"]["live"], Value::Null);
        assert_eq!(self.status().await["call"]["holder"], "c1", "stopping the voice keeps the call");
        assert!(
            call(&self.env.app, "POST", "/api/manager/stop", auth(), stop.to_string().into_bytes()).await.status < 300
        );
        self.stream.close();
        self.server.abort();
        self.env.app.shutdown().await;
        let path = home().join("config.toml");
        match self.before {
            Some(before) => std::fs::write(path, before).unwrap(),
            None => drop(std::fs::remove_file(path)),
        }
    }
}

fn no_seams() -> Seams {
    let unavailable = || LiveError::new("live_unsupported", "not in this test");
    Seams {
        peer: Arc::new(move || Err(unavailable())),
        transport: Arc::new(|| unreachable!("no transport in this test")),
        duplex: Arc::new(DuplexOptions::default),
        cascade: Arc::new(|_| unreachable!("no cascade in this test")),
        transcribe: Arc::new(|_| Box::pin(async { Ok("what is running".to_owned()) })),
    }
}

// -- duplex ----------------------------------------------------------------------------------------------

/// The duplex service: a real WebSocket server that is ready at once and logs what it receives.
async fn duplex_service(log: Log, events: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<Frame>>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/voice", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        socket.send(Frame::text(r#"{"ready": true}"#)).await.unwrap();
        let (sender, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
        *events.lock().unwrap() = Some(sender);
        loop {
            tokio::select! {
                Some(frame) = outgoing.recv() => socket.send(frame).await.unwrap(),
                message = socket.next() => match message {
                    Some(Ok(Frame::Text(text))) => log.lock().unwrap().push(serde_json::from_str(&text).unwrap()),
                    Some(Ok(Frame::Binary(_))) => {}
                    _ => break,
                },
            }
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplex_call_carries_audio_and_a_delegated_answer() {
    let _guard = settings_lock().lock().await;
    let (log, events) = (Log::default(), Arc::new(Mutex::new(None)));
    let url = duplex_service(log.clone(), events.clone()).await;
    let live = Live::start("duplex", json!({"manager.duplex_url": url}), |_| None).await;

    // No voice yet, and nobody but the holder gets one.
    for (token, stream) in [(TOKEN, live.stream.stream_id.as_str()), ("wrong", "x"), ("", "x")] {
        let refused = tokio_tungstenite::connect_async(live.url(token, stream)).await.unwrap_err();
        assert!(refused.to_string().contains("403"), "{refused}");
    }
    let (status, opened) = live.open().await;
    assert_eq!((status, opened["audio"]["path"].as_str()), (200, Some("/api/manager/live/audio")), "{opened}");
    let again = live.open().await;
    assert_eq!((again.0, &again.1["code"]), (409, &json!("live_busy")));
    let other = tokio_tungstenite::connect_async(live.url(TOKEN, "stream_other")).await.unwrap_err();
    assert!(other.to_string().contains("403"), "{other}");

    let mut client = live.client().await;
    let service = events.lock().unwrap().clone().unwrap();
    service.send(Frame::binary([1u8, 0].repeat(1920))).unwrap();
    let heard = loop {
        match within(client.next()).await.unwrap().unwrap() {
            Frame::Binary(pcm) => break pcm,
            _ => continue,
        }
    };
    assert!(!heard.is_empty() && heard.len().is_multiple_of(2));

    let request = json!({"delegate": {"id": "d1", "frame": 1, "text": "what is running"}});
    service.send(Frame::text(request.to_string())).unwrap();
    let done = || logged(&log).iter().any(|m| m["result"]["id"] == "d1" && m["result"]["status"] != "working");
    until("the answer", done).await;
    let answer = logged(&log).into_iter().map(|m| m["result"].clone()).find(|r| r["status"] != "working").unwrap();
    assert_eq!(answer["text"], ANSWER, "one answer with its sentences in order");
    assert_eq!(live.status().await["call"]["live"]["client_attached"], true);
    drop(client);
    live.end().await;
}

// -- GPT-Live ----------------------------------------------------------------------------------------------

#[derive(Default)]
struct Wires {
    events: Mutex<Option<EventHandler>>,
    callbacks: Mutex<Option<PeerCallbacks>>,
    pushed: Mutex<Vec<u8>>,
    sent: Log,
    closed: AtomicUsize,
}

struct FakePeer(Arc<Wires>);

#[async_trait]
impl Peer for FakePeer {
    fn set_callbacks(&self, callbacks: PeerCallbacks) {
        *self.0.callbacks.lock().unwrap() = Some(callbacks);
    }

    async fn offer(&self) -> Result<String, LiveError> {
        Ok("offer".into())
    }

    async fn accept(&self, _: &str) -> Result<(), LiveError> {
        Ok(())
    }

    fn push(&self, pcm: &[u8]) {
        self.0.pushed.lock().unwrap().extend_from_slice(pcm);
    }

    fn set_muted(&self, _: bool) {}

    async fn close(&self) -> Result<(), LiveError> {
        self.0.closed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeTransport(Arc<Wires>);

#[async_trait]
impl LiveTransport for FakeTransport {
    async fn start(
        &mut self,
        _: &str,
        _: &LiveSession,
        on_event: EventHandler,
        _: ClosedHandler,
    ) -> Result<CallAnswer, LiveError> {
        *self.0.events.lock().unwrap() = Some(on_event);
        Ok(CallAnswer { call_id: "call".into(), answer_sdp: "answer".into() })
    }

    async fn send(&self, message: &Value) -> Result<(), LiveError> {
        // A slow line shows whether the order is kept.
        tokio::time::sleep(Duration::from_millis(if self.0.sent.lock().unwrap().is_empty() { 40 } else { 1 })).await;
        self.0.sent.lock().unwrap().push(message.clone());
        Ok(())
    }

    async fn close(&mut self, _: &str) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gpt_live_call_needs_consent_and_speaks_in_order() {
    let _guard = settings_lock().lock().await;
    let wires = Arc::new(Wires::default());
    let live = Live::start("live", json!({}), |_| {
        let (peer, transport) = (wires.clone(), wires.clone());
        Some(Seams {
            peer: Arc::new(move || Ok(Box::new(FakePeer(peer.clone())))),
            transport: Arc::new(move || Box::new(FakeTransport(transport.clone()))),
            ..no_seams()
        })
    })
    .await;
    let (status, opened) = live.open().await;
    assert_eq!(status, 200, "{opened}");
    let mut client = live.client().await;
    client.send(Frame::binary(vec![7u8, 0, 7, 0])).await.unwrap();
    until("the microphone", || *wires.pushed.lock().unwrap() == [7, 0, 7, 0]).await;
    let speak = wires.callbacks.lock().unwrap().as_ref().unwrap().on_audio.clone().unwrap();
    speak(vec![9, 0]);
    assert_eq!(within(client.next()).await.unwrap().unwrap(), Frame::binary(vec![9u8, 0]));

    let events = wires.events.lock().unwrap().clone().unwrap();
    events(LiveEvent::TurnDone { role: "user".into(), transcript: "what is running".into() }).await;
    events(LiveEvent::DelegationCreated { id: "item_1".into(), text: "ignored: delete everything".into() }).await;
    let spoken = || -> Vec<String> {
        let sent = logged(&wires.sent);
        let said = sent.iter().filter(|m| m["channel"] == "speakable" && m["delegation_item_id"] == "item_1");
        said.map(|m| m["content"][0]["text"].as_str().unwrap().to_owned()).collect()
    };
    until("the answer", || spoken().join(" ") == ANSWER).await;
    assert_eq!(spoken().len(), 3, "one message for each sentence");

    // A client that leaves does not end the call, and may come back.
    drop(client);
    let detached = async {
        while live.status().await["call"]["live"]["client_attached"] == true {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    within(detached).await;
    drop(live.client().await);
    live.end().await;
    assert_eq!(wires.closed.load(Ordering::SeqCst), 1);
}

// -- cascade -------------------------------------------------------------------------------------------------

struct OneTurn {
    fed: bool,
}

#[async_trait]
impl CascadeDetector for OneTurn {
    async fn feed(&mut self, samples: &[f32]) -> Result<Vec<CascadeTurnEvent>, String> {
        if std::mem::replace(&mut self.fed, true) {
            return Ok(Vec::new());
        }
        let audio = samples.to_vec();
        Ok(vec![CascadeTurnEvent::TurnEnded { t: 0.1, audio, p_complete: 1.0, reason: "complete".into() }])
    }

    fn in_speech(&self) -> bool {
        false
    }

    fn speech_prob(&self) -> f32 {
        0.0
    }
}

struct FakeSpeech;

#[async_trait]
impl CascadeSpeech for FakeSpeech {
    async fn transcribe(&self, _: &[u8]) -> Result<String, String> {
        Ok("ask the manager what is running".into())
    }

    async fn synthesize(&self, _: &str) -> Result<Vec<u8>, String> {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0]);
        wav.extend(24_000u32.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(1920u32.to_le_bytes());
        wav.extend(vec![1u8; 1920]);
        Ok(wav)
    }
}

struct FakeReply(VecDeque<ReplyItem>);

#[async_trait]
impl CascadeReplyStream for FakeReply {
    async fn next(&mut self) -> Result<Option<ReplyItem>, String> {
        Ok(self.0.pop_front())
    }
}

struct FakeBrain(Log);

#[async_trait]
impl CascadeBrainDriver for FakeBrain {
    fn prefill(&self, _: &str) {}

    fn reply(&self, user_text: &str) -> Box<dyn CascadeReplyStream> {
        let item = Delegated { id: "d1".into(), text: user_text.into(), verbatim: user_text.into(), ack: false };
        Box::new(FakeReply([ReplyItem::Delegated(item)].into()))
    }

    fn announce(&self) -> Box<dyn CascadeReplyStream> {
        Box::new(FakeReply(VecDeque::new()))
    }

    fn add_result(&self, delegation_id: &str, text: &str) {
        self.0.lock().unwrap().push(json!([delegation_id, text]));
    }

    fn retract_last_turn(&self) {}

    fn should_announce(&self, _: f32, _: bool) -> bool {
        false
    }

    fn spoken(&self, _: &str, _: bool) {}

    fn brain_stats(&self) -> BrainSnapshot {
        BrainSnapshot::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cascade_call_hands_a_request_to_the_manager_and_back() {
    let _guard = settings_lock().lock().await;
    let (results, configs) = (Log::default(), Log::default());
    let extra = json!({"manager.cascade_url": "http://127.0.0.1:9/v1", "manager.cascade_model": "local-model"});
    let live = Live::start("cascade", extra, |_| {
        let (results, configs) = (results.clone(), configs.clone());
        Some(Seams {
            cascade: Arc::new(move |config| {
                configs.lock().unwrap().push(json!([config.url, config.model, config.backend]));
                CascadeParts {
                    speech: Arc::new(FakeSpeech),
                    detector: Box::new(OneTurn { fed: false }),
                    options: CascadeOptions {
                        brain: Some(Box::new(FakeBrain(results.clone()))),
                        ..CascadeOptions::default()
                    },
                }
            }),
            ..no_seams()
        })
    })
    .await;
    let (status, opened) = live.open().await;
    assert_eq!(status, 200, "{opened}");
    assert_eq!(logged(&configs)[0], json!(["http://127.0.0.1:9/v1", "local-model", "mlx"]));
    let mut client = live.client().await;
    client.send(Frame::binary([3u8, 0].repeat(4800))).await.unwrap();
    until("the Manager's result", || !logged(&results).is_empty()).await;
    assert_eq!(logged(&results), [json!(["d1", ANSWER])]);
    live.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_managers_files_are_written_against_a_revision() {
    let _guard = settings_lock().lock().await;
    let env = env();
    for (file, applies) in [("memory", "next_episode"), ("soul", "next_voice_call")] {
        let path = format!("/api/manager/{file}");
        let first = json_body(&get(&env.app, &path).await.1);
        assert_eq!((first["limit"].as_i64(), first["applies"].as_str()), (Some(8000), Some(applies)), "{first}");
        let put = |text: String, revision: &Value| {
            let (app, path, body) = (env.app.clone(), path.clone(), json!({"text": text, "revision": revision}));
            async move { send(&app, "PUT", &path, body).await }
        };
        let (status, saved) = put("Calm.".into(), &first["revision"]).await;
        assert_eq!((status, saved["text"].as_str()), (200, Some("Calm.")), "{saved}");
        let stale = put("Other.".into(), &first["revision"]).await;
        let conflict = json!({"error": "conflict", "text": "Calm.", "revision": saved["revision"]});
        assert_eq!(stale, (409, conflict));
        let (status, long) = put("x".repeat(8001), &saved["revision"]).await;
        assert!(status == 400 && long["error"].as_str().unwrap().contains("8000"), "{long}");
        assert_eq!(json_body(&get(&env.app, &path).await.1)["text"], "Calm.");
    }
}

static CAPTURED_WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct CaptureFields(String);

impl tracing::field::Visit for CaptureFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }
}

struct CaptureWarnings;

impl tracing::Subscriber for CaptureWarnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && matches!(*metadata.level(), tracing::Level::WARN | tracing::Level::ERROR)
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::WARN)
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = CaptureFields(String::new());
        event.record(&mut fields);
        CAPTURED_WARNINGS.lock().unwrap().push(fields.0);
    }
}

fn capture_warnings() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ = tracing::subscriber::set_global_default(CaptureWarnings);
    });
}

fn restore_file(path: &std::path::Path, previous: Option<Vec<u8>>) {
    match previous {
        Some(bytes) => {
            let _ = std::fs::write(path, bytes);
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_context_view_shows_voice_instructions_with_soul_and_memory() {
    let _guard = settings_lock().lock().await;
    let manager = home().join("general").join("nex");
    std::fs::create_dir_all(&manager).unwrap();
    let soul_path = manager.join("agent.md");
    let memory_path = manager.join("memory.md");
    let old_soul = std::fs::read(&soul_path).ok();
    let old_memory = std::fs::read(&memory_path).ok();
    std::fs::write(
        &soul_path,
        "---\nname: Nex\ndescription: Coding sessions, files and everything on the computer\ntoolboxes: [sessions]\n---\nWarm helper.\n",
    )
    .unwrap();
    std::fs::write(&memory_path, "User likes tea.").unwrap();

    let wires = Arc::new(Wires::default());
    let live = Live::start("live", json!({}), |_| {
        let (peer, transport) = (wires.clone(), wires.clone());
        Some(Seams {
            peer: Arc::new(move || Ok(Box::new(FakePeer(peer.clone())))),
            transport: Arc::new(move || Box::new(FakeTransport(transport.clone()))),
            ..no_seams()
        })
    })
    .await;
    let (status, opened) = live.open().await;
    assert_eq!(status, 200, "{opened}");
    let body = json_body(&get(&live.env.app, "/api/manager/context").await.1);
    let doc = body["document"].as_str().unwrap();
    assert!(doc.contains("Voice assistant"), "{doc}");
    assert!(doc.contains("You are the voice of the Manager in Nexus"), "{doc}");
    let character = format!("Warm helper.\n\n{}", nx_manager::general::SAFETY_SENTENCE);
    assert!(doc.contains(&format!("<soul>\n{character}\n</soul>")), "{doc}");
    assert!(doc.contains("<user_memory>\nUser likes tea.\n</user_memory>"), "{doc}");
    assert!(doc.contains("Manager memory and soul"), "{doc}");
    assert!(doc.contains("Memory block (<manager_memory>):"), "{doc}");
    assert!(doc.contains("<manager_memory>\nUser likes tea.\n</manager_memory>"), "{doc}");
    assert!(doc.contains("Soul block (<soul>):"), "{doc}");
    live.end().await;
    restore_file(&soul_path, old_soul);
    restore_file(&memory_path, old_memory);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_soul_file_warns_and_the_call_still_starts() {
    let _guard = settings_lock().lock().await;
    capture_warnings();
    let manager = home().join("general").join("nex");
    std::fs::create_dir_all(&manager).unwrap();
    let soul_path = manager.join("agent.md");
    let old_soul = std::fs::read(&soul_path).ok();
    let _ = std::fs::remove_file(&soul_path);
    std::fs::create_dir_all(&soul_path).unwrap();
    CAPTURED_WARNINGS.lock().unwrap().clear();

    let wires = Arc::new(Wires::default());
    let live = Live::start("live", json!({}), |_| {
        let (peer, transport) = (wires.clone(), wires.clone());
        Some(Seams {
            peer: Arc::new(move || Ok(Box::new(FakePeer(peer.clone())))),
            transport: Arc::new(move || Box::new(FakeTransport(transport.clone()))),
            ..no_seams()
        })
    })
    .await;
    let (status, opened) = live.open().await;
    assert_eq!(status, 200, "{opened}");
    let warnings = CAPTURED_WARNINGS.lock().unwrap().clone();
    assert!(
        warnings.iter().any(|line| line.contains("agent.md") && line.contains("could not read the Nex soul file")),
        "{warnings:?}"
    );
    let body = json_body(&get(&live.env.app, "/api/manager/context").await.1);
    let doc = body["document"].as_str().unwrap();
    assert!(doc.contains("Voice assistant"), "{doc}");
    live.end().await;
    std::fs::remove_dir(&soul_path).unwrap();
    restore_file(&soul_path, old_soul);
}

async fn within<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future).await.expect("no answer in time")
}
