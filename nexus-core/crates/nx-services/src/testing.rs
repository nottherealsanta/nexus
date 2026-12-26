//! Test doubles: an in-memory event sink, a mock `CoreApi`, a scripted provider and a temp home.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use futures::stream;
use nx_store::Store;
use nx_types::{
    Approval, BeforeCreate, CancellationToken, CoreApi, CoreError, CoreResult, Event, EventSink,
    EventStream, McpApi, Message, NewSession as CoreNewSession, Observer, Part, Project, PromptOptions, Provider,
    ProviderError, Publish, ReplyOptions, Request, RetryPolicy, Role, Session, StoredMessage, Text, ToolCall,
    ToolOutput, Usage,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::OwnedMutexGuard;

use crate::util::{Clock, lock};

/// Tests that use `$NEXUS10_HOME` take this lock; the environment is process-wide.
pub static ENV_LOCK: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

/// A temporary `$NEXUS10_HOME`, restored on drop.
pub struct TestHome {
    pub dir: TempDir,
    pub home: std::path::PathBuf,
    previous: Option<String>,
    _guard: OwnedMutexGuard<()>,
}

impl TestHome {
    pub async fn new() -> Self {
        let guard = ENV_LOCK.clone().lock_owned().await;
        Self::locked(guard)
    }

    pub fn blocking() -> Self {
        let guard = ENV_LOCK.clone().blocking_lock_owned();
        Self::locked(guard)
    }

    fn locked(guard: OwnedMutexGuard<()>) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let previous = std::env::var("NEXUS10_HOME").ok();
        // SAFETY: ENV_LOCK serializes every reader and writer of the variable in this crate.
        unsafe { std::env::set_var("NEXUS10_HOME", &home) };
        Self { dir, home, previous, _guard: guard }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        // SAFETY: still holding ENV_LOCK.
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var("NEXUS10_HOME", value),
                None => std::env::remove_var("NEXUS10_HOME"),
            }
        }
    }
}

/// A bus that records and delivers events to observers synchronously.
#[derive(Default)]
pub struct TestEvents {
    pub events: Mutex<Vec<Value>>,
    observers: Mutex<Vec<Observer>>,
    seq: AtomicI64,
}

impl TestEvents {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn kinds(&self) -> Vec<String> {
        lock(&self.events).iter().map(|e| e["type"].as_str().unwrap_or_default().to_owned()).collect()
    }

    pub fn of_kind(&self, kind: &str) -> Vec<Value> {
        lock(&self.events).iter().filter(|e| e["type"] == kind).cloned().collect()
    }

    pub fn fire(&self, kind: &str, session_id: Option<&str>, data: Value) -> Value {
        self.publish(kind, data, Publish { session_id: session_id.map(str::to_owned), ..Publish::default() })
            .expect("publish")
    }
}

#[async_trait]
impl EventSink for TestEvents {
    fn publish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let event = json!({"seq": seq, "time": nx_base::time::now(), "type": kind, "session_id": to.session_id,
                           "data": data, "id": if to.durable { json!(seq) } else { Value::Null }});
        lock(&self.events).push(event.clone());
        let observers = lock(&self.observers).clone();
        for observer in observers {
            observer(kind, &event["data"]);
        }
        Ok(event)
    }

    fn deliver_stored(&self, event: Value) {
        self.fire(
            event["type"].as_str().unwrap_or_default(),
            event["session_id"].as_str(),
            event["data"].clone(),
        );
    }

    fn subscribe(&self) -> futures::stream::BoxStream<'static, Value> {
        Box::pin(stream::empty())
    }

    fn observe(&self, observer: Observer) {
        lock(&self.observers).push(observer);
    }
}

/// MCP servers and canned `CallToolResult`s.
#[derive(Default)]
pub struct TestMcp {
    pub servers: Mutex<HashSet<String>>,
    pub results: Mutex<HashMap<String, Value>>,
    pub calls: Mutex<Vec<(String, Value)>>,
}

impl TestMcp {
    pub fn with_server(self, name: &str) -> Self {
        lock(&self.servers).insert(name.to_owned());
        self
    }

    pub fn with_result(&self, target: &str, result: Value) {
        lock(&self.results).insert(target.to_owned(), result);
    }

    /// A successful text result.
    pub fn text_result(&self, target: &str, text: &str) {
        self.with_result(
            target,
            json!({"is_error": false, "content": [{"type": "text", "text": text}], "structured_content": null}),
        );
    }
}

