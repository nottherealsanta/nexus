use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nx_store::{NewEvent, NewSession as StoreNewSession, Store, bus::Bus, prepare_database};
use nx_types::{
    AgentSpec, CoreResult, Event, NewSession, Part, Phase, Provider, ProviderError, Request, Role, Session, Stop, Text,
    ToolCall, ToolError,
};
use serde_json::{Value, json};

use crate::Runtime;
use crate::prompt::Prompt;
use crate::services::Services;
use crate::ticket_notice;

#[derive(Clone)]
enum Step {
    Call { name: String, args: Value },
    Say(String),
    Fail,
    Hang,
}

fn call(name: &str, args: Value) -> Step {
    Step::Call { name: name.to_owned(), args }
}

fn say(text: &str) -> Step {
    Step::Say(text.to_owned())
}

struct Scripted {
    steps: Arc<Mutex<VecDeque<Step>>>,
    calls: Arc<AtomicUsize>,
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> nx_types::EventStream {
        let Some(step) = self.steps.lock().unwrap().pop_front() else {
            return text_stream("done");
        };
        match step {
            Step::Fail => {
                let error =
                    ProviderError { status: Some(400), phase: Phase::Response, ..ProviderError::new("boom") };
                Box::pin(futures::stream::iter([Err(error)]))
            }
            Step::Hang => Box::pin(futures::stream::pending()),
            Step::Say(text) => text_stream(&text),
            Step::Call { name, args } => {
                let id = format!("call_{}", self.calls.fetch_add(1, Ordering::SeqCst));
                let call = ToolCall { id, name, arguments: args.to_string(), ..ToolCall::default() };
                Box::pin(futures::stream::iter([
                    Ok(Event::PartDone(Part::ToolCall(call))),
                    Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
                ]))
            }
        }
    }
}

fn text_stream(text: &str) -> nx_types::EventStream {
    let part = Part::Text(Text { text: text.to_owned(), ..Text::default() });
    Box::pin(futures::stream::iter([
        Ok(Event::TextDelta { text: text.to_owned() }),
        Ok(Event::PartDone(part)),
        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
    ]))
}

struct TicketState {
    linked: Option<String>,
    id: String,
    status: String,
    needs_you: Option<String>,
    updated: f64,
    for_session: usize,
    notice: usize,
    tool_calls: usize,
}

struct TestServices {
    ticket: Mutex<TicketState>,
}

