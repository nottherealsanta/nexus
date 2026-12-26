//! `test_export`. The API headers, the CLI file writing and response cancellation belong to the server and CLI.

use std::collections::HashSet;

use nx_store::export::{ExportView, FORMAT_VERSION, check_options, filename, media_type};
use nx_store::{NewSession, SessionUpdate};
use nx_types::{Message, Part, Reasoning, Role, Text, ToolCall, ToolResult};
use serde_json::{Value, json};

use crate::common::{Env, env, text};

fn run(view: &mut ExportView, format: &str) -> String {
    let mut out = String::new();
    view.stream(format, &mut |chunk| {
        out.push_str(chunk);
        Ok(())
    })
    .unwrap();
    out
}

fn open(env: &Env, session: &str, scope: &str, running: &HashSet<String>) -> ExportView {
    ExportView::open(&env.dir.path().join("nexus.db"), session, scope, running).unwrap()
}

fn export(env: &Env, session: &str, format: &str) -> String {
    run(&mut open(env, session, "session", &HashSet::new()), format)
}

fn document(env: &Env, session: &str) -> Value {
    serde_json::from_str(&export(env, session, "json")).unwrap()
}

fn with_snapshot(env: &Env, snapshot: Value) -> String {
    let new = NewSession { snapshot: Some(snapshot), ..NewSession::new("snap", "build") };
    env.store.db().create_session(&env.project, new).unwrap().id
}