#[async_trait]
impl McpApi for TestMcp {
    fn names(&self, _enabled_only: bool) -> Vec<String> {
        let mut names: Vec<String> = lock(&self.servers).iter().cloned().collect();
        names.sort();
        names
    }

    async fn connect_all(&self, _names: Vec<String>) -> CoreResult<Value> {
        Ok(json!({}))
    }

    fn check(&self, _name: &str) -> CoreResult<()> {
        Ok(())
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
        Ok(("read".into(), true))
    }

    async fn call(&self, target: &str, args: Value) -> CoreResult<Value> {
        lock(&self.calls).push((target.to_owned(), args));
        Ok(lock(&self.results).get(target).cloned().unwrap_or(Value::Null))
    }
}

/// State the mock runtime exposes to tests.
#[derive(Default)]
pub struct CoreState {
    pub prompts: Vec<(String, String, Option<String>)>,
    pub snapshots: HashMap<String, Value>,
    pub running: HashSet<String>,
    pub approvals: Vec<Approval>,
    pub questions: Vec<Value>,
    pub escalations: BTreeMap<String, Vec<String>>,
    pub spent: HashMap<String, i64>,
    pub stale: Vec<String>,
    pub agents: HashSet<String>,
    pub fail_create: Option<String>,
    pub fail_prompt: Option<String>,
    pub deleted: Vec<String>,
    pub published_messages: Vec<(String, StoredMessage)>,
    pub sync_calls: Vec<String>,
}

pub struct TestCore {
    pub store: Store,
    pub events: Arc<TestEvents>,
    pub mcp: Arc<TestMcp>,
    pub state: Mutex<CoreState>,
}

impl TestCore {
    pub fn new(store: Store, events: Arc<TestEvents>, mcp: Arc<TestMcp>) -> Arc<Self> {
        Arc::new(Self { store, events, mcp, state: Mutex::default() })
    }

    pub fn project(&self, id: &str) -> CoreResult<Project> {
        self.store
            .peek(|db| db.project(id))
            .map_err(|e| CoreError::Internal(e.to_string()))?
            .ok_or_else(|| CoreError::NotFound(format!("no project {id}")))
    }

    pub fn open_project(&self, path: &str) -> CoreResult<Project> {
        self.store
            .db()
            .project_for_path(path, None, false)
            .map(|(project, _)| project)
            .map_err(|e| CoreError::Internal(e.to_string()))
    }

    pub fn insert_session(&self, project: &Project, title: &str, fields: CoreNewSession) -> Session {
        let mut new = nx_store::NewSession::new(title, fields.agent.clone().unwrap_or_else(|| "build".into()));
        new.launched_by = fields.launched_by.unwrap_or_else(|| "user".into());
        new.kind = "user".into();
        if let Some(directory) = fields.directory {
            new.directory = Some(directory);
        }
        if let Some(model) = fields.model {
            new.model = model;
        }
        if let Some(parent) = fields.parent {
            new.parent = Some(parent);
        }
        if let Some(from) = fields.continued_from {
            new.continued_from = Some(from);
        }
        self.store.db().create_session(project, new).expect("session")
    }
}

#[async_trait]
impl CoreApi for TestCore {
    fn events(&self) -> Arc<dyn EventSink> {
        self.events.clone()
    }

    fn project(&self, project_id: &str) -> CoreResult<Project> {
        TestCore::project(self, project_id)
    }

    fn open_project(&self, path: &str, _name: Option<&str>, _restore: bool) -> CoreResult<Project> {
        TestCore::open_project(self, path)
    }

    fn session(&self, session_id: &str) -> CoreResult<Session> {
        self.store
            .peek(|db| db.session(session_id))
            .map_err(|e| CoreError::Internal(e.to_string()))?
            .ok_or_else(|| CoreError::NotFound(format!("no session {session_id}")))
    }

    fn root(&self, session: &Session) -> CoreResult<Session> {
        Ok(session.clone())
    }

    fn session_json(&self, session: &Session, _batch: Option<&Value>) -> CoreResult<Value> {
        let snapshot = self.store.peek(|db| db.snapshot(&session.id)).ok().flatten();
        let automation = snapshot.as_ref().map(|s| s["automation"].clone()).unwrap_or(Value::Null);
        Ok(json!({"id": session.id, "title": session.title, "automation": automation}))
    }

    fn check_agent(&self, _project_path: Option<&str>, name: &str, _child: Option<bool>) -> CoreResult<()> {
        if lock(&self.state).agents.contains(name) { Ok(()) } else { Err(CoreError::Invalid(format!("no agent {name}"))) }
    }