#[async_trait]
impl Services for TestServices {
    fn start(&self) {}
    async fn stop(&self) {}
    async fn shutdown_manager(&self) {}
    fn manager_session_json(&self, session: &Session) -> CoreResult<Value> {
        Ok(json!({"id": session.id, "kind": "manager"}))
    }
    fn manager_agent(&self, _: &Session) -> CoreResult<Option<AgentSpec>> {
        Ok(None)
    }
    fn automation_tag(&self, _: &str) -> CoreResult<Option<Value>> {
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
    fn ticket_for_session(&self, session_id: &str) -> Option<Value> {
        let mut ticket = self.ticket.lock().unwrap();
        ticket.for_session += 1;
        (ticket.linked.as_deref() == Some(session_id))
            .then(|| json!({"id": ticket.id, "title": "Ticket title"}))
    }
    fn ticket_notice(&self, session_id: &str) -> Option<Value> {
        let mut ticket = self.ticket.lock().unwrap();
        ticket.notice += 1;
        if ticket.linked.as_deref() != Some(session_id) {
            return None;
        }
        let needs_you = match &ticket.needs_you {
            Some(kind) => json!(kind),
            None => Value::Null,
        };
        Some(json!({
            "id": ticket.id, "status": ticket.status, "needs_you": needs_you, "updated": ticket.updated,
        }))
    }
    async fn ticket_tool(&self, _: &Session, args: &Value) -> Result<String, ToolError> {
        let mut ticket = self.ticket.lock().unwrap();
        ticket.tool_calls += 1;
        match args["action"].as_str().unwrap_or_default() {
            "update" => {
                ticket.updated = nx_base::time::now();
                Ok(format!("Updated {}.", ticket.id))
            }
            "ask" => {
                ticket.needs_you = Some("decision".into());
                ticket.updated = nx_base::time::now();
                Ok(format!("Needs you is set on {}.", ticket.id))
            }
            "take" => {
                ticket.status = "in_progress".into();
                ticket.updated = nx_base::time::now();
                Ok(format!("Took {}.", ticket.id))
            }
            _ => Ok("[]".into()),
        }
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    runtime: Arc<Runtime>,
    store: Store,
    services: Arc<TestServices>,
    session: Session,
}

fn provider(steps: Arc<Mutex<VecDeque<Step>>>, calls: Arc<AtomicUsize>) -> crate::assembly::Providers {
    Arc::new(move |_| {
        let scripted = Arc::new(Scripted { steps: steps.clone(), calls: calls.clone() });
        Some((scripted as Arc<dyn Provider>, "scripted".into()))
    })
}

async fn harness(with_ticket: bool, steps: Vec<Step>) -> Harness {
    harness_in(None, with_ticket, steps).await
}

struct Reuse {
    temp: tempfile::TempDir,
    store: Store,
    workspace: std::path::PathBuf,
}

async fn harness_in(reuse: Option<Reuse>, with_ticket: bool, steps: Vec<Step>) -> Harness {
    let (temp, store, workspace) = match reuse {
        Some(reuse) => (reuse.temp, reuse.store, reuse.workspace),
        None => {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("nexus.db");
            prepare_database(&path).unwrap();
            let store = Store::open(&path).unwrap();
            let workspace = temp.path().join("work");
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::write(workspace.join("a.txt"), "alpha\n").unwrap();
            (temp, store, workspace)
        }
    };
    let bus = Bus::new(Some(store.clone()), 1000);
    let runtime = Runtime::new(store.clone(), bus).unwrap();
    runtime.set_background_requests(false);
    let queue = Arc::new(Mutex::new(VecDeque::from(steps)));
    let calls = Arc::new(AtomicUsize::new(0));
    runtime.set_providers(provider(queue.clone(), calls.clone()));
    let existing = runtime
        .store
        .db()
        .sessions(None, "include", None)
        .unwrap()
        .into_iter()
        .find(|s| s.parent_id.is_none());
    let session = match existing {
        Some(session) => session,
        None => {
            let project = runtime.open_project(&workspace.to_string_lossy(), None, false).unwrap();
            let fields = NewSession {
                title: Some("Ticket work".into()),
                model: Some("codex/scripted".into()),
                permission: Some("allow".into()),
                ..NewSession::default()
            };
            runtime.create_session(&project, &fields, None, None).unwrap()
        }
    };
    let ticket = Mutex::new(TicketState {
        linked: with_ticket.then(|| session.id.clone()),
        id: "NEX-14".into(),
        status: "in_progress".into(),
        needs_you: None,
        updated: nx_base::time::now() - 60.0,
        for_session: 0,
        notice: 0,
        tool_calls: 0,
    });
    let services = Arc::new(TestServices { ticket });
    runtime.set_services(services.clone());
    Harness { _dir: temp, runtime, store, services, session }
}

async fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(value) = check() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out")
}

async fn wait_turns(h: &Harness, n: usize) {
    let runtime = h.runtime.clone();
    let sid = h.session.id.clone();
    until(|| {
        let turns = runtime.store.db().turns_for_session(&sid).ok()?;
        let done = turns.len() >= n && turns.iter().all(|t| t["status"] != "running");
        (done && !runtime.has_turn(&sid)).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
}

fn texts(h: &Harness) -> Vec<String> {
    h.store
        .db()
        .messages(&h.session.id)
        .unwrap()
        .into_iter()
        .filter(|m| m.message.role == Role::User)
        .map(|m| {
            m.message
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(t) => Some(t.text.clone()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect()
}

fn ticket_notices(h: &Harness) -> Vec<String> {
    texts(h).into_iter().filter(|t| t.contains("[Nexus notice: update the ticket]")).collect()
}

async fn prompt(h: &Harness, text: &str) {
    h.runtime.prompt(&h.session.id, Prompt { text: text.into(), ..Prompt::default() }).unwrap();
}

#[tokio::test]
async fn due_after_an_edit_and_once_only() {
    let h = harness(true, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), say("done"), say("updated")]).await;
    prompt(&h, "go").await;
    wait_turns(&h, 2).await;
    let notices = ticket_notices(&h);
    assert_eq!(notices.len(), 1, "{:?}", texts(&h));
    assert!(notices[0].starts_with("[Nexus notice: update the ticket] NEX-14 has no update for the work since "), "{:?}", notices[0]);
    assert!(notices[0].contains("Call `ticket` with action `update` (now, and log or check what was done), or `ask` if you need the user. Then end your turn."));
    let stored = h.store.db().messages(&h.session.id).unwrap();
    assert!(stored.iter().any(|m| m.notices.iter().any(|n| n["kind"] == "ticket_update")));
    assert_eq!(h.store.db().turns_for_session(&h.session.id).unwrap().len(), 2);
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn reads_only_are_not_due() {
    let h = harness(true, vec![call("read", json!({"path": "a.txt"})), say("read"), say("extra")]).await;
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "{:?}", texts(&h));
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn a_ticket_update_after_the_edit_is_not_due() {
    let h = harness(
        true,
        vec![
            call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})),
            call("ticket", json!({"action": "update", "now": "done"})),
            say("done"),
            say("extra"),
        ],
    )
    .await;
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "{:?}", texts(&h));
    assert_eq!(h.services.ticket.lock().unwrap().tool_calls, 1);
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn an_edit_after_the_update_is_due() {
    let h = harness(
        true,
        vec![
            call("ticket", json!({"action": "update", "now": "start"})),
            call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})),
            say("done"),
            say("updated"),
        ],
    )
    .await;
    prompt(&h, "go").await;
    wait_turns(&h, 2).await;
    assert_eq!(ticket_notices(&h).len(), 1, "{:?}", texts(&h));
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn not_while_a_job_runs_and_due_after_it_finished() {
    let h = harness(
        true,
        vec![
            call("bash", json!({"command": "sleep 0.5", "background": true})),
            say("waiting"),
            say("job noted"),
            say("updated"),
        ],
    )
    .await;
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "notice while the job was running: {:?}", texts(&h));
    wait_turns(&h, 3).await;
    assert_eq!(ticket_notices(&h).len(), 1, "{:?}", texts(&h));
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn not_while_a_subagent_runs_and_due_after_it_finished() {
    let h = harness(true, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), say("done"), say("extra")]).await;
    let root = h.session.clone();
    let project = h.runtime.store.db().project_for_path(&root.directory, None, false).unwrap().0;
    let child = h
        .store
        .db()
        .create_session(&project, StoreNewSession { parent: Some(root.clone()), ..StoreNewSession::new("child", "build") })
        .unwrap();
    let stop = Arc::new(tokio::sync::Notify::new());
    let waiter = stop.clone();
    assert!(h.runtime.spawn_turn(&child.id, move |_, _| async move {
        waiter.notified().await;
    }));
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "notice while a sub agent runs: {:?}", texts(&h));
    stop.notify_one();
    let runtime = h.runtime.clone();
    let child_id = child.id.clone();
    until(|| (!runtime.has_turn(&child_id)).then_some(())).await;
    let notice = ticket_notice::due(&h.runtime, &root.id).unwrap();
    assert!(notice.is_some(), "due after the sub agent finished");
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn not_after_a_failed_turn() {
    let h = harness(true, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), Step::Fail, say("extra")]).await;
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    let turns = h.store.db().turns_for_session(&h.session.id).unwrap();
    assert_eq!(turns[0]["status"], "failed", "{turns:?}");
    assert!(ticket_notices(&h).is_empty(), "{:?}", texts(&h));
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn not_after_an_interrupted_turn() {
    let h = harness(true, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), Step::Hang]).await;
    prompt(&h, "go").await;
    let runtime = h.runtime.clone();
    let sid = h.session.id.clone();
    until(|| {
        let tools = runtime.store.db().recent_tools(&sid, 10).ok()?;
        tools.iter().any(|t| t["name"] == "edit").then_some(())
    })
    .await;
    runtime.interrupt(&sid, None).await.unwrap();
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "{:?}", texts(&h));
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn not_with_a_question_pending() {
    let h = harness(true, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), say("done"), say("extra")]).await;
    h.services.ticket.lock().unwrap().needs_you = Some("decision".into());
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "{:?}", texts(&h));
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn once_only_after_a_restart() {
    let h = harness(true, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), say("done"), say("updated")]).await;
    prompt(&h, "go").await;
    wait_turns(&h, 2).await;
    assert_eq!(ticket_notices(&h).len(), 1);
    let sid = h.session.id.clone();
    let workspace = h._dir.path().join("work");
    h.runtime.shutdown().await;
    let store = h.store.clone();
    let temp = h._dir;
    let h2 = harness_in(Some(Reuse { temp, store, workspace }), true, vec![say("extra")]).await;
    assert_eq!(h2.session.id, sid);
    assert!(ticket_notice::due(&h2.runtime, &sid).unwrap().is_none(), "notice repeats after restart");
    h2.runtime.shutdown().await;
}

