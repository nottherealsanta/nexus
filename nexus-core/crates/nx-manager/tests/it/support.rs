//! A fake runtime, event sink, view source and scripted provider for the Manager's service tests.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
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

/// Serializes tests that read or write `<home>/general/nex/memory.md` or `agent.md` (the test binary shares one home).
pub async fn lock_home() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}

pub fn home_memory_path() -> std::path::PathBuf {
    test_home().join("general").join("nex").join("memory.md")
}

pub fn home_soul_path() -> std::path::PathBuf {
    test_home().join("general").join("nex").join("agent.md")
}

pub fn soul_file_text(body: &str) -> String {
    format!(
        "---\nname: Nex\ndescription: Coding sessions, files and everything on the computer\ntoolboxes: [sessions, computer, web, browser, connections, screen]\n---\n{body}\n"
    )
}

pub fn write_soul_body(body: &str) {
    let path = home_soul_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, soul_file_text(body)).unwrap();
}

pub fn soul_block(body: &str) -> String {
    format!("<soul>\n{}\n</soul>", nx_manager::general::character_text(body))
}

pub fn clear_home_files() {
    let _ = std::fs::remove_file(home_memory_path());
    let _ = std::fs::remove_file(home_soul_path());
}

pub fn first_user_text(store: &nx_store::Store, episode_id: &str) -> String {
    store
        .db()
        .messages(episode_id)
        .unwrap()
        .into_iter()
        .find(|message| message.message.role == Role::User)
        .map(|message| {
            message
                .message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        })
        .unwrap_or_default()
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

/// One response item from a scripted model: text to speak, or a tool call.
#[derive(Clone, Debug)]
pub enum PlanItem {
    Text(String),
    Call(String, Value),
}

impl PlanItem {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }

    pub fn call(name: impl Into<String>, args: Value) -> Self {
        Self::Call(name.into(), args)
    }
}

pub type PlanFuture = Pin<Box<dyn Future<Output = Vec<PlanItem>> + Send>>;
/// `Plan(said, step, messages)`: the scripted model's next response.
pub type Plan = Arc<dyn Fn(String, usize, Vec<Message>) -> PlanFuture + Send + Sync>;

pub fn plan_ready<F>(f: F) -> Plan
where
    F: Fn(String, usize, Vec<Message>) -> Vec<PlanItem> + Send + Sync + 'static,
{
    Arc::new(move |said, step, messages| {
        let items = f(said, step, messages);
        Box::pin(async move { items })
    })
}

fn plan_message_text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect()
}

/// A scripted model that reads `<user_said>` and counts its own assistant steps, like the Python `Script`.
pub fn plan_script(plan: Plan) -> Script {
    Arc::new(move |shared, session, _turn| {
        let plan = plan.clone();
        Box::pin(async move {
            let mut said = String::new();
            {
                let messages = shared
                    .store
                    .db()
                    .messages(&session)
                    .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))?;
                let mut found = false;
                for stored in messages.iter().rev() {
                    if stored.message.role != Role::User {
                        continue;
                    }
                    let text = plan_message_text(&stored.message);
                    if text.contains("<user_said") {
                        said = nx_manager::context::utterance_of(&text).unwrap_or(text);
                        found = true;
                        break;
                    }
                }
                if !found {
                    said.clear();
                }
            }
            let mut step = {
                let messages = shared
                    .store
                    .db()
                    .messages(&session)
                    .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))?;
                let mut index = None;
                for (i, stored) in messages.iter().enumerate() {
                    if stored.message.role == Role::User && plan_message_text(&stored.message).contains("<user_said") {
                        index = Some(i);
                    }
                }
                match index {
                    Some(i) => messages[i + 1..].iter().filter(|stored| stored.message.role == Role::Assistant).count(),
                    None => 0,
                }
            };
            loop {
                let messages: Vec<Message> = shared
                    .store
                    .db()
                    .messages(&session)
                    .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))?
                    .into_iter()
                    .map(|stored| stored.message)
                    .collect();
                let items = plan(said.clone(), step, messages).await;
                let mut calls: Vec<(String, String, Value)> = Vec::new();
                let mut texts: Vec<String> = Vec::new();
                for (index, item) in items.into_iter().enumerate() {
                    match item {
                        PlanItem::Text(text) => {
                            shared.emit(&session, "text_delta", json!({"text": text}))?;
                            texts.push(text);
                        }
                        PlanItem::Call(name, args) => {
                            calls.push((format!("c{step}_{index}"), name, args));
                        }
                    }
                }
                if calls.is_empty() {
                    if !texts.is_empty() {
                        shared.message(&session, Role::Assistant, &texts.join(""))?;
                    }
                    return Ok(());
                }
                let mut parts: Vec<Part> = texts.iter().map(|text| Part::Text(Text::new(text.clone()))).collect();
                for (id, name, args) in &calls {
                    parts.push(Part::ToolCall(ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: serde_json::to_string(args).unwrap_or_else(|_| "{}".into()),
                        ..Default::default()
                    }));
                }
                shared
                    .store
                    .db()
                    .append_message(&session, &Message::new(Role::Assistant, parts), None, &[])
                    .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))?;
                let svc = shared.service();
                for (id, name, args) in calls {
                    let result = svc.tools.call_output(&svc, &name, args, Some(&id)).await;
                    let (output, is_error) = match result {
                        Ok(output) => (output.text, false),
                        Err(error) => (error.0, true),
                    };
                    let part = ToolResult { call_id: id, output, is_error, ..Default::default() };
                    shared
                        .store
                        .db()
                        .append_message(&session, &Message::new(Role::Tool, vec![Part::ToolResult(part)]), None, &[])
                        .map_err(|error| json!({"kind": "internal", "message": error.to_string()}))?;
                }
                step += 1;
            }
        })
    })
}

