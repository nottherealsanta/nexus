//! A fake runtime, event sink, view source and scripted provider for the Manager's service tests.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nx_manager::retrieval::Clock;
use nx_manager::service::{Call, ManagerService, ProviderLookup, VoiceError, VoiceFront};
use nx_manager::view::ViewSource;
use nx_types::*;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub fn no() -> CoreError {
    CoreError::Invalid("not in this test".into())
}

pub fn test_home() -> &'static std::path::Path {
    static HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().expect("temp home");
        let path = dir.keep();
        // Tests in this binary share one scratch home; never the real ~/.nexus.
        unsafe { std::env::set_var("NEXUS10_HOME", &path) };
        // The offline mock provider is development-only, as in the Python tests' provider table.
        unsafe { std::env::set_var("NEXUS10_DEV", "1") };
        path
    })
}

pub fn project(store: &nx_store::Store, dir: &std::path::Path, name: &str) -> nx_types::Project {
    let path = dir.join(name);
    std::fs::create_dir_all(&path).unwrap();
    store.db().project_for_path(&path.to_string_lossy(), Some(name), false).unwrap().0
}

pub struct TestSink {
    state: Mutex<SinkState>,
    observers: Mutex<Vec<Observer>>,
}

#[derive(Default)]
struct SinkState {
    events: Vec<Value>,
    subscribers: Vec<mpsc::UnboundedSender<Value>>,
    seq: i64,
}

impl TestSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::default(), observers: Mutex::default() })
    }

    pub fn events(&self) -> Vec<Value> {
        self.state.lock().unwrap().events.clone()
    }

    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.events().into_iter().filter(|e| e["type"] == kind).collect()
    }

    pub fn publish_now(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        self.publish(kind, data, to)
    }
}

impl EventSink for TestSink {
    fn publish(&self, kind: &str, data: Value, to: Publish) -> CoreResult<Value> {
        let mut state = self.state.lock().unwrap();
        state.seq += 1;
        let event = json!({
            "seq": state.seq,
            "type": kind,
            "session_id": to.session_id,
            "data": data,
            "id": if to.durable { Value::from(state.seq) } else { Value::Null },
        });
        state.events.push(event.clone());
        state.subscribers.retain(|sender| sender.send(event.clone()).is_ok());
        drop(state);
        for observer in self.observers.lock().unwrap().iter() {
            observer(kind, &data);
        }
        Ok(event)
    }

    fn deliver_stored(&self, _event: Value) {}

    fn subscribe(&self) -> futures::stream::BoxStream<'static, Value> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.state.lock().unwrap().subscribers.push(sender);
        Box::pin(futures::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|event| (event, receiver))
        }))
    }

    fn observe(&self, observer: Observer) {
        self.observers.lock().unwrap().push(observer);
    }
}

type ScriptFuture = Pin<Box<dyn Future<Output = Result<(), Value>> + Send>>;
#[allow(clippy::type_complexity)]
pub type Script = Arc<dyn Fn(Arc<FakeShared>, String, String) -> ScriptFuture + Send + Sync>;

pub struct FakeShared {
    pub store: nx_store::Store,
    pub sink: Arc<TestSink>,
    pub state: Arc<Mutex<FakeState>>,
}

#[derive(Default)]
pub struct FakeState {
    pub approvals: Vec<Approval>,
    pub replies: Vec<(String, String, bool, ReplyOptions)>,
    pub question_replies: Vec<QuestionReply>,
    pub questions: Vec<Value>,
    pub scripts: VecDeque<Script>,
    pub prompts: Vec<(String, String)>,
    pub prompt_calls: Vec<(String, String, PromptOptions)>,
    pub interrupts: Vec<(String, String)>,
    pub running: HashMap<String, tokio::task::JoinHandle<()>>,
    pub service: Option<std::sync::Weak<ManagerService>>,
    pub provider_lookup: Option<Arc<dyn ProviderLookup>>,
    pub events: Option<Arc<TestSink>>,
    pub unread: Vec<String>,
}

impl FakeShared {
    pub fn emit(&self, session_id: &str, kind: &str, data: Value) -> Result<Value, Value> {
        self.sink
            .publish(kind, data, Publish::session(session_id))
            .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))
    }

    pub fn message(&self, session_id: &str, role: Role, text: &str) -> Result<StoredMessage, Value> {
        let message = Message::new(role, vec![Part::Text(Text::new(text))]);
        let stored = self
            .store
            .db()
            .append_message(session_id, &message, None, &[])
            .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))?;
        self.emit(
            session_id,
            "message.added",
            json!({"message_id": stored.id, "role": role.as_str(),
                   "parts": [{"type": "text", "text": text}]}),
        )?;
        Ok(stored)
    }

    pub fn service(&self) -> Arc<ManagerService> {
        self.state.lock().unwrap().service.as_ref().and_then(|weak| weak.upgrade()).expect("service alive")
    }
}

