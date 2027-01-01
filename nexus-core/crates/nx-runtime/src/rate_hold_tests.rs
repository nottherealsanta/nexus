//! Rate-limit hold acceptance tests: scripted provider and injected time.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use nx_types::{
    CancellationToken, CoreError, Event, NewSession, Part, Phase, Provider, ProviderError, Request, RetryPolicy, Role,
    Session, Stop, Text, ToolCall,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::Runtime;
use crate::prompt::Prompt;
use crate::services::Services;

type Clock = Arc<Mutex<f64>>;
type Handler = Arc<dyn Fn(&Request) -> Reply + Send + Sync>;

enum Reply {
    Text(String),
    Fail { status: u16, retry_after: Option<f64> },
    Calls(Vec<(String, String, Value)>),
    Gated { started: Arc<Notify>, release: CancellationToken, text: String },
}

struct Scripted {
    handler: Handler,
    requests: Mutex<Vec<Request>>,
}

impl Scripted {
    fn new(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { handler: Arc::new(handler), requests: Mutex::default() })
    }
}

fn text_events(text: &str) -> Vec<Result<Event, ProviderError>> {
    let part = Part::Text(Text { text: text.into(), ..Text::default() });
    vec![
        Ok(Event::TextDelta { text: text.into() }),
        Ok(Event::PartDone(part)),
        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
    ]
}

fn call_events(calls: Vec<(String, String, Value)>) -> Vec<Result<Event, ProviderError>> {
    let mut events = Vec::new();
    for (id, name, arguments) in calls {
        let call = ToolCall { id, name, arguments: arguments.to_string(), origin: None, raw: None };
        events.push(Ok(Event::PartDone(Part::ToolCall(call))));
    }
    events.push(Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }));
    events
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(Value::Null)
    }
    fn stream(&self, request: Request) -> nx_types::EventStream {
        self.requests.lock().unwrap().push(request.clone());
        match (self.handler)(&request) {
            Reply::Text(text) => Box::pin(futures::stream::iter(text_events(&text))),
            Reply::Fail { status, retry_after } => {
                let error = ProviderError {
                    message: format!("scripted: HTTP {status}"),
                    status: Some(status),
                    phase: Phase::Stream,
                    retry_after,
                    ..ProviderError::default()
                };
                Box::pin(futures::stream::iter(vec![Err(error)]))
            }
            Reply::Calls(calls) => Box::pin(futures::stream::iter(call_events(calls))),
            Reply::Gated { started, release, text } => {
                let events = text_events(&text);
                let wait = async move {
                    started.notify_one();
                    release.cancelled().await;
                    futures::stream::iter(events)
                };
                Box::pin(futures::stream::once(wait).flatten())
            }
        }
    }
}

struct FakeServices {
    usage: Mutex<Option<Value>>,
    clock: Clock,
    refreshed: AtomicUsize,
    usage_gate: Mutex<Option<UsageGate>>,
}

struct UsageGate {
    started: Arc<Notify>,
    release: CancellationToken,
}

fn block_usage(services: &FakeServices) -> (Arc<Notify>, CancellationToken) {
    let started = Arc::new(Notify::new());
    let release = CancellationToken::new();
    *services.usage_gate.lock().unwrap() = Some(UsageGate { started: started.clone(), release: release.clone() });
    (started, release)
}

#[async_trait]
impl Services for FakeServices {
    fn start(&self) {}
    async fn stop(&self) {}
    async fn shutdown_manager(&self) {}
    fn manager_session_json(&self, _: &Session) -> Result<Value, CoreError> {
        Ok(json!({}))
    }
    fn automation_tag(&self, _: &str) -> Result<Option<Value>, CoreError> {
        Ok(None)
    }
    fn attention_peek(&self, _: &str) -> Option<Value> {
        None
    }
    fn attention_held(&self) -> HashSet<String> {
        HashSet::new()
    }
    fn validate_automation(&self, _: &str, _: &Value, _: &Value, _: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    async fn usage_snapshot(&self, max_age: f64) -> Option<Value> {
        let gate = self.usage_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.started.notify_one();
            gate.release.cancelled().await;
        }
        let mut snapshot = self.usage.lock().unwrap().clone()?;
        let now = *self.clock.lock().unwrap();
        let fetched = snapshot["fetched"].as_f64().unwrap_or(0.0);
        if now - fetched > max_age {
            self.refreshed.fetch_add(1, Ordering::SeqCst);
            snapshot["fetched"] = json!(now);
            *self.usage.lock().unwrap() = Some(snapshot.clone());
        }
        Some(snapshot)
    }
}

fn scripted_runtime(
    path: &std::path::Path,
    handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
) -> (Arc<Runtime>, Arc<Scripted>, Clock, Arc<FakeServices>) {
    let clock: Clock = Arc::new(Mutex::new(1_700_000_000.0));
    let provider = Scripted::new(handler);
    let (mut runtime, store) = {
        nx_store::prepare_database(path).unwrap();
        let store = nx_store::Store::open(path).unwrap();
        let bus = nx_store::bus::Bus::new(Some(store.clone()), 1000);
        let runtime = Runtime::new(store.clone(), bus).unwrap();
        (runtime, store)
    };
    let _ = store;
    if let Some(mutable) = Arc::get_mut(&mut runtime) {
        mutable.retry_policy = RetryPolicy { max_attempts: 1, base_delay: 0.01, max_wait: 0.01, max_elapsed: 0.1 };
    }
    runtime.state().hold_clock = Some(*clock.lock().unwrap());
    runtime.set_background_requests(false);
    let provider_for_runtime: Arc<dyn Provider> = provider.clone();
    runtime.set_providers(Arc::new(move |_| Some((provider_for_runtime.clone(), "scripted".into()))));
    let services = Arc::new(FakeServices {
        usage: Mutex::new(None),
        clock: clock.clone(),
        refreshed: AtomicUsize::default(),
        usage_gate: Mutex::new(None),
    });
    runtime.set_services(services.clone());
    (runtime, provider, clock, services)
}

