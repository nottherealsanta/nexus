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

async fn run_code_direct(runtime: &Runtime, session: &Session, code: &str) -> String {
    let tree = runtime.shared_store_root(session).unwrap();
    let ctx = nx_types::ToolContext::new(std::path::PathBuf::from(&session.directory));
    let run = nx_tools::kernels::Run {
        root: session.id.clone(),
        caller: session.id.clone(),
        tree: tree.id,
        tree_created: tree.created,
        ctx,
        tools: Vec::new(),
        approve: Arc::new(|_, _| Box::pin(async { Ok(true) })),
        publish: Arc::new(|_, _| {}),
        isolated: false,
        kernel_tools: Vec::new(),
    };
    match runtime.kernels.run(json!({"code": code}), run).await {
        Ok(output) => output.text,
        Err(error) => format!("error: {error}"),
    }
}

fn has_code_tool(request: &Request) -> bool {
    request.tools.iter().any(|tool| tool.name == "code")
}

#[tokio::test]
async fn fork_gets_a_variable_copy_and_share_kernel_still_borrows() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|request| {
        if !has_code_tool(request) {
            return Reply::Text("title".into());
        }
        if has_tool_call(request) {
            return Reply::Text("fork done".into());
        }
        Reply::Call { id: "c1".into(), name: "code".into(), arguments: json!({"code": "x + 1"}) }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    assert!(run_code_direct(&runtime, &root, "x = 41\nx").await.contains("Out [1]: 41"));
    let report = runtime
        .launch(&root.id, &json!({"agent": "fork", "prompt": "read x", "wait": true}), None, true)
        .await
        .unwrap();
    assert!(report.contains("fork done"), "{report}");
    let child = child_of(&runtime, &root.id).unwrap();
    let results = tool_results(&runtime, &child.id);
    assert!(results.iter().any(|output| output.contains("Out [1]: 42")), "{results:?}");
    let parent = run_code_direct(&runtime, &root, "x").await;
    assert!(parent.contains("Out [2]: 41"), "{parent}");
    runtime.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|request| {
        if !has_code_tool(request) {
            return Reply::Text("title".into());
        }
        if has_tool_call(request) {
            return Reply::Text("shared done".into());
        }
        Reply::Call { id: "c1".into(), name: "code".into(), arguments: json!({"code": "x = x + 1\nx"}) }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    assert!(run_code_direct(&runtime, &root, "x = 41\nx").await.contains("Out [1]: 41"));
    let report = runtime
        .launch(
            &root.id,
            &json!({"agent": "build", "prompt": "increment x", "wait": true, "share_kernel": true}),
            None,
            true,
        )
        .await
        .unwrap();
    assert!(report.contains("shared done"), "{report}");
    let child = child_of(&runtime, &root.id).unwrap();
    let results = tool_results(&runtime, &child.id);
    assert!(results.iter().any(|output| output.contains("Out [2]: 42")), "{results:?}");
    let parent = run_code_direct(&runtime, &root, "x").await;
    assert!(parent.contains("Out [3]: 42"), "{parent}");
    assert_eq!(runtime.kernels.list().len(), 1, "share_kernel created a second kernel");
    runtime.shutdown().await;
}

#[tokio::test]
async fn child_report_ends_with_shared_names_and_omits_the_line_when_none() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|request| {
        if !has_code_tool(request) {
            return Reply::Text("title".into());
        }
        if has_tool_call(request) {
            return Reply::Text("child done".into());
        }
        Reply::Call {
            id: "c1".into(),
            name: "code".into(),
            arguments: json!({"code": "share('call_sites', list(range(42)))\nshare('notes', 'x' * 1204)\nshare('single', 5)"}),
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    let report = runtime
        .launch(&root.id, &json!({"agent": "build", "prompt": "share things", "wait": true}), None, true)
        .await
        .unwrap();
    let line = report.rsplit('\n').next().unwrap();
    assert!(line.starts_with("shared: "), "{report}");
    assert!(line.contains("call_sites (list, 42 items)"), "{line}");
    assert!(line.contains("notes (str, 1,204 characters)"), "{line}");
    assert!(line.contains("single (int)"), "{line}");
    runtime.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|request| {
        if has_text(request, "[Notification: sub agent finished]") {
            return Reply::Text("ack".into());
        }
        if !has_code_tool(request) {
            return Reply::Text("title".into());
        }
        if has_tool_call(request) {
            return Reply::Text("background done".into());
        }
        Reply::Call { id: "c1".into(), name: "code".into(), arguments: json!({"code": "share('notes', 'y' * 1204)"}) }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    runtime
        .launch(&root.id, &json!({"agent": "build", "prompt": "share in background", "wait": false}), None, false)
        .await
        .unwrap();
    let reports = until(|| {
        let reports = report_messages(&runtime, &root.id);
        (!reports.is_empty()).then_some(reports)
    })
    .await;
    assert!(reports[0].contains("background done"), "{}", reports[0]);
    assert!(reports[0].contains("shared: notes (str, 1,204 characters)"), "{}", reports[0]);
    runtime.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|request| {
        if !has_code_tool(request) {
            return Reply::Text("title".into());
        }
        if has_tool_call(request) {
            return Reply::Text("plain done".into());
        }
        Reply::Call { id: "c1".into(), name: "code".into(), arguments: json!({"code": "print('nothing shared')"}) }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    let report = runtime
        .launch(&root.id, &json!({"agent": "build", "prompt": "share nothing", "wait": true}), None, true)
        .await
        .unwrap();
    assert!(report.contains("plain done") && !report.contains("shared:"), "{report}");
    runtime.shutdown().await;
}

#[tokio::test]
async fn archive_delete_drop_shared_store_and_root_handoff_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    assert!(!run_code_direct(&runtime, &root, "share('k', {'v': 1})").await.starts_with("error:"));
    let view = runtime.shared_view(&root.id).await.unwrap();
    assert_eq!(view["root"], json!(root.id));
    assert_eq!(view["entries"].as_array().unwrap().len(), 1, "{view}");
    runtime.archive_session(&root.id, true, false).unwrap();
    let view = runtime.shared_view(&root.id).await.unwrap();
    assert!(view["entries"].as_array().unwrap().is_empty() && view["bytes"] == 0, "{view}");
    runtime.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    assert!(!run_code_direct(&runtime, &root, "share('k', 1)").await.starts_with("error:"));
    runtime.delete_session(&root.id, false).await.unwrap();
    let payload = runtime.kernels.shared_payload(&root.id).await;
    assert!(payload["entries"].as_array().unwrap().is_empty(), "{payload}");
    runtime.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with(|_| Reply::Text("done".into()));
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    runtime.prompt(&root.id, Prompt { text: "hello".into(), ..Prompt::default() }).unwrap();
    until(|| (has_assistant(&runtime, &root.id, "done") && !runtime.has_turn(&root.id)).then_some(())).await;
    assert!(!run_code_direct(&runtime, &root, "share('kept', [1, 2])").await.starts_with("error:"));
    let result = runtime.handoff(&root.id, "user").await.unwrap();
    let new_id = result["to"].as_str().unwrap().to_owned();
    let old = runtime.kernels.shared_payload(&root.id).await;
    let new = runtime.kernels.shared_payload(&new_id).await;
    assert!(old["entries"].as_array().unwrap().is_empty(), "{old}");
    assert_eq!(new["entries"][0]["name"], json!("kept"), "{new}");
    runtime.shutdown().await;
}

#[tokio::test]
async fn root_handoff_with_carried_child_moves_the_shared_store_and_child_handoff_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let child_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let slot = child_id.clone();
    let runtime = runtime_with(move |request| {
        if has_text(request, "The context window of this session is nearly full") {
            if has_text(request, "Carry sub agents:") {
                let id = slot.lock().unwrap().clone().unwrap_or_else(|| "none".into());
                return Reply::Text(format!("## Goal\ncarry the child\n\nCarry sub agents: {id}"));
            }
            return Reply::Text("## Goal\nhandoff\n".into());
        }
        if !has_code_tool(request) {
            return Reply::Text("title".into());
        }
        if has_text(request, "root context") {
            return Reply::Text("root ack".into());
        }
        if has_text(request, "child context") {
            return Reply::Text("child ack".into());
        }
        if has_tool_call(request) {
            return Reply::Text("child done".into());
        }
        if has_text(request, "grandchild") {
            return Reply::Call {
                id: "g1".into(),
                name: "code".into(),
                arguments: json!({"code": "print(shared('from_child'))\nshare('from_grandchild', [3])\n'ok'"}),
            };
        }
        Reply::Call {
            id: "c1".into(),
            name: "code".into(),
            arguments: json!({"code": "share('from_child', [1, 2])\n'ok'"}),
        }
    });
    let project = open(&runtime, &dir);
    let root = root_session(&runtime, &project, "orchestrate", "allow");
    runtime.prompt(&root.id, Prompt { text: "root context".into(), ..Prompt::default() }).unwrap();
    until(|| (has_assistant(&runtime, &root.id, "root ack") && !runtime.has_turn(&root.id)).then_some(())).await;
    let report = runtime
        .launch(&root.id, &json!({"agent": "build", "prompt": "share a value", "wait": true}), None, true)
        .await
        .unwrap();
    assert!(report.contains("child done") && report.contains("shared: from_child"), "{report}");
    let child = child_of(&runtime, &root.id).unwrap();
    *child_id.lock().unwrap() = Some(child.id.clone());
    let names = |payload: &Value| -> Vec<String> {
        payload["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
            .collect()
    };

    let result = runtime.handoff(&root.id, "user").await.unwrap();
    let new_id = result["to"].as_str().unwrap().to_owned();
    let old = runtime.kernels.shared_payload(&root.id).await;
    assert!(old["entries"].as_array().unwrap().is_empty(), "{old}");
    let view = runtime.shared_view(&new_id).await.unwrap();
    assert!(names(&view).contains(&"from_child".into()), "{view}");
    let successor = runtime.session(&new_id).unwrap();
    let got = run_code_direct(&runtime, &successor, "print(shared('from_child'))").await;
    assert!(got.contains("[1, 2]"), "{got}");
    let child_now = runtime.session(&child.id).unwrap();
    assert_eq!(child_now.parent_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(child_now.carried_to.as_deref(), Some(new_id.as_str()));
    let got = run_code_direct(&runtime, &child_now, "print(shared('from_child'))").await;
    assert!(got.contains("[1, 2]"), "carried child: {got}");
    let line = runtime.shared_report_line(&child.id).await;
    assert!(line.contains("from_child"), "{line}");

    let grandchild = runtime
        .launch(
            &child.id,
            &json!({"agent": "quick", "prompt": "grandchild reads and writes", "wait": true}),
            None,
            true,
        )
        .await
        .unwrap();
    assert!(grandchild.contains("child done") && grandchild.contains("shared: from_grandchild"), "{grandchild}");
    let view = runtime.shared_view(&new_id).await.unwrap();
    let stored = names(&view);
    assert!(stored.contains(&"from_child".into()) && stored.contains(&"from_grandchild".into()), "{view}");
    let got = run_code_direct(
        &runtime,
        &runtime.session(&child.id).unwrap(),
        "print(shared('from_child'), shared('from_grandchild'))",
    )
    .await;
    assert!(got.contains("[1, 2] [3]"), "{got}");

    runtime.prompt(&child.id, Prompt { text: "child context".into(), ..Prompt::default() }).unwrap();
    until(|| (has_assistant(&runtime, &child.id, "child ack") && !runtime.has_turn(&child.id)).then_some(())).await;
    let second = runtime.handoff(&new_id, "user").await.unwrap();
    let second_id = second["to"].as_str().unwrap().to_owned();
    let old_new = runtime.kernels.shared_payload(&new_id).await;
    assert!(old_new["entries"].as_array().unwrap().is_empty(), "{old_new}");
    let view = runtime.shared_view(&second_id).await.unwrap();
    let stored = names(&view);
    assert!(stored.contains(&"from_child".into()) && stored.contains(&"from_grandchild".into()), "{view}");
    let child_now = runtime.session(&child.id).unwrap();
    assert_eq!(child_now.parent_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(child_now.carried_to.as_deref(), Some(second_id.as_str()));
    let got = run_code_direct(&runtime, &child_now, "print(shared('from_child'), shared('from_grandchild'))").await;
    assert!(got.contains("[1, 2] [3]"), "carried child after second handoff: {got}");

    let child_handoff = runtime.handoff(&child.id, "user").await.unwrap();
    let new_child = child_handoff["to"].as_str().unwrap().to_owned();
    let kept = runtime.kernels.shared_payload(&second_id).await;
    let kept_names = names(&kept);
    assert!(kept_names.contains(&"from_child".into()) && kept_names.contains(&"from_grandchild".into()), "{kept}");
    let moved = runtime.kernels.shared_payload(&new_child).await;
    assert!(moved["entries"].as_array().unwrap().is_empty(), "{moved}");
    until(|| {
        let ids = runtime.read_db(|db| db.tree_ids(&root.id)).unwrap();
        let active = runtime.active_sessions();
        (!ids.iter().any(|id| active.contains(id))).then_some(())
    })
    .await;
    runtime.archive_session(&root.id, true, false).unwrap();
    let after_archive = runtime.shared_view(&second_id).await.unwrap();
    let stored = names(&after_archive);
    assert!(stored.contains(&"from_child".into()) && stored.contains(&"from_grandchild".into()), "{after_archive}");

    // A child carried to a session that was deleted since can still run code.
    runtime.delete_session(&second_id, true).await.unwrap();
    let orphan = runtime.session(&child.id).unwrap();
    assert_eq!(orphan.carried_to.as_deref(), Some(second_id.as_str()));
    assert_eq!(runtime.shared_store_root(&orphan).unwrap().id, root.id);
    runtime.shutdown().await;
}