pub struct FakeRuntime {
    pub shared: Arc<FakeShared>,
}

impl FakeRuntime {
    pub fn new(store: nx_store::Store, sink: Arc<TestSink>) -> Arc<Self> {
        let state = Arc::new(Mutex::new(FakeState::default()));
        Arc::new(Self { shared: Arc::new(FakeShared { store, sink, state }) })
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.shared.state.lock().unwrap()
    }

    pub fn push_script(&self, script: Script) {
        self.state().scripts.push_back(script);
    }

    pub fn events(&self) -> Arc<TestSink> {
        self.shared.sink.clone()
    }

    pub fn attach(&self, service: &Arc<ManagerService>) {
        self.state().service = Some(Arc::downgrade(service));
    }
}

#[async_trait]
impl CoreApi for FakeRuntime {
    fn events(&self) -> Arc<dyn EventSink> {
        self.shared.sink.clone()
    }
    fn project(&self, _id: &str) -> CoreResult<Project> {
        Err(no())
    }
    fn open_project(&self, _path: &str, _name: Option<&str>, _restore: bool) -> CoreResult<Project> {
        Err(no())
    }
    fn session(&self, _id: &str) -> CoreResult<Session> {
        Err(no())
    }
    fn root(&self, session: &Session) -> CoreResult<Session> {
        Ok(session.clone())
    }
    fn session_json(&self, _s: &Session, _b: Option<&Value>) -> CoreResult<Value> {
        Err(no())
    }
    fn check_agent(&self, _p: Option<&str>, _n: &str, _c: Option<bool>) -> CoreResult<()> {
        Err(no())
    }
    fn snapshot_for(&self, _s: &Session) -> CoreResult<Value> {
        Ok(json!({}))
    }
    fn sync_tool_definitions(&self, _s: &mut Value, _session: &Session) -> CoreResult<()> {
        Ok(())
    }
    fn plan_session(&self, _p: &Project, _f: NewSession) -> CoreResult<Value> {
        Err(no())
    }
    async fn create_session_ready(&self, _p: &Project, _f: NewSession, _b: Option<BeforeCreate>, _i: bool) -> CoreResult<Session> {
        Err(no())
    }
    async fn delete_session(&self, _id: &str, _d: bool) -> CoreResult<()> {
        Err(no())
    }
    fn archive_session(&self, _id: &str, _a: bool, _d: bool) -> CoreResult<Session> {
        Err(no())
    }
    fn archive_stale_sessions(&self, _o: f64, _n: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn archive_stale_sessions_async(&self, _o: f64, _n: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    fn prompt(&self, session_id: &str, text: &str, _o: PromptOptions) -> CoreResult<Value> {
        let script = self.state().scripts.pop_front();
        let user = Message::new(Role::User, vec![Part::Text(Text::new(text))]);
        self.shared.store.db().append_message(session_id, &user, None, &[])?;
        let turn = self.shared.store.db().start_turn(session_id, None, None, None, None, None)?;
        let turn_id = turn["id"].as_str().unwrap_or("trn").to_owned();
        self.state().prompts.push((session_id.to_owned(), text.to_owned()));
        self.state().prompt_calls.push((session_id.to_owned(), text.to_owned(), _o));
        let shared = self.shared.clone();
        let sid = session_id.to_owned();
        let tid = turn_id.clone();
        let handle = tokio::spawn(async move {
            let outcome = match script {
                Some(script) => script(shared.clone(), sid.clone(), tid.clone()).await,
                None => Ok(()),
            };
            match outcome {
                Ok(()) => {
                    let _ = shared.store.db().finish_turn(&tid, "completed", 1, None);
                }
                Err(error) => {
                    let _ = shared.store.db().finish_turn(&tid, "failed", 1, Some(&error));
                }
            }
            let _ = shared.emit(
                &sid,
                "turn.ended",
                json!({"turn_id": tid, "status": "completed"}),
            );
        });
        self.state().running.insert(session_id.to_owned(), handle);
        Ok(json!({"turn_id": turn_id, "status": "started"}))
    }
    async fn interrupt(&self, session_id: &str, reason: &str) -> CoreResult<bool> {
        self.state().interrupts.push((session_id.to_owned(), reason.to_owned()));
        Ok(true)
    }
    fn running_sessions(&self) -> Vec<String> {
        self.state().running.keys().cloned().collect()
    }
    fn is_running(&self, session_id: &str) -> bool {
        self.state().running.contains_key(session_id)
    }
    async fn wait_turn(&self, session_id: &str) {
        let handle = self.state().running.remove(session_id);
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
    fn publish_message(&self, session_id: &str, stored: &StoredMessage) -> CoreResult<()> {
        let parts: Vec<Value> = stored
            .message
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) => Some(json!({"type": "text", "text": text.text})),
                _ => None,
            })
            .collect();
        self.shared
            .emit(
                session_id,
                "message.added",
                json!({"message_id": stored.id, "role": stored.message.role.as_str(), "parts": parts}),
            )
            .map(|_| ())
            .map_err(|error| CoreError::Internal(error.to_string()))
    }
    fn publish_turn_summary_sync(&self, _s: &str, _t: &str, _r: Option<&str>) -> CoreResult<()> {
        Ok(())
    }
    fn render_media(&self, m: Message, _model: &str) -> CoreResult<Message> {
        Ok(m)
    }
    async fn stop_cache_warmer(&self, _id: &str) {}
    fn spent_tokens(&self, _id: &str) -> CoreResult<i64> {
        Ok(0)
    }
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::default()
    }
    fn mutation_lifetime(&self) -> f64 {
        0.0
    }
    async fn approve(&self, _s: &str, _c: &ToolCall, _a: &Value, _l: bool) -> CoreResult<bool> {
        Ok(true)
    }
    fn approvals(&self) -> Vec<Approval> {
        self.state().approvals.clone()
    }
    fn reply(&self, session_id: &str, approval_id: &str, allow: bool, options: ReplyOptions) -> CoreResult<()> {
        let mut state = self.state();
        state.replies.push((session_id.to_owned(), approval_id.to_owned(), allow, options));
        state.approvals.retain(|a| a.id != approval_id);
        Ok(())
    }
    fn pending_questions(&self, session_id: Option<&str>) -> Vec<Value> {
        let state = self.state();
        state
            .questions
            .iter()
            .filter(|q| session_id.is_none_or(|s| q.get("session_id").and_then(Value::as_str) == Some(s)))
            .cloned()
            .collect()
    }
    fn reply_question(&self, session_id: &str, question_id: &str, answers: &Value, via: Option<&str>, heard: Option<&str>) -> CoreResult<()> {
        let mut state = self.state();
        state.question_replies.push((
            session_id.to_owned(),
            question_id.to_owned(),
            answers.clone(),
            via.map(str::to_owned),
            heard.map(str::to_owned),
        ));
        state.questions.retain(|q| q.get("id").and_then(Value::as_str) != Some(question_id));
        Ok(())
    }
    fn mark_question_resolved(&self, _q: &str, _o: &str) {}
    fn escalations(&self) -> BTreeMap<String, Vec<String>> {
        BTreeMap::new()
    }
    fn update_notify(&self, _r: BTreeMap<String, String>) {}
    fn finished_unread(&self) -> Option<Vec<String>> {
        Some(self.state().unread.clone())
    }
    fn mcp(&self) -> Arc<dyn McpApi> {
        Arc::new(NoMcp)
    }
    fn project_mcp(&self, _p: &Project) -> Arc<dyn McpApi> {
        Arc::new(NoMcp)
    }
    fn mcp_allowed(&self, _s: &Session) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn mcp_search(&self, _s: &str, _a: &Value) -> CoreResult<ToolOutput> {
        Err(no())
    }
    async fn mcp_call(&self, _s: &str, _a: &Value) -> CoreResult<ToolOutput> {
        Err(no())
    }
    async fn browser_call(&self, _s: &str, _t: &str, _a: Value, _c: Option<&str>) -> CoreResult<ToolOutput> {
        Err(no())
    }
}

