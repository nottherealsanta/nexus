//! The Manager's hidden context document: what it is given, what it did, and how cuts are announced.

use std::sync::Arc;

use nx_types::{Message, Part, Reasoning, Role, Text, ToolCall, ToolResult};
use serde_json::json;

use crate::support::*;

struct Rig {
    _dir: tempfile::TempDir,
    store: nx_store::Store,
    runtime: Arc<FakeRuntime>,
    service: Arc<nx_manager::service::ManagerService>,
    stream: String,
}

async fn rig(enabled: bool) -> Rig {
    test_home();
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("nexus.db")).unwrap();
    if enabled {
        write_config(dir.path(), "duplex", "mock/manager_demo");
    }
    let sink = TestSink::new();
    let runtime = FakeRuntime::new(store.clone(), sink);
    let views = FakeViews::new();
    views.attach("stream_ctx");
    let service = make_service(runtime.clone(), store.clone(), dir.path(), Some(views));
    Rig { _dir: dir, store, runtime, service, stream: "stream_ctx".into() }
}

async fn settle(service: &Arc<nx_manager::service::ManagerService>) {
    until(
        || {
            !service.is_working()
                && service.queue_len() == 0
                && service.current_call().is_some_and(|c| c.phase == "idle")
        },
        "the Manager to settle",
    )
    .await;
}

#[tokio::test]
async fn with_no_episode_it_says_so_instead_of_failing() {
    let r = rig(true).await;
    let body = r.service.context_view();
    assert!(body["episode"].is_null());
    assert_eq!(body["episodes"], json!([]));
    assert_eq!(body["title"], "Manager context");
    assert!(body["document"].as_str().unwrap().contains("no episode yet"));
}

#[tokio::test]
async fn it_shows_the_episode_recap_state_and_the_recent_log() {
    let r = rig(true).await;
    let script: Script = Arc::new(|shared, session, _turn| {
        Box::pin(async move {
            let db = shared.store.db();
            let call =
                ToolCall { id: "call_1".into(), name: "overview".into(), arguments: "{}".into(), ..Default::default() };
            let assistant = Message::new(
                Role::Assistant,
                vec![
                    Part::Text(Text::new("Here is what is going on.")),
                    Part::Reasoning(Reasoning {
                        summary: "Looked at the overview first.".into(),
                        ..Default::default()
                    }),
                    Part::ToolCall(call),
                ],
            );
            db.append_message(&session, &assistant, None, &[]).unwrap();
            let result =
                ToolResult { call_id: "call_1".into(), output: "nothing is waiting".into(), ..Default::default() };
            let tool = Message::new(Role::Tool, vec![Part::ToolResult(result)]);
            db.append_message(&session, &tool, None, &[]).unwrap();
            shared.emit(&session, "text_delta", json!({"text": "Here is what is going on."}))?;
            Ok(())
        })
    });
    r.runtime.push_script(script);
    r.service.start(&r.stream, "tui", true).await.unwrap();
    r.service.say(&r.stream, &json!("what's going on?"), &json!("typed")).unwrap();
    settle(&r.service).await;

    let episode = r.service.current_episode().expect("episode");
    let body = r.service.context_view();
    assert_eq!(body["episode"]["id"], episode.id);
    assert_eq!(body["episodes"][0]["id"], episode.id);
    assert_eq!(body["episodes"][0]["current"], true);
    let doc = body["document"].as_str().unwrap();
    for want in [
        "Episodes",
        "Recap",
        "State snapshot and deltas",
        "State snapshot",
        "Recent log",
        "what's going on?",
        "Tool overview",
        "result:",
        episode.id.as_str(),
        "Looked at the overview first.",
    ] {
        assert!(doc.contains(want), "missing {want:?}\n{doc}");
    }
    assert!(!doc.contains("<user_said") && !doc.contains("<nexus_state>"));
}

#[tokio::test]
async fn long_logs_and_blocks_announce_what_was_cut() {
    let r = rig(true).await;
    r.runtime.push_script(silent_script());
    r.service.start(&r.stream, "tui", true).await.unwrap();
    r.service.say(&r.stream, &json!("what's going on?"), &json!("typed")).unwrap();
    settle(&r.service).await;
    let episode = r.service.current_episode().unwrap();
    for i in 0..60 {
        let text = format!("long answer {i} {}", "x".repeat(1400));
        let message = Message::new(Role::Assistant, vec![Part::Text(Text::new(text))]);
        r.store.db().append_message(&episode.id, &message, None, &[]).unwrap();
    }
    let body = r.service.context_view();
    let doc = body["document"].as_str().unwrap();
    assert!(doc.contains("earlier not shown"));
    assert!(doc.contains("Clipped:"));
    assert!(body["clipped"]["log"].as_u64().unwrap() > 0);
    assert!(body["clipped"]["entries"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn archived_episode_starts_new_episode() {
    let r = rig(true).await;
    r.service.set_narrator(Arc::new(|_material| Box::pin(async { Ok("Earlier episode recap.".to_owned()) })));
    r.runtime.push_script(silent_script());
    r.service.start(&r.stream, "tui", true).await.unwrap();
    r.service.say(&r.stream, &json!("note"), &json!("typed")).unwrap();
    settle(&r.service).await;
    let previous = r.service.current_episode().unwrap();
    let archived = r.store.db().set_tree_archived(&previous.id, true).unwrap();
    assert!(archived.1);
    r.runtime.push_script(silent_script());
    r.service.say(&r.stream, &json!("note"), &json!("typed")).unwrap();
    settle(&r.service).await;
    let body = r.service.context_view();
    assert_eq!(body["episodes"].as_array().unwrap().len(), 2);
    assert_ne!(body["episode"]["id"].as_str().unwrap(), previous.id);
    assert!(body["document"].as_str().unwrap().contains("Earlier episode recap."));
}

#[tokio::test]
async fn recap_uses_the_model_and_falls_back_without_one() {
    let r = rig(true).await;
    let provider = ScriptedProvider::new(vec![ScriptedProvider::text("The user asked what is going on; I checked.")]);
    r.service.set_provider_lookup(Arc::new(FixedLookup {
        provider: provider.clone(),
        model: "manager_demo".into(),
        error: None,
    }));
    r.runtime.push_script(assistant_events("I looked at it."));
    r.service.start(&r.stream, "tui", true).await.unwrap();
    r.service.say(&r.stream, &json!("what's going on?"), &json!("typed")).unwrap();
    settle(&r.service).await;
    let episode = r.service.current_episode().unwrap();
    let recap = r.service.recap(&episode).await.unwrap();
    assert!(recap.contains("The user asked what is going on; I checked."), "{recap}");
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].conversation_id.as_deref(), Some("manager-recap"));
        assert!(requests[0].tools.is_empty());
        assert!(requests[0].instructions.contains("Summarise this conversation"));
    }
    r.service.set_provider_lookup(Arc::new(FixedLookup {
        provider: provider.clone(),
        model: "manager_demo".into(),
        error: Some("model down".into()),
    }));
    let fallback = r.service.recap(&episode).await.unwrap();
    assert!(!fallback.contains("The user asked what is going on; I checked."));
    assert!(fallback.contains("what's going on?"), "{fallback}");
}