pub struct FakeShared {
    pub store: nx_store::Store,
    pub sink: Arc<TestSink>,
    pub state: Arc<Mutex<FakeState>>,
}

#[derive(Default)]
pub struct FakeState {
    pub approvals: Vec<Approval>,
    pub replies: Vec<(String, String, bool, ReplyOptions)>,
    pub approve_calls: Vec<(String, String, Value, bool)>,
    pub approve_result: Option<bool>,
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
    pub worktrees: HashSet<String>,
    pub turn_aborts: HashMap<String, tokio::task::AbortHandle>,
    pub plan: Option<Plan>,
    pub browser_calls: Vec<(String, String, Value, Option<String>)>,
    pub browser_text: Option<String>,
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

    pub fn use_plan(&self, plan: Plan) {
        self.state().plan = Some(plan);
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
    fn open_project(&self, path: &str, name: Option<&str>, _restore: bool) -> CoreResult<Project> {
        let fallback = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("project");
        self.shared
            .store
            .db()
            .project_for_path(path, name.or(Some(fallback)), false)
            .map(|(project, _)| project)
            .map_err(|error| CoreError::Internal(error.to_string()))
    }
    fn session(&self, id: &str) -> CoreResult<Session> {
        self.shared
            .store
            .db()
            .session(id)
            .map_err(|error| CoreError::Internal(error.to_string()))?
            .ok_or_else(|| CoreError::NotFound(format!("no session {id}")))
    }
    fn root(&self, session: &Session) -> CoreResult<Session> {
        Ok(session.clone())
    }
    fn session_json(&self, session: &Session, _b: Option<&Value>) -> CoreResult<Value> {
        let active = self.state().worktrees.contains(&session.id);
        Ok(json!({
            "id": session.id, "project_id": session.project_id, "directory": session.directory,
            "title": session.title, "agent": session.agent, "kind": session.kind,
            "model": session.model, "children": [],
            "workspace": {"entry": false, "active": active},
        }))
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
    async fn create_session_ready(
        &self,
        project: &Project,
        fields: NewSession,
        _before: Option<BeforeCreate>,
        _interactive: bool,
    ) -> CoreResult<Session> {
        if fields.worktree {
            let path = project.path.clone();
            let valid = tokio::task::spawn_blocking(move || {
                std::process::Command::new("git")
                    .args(["-C", &path, "rev-parse", "--verify", "HEAD"])
                    .output()
                    .is_ok_and(|output| output.status.success())
            })
            .await
            .unwrap_or(false);
            if !valid {
                return Err(CoreError::Invalid(format!(
                    "{} is not a Git repository with a commit; start without a worktree",
                    project.path
                )));
            }
        }
        let worktree = fields.worktree;
        let mut new = nx_store::NewSession::new(
            fields.title.unwrap_or_else(|| "New session".into()),
            fields.agent.unwrap_or_else(|| "build".into()),
        );
        new.model = fields.model.unwrap_or_default();
        new.permission = fields.permission.unwrap_or_else(|| "ask".into());
        new.effort = fields.effort;
        new.parent = fields.parent;
        new.parent_call_id = fields.parent_call_id;
        new.launched_by = fields.launched_by.unwrap_or_else(|| "user".into());
        new.disabled_tools = fields.disabled_tools.unwrap_or_default();
        new.directory = Some(project.path.clone());
        new.continued_from = fields.continued_from;
        new.snapshot = Some(json!({"workspace": {"entry": false, "activated": worktree}}));
        let session = self
            .shared
            .store
            .db()
            .create_session(project, new)
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        if worktree {
            let notice = format!(
                "[Nexus notice: start in a worktree] The user asked for this session to work in a new Git worktree. \
                 Before you change anything, create one for this task with the `worktree` tool and move into it with \
                 `change_session_directory`. Do all of the work there.\nRepository: {}",
                project.path
            );
            let message = Message::new(Role::User, vec![Part::Text(Text::new(notice))]);
            self.shared
                .store
                .db()
                .append_message(&session.id, &message, None, &[])
                .map_err(|error| CoreError::Internal(error.to_string()))?;
            self.state().worktrees.insert(session.id.clone());
        }
        Ok(session)
    }
    async fn delete_session(&self, _id: &str, _d: bool) -> CoreResult<()> {
        Err(no())
    }
    fn archive_session(&self, id: &str, archived: bool, _drop_inputs: bool) -> CoreResult<Session> {
        self.shared
            .store
            .db()
            .set_tree_archived(id, archived)
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        self.session(id)
    }
    fn archive_stale_sessions(&self, _o: f64, _n: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn archive_stale_sessions_async(&self, _o: f64, _n: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    fn prompt(&self, session_id: &str, text: &str, options: PromptOptions) -> CoreResult<Value> {
        let kind =
            self.shared.store.db().session(session_id).ok().flatten().map(|session| session.kind).unwrap_or_default();
        let script = if kind == "manager" {
            let mut state = self.state();
            state.scripts.pop_front().or_else(|| state.plan.clone().map(plan_script))
        } else {
            None
        };
        let user = Message::new(Role::User, vec![Part::Text(Text::new(text))]);
        let stored = self.shared.store.db().append_message(session_id, &user, options.via.as_deref(), &[])?;
        let mut added = json!({
            "message_id": stored.id, "role": "user",
            "parts": [{"type": "text", "text": text}],
        });
        if let Some(via) = options.via.as_deref() {
            added["origin"] = json!(via);
        }
        let _ = self.shared.emit(session_id, "message.added", added);
        let turn = self.shared.store.db().start_turn(session_id, None, None, None, None, None)?;
        let turn_id = turn["id"].as_str().unwrap_or("trn").to_owned();
        self.state().prompts.push((session_id.to_owned(), text.to_owned()));
        self.state().prompt_calls.push((session_id.to_owned(), text.to_owned(), options));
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
            let _ = shared.emit(&sid, "turn.ended", json!({"turn_id": tid, "status": "completed"}));
            let mut state = shared.state.lock().unwrap();
            state.running.remove(&sid);
            state.turn_aborts.remove(&sid);
        });
        let abort = handle.abort_handle();
        {
            let mut state = self.state();
            state.running.insert(session_id.to_owned(), handle);
            state.turn_aborts.insert(session_id.to_owned(), abort);
        }
        Ok(json!({"turn_id": turn_id, "status": "busy"}))
    }
    async fn interrupt(&self, session_id: &str, reason: &str) -> CoreResult<bool> {
        self.state().interrupts.push((session_id.to_owned(), reason.to_owned()));
        let abort = self.state().turn_aborts.get(session_id).cloned();
        if let Some(abort) = abort.filter(|abort| !abort.is_finished()) {
            abort.abort();
            while !abort.is_finished() {
                tokio::task::yield_now().await;
            }
            let mut state = self.state();
            state.turn_aborts.remove(session_id);
            state.running.retain(|session, handle| session != session_id || !handle.is_finished());
            return Ok(true);
        }
        Ok(false)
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
        let mut state = self.state();
        state.turn_aborts.remove(session_id);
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
    async fn approve(&self, session_id: &str, call: &ToolCall, args: &Value, builtin_lsp: bool) -> CoreResult<bool> {
        let result = {
            let mut state = self.state();
            state.approve_calls.push((session_id.to_owned(), call.name.clone(), args.clone(), builtin_lsp));
            state.approve_result.unwrap_or(true)
        };
        Ok(result)
    }
    fn approvals(&self) -> Vec<Approval> {
        self.state().approvals.clone()
    }
    fn reply(&self, session_id: &str, approval_id: &str, allow: bool, options: ReplyOptions) -> CoreResult<()> {
        let state = self.state();
        let Some(entry) = state.approvals.iter().find(|a| a.id == approval_id && a.session_id == session_id) else {
            return Err(CoreError::NotFound(format!("no pending permission {approval_id}")));
        };
        let grant = entry.request.get("grant").and_then(Value::as_str).map(str::to_owned);
        let mut event = json!({
            "id": approval_id, "session_id": session_id,
            "outcome": if allow { "allowed" } else { "denied" }, "allow": allow,
        });
        if let Some(origin) = options.via.as_deref().filter(|origin| !origin.is_empty()) {
            event["origin"] = json!(origin);
            if let Some(heard) = options.heard.as_deref().filter(|heard| !heard.is_empty()) {
                event["heard"] = json!(heard.chars().take(500).collect::<String>());
            }
        }
        if options.scope == "session" {
            event["scope"] = json!("session");
            if let Some(grant) = &grant {
                event["grant"] = json!(grant);
            }
        }
        let note = options.note.trim();
        if !note.is_empty() {
            event["note"] = json!(note);
        }
        drop(state);
        let _ = self.shared.emit(session_id, "permission.replied", event);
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
    fn reply_question(
        &self,
        session_id: &str,
        question_id: &str,
        answers: &Value,
        via: Option<&str>,
        heard: Option<&str>,
    ) -> CoreResult<()> {
        let state = self.state();
        let request = state
            .questions
            .iter()
            .find(|q| q.get("id").and_then(Value::as_str) == Some(question_id))
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("no pending question {question_id}")))?;
        let questions = request.get("questions").and_then(Value::as_array).cloned().unwrap_or_default();
        let validated = nx_types::questions::validate_answers(&questions, answers)
            .map(Value::Array)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
        let mut event = json!({
            "id": question_id, "session_id": session_id,
            "call_id": request.get("call_id").cloned().unwrap_or(Value::Null),
            "outcome": "answered", "answers": validated,
        });
        if let Some(origin) = via.filter(|origin| !origin.is_empty()) {
            event["origin"] = json!(origin);
            if let Some(heard) = heard.filter(|heard| !heard.is_empty()) {
                event["heard"] = json!(heard.chars().take(500).collect::<String>());
            }
        }
        drop(state);
        let _ = self.shared.emit(session_id, "question.replied", event);
        let mut state = self.state();
        state.question_replies.push((
            session_id.to_owned(),
            question_id.to_owned(),
            validated,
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
    async fn browser_call(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        call_id: Option<&str>,
    ) -> CoreResult<ToolOutput> {
        let output = {
            let mut state = self.state();
            state.browser_calls.push((session_id.to_owned(), tool.to_owned(), args, call_id.map(str::to_owned)));
            state.browser_text.clone()
        };
        match output {
            Some(text) => Ok(ToolOutput::from(text)),
            None => Err(no()),
        }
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
        self.streams
            .lock()
            .unwrap()
            .insert(stream_id.to_owned(), json!({"project": null, "session": null, "panel": null}));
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
    let service =
        ManagerService::new_details(runtime.clone(), store, config, clock, views.map(|v| v as Arc<dyn ViewSource>))
            .unwrap();
    runtime.attach(&service);
    service
}

/// A full test harness around one isolated store, sink, views and Manager service.
pub struct TestRig {
    pub _dir: tempfile::TempDir,
    pub store: nx_store::Store,
    pub runtime: Arc<FakeRuntime>,
    pub sink: Arc<TestSink>,
    pub views: Arc<FakeViews>,
    pub service: Arc<ManagerService>,
    pub stream: String,
    pub clock_offset: Arc<Mutex<f64>>,
}

impl TestRig {
    pub fn new() -> Self {
        Self::with_config("duplex", "mock/manager_demo", true)
    }

    pub fn with_config(mode: &str, model: &str, enabled: bool) -> Self {
        test_home();
        let dir = tempfile::tempdir().unwrap();
        let store = nx_store::Store::open(dir.path().join("nexus.db")).unwrap();
        if enabled {
            write_config(dir.path(), mode, model);
        }
        let sink = TestSink::new();
        let runtime = FakeRuntime::new(store.clone(), sink.clone());
        let views = FakeViews::new();
        let stream = "stream_test".to_owned();
        views.attach(&stream);
        let config = nx_config::ConfigFile::new(dir.path().join("config.toml"));
        let clock_offset = Arc::new(Mutex::new(0.0));
        let offset = clock_offset.clone();
        let base = Instant::now();
        let clock: Clock = Arc::new(move || 1_780_000_000.0 + base.elapsed().as_secs_f64() + *offset.lock().unwrap());
        let service = ManagerService::new_details(
            runtime.clone(),
            store.clone(),
            config,
            clock,
            Some(views.clone() as Arc<dyn ViewSource>),
        )
        .unwrap();
        runtime.attach(&service);
        Self { _dir: dir, store, runtime, sink, views, service, stream, clock_offset }
    }

    pub fn project(&self, name: &str) -> nx_types::Project {
        project(&self.store, self._dir.path(), name)
    }

    pub fn advance_clock(&self, seconds: f64) {
        *self.clock_offset.lock().unwrap() += seconds;
    }

    pub fn seed(&self, project: &nx_types::Project, title: &str, user: &str, answer: &str) -> Session {
        let mut new = nx_store::NewSession::new(title, "build");
        new.model = "mock/hello".into();
        new.directory = Some(project.path.clone());
        let session = self.store.db().create_session(project, new).unwrap();
        let user_message = Message::new(Role::User, vec![Part::Text(Text::new(user))]);
        self.store.db().append_message(&session.id, &user_message, None, &[]).unwrap();
        let turn = self.store.db().start_turn(&session.id, None, None, None, None, None).unwrap();
        let answer_message = Message::new(Role::Assistant, vec![Part::Text(Text::new(answer))]);
        self.store.db().append_message(&session.id, &answer_message, None, &[]).unwrap();
        self.store.db().finish_turn(turn["id"].as_str().unwrap(), "completed", 1, None).unwrap();
        self.store.db().session(&session.id).unwrap().unwrap()
    }

    pub async fn start(&self) -> Result<Value, nx_manager::service::StartError> {
        self.service.start(&self.stream, "tui", true).await
    }

    pub fn say_async(&self, text: &str, source: &str) -> Result<Value, nx_manager::service::SayError> {
        self.service.say(&self.stream, &json!(text), &json!(source))
    }

    pub async fn say(&self, text: &str) -> Value {
        let result = self.say_async(text, "typed").unwrap();
        self.settle().await;
        result
    }

    pub async fn settle(&self) {
        until(
            || {
                !self.service.is_working()
                    && self.service.queue_len() == 0
                    && self.service.current_call().is_some_and(|call| call.phase == "idle")
            },
            "the Manager to settle",
        )
        .await
    }

    pub fn use_plan(&self, plan: Plan) {
        self.runtime.use_plan(plan);
    }

    pub fn pending_approval(&self, session: &Session, command: &str) -> String {
        let id = nx_store::new_id("per");
        let request = json!({
            "id": id, "session_id": session.id, "tool": "bash", "call_id": "c1",
            "args": {"command": command}, "grant": format!("bash: {command}"),
        });
        self.runtime.state().approvals.push(Approval { id: id.clone(), session_id: session.id.clone(), request });
        id
    }

    pub fn pending_question(&self, session: &Session, text: &str) -> String {
        let question = json!([{
            "id": "db",
            "question": text,
            "options": [{"id": "pg", "label": "Postgres"}, {"id": "lite", "label": "SQLite"}],
            "multiple": false,
            "allow_free_text": true,
        }]);
        self.add_question(session, question)
    }

    pub fn add_question(&self, session: &Session, questions: Value) -> String {
        let id = nx_store::new_id("qst");
        self.runtime.state().questions.push(json!({"id": id, "session_id": session.id, "questions": questions}));
        id
    }

    pub fn present(&self, item_id: &str, request: &Value) {
        let print = nx_manager::tools::fingerprint(request);
        self.service.with_state(|state| {
            state.presented.insert(item_id.to_owned(), (print, 0));
        });
    }

    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.sink.of(kind)
    }

    pub fn spoken(&self) -> Vec<String> {
        self.of("manager.speech")
            .into_iter()
            .filter_map(|event| event["data"]["text"].as_str().map(str::to_owned))
            .collect()
    }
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