pub struct NoMcp;

#[async_trait]
impl McpApi for NoMcp {
    fn names(&self, _enabled_only: bool) -> Vec<String> {
        Vec::new()
    }
    async fn connect_all(&self, _names: Vec<String>) -> CoreResult<Value> {
        Ok(json!({}))
    }
    fn check(&self, _name: &str) -> CoreResult<()> {
        Err(CoreError::Invalid("none".into()))
    }
    fn connection_state(&self, _name: &str) -> Option<Value> {
        None
    }
    fn listing_rows(&self, _names: &[String]) -> Vec<Value> {
        Vec::new()
    }
    fn listing(&self, _rows: &[Value], _full: bool, _max_listed: usize) -> String {
        String::new()
    }
    fn approval(&self, _target: &str) -> CoreResult<(String, bool)> {
        Err(CoreError::Invalid("none".into()))
    }
    async fn call(&self, _target: &str, _args: Value) -> CoreResult<Value> {
        Err(CoreError::Invalid("none".into()))
    }
}

pub type DetachCallback = Arc<dyn Fn(&str) + Send + Sync>;

pub struct FakeViews {
    streams: Mutex<HashMap<String, Value>>,
    detach: Mutex<Vec<DetachCallback>>,
}

impl FakeViews {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { streams: Mutex::default(), detach: Mutex::default() })
    }
    pub fn attach(&self, stream_id: &str) {
        self.streams.lock().unwrap().insert(stream_id.to_owned(), json!({"project": null, "session": null, "panel": null}));
    }
    pub fn detach(&self, stream_id: &str) {
        self.streams.lock().unwrap().remove(stream_id);
        let callbacks = self.detach.lock().unwrap().clone();
        for callback in callbacks {
            callback(stream_id);
        }
    }
    pub fn set_view(&self, stream_id: &str, view: Value) {
        self.streams.lock().unwrap().insert(stream_id.to_owned(), view);
    }
}