fn runtime_on_store(
    store: &nx_store::Store,
    handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
    clock: Clock,
    usage: Option<Value>,
) -> (Arc<Runtime>, Arc<Scripted>, Arc<FakeServices>) {
    let provider = Scripted::new(handler);
    let bus = nx_store::bus::Bus::new(Some(store.clone()), 1000);
    let mut runtime = Runtime::new(store.clone(), bus).unwrap();
    if let Some(mutable) = Arc::get_mut(&mut runtime) {
        mutable.retry_policy = RetryPolicy { max_attempts: 1, base_delay: 0.01, max_wait: 0.01, max_elapsed: 0.1 };
    }
    runtime.state().hold_clock = Some(*clock.lock().unwrap());
    runtime.set_background_requests(false);
    let provider_for_runtime: Arc<dyn Provider> = provider.clone();
    runtime.set_providers(Arc::new(move |_| Some((provider_for_runtime.clone(), "scripted".into()))));
    let services = Arc::new(FakeServices {
        usage: Mutex::new(usage),
        clock,
        refreshed: AtomicUsize::default(),
        usage_gate: Mutex::new(None),
    });
    runtime.set_services(services.clone());
    (runtime, provider, services)
}

fn set_now(runtime: &Runtime, clock: &Clock, at: f64) {
    *clock.lock().unwrap() = at;
    runtime.state().hold_clock = Some(at);
}

fn wake(runtime: &Runtime) {
    runtime.rate_hold_wake.notify_one();
}

fn open(root: &Arc<Runtime>, dir: &tempfile::TempDir) -> nx_types::Project {
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    root.open_project(&work.to_string_lossy(), None, false).unwrap()
}

fn root_session(root: &Arc<Runtime>, project: &nx_types::Project) -> Session {
    let fields = NewSession {
        title: Some("root".into()),
        model: Some("codex/scripted".into()),
        permission: Some("allow".into()),
        agent: Some("orchestrate".into()),
        ..NewSession::default()
    };
    root.create_session(project, &fields, None, None).unwrap()
}

fn plain_session(root: &Arc<Runtime>, project: &nx_types::Project, launched_by: &str) -> Session {
    let fields = NewSession {
        title: Some("root".into()),
        model: Some("codex/scripted".into()),
        permission: Some("allow".into()),
        agent: Some("build".into()),
        launched_by: Some(launched_by.into()),
        ..NewSession::default()
    };
    root.create_session(project, &fields, None, None).unwrap()
}

trait Ready {
    type Out;
    fn ready(self) -> Option<Self::Out>;
}

impl Ready for bool {
    type Out = ();
    fn ready(self) -> Option<()> {
        self.then_some(())
    }
}

impl<T> Ready for Option<T> {
    type Out = T;
    fn ready(self) -> Option<T> {
        self
    }
}