    fn snapshot_for(&self, session: &Session) -> CoreResult<Value> {
        Ok(self
            .store
            .peek(|db| db.snapshot(&session.id))
            .ok()
            .flatten()
            .or_else(|| lock(&self.state).snapshots.get(&session.id).cloned())
            .unwrap_or_else(|| json!({"agent": {}})))
    }

    fn sync_tool_definitions(&self, snapshot: &mut Value, session: &Session) -> CoreResult<()> {
        lock(&self.state).sync_calls.push(session.id.clone());
        snapshot["tools"] = json!([]);
        Ok(())
    }

    fn plan_session(&self, _project: &Project, fields: CoreNewSession) -> CoreResult<Value> {
        if fields.model.as_deref().is_some_and(|m| m.starts_with("bad/")) {
            return Err(CoreError::Invalid("unknown provider bad".into()));
        }
        Ok(json!({}))
    }

    async fn create_session_ready(
        &self,
        project: &Project,
        fields: CoreNewSession,
        _before_create: Option<BeforeCreate>,
        _inline: bool,
    ) -> CoreResult<Session> {
        if let Some(error) = lock(&self.state).fail_create.clone() {
            return Err(CoreError::Internal(error));
        }
        let title = fields.title.clone().unwrap_or_else(|| "session".into());
        Ok(self.insert_session(project, &title, fields))
    }

    async fn delete_session(&self, session_id: &str, _drop_inputs: bool) -> CoreResult<()> {
        lock(&self.state).deleted.push(session_id.to_owned());
        Ok(())
    }

    fn archive_session(&self, session_id: &str, archived: bool, _drop_inputs: bool) -> CoreResult<Session> {
        self.store
            .db()
            .set_tree_archived(session_id, archived)
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        self.session(session_id)
    }

    fn archive_stale_sessions(&self, _older_than: f64, _now: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(lock(&self.state).stale.clone())
    }

    async fn archive_stale_sessions_async(&self, _older_than: f64, _now: Option<f64>) -> CoreResult<Vec<String>> {
        self.archive_stale_sessions(0.0, None)
    }

    fn prompt(&self, session_id: &str, text: &str, options: PromptOptions) -> CoreResult<Value> {
        if let Some(error) = lock(&self.state).fail_prompt.clone() {
            return Err(CoreError::Invalid(error));
        }
        lock(&self.state).prompts.push((session_id.to_owned(), text.to_owned(), options.via.clone()));
        let message = Message::new(Role::User, vec![Part::Text(Text::new(text))]);
        self.store
            .db()
            .append_message(session_id, &message, options.via.as_deref(), &[])
            .map(|stored| serde_json::to_value(&stored.id).unwrap_or(Value::Null))
            .map_err(|e| CoreError::Internal(e.to_string()))
    }

    async fn interrupt(&self, session_id: &str, _reason: &str) -> CoreResult<bool> {
        Ok(lock(&self.state).running.remove(session_id))
    }

    fn running_sessions(&self) -> Vec<String> {
        let mut running: Vec<String> = lock(&self.state).running.iter().cloned().collect();
        running.sort();
        running
    }

    fn is_running(&self, session_id: &str) -> bool {
        lock(&self.state).running.contains(session_id)
    }

    async fn wait_turn(&self, _session_id: &str) {}

    fn publish_message(&self, session_id: &str, stored: &StoredMessage) -> CoreResult<()> {
        lock(&self.state).published_messages.push((session_id.to_owned(), stored.clone()));
        Ok(())
    }

    fn publish_turn_summary_sync(&self, _session_id: &str, _turn_id: &str, _recovery: Option<&str>) -> CoreResult<()> {
        Ok(())
    }

    fn render_media(&self, message: Message, _model: &str) -> CoreResult<Message> {
        Ok(message)
    }

    async fn stop_cache_warmer(&self, _session_id: &str) {}