impl ViewSource for FakeViews {
    fn view_for(&self, stream_id: &str) -> Option<Value> {
        self.streams.lock().unwrap().get(stream_id).cloned()
    }
    fn has_stream(&self, stream_id: &str) -> bool {
        self.streams.lock().unwrap().contains_key(stream_id)
    }
    fn on_detach(&self, callback: DetachCallback) {
        self.detach.lock().unwrap().push(callback);
    }
}

pub struct FakeVoice {
    pub spoken: Mutex<Vec<(String, Option<String>)>>,
    pub done: Mutex<Vec<TurnDone>>,
    pub closed: Mutex<Vec<String>>,
    pub stopped: Mutex<u32>,
    pub opened: Mutex<Result<(), VoiceError>>,
    pub tier1: bool,
    pub undelegated: bool,
    pub pending: Mutex<usize>,
    pub pending_delegations: Mutex<usize>,
    pub farewell: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

pub type TurnDone = (Option<String>, bool, Option<String>);
pub type QuestionReply = (String, String, Value, Option<String>, Option<String>);

impl Default for FakeVoice {
    fn default() -> Self {
        Self {
            spoken: Mutex::default(),
            done: Mutex::default(),
            closed: Mutex::default(),
            stopped: Mutex::default(),
            opened: Mutex::new(Ok(())),
            tier1: false,
            undelegated: true,
            pending: Mutex::new(0),
            pending_delegations: Mutex::new(0),
            farewell: Mutex::new(None),
        }
    }
}

impl FakeVoice {
    pub fn new(tier1: bool) -> Arc<Self> {
        Arc::new(Self { tier1, ..Self::default() })
    }