async fn until<T: Ready>(mut ready: impl FnMut() -> T) -> T::Out {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(value) = ready().ready() {
                return value;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition timed out")
}

fn is_root(request: &Request, root: &str) -> bool {
    request.thread_id.as_deref() == Some(root)
}

fn user_text(request: &Request) -> String {
    request
        .messages
        .iter()
        .rev()
        .filter(|message| message.role == Role::User)
        .flat_map(|message| message.parts.iter())
        .filter_map(|part| match part {
            Part::Text(Text { text, .. }) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn all_user_texts(request: &Request) -> Vec<String> {
    request
        .messages
        .iter()
        .filter(|message| message.role == Role::User)
        .map(|message| {
            message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(Text { text, .. }) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

fn root_requests(provider: &Arc<Scripted>, root: &str) -> Vec<Request> {
    provider.requests.lock().unwrap().iter().filter(|request| is_root(request, root)).cloned().collect()
}

fn turns(runtime: &Runtime, session: &str) -> usize {
    runtime.store.db().turns_for_session(session).unwrap().len()
}

fn report_messages(runtime: &Runtime, session: &str) -> Vec<String> {
    runtime
        .store
        .db()
        .messages(session)
        .unwrap()
        .into_iter()
        .map(|stored| stored.message)
        .filter(|message| message.role == Role::User)
        .map(|message| {
            message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(Text { text, .. }) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .filter(|text| text.contains("[Notification: sub agent finished]"))
        .collect()
}

fn rate_hold_events(runtime: &Runtime, session: &str) -> Vec<Value> {
    runtime
        .store
        .db()
        .events(session, 0, 1000, None)
        .unwrap()
        .into_iter()
        .filter(|event| event["type"] == "session.rate_hold")
        .map(|event| event["data"].clone())
        .collect()
}

fn hold_of(runtime: &Runtime, session: &str) -> Option<nx_store::rate_holds::Hold> {
    runtime.rate_holds().get(session).unwrap()
}

async fn wait_children(runtime: &Runtime, root: &str, count: usize) -> Vec<Session> {
    until(|| {
        let children = runtime.store.db().children(root, "include").unwrap();
        (children.len() == count).then_some(children)
    })
    .await
}

fn three_children() -> Reply {
    let calls = (1..=3)
        .map(|n| {
            (
                format!("c{n}"),
                "session".to_owned(),
                json!({"agent": "build", "prompt": format!("work-{n}"), "wait": false}),
            )
        })
        .collect();
    Reply::Calls(calls)
}

fn passing(text: &str) -> Reply {
    Reply::Gated {
        started: Arc::new(Notify::new()),
        release: {
            let token = CancellationToken::new();
            token.cancel();
            token
        },
        text: text.into(),
    }
}

/// A held root with three running children: they finish, nothing runs before due, then one turn with the reports.
#[tokio::test]
async fn rate_hold_defers_three_child_reports_until_due_then_one_resume_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let releases = Arc::new(Mutex::new(Vec::<(usize, CancellationToken)>::new()));
    let (runtime, provider, clock, _services) = scripted_runtime(&path, {
        let (slot, releases) = (slot.clone(), releases.clone());
        move |request| {
            let root = slot.lock().unwrap().clone();
            if root.as_deref().is_some_and(|root| is_root(request, root)) {
                let text = user_text(request);
                if text.contains("[Nexus notice: rate limit]") {
                    return Reply::Text("resumed".into());
                }
                if text.contains("Sub agent") || text.contains("tool_result") {
                    return Reply::Fail { status: 429, retry_after: Some(5.0) };
                }
                if request.messages.iter().any(|m| m.parts.iter().any(|p| matches!(p, Part::ToolResult(_)))) {
                    return Reply::Fail { status: 429, retry_after: Some(5.0) };
                }
                return three_children();
            }
            let text = user_text(request);
            for (n, answer) in [(1, "answer-one"), (2, "answer-two"), (3, "answer-three")] {
                if text.contains(&format!("work-{n}")) {
                    let token = CancellationToken::new();
                    releases.lock().unwrap().push((n, token.clone()));
                    return Reply::Gated { started: Arc::new(Notify::new()), release: token, text: answer.into() };
                }
            }
            Reply::Text("unexpected".into())
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let t0 = *clock.lock().unwrap();
    let hold = hold_of(&runtime, &root.id).unwrap();
    assert_eq!(hold.due, Some(t0 + 120.0));
    assert_eq!(hold.attempts, 0);
    assert_eq!(hold.created, t0);
    assert_eq!(hold.reason, "rate_limit");
    assert_eq!(hold.model, "codex/scripted");
    let events = rate_hold_events(&runtime, &root.id);
    assert_eq!(
        events,
        vec![json!({"held": true, "until": t0 + 120.0, "model": "codex/scripted", "reason": "rate_limit"})]
    );
    let json = runtime.session_json(&root).unwrap();
    assert_eq!(json["rate_hold"], json!({"until": t0 + 120.0, "model": "codex/scripted", "reason": "rate_limit"}));

    wait_children(&runtime, &root.id, 3).await;
    let children = runtime.store.db().children(&root.id, "include").unwrap();
    until(|| (releases.lock().unwrap().len() == 3).then_some(())).await;
    // Children finish one by one while held: their reports stay deferred in arrival order.
    for n in 1..=3 {
        let token = releases.lock().unwrap().iter().find(|(child, _)| *child == n).unwrap().1.clone();
        token.cancel();
        until(|| (runtime.state().deferred_reports.get(&root.id).map(Vec::len) == Some(n)).then_some(())).await;
    }
    let root_turns = turns(&runtime, &root.id);
    let root_requests_before = root_requests(&provider, &root.id).len();
    assert_eq!(root_turns, 1);
    assert!(report_messages(&runtime, &root.id).is_empty(), "held reports must not be appended yet");

    // Before due: nothing resumes.
    set_now(&runtime, &clock, t0 + 119.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), root_turns);
    assert_eq!(root_requests(&provider, &root.id).len(), root_requests_before);

    // At due: one turn with the three reports in arrival order, then the notice.
    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    until(|| {
        (turns(&runtime, &root.id) == 2 && root_requests(&provider, &root.id).len() == root_requests_before + 1)
            .then_some(())
    })
    .await;
    until(|| {
        runtime
            .store
            .db()
            .messages(&root.id)
            .unwrap()
            .iter()
            .any(|m| m.message.parts.iter().any(|p| matches!(p, Part::Text(t) if t.text.contains("resumed"))))
            .then_some(())
    })
    .await;
    let requests = root_requests(&provider, &root.id);
    let resume = requests.last().unwrap();
    let texts = all_user_texts(resume);
    let position = |needle: &str| {
        texts.iter().position(|text| text.contains(needle)).unwrap_or_else(|| panic!("missing {needle}: {texts:?}"))
    };
    let notice = position("[Nexus notice: rate limit]");
    let left = texts.iter().position(|text| text.contains("The provider limit that stopped the last turn should be over. Continue the task; reports that arrived meanwhile are above.")).unwrap();
    assert_eq!(notice, left);
    for needle in ["answer-one", "answer-two", "answer-three"] {
        assert!(position(needle) < notice, "{needle} must be above the notice: {texts:?}");
    }
    assert!(
        texts.iter().position(|text| text.contains("answer-one")).unwrap()
            < texts.iter().position(|text| text.contains("answer-two")).unwrap()
    );
    assert!(
        texts.iter().position(|text| text.contains("answer-two")).unwrap()
            < texts.iter().position(|text| text.contains("answer-three")).unwrap()
    );
    assert_eq!(report_messages(&runtime, &root.id).len(), 3);
    assert_eq!(hold_of(&runtime, &root.id), None);
    let json = runtime.session_json(&root).unwrap();
    assert!(json.get("rate_hold").is_none());
    let held_events = rate_hold_events(&runtime, &root.id);
    assert_eq!(held_events.len(), 2);
    assert_eq!(held_events[1]["held"], false);
    assert_eq!(held_events[1]["until"], Value::Null);
    // A later timer wake starts nothing more.
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), 2);
    let _ = children;
    runtime.shutdown().await;
}

async fn first_hold_due(path: &std::path::Path, reply: Reply, usage: Option<Value>) -> (Option<f64>, usize) {
    let dir = tempfile::tempdir().unwrap();
    let _ = path;
    let path = dir.path().join("nexus.db");
    let reply = Arc::new(Mutex::new(Some(reply)));
    let (runtime, _provider, _clock, services) =
        scripted_runtime(&path, move |_| reply.lock().unwrap().take().unwrap_or(Reply::Text("after".into())));
    if let Some(usage) = usage {
        *services.usage.lock().unwrap() = Some(usage);
    }
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let hold = hold_of(&runtime, &root.id).unwrap();
    let refreshed = services.refreshed.load(Ordering::SeqCst);
    runtime.shutdown().await;
    (hold.due, refreshed)
}

/// Due time from Retry-After, then the usage snapshot (refreshed once when old), then the unknown backoff.
#[tokio::test]
async fn rate_hold_due_from_retry_after_usage_snapshot_and_backoff() {
    let t0 = 1_700_000_000.0;
    let usage = |resets_at: f64, fetched: f64, used: f64| {
        json!({"fetched": fetched, "providers": [{"id": "codex", "base": "codex", "label": "Codex",
            "windows": [{"label": "5h", "used_percent": used, "resets_at": resets_at}, {"label": "week", "used_percent": 10.0, "resets_at": resets_at + 86_400.0}]}]})
    };
    let scratch = tempfile::tempdir().unwrap();

    let (due, refreshed) =
        first_hold_due(&scratch.path().join("a.db"), Reply::Fail { status: 429, retry_after: Some(120.0) }, None).await;
    assert_eq!(due, Some(t0 + 120.0 + 30.0));
    assert_eq!(refreshed, 0);

    let stale = usage(t0 + 900.0, t0 - 600.0, 100.0);
    let (due, refreshed) =
        first_hold_due(&scratch.path().join("b.db"), Reply::Fail { status: 429, retry_after: Some(5.0) }, Some(stale))
            .await;
    assert_eq!(due, Some(t0 + 900.0 + 30.0), "a short Retry-After is ignored; the used window's reset is used");
    assert_eq!(refreshed, 1, "an old snapshot is refreshed once");

    let fresh = usage(t0 + 900.0, t0, 100.0);
    let (due, refreshed) =
        first_hold_due(&scratch.path().join("c.db"), Reply::Fail { status: 429, retry_after: None }, Some(fresh)).await;
    assert_eq!(due, Some(t0 + 900.0 + 30.0));
    assert_eq!(refreshed, 0, "a fresh snapshot is not refreshed");

    let not_used = usage(t0 + 900.0, t0, 50.0);
    let (due, _refreshed) =
        first_hold_due(&scratch.path().join("d.db"), Reply::Fail { status: 429, retry_after: None }, Some(not_used))
            .await;
    assert_eq!(due, Some(t0 + 120.0), "no used-up window falls back to the first unknown backoff");

    let (due, _refreshed) =
        first_hold_due(&scratch.path().join("e.db"), Reply::Fail { status: 429, retry_after: None }, None).await;
    assert_eq!(due, Some(t0 + 120.0));
}

/// A second 429 at the resume holds again with the next backoff and the original created time.
#[tokio::test]
async fn rate_hold_second_429_at_resume_uses_the_next_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    let replies = Arc::new(Mutex::new(VecDeque::from([
        Reply::Fail { status: 429, retry_after: None },
        Reply::Fail { status: 429, retry_after: None },
        Reply::Text("done".into()),
    ])));
    let (runtime, provider, clock, _services) = scripted_runtime(&path, {
        let replies = replies.clone();
        move |_| replies.lock().unwrap().pop_front().unwrap_or(Reply::Text("extra".into()))
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    assert_eq!(hold_of(&runtime, &root.id).unwrap().due, Some(t0 + 120.0));

    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    until(|| turns(&runtime, &root.id) == 2 && hold_of(&runtime, &root.id).is_some_and(|hold| hold.attempts == 1))
        .await;
    let second = hold_of(&runtime, &root.id).unwrap();
    assert_eq!(second.attempts, 1);
    assert_eq!(second.created, t0, "the original first failure time stays");
    assert_eq!(second.due, Some(t0 + 120.0 + 300.0), "the second unknown backoff is five minutes");
    assert_eq!(root_requests(&provider, &root.id).len(), 2);
    let events = rate_hold_events(&runtime, &root.id);
    assert_eq!(
        events.iter().map(|event| event["held"].as_bool().unwrap()).collect::<Vec<_>>(),
        vec![true, false, true]
    );
    assert_eq!(events[2]["until"], json!(t0 + 420.0));

    // Not yet due: nothing resumes.
    set_now(&runtime, &clock, t0 + 419.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), 2);
    // At the next due it resumes once more.
    set_now(&runtime, &clock, t0 + 420.0);
    wake(&runtime);
    until(|| turns(&runtime, &root.id) == 3).await;
    until(|| runtime.state().turns.is_empty()).await;
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(root_requests(&provider, &root.id).len(), 3);
    runtime.shutdown().await;
}

/// A user message during the hold runs one turn with the reports before it; the timer never fires later.
#[tokio::test]
async fn rate_hold_user_message_clears_it_and_runs_reports_before_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let release = CancellationToken::new();
    let (runtime, provider, clock, _services) = scripted_runtime(&path, {
        let (slot, release) = (slot.clone(), release.clone());
        move |request| {
            let root = slot.lock().unwrap().clone();
            if root.as_deref().is_some_and(|root| is_root(request, root)) {
                if user_text(request).contains("carry on") {
                    return Reply::Text("ok".into());
                }
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Gated { started: Arc::new(Notify::new()), release: release.clone(), text: "child answer".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    // Launch one wait:false child through the session tool on a fresh root turn is not possible while held,
    // so create and prompt the child directly and route its report to the root.
    let child = runtime
        .create_session(
            &project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(root.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    release.cancel();
    // Wait until the child report is actually deferred while held.
    until(|| {
        runtime
            .state()
            .deferred_reports
            .get(&root.id)
            .is_some_and(|ids| ids.iter().any(|id| id == &child.id))
            .then_some(())
    })
    .await;

    runtime.prompt(&root.id, Prompt { text: "carry on".into(), ..Prompt::default() }).unwrap();
    until(|| turns(&runtime, &root.id) == 2).await;
    until(|| runtime.state().turns.is_empty()).await;
    let requests = root_requests(&provider, &root.id);
    assert_eq!(requests.len(), 2);
    let texts = all_user_texts(requests.last().unwrap());
    let report = texts.iter().position(|text| text.contains("child answer")).expect("report in context");
    let message = texts.iter().position(|text| text.contains("carry on")).expect("user message in context");
    assert!(report < message, "{texts:?}");
    assert!(!texts.iter().any(|text| text.contains("[Nexus notice: rate limit]")));
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    let root_turns = turns(&runtime, &root.id);
    let root_requests_count = root_requests(&provider, &root.id).len();
    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), root_turns);
    assert_eq!(root_requests(&provider, &root.id).len(), root_requests_count);
    runtime.shutdown().await;
}

/// Stop clears the hold, appends the held reports without waking and starts nothing.
#[tokio::test]
async fn rate_hold_stop_appends_reports_without_a_turn_and_timer_does_not_fire() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let release = CancellationToken::new();
    let (runtime, provider, clock, _services) = scripted_runtime(&path, {
        let (slot, release) = (slot.clone(), release.clone());
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Gated { started: Arc::new(Notify::new()), release: release.clone(), text: "child answer".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let child = runtime
        .create_session(
            &project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(root.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    release.cancel();
    until(|| {
        (runtime.state().deferred_reports.get(&root.id).is_some_and(|ids| ids.iter().any(|id| id == &child.id)))
            .then_some(())
    })
    .await;

    runtime.interrupt(&root.id, None).await.unwrap();
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    assert_eq!(turns(&runtime, &root.id), 1);
    assert_eq!(root_requests(&provider, &root.id).len(), 1);
    let events = rate_hold_events(&runtime, &root.id);
    assert_eq!(events.iter().map(|event| event["held"].as_bool().unwrap()).collect::<Vec<_>>(), vec![true, false]);
    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), 1);
    assert_eq!(root_requests(&provider, &root.id).len(), 1);
    runtime.shutdown().await;
}

/// Restart while held: reports stay pending at startup, one resume at due, no duplicates.
#[tokio::test]
async fn rate_hold_restart_while_held_keeps_reports_and_resumes_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let release = CancellationToken::new();
    let (runtime, _provider, clock, _services) = scripted_runtime(&path, {
        let (slot, release) = (slot.clone(), release.clone());
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Gated { started: Arc::new(Notify::new()), release: release.clone(), text: "child answer".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    let t0 = *clock.lock().unwrap();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let child = runtime
        .create_session(
            &project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(root.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    release.cancel();
    until(|| runtime.state().deferred_reports.get(&root.id).is_some_and(|ids| ids.len() == 1)).await;
    assert!(runtime.store.db().pending_reports().unwrap().iter().any(|(c, p)| c == &child.id && p == &root.id));
    let store = runtime.store.clone();
    drop(runtime);

    // A fresh runtime on the same store, as a restart.
    let slot2: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some(root.id.clone())));
    let (runtime2, provider2, _services2) = runtime_on_store(
        &store,
        {
            let slot = slot2.clone();
            move |request| {
                if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                    if user_text(request).contains("[Nexus notice: rate limit]") {
                        return Reply::Text("resumed".into());
                    }
                    return Reply::Fail { status: 429, retry_after: None };
                }
                Reply::Text("no more child work".into())
            }
        },
        clock.clone(),
        None,
    );
    runtime2.recover().unwrap();
    assert!(runtime2.is_rate_held(&root.id), "the durable hold is loaded before reports");
    assert!(report_messages(&runtime2, &root.id).is_empty(), "held reports are not delivered at startup");
    assert!(runtime2.store.db().pending_reports().unwrap().iter().any(|(c, p)| c == &child.id && p == &root.id));
    assert_eq!(turns(&runtime2, &root.id), 1);

    runtime2.start_rate_hold_timer();
    set_now(&runtime2, &clock, t0 + 120.0);
    wake(&runtime2);
    until(|| turns(&runtime2, &root.id) == 2 && !runtime2.state().turns.is_empty()).await;
    until(|| runtime2.state().turns.is_empty()).await;
    assert_eq!(report_messages(&runtime2, &root.id).len(), 1);
    assert!(runtime2.store.db().pending_reports().unwrap().iter().all(|(c, _)| c != &child.id));
    let resumes = root_requests(&provider2, &root.id);
    assert_eq!(resumes.len(), 1);
    let texts = all_user_texts(&resumes[0]);
    let report = texts.iter().position(|text| text.contains("child answer")).unwrap();
    let notice = texts.iter().position(|text| text.contains("[Nexus notice: rate limit]")).unwrap();
    assert!(report < notice);
    // Delivering the child again and waking the timer lose nothing and duplicate nothing.
    runtime2.deliver(&child.id).await.unwrap();
    wake(&runtime2);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(report_messages(&runtime2, &root.id).len(), 1);
    assert_eq!(turns(&runtime2, &root.id), 2);
    assert_eq!(root_requests(&provider2, &root.id).len(), 1);
    runtime2.shutdown().await;
}

/// A crash right after the atomic claim leaves the reports stored once, routes clear and no hold to resume.
#[tokio::test]
async fn rate_hold_restart_after_claim_loses_nothing_and_does_not_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("claim.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let release = CancellationToken::new();
    let (runtime, _provider, clock, _services) = scripted_runtime(&path, {
        let (slot, release) = (slot.clone(), release.clone());
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Gated { started: Arc::new(Notify::new()), release: release.clone(), text: "child answer".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    let t0 = *clock.lock().unwrap();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let child = runtime
        .create_session(
            &project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(root.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    release.cancel();
    until(|| runtime.state().deferred_reports.get(&root.id).is_some_and(|ids| ids.len() == 1)).await;
    // Simulate the claim committing and the process dying before publishing or starting the notice turn.
    let released = runtime.release_rate_hold(&root.id, None, true).unwrap().expect("claimed");
    assert_eq!(released.stored.len(), 1);
    let store = runtime.store.clone();
    drop(runtime);

    let (runtime2, provider2, _services2) =
        runtime_on_store(&store, |_| Reply::Text("never".into()), clock.clone(), None);
    runtime2.recover().unwrap();
    assert!(!runtime2.is_rate_held(&root.id));
    assert_eq!(report_messages(&runtime2, &root.id).len(), 1);
    assert!(runtime2.store.db().pending_reports().unwrap().iter().all(|(c, _)| c != &child.id));
    assert_eq!(turns(&runtime2, &root.id), 1);
    runtime2.start_rate_hold_timer();
    set_now(&runtime2, &clock, t0 + 120.0);
    wake(&runtime2);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(report_messages(&runtime2, &root.id).len(), 1);
    assert_eq!(turns(&runtime2, &root.id), 1);
    assert!(root_requests(&provider2, &root.id).is_empty());
    runtime2.deliver(&child.id).await.unwrap();
    assert_eq!(report_messages(&runtime2, &root.id).len(), 1);
    runtime2.shutdown().await;
}

/// A due more than 12 hours away never resumes by itself; a user message still works.
#[tokio::test]
async fn rate_hold_far_due_never_resumes_but_a_user_message_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("far.db");
    let replies = Arc::new(Mutex::new(VecDeque::from([
        Reply::Fail { status: 429, retry_after: None },
        Reply::Text("later".into()),
    ])));
    let (runtime, provider, clock, services) =
        scripted_runtime(&path, move |_| replies.lock().unwrap().pop_front().unwrap_or(Reply::Text("extra".into())));
    let t0 = *clock.lock().unwrap();
    *services.usage.lock().unwrap() = Some(json!({"fetched": t0, "providers": [{"id": "codex", "base": "codex",
        "windows": [{"used_percent": 100.0, "resets_at": t0 + 13.0 * 3600.0}]}]}));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let hold = hold_of(&runtime, &root.id).unwrap();
    assert_eq!(hold.due, None);
    let events = rate_hold_events(&runtime, &root.id);
    assert_eq!(events[0]["held"], true);
    assert_eq!(events[0]["until"], json!(t0 + 120.0), "published first with the provisional due");
    assert_eq!(events.last().unwrap()["until"], Value::Null, "then with the capped due");
    let json = runtime.session_json(&root).unwrap();
    assert_eq!(json["rate_hold"]["until"], Value::Null);
    set_now(&runtime, &clock, t0 + 13.0 * 3600.0 + 10_000.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), 1);
    assert_eq!(root_requests(&provider, &root.id).len(), 1);

    runtime.prompt(&root.id, Prompt { text: "still here".into(), ..Prompt::default() }).unwrap();
    until(|| turns(&runtime, &root.id) == 2 && runtime.state().turns.is_empty()).await;
    assert_eq!(root_requests(&provider, &root.id).len(), 2);
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert!(runtime.session_json(&root).unwrap().get("rate_hold").is_none());
    runtime.shutdown().await;
}

/// Child, automation and Manager sessions get no hold on 429.
#[tokio::test]
async fn rate_hold_ignores_child_automation_and_manager_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("others.db");
    let (runtime, provider, _clock, _services) = scripted_runtime(&path, |request| {
        if user_text(request).contains("notice") {
            Reply::Text("unrelated".into())
        } else {
            Reply::Fail { status: 429, retry_after: None }
        }
    });
    let project = open(&runtime, &dir);
    let parent = plain_session(&runtime, &project, "user");
    let child = runtime
        .create_session(
            &project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(parent.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    let automation = plain_session(&runtime, &project, "automation");
    let manager = runtime
        .store
        .db()
        .create_session(
            &project,
            nx_store::NewSession { kind: "manager".into(), ..nx_store::NewSession::new("manager", "build") },
        )
        .unwrap();
    for session in [&child, &automation] {
        let sid = session.id.clone();
        runtime.prompt(&sid, Prompt { text: format!("go-{sid}"), ..Prompt::default() }).unwrap();
        until(|| {
            let turns = runtime.store.db().turns_for_session(&sid).unwrap();
            (!runtime.has_turn(&sid) && turns.iter().any(|t| t["status"] == "failed")).then_some(())
        })
        .await;
        assert!(!runtime.is_rate_held(&sid), "{sid} must not be held");
        assert_eq!(hold_of(&runtime, &sid), None);
        assert!(rate_hold_events(&runtime, &sid).is_empty());
    }
    runtime.enter_rate_hold(&manager.id, "codex/scripted".into(), None).await;
    assert!(!runtime.is_rate_held(&manager.id));
    assert_eq!(hold_of(&runtime, &manager.id), None);
    assert!(rate_hold_events(&runtime, &manager.id).is_empty());
    // A plain root user session still holds.
    let root = plain_session(&runtime, &project, "user");
    runtime.prompt(&root.id, Prompt { text: "go-root".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    assert!(hold_of(&runtime, &root.id).is_some());
    let _ = provider;
    runtime.shutdown().await;
}

/// A report racing the resume is delivered exactly once.
#[tokio::test]
async fn rate_hold_report_racing_the_resume_is_delivered_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let release = CancellationToken::new();
    let (runtime, provider, clock, _services) = scripted_runtime(&path, {
        let (slot, release) = (slot.clone(), release.clone());
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                if user_text(request).contains("[Nexus notice: rate limit]") {
                    return Reply::Text("resumed".into());
                }
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Gated { started: Arc::new(Notify::new()), release: release.clone(), text: "racing answer".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let child = runtime
        .create_session(
            &project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(root.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.state().notify.contains_key(&child.id)).await;
    let lock = runtime.report_lock.lock().await;
    release.cancel();
    // The child's finish now waits on the report lock inside deliver; the timer waits on it too.
    until(|| !runtime.has_turn(&child.id)).await;
    assert!(runtime.state().notify.contains_key(&child.id));
    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    tokio::task::yield_now().await;
    drop(lock);
    until(|| turns(&runtime, &root.id) == 2 && runtime.state().turns.is_empty()).await;
    until(|| {
        runtime
            .store
            .db()
            .messages(&root.id)
            .unwrap()
            .iter()
            .any(|m| m.message.parts.iter().any(|p| matches!(p, Part::Text(t) if t.text.contains("resumed"))))
            .then_some(())
    })
    .await;
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    runtime.deliver(&child.id).await.unwrap();
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    assert_eq!(turns(&runtime, &root.id), 2);
    let requests = root_requests(&provider, &root.id);
    let texts = all_user_texts(requests.last().unwrap());
    assert!(texts.iter().any(|text| text.contains("racing answer")));
    assert!(texts.iter().any(|text| text.contains("[Nexus notice: rate limit]")));
    runtime.shutdown().await;
}

/// A release that fails once waits 30 s and retries, never spinning in a hot loop.
#[tokio::test]
async fn rate_hold_failed_release_retries_after_pause_without_spinning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retry.db");
    let replies = Arc::new(Mutex::new(VecDeque::from([
        Reply::Fail { status: 429, retry_after: None },
        Reply::Text("resumed".into()),
    ])));
    let (runtime, provider, clock, _services) =
        scripted_runtime(&path, move |_| replies.lock().unwrap().pop_front().unwrap_or(Reply::Text("extra".into())));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "create trigger block_hold_delete before delete on rate_hold begin select raise(abort, 'blocked'); end;",
        )
        .unwrap();
    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    until(|| runtime.state().rate_hold_attempts.get(&root.id).copied() == Some(1)).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(runtime.state().rate_hold_attempts.get(&root.id).copied(), Some(1), "a failed release must not spin");
    assert_eq!(hold_of(&runtime, &root.id).map(|hold| hold.due), Some(Some(t0 + 120.0)));
    assert_eq!(turns(&runtime, &root.id), 1);
    rusqlite::Connection::open(&path).unwrap().execute_batch("drop trigger block_hold_delete;").unwrap();
    // Before the 30 s pause: still not retried.
    set_now(&runtime, &clock, t0 + 149.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(runtime.state().rate_hold_attempts.get(&root.id).copied(), Some(1));
    assert_eq!(turns(&runtime, &root.id), 1);
    // At the pause it retries once and resumes.
    set_now(&runtime, &clock, t0 + 150.0);
    wake(&runtime);
    until(|| runtime.state().rate_hold_attempts.get(&root.id).copied() == Some(2)).await;
    until(|| turns(&runtime, &root.id) == 2 && runtime.state().turns.is_empty()).await;
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(root_requests(&provider, &root.id).len(), 2);
    runtime.shutdown().await;
}

/// A resume turn that cannot start puts the hold back with the same created time and attempts.
#[tokio::test]
async fn rate_hold_failed_resume_turn_restores_the_hold() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restore.db");
    let replies = Arc::new(Mutex::new(VecDeque::from([
        Reply::Fail { status: 429, retry_after: None },
        Reply::Text("resumed".into()),
    ])));
    let (runtime, provider, clock, _services) =
        scripted_runtime(&path, move |_| replies.lock().unwrap().pop_front().unwrap_or(Reply::Text("extra".into())));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    let (_tx, rx) = tokio::sync::watch::channel(false);
    runtime.state().turns.insert(root.id.clone(), crate::TurnHandle { cancel: CancellationToken::new(), done: rx });
    set_now(&runtime, &clock, t0 + 120.0);
    wake(&runtime);
    until(|| {
        let state = runtime.state();
        state.rate_hold_attempts.get(&root.id).copied() == Some(1)
            && state.rate_holds.contains_key(&root.id)
            && state.rate_hold_retry_at.contains_key(&root.id)
    })
    .await;
    let restored = hold_of(&runtime, &root.id).unwrap();
    assert_eq!(restored.attempts, 0);
    assert_eq!(restored.created, t0);
    assert_eq!(restored.due, Some(t0 + 120.0));
    let events = rate_hold_events(&runtime, &root.id);
    assert_eq!(
        events.iter().map(|event| event["held"].as_bool().unwrap()).collect::<Vec<_>>(),
        vec![true, false, true]
    );
    assert_eq!(turns(&runtime, &root.id), 1);
    assert_eq!(root_requests(&provider, &root.id).len(), 1);
    runtime.state().turns.remove(&root.id);
    set_now(&runtime, &clock, t0 + 149.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(runtime.state().rate_hold_attempts.get(&root.id).copied(), Some(1));
    assert_eq!(turns(&runtime, &root.id), 1);
    set_now(&runtime, &clock, t0 + 150.0);
    wake(&runtime);
    until(|| turns(&runtime, &root.id) == 2 && runtime.state().turns.is_empty()).await;
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(root_requests(&provider, &root.id).len(), 2);
    assert_eq!(
        rate_hold_events(&runtime, &root.id).iter().map(|event| event["held"].as_bool().unwrap()).collect::<Vec<_>>(),
        vec![true, false, true, false]
    );
    runtime.shutdown().await;
}

/// When the wall clock jumps past due while the timer slept, one check interval resumes it.
#[tokio::test(start_paused = true)]
async fn rate_hold_wall_clock_jump_past_due_resumes_within_one_check_interval() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jump.db");
    let replies = Arc::new(Mutex::new(VecDeque::from([
        Reply::Fail { status: 429, retry_after: None },
        Reply::Text("resumed".into()),
    ])));
    let (runtime, provider, clock, _services) =
        scripted_runtime(&path, move |_| replies.lock().unwrap().pop_front().unwrap_or(Reply::Text("extra".into())));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    let t0 = *clock.lock().unwrap();
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    until(|| runtime.is_rate_held(&root.id).then_some(())).await;
    tokio::task::yield_now().await;
    // The clock jumps past due without a wake; one 60 s check interval passes.
    set_now(&runtime, &clock, t0 + 125.0);
    tokio::time::advance(Duration::from_secs(61)).await;
    for _ in 0..200 {
        if turns(&runtime, &root.id) == 2 && runtime.state().turns.is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(turns(&runtime, &root.id), 2, "the jump past due resumed within the check interval");
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(root_requests(&provider, &root.id).len(), 2);
    runtime.shutdown().await;
}

fn full_usage(t0: f64) -> Value {
    json!({
        "fetched": t0,
        "providers": [{
            "id": "codex",
            "base": "codex",
            "label": "Codex",
            "windows": [
                {"label": "5h", "used_percent": 100.0, "resets_at": t0 + 900.0},
                {"label": "week", "used_percent": 10.0, "resets_at": t0 + 900.0 + 86_400.0},
            ],
        }],
    })
}

fn child_of(runtime: &Arc<Runtime>, project: &nx_types::Project, root: &Session) -> Session {
    runtime
        .create_session(
            project,
            &NewSession {
                title: Some("child".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                agent: Some("build".into()),
                parent: Some(root.clone()),
                launched_by: Some("agent".into()),
                ..NewSession::default()
            },
            None,
            None,
        )
        .unwrap()
}

/// While the usage refresh blocks, the provisional hold already defers a child report and starts no turn.
#[tokio::test]
async fn rate_hold_refresh_defers_a_child_report_arriving_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("refresh-child.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (runtime, provider, clock, services) = scripted_runtime(&path, {
        let slot = slot.clone();
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Text("child answer".into())
        }
    });
    let t0 = *clock.lock().unwrap();
    *services.usage.lock().unwrap() = Some(full_usage(t0));
    let (started, release) = block_usage(&services);
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified()).await.expect("usage refresh did not start");
    assert_eq!(hold_of(&runtime, &root.id).unwrap().due, Some(t0 + 120.0), "provisional unknown backoff is recorded");
    assert_eq!(turns(&runtime, &root.id), 1);
    let requests_before = root_requests(&provider, &root.id).len();
    assert_eq!(requests_before, 1);

    let child = child_of(&runtime, &project, &root);
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    until(|| {
        runtime
            .state()
            .deferred_reports
            .get(&root.id)
            .is_some_and(|ids| ids.iter().any(|id| id == &child.id))
            .then_some(())
    })
    .await;
    assert_eq!(turns(&runtime, &root.id), 1, "a report arriving during the refresh starts no turn");
    assert_eq!(root_requests(&provider, &root.id).len(), requests_before);
    assert!(report_messages(&runtime, &root.id).is_empty(), "the report stays held");

    release.cancel();
    until(|| hold_of(&runtime, &root.id).is_some_and(|hold| hold.due == Some(t0 + 930.0))).await;
    assert_eq!(turns(&runtime, &root.id), 1);
    assert!(report_messages(&runtime, &root.id).is_empty());
    runtime.shutdown().await;
}

/// A user message during the refresh clears the provisional hold; the late reset update finds no hold.
#[tokio::test]
async fn rate_hold_refresh_user_message_clears_hold_and_ignores_late_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("refresh-user.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (runtime, provider, clock, services) = scripted_runtime(&path, {
        let slot = slot.clone();
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                if user_text(request).contains("carry on") {
                    return Reply::Text("ok".into());
                }
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Text("child answer".into())
        }
    });
    let t0 = *clock.lock().unwrap();
    *services.usage.lock().unwrap() = Some(full_usage(t0));
    let (started, release) = block_usage(&services);
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.start_rate_hold_timer();
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified()).await.expect("usage refresh did not start");
    assert_eq!(hold_of(&runtime, &root.id).unwrap().due, Some(t0 + 120.0));

    let child = child_of(&runtime, &project, &root);
    runtime.route_report(&child.id, &root.id).unwrap();
    runtime.prompt(&child.id, Prompt { text: "work".into(), ..Prompt::default() }).unwrap();
    until(|| {
        runtime
            .state()
            .deferred_reports
            .get(&root.id)
            .is_some_and(|ids| ids.iter().any(|id| id == &child.id))
            .then_some(())
    })
    .await;

    runtime.prompt(&root.id, Prompt { text: "carry on".into(), ..Prompt::default() }).unwrap();
    until(|| (turns(&runtime, &root.id) == 2 && runtime.state().turns.is_empty()).then_some(())).await;
    let requests = root_requests(&provider, &root.id);
    assert_eq!(requests.len(), 2);
    let texts = all_user_texts(requests.last().unwrap());
    let report = texts.iter().position(|text| text.contains("child answer")).expect("report in context");
    let message = texts.iter().position(|text| text.contains("carry on")).expect("user message in context");
    assert!(report < message, "{texts:?}");
    assert_eq!(hold_of(&runtime, &root.id), None);
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    assert_eq!(
        rate_hold_events(&runtime, &root.id).iter().map(|event| event["held"].as_bool().unwrap()).collect::<Vec<_>>(),
        vec![true, false]
    );

    release.cancel();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hold_of(&runtime, &root.id), None, "the late reset must not recreate the hold");
    assert!(!runtime.is_rate_held(&root.id));
    set_now(&runtime, &clock, t0 + 930.0);
    wake(&runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(turns(&runtime, &root.id), 2, "no timer resume happens");
    assert_eq!(root_requests(&provider, &root.id).len(), 2);
    assert_eq!(
        rate_hold_events(&runtime, &root.id).iter().map(|event| event["held"].as_bool().unwrap()).collect::<Vec<_>>(),
        vec![true, false]
    );
    runtime.shutdown().await;
}

/// The normal case: the hold is published provisionally, then once more when the usage reset sets `until`.
#[tokio::test]
async fn rate_hold_refresh_updates_until_to_the_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("refresh-normal.db");
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (runtime, _provider, clock, services) = scripted_runtime(&path, {
        let slot = slot.clone();
        move |request| {
            if slot.lock().unwrap().as_deref().is_some_and(|root| is_root(request, root)) {
                return Reply::Fail { status: 429, retry_after: None };
            }
            Reply::Text("unused".into())
        }
    });
    let t0 = *clock.lock().unwrap();
    *services.usage.lock().unwrap() = Some(full_usage(t0));
    let (started, release) = block_usage(&services);
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project);
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified()).await.expect("usage refresh did not start");
    let provisional = hold_of(&runtime, &root.id).unwrap();
    assert_eq!(provisional.due, Some(t0 + 120.0));
    assert_eq!(provisional.attempts, 0);
    assert_eq!(provisional.created, t0);
    assert_eq!(provisional.model, "codex/scripted");
    assert_eq!(
        rate_hold_events(&runtime, &root.id),
        vec![json!({"held": true, "until": t0 + 120.0, "model": "codex/scripted", "reason": "rate_limit"})]
    );

    release.cancel();
    until(|| hold_of(&runtime, &root.id).is_some_and(|hold| hold.due == Some(t0 + 930.0))).await;
    let updated = hold_of(&runtime, &root.id).unwrap();
    assert_eq!(updated.attempts, 0);
    assert_eq!(updated.created, t0);
    assert_eq!(updated.model, "codex/scripted");
    assert_eq!(
        rate_hold_events(&runtime, &root.id),
        vec![
            json!({"held": true, "until": t0 + 120.0, "model": "codex/scripted", "reason": "rate_limit"}),
            json!({"held": true, "until": t0 + 930.0, "model": "codex/scripted", "reason": "rate_limit"}),
        ]
    );
    assert_eq!(
        runtime.session_json(&root).unwrap()["rate_hold"],
        json!({"until": t0 + 930.0, "model": "codex/scripted", "reason": "rate_limit"})
    );
    runtime.shutdown().await;
}

// Keep the passing helper exercised so an unused helper does not warn.
#[allow(dead_code)]
fn _passing_text() -> Reply {
    passing("x")
}