    fn spent_tokens(&self, session_id: &str) -> CoreResult<i64> {
        Ok(lock(&self.state).spent.get(session_id).copied().unwrap_or(0))
    }

    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::default()
    }

    fn mutation_lifetime(&self) -> f64 {
        3600.0
    }

    async fn approve(&self, _session_id: &str, _call: &ToolCall, _args: &Value, _builtin_lsp: bool) -> CoreResult<bool> {
        Ok(false)
    }

    fn approvals(&self) -> Vec<Approval> {
        lock(&self.state).approvals.clone()
    }

    fn reply(&self, _session_id: &str, _approval_id: &str, _allow: bool, _options: ReplyOptions) -> CoreResult<()> {
        Ok(())
    }

    fn pending_questions(&self, _session_id: Option<&str>) -> Vec<Value> {
        lock(&self.state).questions.clone()
    }

    fn reply_question(
        &self,
        _session_id: &str,
        _question_id: &str,
        _answers: &Value,
        _via: Option<&str>,
        _heard: Option<&str>,
    ) -> CoreResult<()> {
        Ok(())
    }

    fn mark_question_resolved(&self, _question_id: &str, _outcome: &str) {}

    fn escalations(&self) -> BTreeMap<String, Vec<String>> {
        lock(&self.state).escalations.clone()
    }

    fn update_notify(&self, _reports: BTreeMap<String, String>) {}

    fn mcp(&self) -> Arc<dyn McpApi> {
        self.mcp.clone()
    }

    fn project_mcp(&self, _project: &Project) -> Arc<dyn McpApi> {
        self.mcp.clone()
    }

    fn mcp_allowed(&self, _session: &Session) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn mcp_search(&self, _session_id: &str, _args: &Value) -> CoreResult<ToolOutput> {
        Err(CoreError::Internal("not used in tests".into()))
    }

    async fn mcp_call(&self, _session_id: &str, _args: &Value) -> CoreResult<ToolOutput> {
        Err(CoreError::Internal("not used in tests".into()))
    }

    async fn browser_call(
        &self,
        _session_id: &str,
        _tool: &str,
        _args: Value,
        _call_id: Option<&str>,
    ) -> CoreResult<ToolOutput> {
        Err(CoreError::Internal("not used in tests".into()))
    }
}

/// A scripted model: each `stream` pops the next reply text.
pub struct TestProvider {
    pub replies: Mutex<VecDeque<String>>,
    pub requests: Mutex<Vec<Request>>,
}

impl TestProvider {
    pub fn new(replies: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.iter().map(|r| (*r).to_owned()).collect()),
            requests: Mutex::default(),
        })
    }

    pub fn set_replies(&self, replies: &[&str]) {
        *lock(&self.replies) = replies.iter().map(|r| (*r).to_owned()).collect();
    }
}

impl Provider for TestProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn body(&self, request: &Request) -> Result<Value, ProviderError> {
        Ok(json!({"instructions": request.instructions}))
    }

    fn stream(&self, request: Request) -> EventStream {
        lock(&self.requests).push(request);
        let reply = lock(&self.replies).pop_front().unwrap_or_else(|| "done".into());
        let events: Vec<Result<Event, ProviderError>> = vec![
            Ok(Event::TextDelta { text: reply.clone() }),
            Ok(Event::PartDone(Part::Text(Text::new(reply)))),
            Ok(Event::Done { stop: nx_types::Stop::EndTurn, response_id: None, detail: None }),
        ];
        Box::pin(stream::iter(events))
    }
}

/// A provider lookup answering `scripted/...` with `provider` and failing for `nope/...`.
pub fn provider_lookup(provider: Arc<TestProvider>) -> crate::ProviderLookup {
    Arc::new(move |model_ref: &str| {
        let (provider_id, model) = model_ref.split_once('/').unwrap_or(("scripted", model_ref));
        match provider_id {
            "scripted" => Ok((provider.clone() as Arc<dyn Provider>, model.to_owned())),
            "nope" => Err(ProviderError::new(format!("unknown provider {provider_id}"))),
            _ => Err(ProviderError::new(format!("unknown provider {provider_id}"))),
        }
    })
}

/// A clock tests move by hand.
#[derive(Clone)]
pub struct TestClock(pub Arc<Mutex<f64>>);

impl TestClock {
    pub fn new(now: f64) -> Self {
        Self(Arc::new(Mutex::new(now)))
    }

    pub fn advance(&self, seconds: f64) {
        *lock(&self.0) += seconds;
    }

    pub fn now(&self) -> f64 {
        *lock(&self.0)
    }

    pub fn clock(&self) -> Clock {
        let now = self.0.clone();
        Arc::new(move || *lock(&now))
    }
}

/// `tokio::time` is never slept on in tests; `yield_now` only drains ready tasks.
pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

#[allow(dead_code)]
pub fn usage_text(_: Usage) -> String {
    String::new()
}

#[allow(dead_code)]
pub fn unused(_: CancellationToken) {}