    pub fn duplex(tier1: bool) -> Arc<Self> {
        Arc::new(Self { tier1, undelegated: false, ..Self::default() })
    }
}

#[async_trait]
impl VoiceFront for FakeVoice {
    async fn open(&self) -> Result<(), VoiceError> {
        self.opened.lock().unwrap().clone()
    }
    fn info(&self) -> Value {
        json!({"style": "fake", "pending": *self.pending.lock().unwrap()})
    }
    fn speak(&self, text: &str, delegation_id: Option<&str>) {
        self.spoken.lock().unwrap().push((text.to_owned(), delegation_id.map(str::to_owned)));
    }
    async fn stop_speaking(&self) {
        *self.stopped.lock().unwrap() += 1;
    }
    async fn close(&self, reason: &str) {
        self.closed.lock().unwrap().push(reason.to_owned());
    }
    fn turn_done(&self, delegation_id: Option<&str>, spoken: bool, error: Option<&str>) {
        self.done.lock().unwrap().push((delegation_id.map(str::to_owned), spoken, error.map(str::to_owned)));
    }
    fn stop_input(&self) {}
    async fn wait_farewell(&self) {
        let notify = self.farewell.lock().unwrap().clone();
        if let Some(notify) = notify {
            notify.notified().await;
        }
    }
    fn pending(&self) -> usize {
        *self.pending.lock().unwrap()
    }
    fn pending_delegations(&self) -> usize {
        *self.pending_delegations.lock().unwrap()
    }
    fn tier1(&self) -> bool {
        self.tier1
    }
    fn speaks_undelegated(&self) -> bool {
        self.undelegated
    }
}

/// Poll a condition until it holds; a ceiling only bounds a hang.
pub async fn until<F: FnMut() -> bool>(mut check: F, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if check() {
            return;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("{what} never became true");
}

pub fn make_service(
    runtime: Arc<FakeRuntime>,
    store: nx_store::Store,
    dir: &std::path::Path,
    views: Option<Arc<FakeViews>>,
) -> Arc<ManagerService> {
    let config = nx_config::ConfigFile::new(dir.join("config.toml"));
    let base = std::time::Instant::now();
    let clock: Clock = Arc::new(move || 1_780_000_000.0 + base.elapsed().as_secs_f64());
    let service = ManagerService::new_details(
        runtime.clone(),
        store,
        config,
        clock,
        views.map(|v| v as Arc<dyn ViewSource>),
    )
    .unwrap();
    runtime.attach(&service);
    service
}

pub fn write_config(dir: &std::path::Path, mode: &str, model: &str) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(
        dir.join("config.toml"),
        format!("[manager]\nenabled = true\nmodel = \"{model}\"\nmode = \"{mode}\"\n"),
    );
}

pub struct ScriptedProvider {
    pub events: Mutex<VecDeque<Vec<Event>>>,
    pub requests: Mutex<Vec<Request>>,
}

impl ScriptedProvider {
    pub fn new(responses: Vec<Vec<Event>>) -> Arc<Self> {
        Arc::new(Self { events: Mutex::new(responses.into()), requests: Mutex::default() })
    }

    pub fn text(text: &str) -> Vec<Event> {
        vec![
            Event::TextDelta { text: text.to_owned() },
            Event::Done { stop: Stop::EndTurn, response_id: None, detail: None },
        ]
    }
}

impl Provider for ScriptedProvider {
    fn name(&self) -> &str {
        "scripted"
    }
    fn body(&self, _request: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }
    fn stream(&self, request: Request) -> EventStream {
        self.requests.lock().unwrap().push(request);
        let events = self.events.lock().unwrap().pop_front().unwrap_or_default();
        Box::pin(futures::stream::iter(events.into_iter().map(Ok)))
    }
}

pub struct FixedLookup {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub error: Option<String>,
}

impl ProviderLookup for FixedLookup {
    fn provider_for(&self, _reference: &str) -> Result<(Arc<dyn Provider>, String), String> {
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok((self.provider.clone(), self.model.clone())),
        }
    }
}

pub fn assistant_events(text: &str) -> Script {
    let text = text.to_owned();
    Arc::new(move |shared, session, _turn| {
        let text = text.clone();
        Box::pin(async move {
            shared.emit(&session, "text_delta", json!({"text": text}))?;
            shared.message(&session, Role::Assistant, &text)?;
            Ok(())
        })
    })
}

pub fn silent_script() -> Script {
    Arc::new(|_shared, _session, _turn| Box::pin(async { Ok(()) }))
}

pub fn fail_script(kind: &str, message: &str) -> Script {
    let (kind, message) = (kind.to_owned(), message.to_owned());
    Arc::new(move |_shared, _session, _turn| {
        let (kind, message) = (kind.clone(), message.clone());
        Box::pin(async move { Err(json!({"kind": kind, "message": message})) })
    })
}

pub fn wait_script(before: &str, gate: Arc<tokio::sync::Notify>, after: &str) -> Script {
    let (before, after) = (before.to_owned(), after.to_owned());
    Arc::new(move |shared, session, _turn| {
        let (before, after, gate) = (before.clone(), after.clone(), gate.clone());
        Box::pin(async move {
            shared.emit(&session, "text_delta", json!({"text": before}))?;
            gate.notified().await;
            shared.emit(&session, "text_delta", json!({"text": after}))?;
            Ok(())
        })
    })
}

pub fn call_for(service: &Arc<ManagerService>) -> Call {
    service.with_state(|state| state.call.clone().expect("active call"))
}

pub fn wait_context() -> (tokio::runtime::Handle, Arc<tokio::sync::Notify>) {
    (tokio::runtime::Handle::current(), Arc::new(tokio::sync::Notify::new()))
}