#[tokio::test]
async fn no_ticket_costs_one_lookup() {
    let h = harness(false, vec![call("edit", json!({"path": "a.txt", "old_string": "alpha", "new_string": "beta"})), say("done"), say("extra")]).await;
    prompt(&h, "go").await;
    wait_turns(&h, 1).await;
    assert!(ticket_notices(&h).is_empty(), "{:?}", texts(&h));
    {
        let mut ticket = h.services.ticket.lock().unwrap();
        ticket.for_session = 0;
        ticket.notice = 0;
    }
    assert!(ticket_notice::due(&h.runtime, &h.session.id).unwrap().is_none());
    {
        let ticket = h.services.ticket.lock().unwrap();
        assert_eq!(ticket.for_session, 1);
        assert_eq!(ticket.notice, 0);
    }
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn a_nested_code_call_counts_as_a_change() {
    let h = harness(true, vec![say("extra")]).await;
    let now = nx_base::time::now();
    let data = json!({"tool": "edit", "arguments": {}, "error": null});
    h.store
        .db()
        .append_event(NewEvent {
            session_id: Some(&h.session.id),
            seq: 1,
            time: now,
            kind: "code.call",
            data: &data,
            turn_id: None,
            body: Default::default(),
        })
        .unwrap();
    let notice = ticket_notice::due(&h.runtime, &h.session.id).unwrap();
    assert!(notice.is_some(), "nested edit should count");
    h.runtime.shutdown().await;
}

#[tokio::test]
async fn manager_and_chat_sessions_never_get_a_forgotten_update_notice() {
    let h = harness(false, vec![say("extra")]).await;
    let project = h.store.db().project(&h.session.project_id).unwrap().unwrap();
    for kind in ["manager", "chat"] {
        let mut new = StoreNewSession::new("Non-ticket session", "build");
        new.kind = kind.into();
        new.snapshot = Some(json!({
            "agent": {"id": "nex"},
            "tools": ["ticket", "edit"],
            "tool_definitions": {"ticket": {"name": "ticket"}},
        }));
        let session = h.store.db().create_session(&project, new).unwrap();
        h.services.ticket.lock().unwrap().linked = Some(session.id.clone());
        assert!(ticket_notice::due(&h.runtime, &session.id).unwrap().is_none(), "{kind}");
    }
    h.runtime.shutdown().await;
}
