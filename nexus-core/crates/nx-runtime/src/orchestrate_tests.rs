//! A user interrupt of `orchestrate` stops only its own turn; its sub agents keep running and report.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use nx_types::CancellationToken;
use nx_types::{
    Event, Message, NewSession, Part, Provider, ProviderError, Request, Role, Session, Stop, Text, ToolCall,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::Runtime;
use crate::prompt::Prompt;
use crate::test_support::new_runtime;

enum Reply {
    Text(String),
    Call { id: String, name: String, arguments: Value },
    Hang,
    WaitHang { started: Arc<Notify> },
    Gated { started: Arc<Notify>, release: CancellationToken, text: String },
}

struct Scripted {
    handler: Arc<dyn Fn(&Request) -> Reply + Send + Sync>,
}

fn text_events(text: &str) -> Vec<Result<Event, ProviderError>> {
    let part = Part::Text(Text { text: text.into(), ..Text::default() });
    vec![
        Ok(Event::TextDelta { text: text.into() }),
        Ok(Event::PartDone(part)),
        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
    ]
}

fn call_events(id: String, name: String, arguments: Value) -> Vec<Result<Event, ProviderError>> {
    let call = ToolCall { id, name, arguments: arguments.to_string(), origin: None, raw: None };
    vec![
        Ok(Event::PartDone(Part::ToolCall(call))),
        Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
    ]
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(Value::Null)
    }
    fn stream(&self, request: Request) -> nx_types::EventStream {
        match (self.handler)(&request) {
            Reply::Text(text) => Box::pin(futures::stream::iter(text_events(&text))),
            Reply::Call { id, name, arguments } => Box::pin(futures::stream::iter(call_events(id, name, arguments))),
            Reply::Hang => Box::pin(futures::stream::pending()),
            Reply::WaitHang { started } => Box::pin(futures::stream::once(async move {
                started.notify_one();
                std::future::pending::<Result<Event, ProviderError>>().await
            })),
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

fn runtime_with(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Arc<Runtime> {
    let runtime = new_runtime();
    let provider = Arc::new(Scripted { handler: Arc::new(handler) });
    runtime.set_providers(Arc::new(move |_| Some((provider.clone() as Arc<dyn Provider>, "scripted".into()))));
    runtime
}

fn open(root: &Arc<Runtime>, dir: &tempfile::TempDir) -> nx_types::Project {
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    root.open_project(&work.to_string_lossy(), None, false).unwrap()
}

fn root_session(root: &Arc<Runtime>, project: &nx_types::Project, agent: &str, permission: &str) -> Session {
    let fields = NewSession {
        title: Some("root".into()),
        model: Some("codex/scripted".into()),
        permission: Some(permission.into()),
        agent: Some(agent.into()),
        ..NewSession::default()
    };
    root.create_session(project, &fields, None, None).unwrap()
}

fn parent_of(request: &Request, slot: &Arc<Mutex<Option<String>>>) -> bool {
    let parent = slot.lock().unwrap().clone();
    parent.is_some() && parent.as_deref() == request.thread_id.as_deref()
}

fn has_text(request: &Request, needle: &str) -> bool {
    request
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .any(|part| matches!(part, Part::Text(text) if text.text.contains(needle)))
}

fn has_tool_call(request: &Request) -> bool {
    request.messages.iter().any(|m| m.parts.iter().any(|part| matches!(part, Part::ToolCall(_))))
}

fn text_of(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_assistant(runtime: &Runtime, session_id: &str, needle: &str) -> bool {
    runtime
        .store
        .db()
        .messages(session_id)
        .unwrap()
        .iter()
        .any(|m| m.message.role == Role::Assistant && text_of(&m.message).contains(needle))
}

fn report_messages(runtime: &Runtime, parent_id: &str) -> Vec<String> {
    runtime
        .store
        .db()
        .messages(parent_id)
        .unwrap()
        .into_iter()
        .map(|m| text_of(&m.message))
        .filter(|text| text.contains("[Notification: sub agent finished]"))
        .collect()
}

fn tool_results(runtime: &Runtime, session_id: &str) -> Vec<String> {
    runtime
        .store
        .db()
        .messages(session_id)
        .unwrap()
        .into_iter()
        .flat_map(|m| m.message.parts)
        .filter_map(|part| match part {
            Part::ToolResult(result) => Some(result.output),
            _ => None,
        })
        .collect()
}

fn child_of(runtime: &Runtime, parent_id: &str) -> Option<Session> {
    runtime.store.db().children(parent_id, "include").unwrap().into_iter().next()
}

fn has_session_tool_call(runtime: &Runtime, session_id: &str) -> bool {
    runtime
        .store
        .db()
        .messages(session_id)
        .unwrap()
        .iter()
        .any(|m| m.message.parts.iter().any(|part| matches!(part, Part::ToolCall(call) if call.name == "session")))
}

async fn until<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(value) = ready() {
                return value;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition timed out")
}

#[tokio::test]
async fn orchestrate_interrupt_keeps_a_background_child_and_its_report_wakes_it() {
    let dir = tempfile::tempdir().unwrap();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let started = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let parent_waiting = Arc::new(Notify::new());
    let runtime = runtime_with({
        let (slot, started, release, parent_waiting) =
            (slot.clone(), started.clone(), release.clone(), parent_waiting.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_text(request, "[Notification: sub agent finished]") {
                    return Reply::Text("ack".into());
                }
                if has_tool_call(request) {
                    return Reply::WaitHang { started: parent_waiting.clone() };
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "build", "prompt": "work", "wait": false}),
                };
            }
            Reply::Gated { started: started.clone(), release: release.clone(), text: "child done".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    started.notified().await;
    let child = until(|| child_of(&runtime, &root.id)).await;
    parent_waiting.notified().await;
    assert!(runtime.has_turn(&root.id) && runtime.has_turn(&child.id));

    assert!(runtime.interrupt(&root.id, None).await.unwrap());
    assert!(!runtime.has_turn(&root.id));
    assert!(runtime.has_turn(&child.id), "the child was stopped");
    assert!(Runtime::resume_marker(&runtime.session(&child.id).unwrap()).is_none());
    assert_eq!(runtime.state().notify.get(&child.id).map(String::as_str), Some(root.id.as_str()));

    release.cancel();
    until(|| has_assistant(&runtime, &root.id, "ack").then_some(())).await;
    let reports = report_messages(&runtime, &root.id);
    assert_eq!(reports.len(), 1, "reports: {reports:?}");
    assert!(reports[0].contains("child done"), "{}", reports[0]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn orchestrate_interrupt_keeps_a_waited_child_and_its_single_report_reaches_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let started = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let runtime = runtime_with({
        let (slot, started, release) = (slot.clone(), started.clone(), release.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_text(request, "[Notification: sub agent finished]") {
                    return Reply::Text("ack".into());
                }
                if has_tool_call(request) {
                    return Reply::Hang;
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "build", "prompt": "work", "wait": true}),
                };
            }
            Reply::Gated { started: started.clone(), release: release.clone(), text: "child done".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    started.notified().await;
    let child = until(|| child_of(&runtime, &root.id)).await;
    until(|| has_session_tool_call(&runtime, &root.id).then_some(())).await;

    assert!(runtime.interrupt(&root.id, None).await.unwrap());
    assert!(!runtime.has_turn(&root.id));
    assert!(runtime.has_turn(&child.id), "the waited child was stopped");
    let dangling = tool_results(&runtime, &root.id);
    let result = dangling.iter().find(|o| o.contains("while sub agent")).expect("no dangling sub agent result");
    assert!(
        result.contains("interrupted by the user while sub agent ")
            && result.contains(
                "was working; the sub agent was not stopped and is still working. Its result will arrive as a sub \
             agent report."
            ),
        "{result}"
    );
    assert!(!result.contains("was interrupted too"), "{result}");
    assert!(result.contains("`message_session`"), "{result}");

    // Release right after the interrupt so the report either arrives through the finishing child or is
    // delivered by the unwinding wait; either way it must land exactly once.
    release.cancel();
    until(|| has_assistant(&runtime, &root.id, "ack").then_some(())).await;
    let reports = report_messages(&runtime, &root.id);
    assert_eq!(reports.len(), 1, "reports: {reports:?}");
    assert!(reports[0].contains("child done"), "{}", reports[0]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn orchestrate_interrupt_preserves_a_childs_pending_question_and_approval() {
    let dir = tempfile::tempdir().unwrap();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let parent_waiting = Arc::new(Notify::new());
    let runtime = runtime_with({
        let (slot, parent_waiting) = (slot.clone(), parent_waiting.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_tool_call(request) {
                    return Reply::WaitHang { started: parent_waiting.clone() };
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "build", "prompt": "work", "wait": false}),
                };
            }
            Reply::Call { id: "cb".into(), name: "bash".into(), arguments: json!({"command": "echo hi"}) }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "ask");
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    let child = until(|| child_of(&runtime, &root.id)).await;
    until(|| (!runtime.pending_approvals(&child.id).is_empty()).then_some(())).await;
    parent_waiting.notified().await;
    let questions =
        nx_types::questions::normalize_request(&json!({"questions": [{"id": "a", "question": "?"}]})).unwrap();
    let (inner, sid, asked) = (runtime.clone(), child.id.clone(), questions);
    let question_task = tokio::spawn(async move { inner.ask_user(&sid, Some("qcall"), asked).await });
    until(|| runtime.pending_questions(Some(&child.id)).into_iter().next()).await;

    assert!(runtime.interrupt(&root.id, None).await.unwrap());
    assert!(!runtime.has_turn(&root.id));
    assert!(runtime.has_turn(&child.id));
    assert!(!runtime.pending_approvals(&child.id).is_empty(), "the child's approval was cancelled");
    assert!(!runtime.pending_questions(Some(&child.id)).is_empty(), "the child's question was cancelled");

    question_task.abort();
    runtime.interrupt(&child.id, Some("test cleanup")).await.unwrap();
    assert!(!runtime.has_turn(&child.id));
    runtime.shutdown().await;
}

#[tokio::test]
async fn orchestrate_interrupt_and_send_starts_the_new_turn_while_the_child_runs() {
    let dir = tempfile::tempdir().unwrap();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let started = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let runtime = runtime_with({
        let (slot, started, release) = (slot.clone(), started.clone(), release.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_text(request, "[Notification: sub agent finished]") {
                    return Reply::Text("ack".into());
                }
                if has_text(request, "new direction") {
                    return Reply::Text("new plan".into());
                }
                if has_tool_call(request) {
                    return Reply::Hang;
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "build", "prompt": "work", "wait": true}),
                };
            }
            Reply::Gated { started: started.clone(), release: release.clone(), text: "child done".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    started.notified().await;
    let child = until(|| child_of(&runtime, &root.id)).await;
    until(|| has_session_tool_call(&runtime, &root.id).then_some(())).await;

    let result =
        runtime.interrupt_prompt(&root.id, Prompt { text: "new direction".into(), ..Prompt::default() }, false).await;
    assert!(result.is_ok(), "{result:?}");
    until(|| has_assistant(&runtime, &root.id, "new plan").then_some(())).await;
    assert!(has_assistant(&runtime, &root.id, "new plan"));
    assert!(runtime.has_turn(&child.id), "interrupt-and-send stopped the child");

    release.cancel();
    until(|| has_assistant(&runtime, &root.id, "ack").then_some(())).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(report_messages(&runtime, &root.id).len(), 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_build_parent_still_stops_its_children_and_marks_them_for_resume() {
    let dir = tempfile::tempdir().unwrap();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let started = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let parent_waiting = Arc::new(Notify::new());
    let runtime = runtime_with({
        let (slot, started, release, parent_waiting) =
            (slot.clone(), started.clone(), release.clone(), parent_waiting.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_tool_call(request) {
                    return Reply::WaitHang { started: parent_waiting.clone() };
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "quick", "prompt": "work", "wait": false}),
                };
            }
            Reply::Gated { started: started.clone(), release: release.clone(), text: "child done".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "build", "allow");
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    started.notified().await;
    let child = until(|| child_of(&runtime, &root.id)).await;
    parent_waiting.notified().await;

    assert!(runtime.interrupt(&root.id, None).await.unwrap());
    assert!(!runtime.has_turn(&root.id));
    assert!(!runtime.has_turn(&child.id), "a build child kept running");
    let marker = Runtime::resume_marker(&runtime.session(&child.id).unwrap()).expect("no resume marker");
    assert_eq!(marker["with"], root.id.as_str());
    runtime.shutdown().await;
}

#[tokio::test]
async fn an_orchestrate_parent_non_user_interrupt_still_stops_a_waited_child() {
    let dir = tempfile::tempdir().unwrap();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let started = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let runtime = runtime_with({
        let (slot, started, release) = (slot.clone(), started.clone(), release.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_tool_call(request) {
                    return Reply::Hang;
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "build", "prompt": "work", "wait": true}),
                };
            }
            Reply::Gated { started: started.clone(), release: release.clone(), text: "child done".into() }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    *slot.lock().unwrap() = Some(root.id.clone());
    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    started.notified().await;
    let child = until(|| child_of(&runtime, &root.id)).await;
    until(|| has_session_tool_call(&runtime, &root.id).then_some(())).await;

    assert!(runtime.interrupt(&root.id, Some("the session was deleted")).await.unwrap());
    assert!(!runtime.has_turn(&root.id));
    assert!(!runtime.has_turn(&child.id), "a non-user interrupt left the waited child running");
    assert!(Runtime::resume_marker(&runtime.session(&child.id).unwrap()).is_none());
    tokio::task::yield_now().await;
    assert!(report_messages(&runtime, &root.id).is_empty());
    let dangling = tool_results(&runtime, &root.id);
    assert!(dangling.iter().any(|o| o.contains("was interrupted too")), "{dangling:?}");
    assert!(!dangling.iter().any(|o| o.contains("was not stopped and is still working")), "{dangling:?}");
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_kept_waited_child_that_is_handing_off_reports_only_from_its_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("ack".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    let child = |continued_from: Option<String>| {
        let fields = NewSession {
            model: Some("codex/scripted".into()),
            agent: Some("quick".into()),
            parent: Some(root.clone()),
            continued_from,
            ..NewSession::default()
        };
        runtime.create_session(&project, &fields, None, None).unwrap()
    };
    let old = child(None);
    let new = child(Some(old.id.clone()));

    // The new session exists, but its first turn has not started: nothing may be reported yet.
    runtime.state().handoffs.insert(old.id.clone());
    runtime.route_kept_wait_report(&old.id, &root.id).await.unwrap();
    assert!(report_messages(&runtime, &root.id).is_empty());
    assert_eq!(runtime.state().notify.get(&new.id), Some(&root.id));
    assert!(!runtime.state().notify.contains_key(&old.id));

    // Both already finished: the report is delivered at once, and only once.
    runtime.state().handoffs.remove(&old.id);
    runtime.route_kept_wait_report(&old.id, &root.id).await.unwrap();
    runtime.deliver(&new.id).await.unwrap();
    until(|| has_assistant(&runtime, &root.id, "ack").then_some(())).await;
    let reports = report_messages(&runtime, &root.id);
    assert_eq!(reports.len(), 1, "reports: {reports:?}");
    assert!(reports[0].contains(&new.id), "{}", reports[0]);
    runtime.shutdown().await;
}

fn root_session_in(
    root: &Arc<Runtime>,
    project: &nx_types::Project,
    directory: &std::path::Path,
    agent: &str,
    permission: &str,
) -> Session {
    let fields = NewSession {
        title: Some("root".into()),
        model: Some("codex/scripted".into()),
        permission: Some(permission.into()),
        agent: Some(agent.into()),
        directory: Some(directory.to_string_lossy().into_owned()),
        ..NewSession::default()
    };
    root.create_session(project, &fields, None, None).unwrap()
}

fn resolved(path: &std::path::Path) -> String {
    nx_types::resolve_path(path).to_string_lossy().into_owned()
}

#[tokio::test]
async fn session_directory_absolute_starts_child_there_with_its_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    let target = dir.path().join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("AGENTS.md"), "INSTRUCTIONS FROM TARGET\n").unwrap();

    runtime
        .launch(
            &root.id,
            &json!({"agent": "build", "prompt": "work", "wait": false, "directory": target.to_string_lossy()}),
            None,
            false,
        )
        .await
        .unwrap();
    let child = until(|| child_of(&runtime, &root.id)).await;
    assert_eq!(child.directory, resolved(&target));
    assert_eq!(child.project_id, root.project_id);
    let snapshot = runtime.snapshot_for(&child).unwrap();
    assert_eq!(snapshot["instruction_file"]["path"], json!(resolved(&target.join("AGENTS.md"))));
    assert_eq!(snapshot["instruction_file"]["content"], "INSTRUCTIONS FROM TARGET\n");
    assert!(snapshot["system_prompt"].as_str().unwrap().contains("INSTRUCTIONS FROM TARGET"));
    runtime.shutdown().await;
}

#[tokio::test]
async fn session_directory_relative_resolves_against_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let parent_dir = dir.path().join("parent");
    let child_dir = parent_dir.join("child");
    std::fs::create_dir_all(&child_dir).unwrap();
    let root = root_session_in(&runtime, &project, &parent_dir, "orchestrate", "allow");

    runtime
        .launch(
            &root.id,
            &json!({"agent": "build", "prompt": "work", "wait": false, "directory": "child"}),
            None,
            false,
        )
        .await
        .unwrap();
    let child = until(|| child_of(&runtime, &root.id)).await;
    assert_eq!(child.directory, resolved(&child_dir));
    assert_eq!(child.project_id, root.project_id);
    runtime.shutdown().await;
}

#[tokio::test]
async fn session_directory_missing_or_file_fails_and_creates_no_child() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    let missing = dir.path().join("missing");
    let file = dir.path().join("a-file");
    std::fs::write(&file, "not a directory").unwrap();

    for (path, bad) in [(&missing, "missing"), (&file, "a-file")] {
        let error = runtime
            .launch(
                &root.id,
                &json!({"agent": "build", "prompt": "work", "wait": false, "directory": dir.path().join(bad).to_string_lossy()}),
                None,
                false,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&resolved(path)), "{error}");
        assert!(error.contains("is not an existing directory"), "{error}");
        assert!(child_of(&runtime, &root.id).is_none());
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn session_directory_omitted_uses_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let parent_dir = dir.path().join("parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let root = root_session_in(&runtime, &project, &parent_dir, "orchestrate", "allow");

    runtime.launch(&root.id, &json!({"agent": "build", "prompt": "work", "wait": false}), None, false).await.unwrap();
    let child = until(|| child_of(&runtime, &root.id)).await;
    assert_eq!(child.directory, root.directory);
    assert_eq!(child.project_id, root.project_id);
    runtime.shutdown().await;
}

#[tokio::test]
async fn fork_with_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    let target = dir.path().join("target");
    std::fs::create_dir_all(&target).unwrap();

    let error = runtime
        .launch(
            &root.id,
            &json!({"agent": "fork", "prompt": "check", "directory": target.to_string_lossy()}),
            None,
            true,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("`fork` does not take directory"), "{error}");
    assert!(child_of(&runtime, &root.id).is_none());
    runtime.shutdown().await;
}

#[tokio::test]
async fn session_directory_child_write_lands_in_directory_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("worktree");
    std::fs::create_dir_all(&target).unwrap();
    let target_text = target.to_string_lossy().into_owned();
    let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let runtime = runtime_with({
        let (slot, target_text) = (slot.clone(), target_text.clone());
        move |request| {
            if parent_of(request, &slot) {
                if has_tool_call(request) {
                    return Reply::Text("ack".into());
                }
                return Reply::Call {
                    id: "c1".into(),
                    name: "session".into(),
                    arguments: json!({"agent": "build", "prompt": "write the file", "wait": true, "directory": target_text}),
                };
            }
            if has_tool_call(request) {
                return Reply::Text("done".into());
            }
            Reply::Call {
                id: "w1".into(),
                name: "write".into(),
                arguments: json!({"path": "relative.txt", "content": "hello from child\n"}),
            }
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    *slot.lock().unwrap() = Some(root.id.clone());

    runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    let child = until(|| child_of(&runtime, &root.id)).await;
    until(|| target.join("relative.txt").is_file().then_some(())).await;
    until(|| has_assistant(&runtime, &child.id, "done").then_some(())).await;
    assert_eq!(std::fs::read_to_string(target.join("relative.txt")).unwrap(), "hello from child\n");
    let results = tool_results(&runtime, &child.id);
    assert!(!results.iter().any(|o| o.contains("outside the workspace")), "{results:?}");
    assert!(results.iter().any(|o| o.contains("relative.txt")), "{results:?}");
    runtime.shutdown().await;
}