#[test]
fn markdown_and_json_formats() {
    let env = env();
    let sid = with_snapshot(
        &env,
        json!({"origin": "created", "created": 1.0, "system_prompt": "You are Nexus.", "tool_definitions": {"bash": {}}}),
    );
    let call = ToolCall {
        id: "call_1".into(),
        name: "read".into(),
        arguments: r#"{"path": "a.txt"}"#.into(),
        origin: Some("codex".into()),
        raw: Some(json!({"type": "function_call"})),
    };
    let reasoning = Reasoning {
        summary: "Need to read a.txt".into(),
        origin: Some("codex".into()),
        raw: Some(json!({"encrypted_content": "ciphertext", "id": "rs1"})),
    };
    let result = ToolResult {
        call_id: "call_1".into(),
        output: "hello\n[clipped: 20 more lines]".into(),
        ..ToolResult::default()
    };
    let db = env.store.db();
    for message in [
        text(Role::User, "Please inspect a.txt"),
        Message::new(Role::Assistant, vec![Part::Reasoning(reasoning), Part::ToolCall(call)]),
        Message::new(Role::Tool, vec![Part::ToolResult(result)]),
        text(Role::User, "[Nexus notice: tool availability changed] bash is now switched off."),
    ] {
        db.append_message(&sid, &message, None, &[]).unwrap();
    }
    let markdown = export(&env, &sid, "markdown");
    for expected in [
        "### Stored context, in order",
        "#### Message 1 · user",
        "Please inspect a.txt",
        "Readable reasoning summary:",
        "Encrypted reasoning: present (10 characters of encrypted state) and not readable",
        "Tool call",
        "Tool result",
        "\"path\": \"a.txt\"",
        "[clipped: 20 more lines]",
        "Kind: context notice stored as a user message",
        "origin `codex` · raw wire item: present",
        "You are Nexus.",
        "Stored snapshot tool definitions",
        "may not yet have been sent",
    ] {
        assert!(markdown.contains(expected), "{expected}: {markdown}");
    }
    assert!(markdown.starts_with("# Nexus session export") && markdown.contains(&format!("## Session `{sid}`")));
    assert!(!markdown.contains("the model received it"));

    let doc = document(&env, &sid);
    assert_eq!(
        (doc["format"].as_str(), doc["format_version"].as_i64()),
        (Some("nexus.session-export"), Some(FORMAT_VERSION))
    );
    assert_eq!((doc["scope"].as_str(), doc["root"].as_str()), (Some("session"), Some(sid.as_str())));
    assert_eq!(doc["state"]["durable_partial"], false);
    assert_eq!(doc["boundary"]["counts"][&sid]["messages"], 4);
    let exported = &doc["sessions"][0];
    assert_eq!(exported["session"]["archived"], false);
    assert_eq!(exported["snapshot"]["origin"], "created");
    assert!(exported["snapshot_notice"].as_str().unwrap().starts_with("Recorded when the session was created"));
    let seqs: Vec<i64> = exported["messages"].as_array().unwrap().iter().map(|m| m["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs, [1, 2, 3, 4]);

    assert_eq!(media_type("markdown"), "text/markdown; charset=utf-8");
    assert_eq!(media_type("json"), "application/json; charset=utf-8");
    assert!(filename(&sid, "tree", "markdown", 0.0).ends_with(".md"));
    assert_eq!(check_options(Some("json"), None).unwrap(), ("json", "session"));
    assert!(check_options(None, None).is_err() && check_options(Some("xml"), None).is_err());
    assert!(check_options(Some("json"), Some("all")).is_err());
}

#[test]
fn scopes_archived_sessions_and_running_state() {
    let env = env();
    let parent = env.store.db().session(&env.session).unwrap().unwrap();
    let new = NewSession { parent: Some(parent), ..NewSession::new("child", "explore") };
    let child = env.store.db().create_session(&env.project, new).unwrap().id;
    env.store.db().append_message(&env.session, &text(Role::User, "parent words"), None, &[]).unwrap();
    env.store.db().append_message(&child, &text(Role::User, "child words"), None, &[]).unwrap();
    let alone = export(&env, &env.session, "json");
    assert!(alone.contains("parent words") && !alone.contains("child words"));
    env.store.db().set_tree_archived(&env.session, true).unwrap();
    let running = HashSet::from([child.clone()]);
    let mut view = open(&env, &env.session, "tree", &running);
    assert_eq!(view.state()["running"], true);
    let tree: Value = serde_json::from_str(&run(&mut view, "json")).unwrap();
    assert_eq!(tree["state"]["running_sessions"], json!([child]));
    let sessions = tree["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["session"]["archived"], true);
    assert_eq!(sessions[1]["state"], json!({"running": true, "durable_partial": true}));
    assert_eq!(sessions[1]["messages"][0]["parts"][0]["text"], "child words");
    assert!(env.store.db().session(&env.session).unwrap().unwrap().archived == 1, "export does not unarchive");
    let markdown = run(&mut open(&env, &env.session, "tree", &running), "markdown");
    assert!(markdown.contains("durable partial state") && markdown.contains("**running**"));
}

#[test]
fn snapshot_origins_are_labelled_and_a_missing_one_is_not_reconstructed() {
    let env = env();
    let none = document(&env, &env.session);
    assert!(none["sessions"][0]["snapshot"].is_null());
    assert!(none["sessions"][0]["snapshot_notice"].as_str().unwrap().contains("does not reconstruct"));
    assert!(export(&env, &env.session, "markdown").contains("Snapshot: none stored"));
    assert!(env.store.db().messages(&env.session).unwrap().is_empty() && env.events().is_empty());
    assert_eq!(env.count("select count(*) from session_snapshot"), 0);

    for (origin, notice) in [
        ("agent-switch", "not the session's original historical prompt"),
        ("reconstructed", "not a record of the exact prompt"),
    ] {
        let sid = with_snapshot(&env, json!({"origin": origin, "created": 5.0, "system_prompt": "p"}));
        let doc = document(&env, &sid);
        assert_eq!(doc["sessions"][0]["snapshot_origin"], origin);
        assert!(doc["sessions"][0]["snapshot_notice"].as_str().unwrap().contains(notice));
        let markdown = export(&env, &sid, "markdown");
        assert!(markdown.contains(&format!("origin `{origin}`")) && markdown.contains(notice), "{markdown}");
    }
}

#[test]
fn fences_unicode_and_redaction_of_transport_headers_only() {
    let env = env();
    let tricky =
        "line with ``` four ```` and five ````` ticks\n~~~\n## not a heading\n日本語 🙂 مرحبا e\u{301} \u{200b}";
    let message = Message::new(Role::User, vec![Part::Text(Text { text: tricky.into(), ..Text::default() })]);
    env.store.db().append_message(&env.session, &message, None, &[]).unwrap();
    env.store
        .db()
        .append_message(&env.session, &text(Role::User, "my token is Bearer supersecret"), None, &[])
        .unwrap();
    let tool_data = json!({"headers": {"Authorization": "intentional tool data"}});
    env.publish("tool_start", json!({"args": tool_data}), None);
    env.publish(
        "wire_request",
        json!({"headers": {"Authorization": "Bearer supersecret", "x-api-key": "key-123", "x-safe": "visible"},
               "body": tool_data}),
        None,
    );
    env.publish("wire_response", json!({"headers": {"set-cookie": "session=secret", "x-request-id": "abc"}}), None);

    let markdown = export(&env, &env.session, "markdown");
    assert!(markdown.contains(tricky));
    assert!(markdown.contains("``````text\n"), "the fence is longer than the longest backtick run");
    let doc = document(&env, &env.session);
    let exported = &doc["sessions"][0];
    assert_eq!(exported["messages"][0]["parts"][0]["text"], tricky);
    assert!(exported["messages"].to_string().contains("Bearer supersecret"));
    let events = exported["events"].as_array().unwrap();
    assert_eq!(events[0]["data"]["args"], tool_data);
    assert_eq!(events[1]["data"]["headers"], json!({"Authorization": "***", "x-api-key": "***", "x-safe": "visible"}));
    assert_eq!(events[1]["data"]["body"], tool_data);
    assert_eq!(events[2]["data"]["headers"], json!({"set-cookie": "***", "x-request-id": "abc"}));
}

#[test]
fn many_events_export_in_order_from_one_boundary() {
    let env = env();
    env.sql(&format!(
        "with recursive n(i) as (select 1 union all select i + 1 from n where i < 2500)
         insert into event (session_id, seq, time, type, data) select '{}', i, 1, 'probe', '{{\"n\":' || i || '}}' from n",
        env.session
    ));
    env.store.db().append_message(&env.session, &text(Role::User, "before"), None, &[]).unwrap();
    let mut view = open(&env, &env.session, "session", &HashSet::new());
    env.store.db().append_message(&env.session, &text(Role::User, "zebra-message"), None, &[]).unwrap();
    let title = SessionUpdate { title: Some("zebra-title".into()), ..SessionUpdate::default() };
    env.store.db().update_session(&env.session, title).unwrap();
    env.publish("probe", json!({"n": "zebra-event"}), None);
    let out = run(&mut view, "json");
    assert!(!out.contains("zebra"), "{out}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    let numbers: Vec<i64> =
        doc["sessions"][0]["events"].as_array().unwrap().iter().map(|e| e["data"]["n"].as_i64().unwrap()).collect();
    assert_eq!(numbers, (1..=2500).collect::<Vec<_>>());
}

#[test]
fn a_clipped_event_log_says_so_and_messages_are_never_clipped() {
    let env = env();
    env.store.db().append_message(&env.session, &text(Role::User, "keep me"), None, &[]).unwrap();
    for _ in 0..50 {
        env.publish("probe", json!({"n": "x".repeat(100)}), None);
    }
    let clipped = |bytes: Option<usize>, hold: Option<f64>| {
        let mut view = open(&env, &env.session, "session", &HashSet::new());
        view.max_event_bytes = bytes.unwrap_or(view.max_event_bytes);
        view.max_hold_seconds = hold.unwrap_or(view.max_hold_seconds);
        serde_json::from_str::<Value>(&run(&mut view, "json")).unwrap()["sessions"][0].clone()
    };
    let entry = clipped(Some(1000), None);
    let events = entry["events"].as_array().unwrap();
    let note = &entry["events_clipped"];
    assert!(!events.is_empty() && events.len() < 50);
    assert_eq!(note["events_emitted"], events.len());
    assert_eq!(note["events_stored"], 50);
    assert!(note["reason"].as_str().unwrap().contains("event budget"));
    assert!(note["first_omitted_event_id"].as_i64() > events.last().unwrap()["id"].as_i64());
    assert_eq!(entry["messages"][0]["parts"][0]["text"], "keep me");
    let held = clipped(None, Some(-1.0));
    assert!(held["events_clipped"]["reason"].as_str().unwrap().contains("read snapshot"));
    assert_eq!(held["events"], json!([]));
    let full = clipped(None, None);
    assert!(full["events_clipped"].is_null());
    assert_eq!(full["events"].as_array().unwrap().len(), 50);
}
