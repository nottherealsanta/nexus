//! Client actions: events and audit, public-URL refusal, authority/rate limits, and fuzzy navigation targets.

use std::collections::HashSet;

use nx_manager::turn::TurnState;
use nx_types::Session;
use serde_json::{Map, Value, json};

use crate::support::*;

fn set_turn(rig: &TestRig, source: &str, heard: &str, index: i64) {
    let turn = TurnState::new("turn", source, heard, index);
    rig.service.with_state(|state| state.turn = Some(turn));
}

fn audit(rig: &TestRig) -> Vec<Map<String, Value>> {
    rig.store.db().audit(100, None).unwrap()
}

async fn navigated(rig: &TestRig, name: &str, args: Value) -> (String, Value) {
    let tools = rig.service.tools.clone();
    let svc = rig.service.clone();
    let name = name.to_owned();
    let before = rig.of("manager.navigate").len();
    let task = tokio::spawn(async move { tools.call(&svc, &name, args, None).await });
    until(|| rig.of("manager.navigate").len() > before, "the navigation request").await;
    let event = rig.of("manager.navigate").pop().unwrap();
    let request_id = event["data"]["request_id"].as_str().unwrap().to_owned();
    assert!(rig.service.navigate_result(&rig.stream, &request_id, true, None).unwrap());
    let out = task.await.unwrap().unwrap();
    (out, event["data"].clone())
}

#[tokio::test]
async fn client_events_and_audit() {
    let rig = TestRig::new();
    set_turn(&rig, "typed", "open it", 1);
    let url = "https://huggingface.co/path";
    rig.service.tools.call(&rig.service, "open_website", json!({"url": url}), None).await.unwrap();
    rig.service.tools.call(&rig.service, "start_recording", json!({}), None).await.unwrap();
    assert_eq!(rig.of("open_url").last().unwrap()["data"], json!({"url": url}));
    assert_eq!(rig.of("start_recording").last().unwrap()["data"], json!({}));
    let tools: HashSet<String> =
        audit(&rig).into_iter().filter_map(|row| row.get("tool").and_then(Value::as_str).map(str::to_owned)).collect();
    assert!(tools.contains("open_website") && tools.contains("start_recording"), "{tools:?}");
    assert!(rig.service.with_state(|state| state.turn.as_ref().is_some_and(|turn| turn.acted)));
}

#[tokio::test]
async fn reject_non_public_urls() {
    let urls = [
        "file:///tmp/a",
        "http://localhost",
        "http://foo.localhost",
        "http://127.0.0.1",
        "https://[::1]/",
        "http://192.168.1.1",
        "https://foo.local",
        "https://example.com@127.0.0.1",
        "https://example.com bad",
        "https://example.com:99999",
    ];
    for url in urls {
        let rig = TestRig::new();
        set_turn(&rig, "typed", "open it", 1);
        rig.service.tools.call(&rig.service, "open_website", json!({"url": url}), None).await.unwrap_err();
        let rows = audit(&rig);
        assert_eq!(rows[0]["ok"], json!(false), "{url}: {rows:?}");
        assert!(rig.of("open_url").is_empty(), "{url}");
    }
}

#[tokio::test]
async fn tools_require_authority_and_rate_limit() {
    let rig = TestRig::new();
    set_turn(&rig, "wake", "open it", 1);
    rig.service.tools.call(&rig.service, "start_recording", json!({}), None).await.unwrap_err();
    assert_eq!(audit(&rig)[0]["ok"], json!(false));
    assert!(rig.of("start_recording").is_empty());

    set_turn(&rig, "typed", "open it", 1);
    // TURN_TOTAL is 8 in the Manager's rate limiter, as in Python.
    rig.service.with_state(|state| {
        state.turn.as_mut().unwrap().counts.insert("other".into(), 8);
    });
    let error = rig.service.tools.call(&rig.service, "start_recording", json!({}), None).await.unwrap_err();
    assert!(error.0.contains("too many actions in one turn"), "{}", error.0);
    assert_eq!(audit(&rig)[0]["ok"], json!(false));
    assert!(rig.of("start_recording").is_empty());
}

#[tokio::test]
async fn open_project_fuzzy_and_session_rank() {
    let rig = TestRig::new();
    let project = rig.project("nexus");
    let session: Session = rig.seed(&project, "Fix broken sidebar", "fix sidebar", "done");
    rig.start().await.unwrap();
    set_turn(&rig, "typed", "open it", 1);

    let (out, event) = navigated(&rig, "open_project", json!({"name": "nexu"})).await;
    assert_eq!(event["project"], json!(project.id), "{event}");
    assert!(event.get("session").is_none(), "{event}");
    assert!(out.contains("nexus"), "{out}");

    let (out, event) = navigated(&rig, "open_session", json!({"topic": "Fix broken sidebar"})).await;
    assert_eq!(event["session"], json!(session.id), "{event}");
    assert_eq!(event["project"], json!(project.id), "{event}");
    assert!(!out.is_empty());

    let error = rig
        .service
        .tools
        .call(&rig.service, "open_session", json!({"topic": "unrelated astronomic quantum neutron"}), None)
        .await
        .unwrap_err();
    assert!(!error.0.is_empty());
    let tools: HashSet<String> =
        audit(&rig).into_iter().filter_map(|row| row.get("tool").and_then(Value::as_str).map(str::to_owned)).collect();
    assert!(tools.contains("open_project") && tools.contains("open_session"), "{tools:?}");
}

#[tokio::test]
async fn open_project_path_succeeds_when_navigation_is_refused_or_times_out() {
    let rig = TestRig::new();
    rig.start().await.unwrap();
    set_turn(&rig, "typed", "open it", 1);

    let refused = rig._dir.path().join("PreviewProject");
    std::fs::create_dir_all(&refused).unwrap();
    let tools = rig.service.tools.clone();
    let svc = rig.service.clone();
    let refused_text = refused.to_string_lossy().into_owned();
    let before = rig.of("manager.navigate").len();
    let task = tokio::spawn(async move { tools.call(&svc, "open_project", json!({"path": refused_text}), None).await });
    until(|| rig.of("manager.navigate").len() > before, "the refused navigation request").await;
    let event = rig.of("manager.navigate").pop().unwrap();
    let request_id = event["data"]["request_id"].as_str().unwrap().to_owned();
    assert!(rig.service.navigate_result(&rig.stream, &request_id, false, Some("the client refused".into())).unwrap());
    let out = task.await.unwrap().unwrap();
    assert!(out.contains("Registered project PreviewProject at "), "{out}");
    assert!(out.ends_with(". The screen did not move: the client refused."), "{out}");

    let slow = rig._dir.path().join("TimeoutProject");
    std::fs::create_dir_all(&slow).unwrap();
    let tools = rig.service.tools.clone();
    let svc = rig.service.clone();
    let slow_text = slow.to_string_lossy().into_owned();
    let before = rig.of("manager.navigate").len();
    let task = tokio::spawn(async move { tools.call(&svc, "open_project", json!({"path": slow_text}), None).await });
    until(|| rig.of("manager.navigate").len() > before, "the timed-out navigation request").await;
    let out = task.await.unwrap().unwrap();
    assert!(out.contains("Registered project TimeoutProject at "), "{out}");
    assert!(out.ends_with(". The screen did not move: the client did not confirm the move in time."), "{out}");
    let projects: Vec<String> = rig.store.db().projects(false).unwrap().into_iter().map(|p| p.name).collect();
    assert!(projects.contains(&"PreviewProject".to_owned()) && projects.contains(&"TimeoutProject".to_owned()), "{projects:?}");
}
