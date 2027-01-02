use nx_store::NewSession;
use nx_types::Role;
use serde_json::json;

use crate::common::{env, text};

#[test]
fn append_message_once_inserts_and_records_the_key_once() {
    let env = env();
    let db = env.store.db();
    let message = text(Role::Assistant, "once");
    let stored = db.append_message_once(&env.session, &message, Some("automation"), "key.one").unwrap().unwrap();
    assert_eq!(stored.origin.as_deref(), Some("automation"));
    assert_eq!(db.preference("key.one").unwrap().as_deref(), Some(stored.id.as_str()));
    assert_eq!(db.append_message_once(&env.session, &message, Some("automation"), "key.one").unwrap(), None);
    assert_eq!(db.messages(&env.session).unwrap().len(), 1);
    let other = db.append_message_once(&env.session, &message, None, "key.two").unwrap().unwrap();
    assert_ne!(other.id, stored.id);
    assert_eq!(db.preference("key.two").unwrap().as_deref(), Some(other.id.as_str()));
    assert_eq!(db.messages(&env.session).unwrap().len(), 2);
}

#[test]
fn context_keeps_message_order_and_rejects_invalid_parts() {
    let env = env();
    let db = env.store.db();
    let history = [text(Role::User, "first"), text(Role::Assistant, "second")];
    for message in &history {
        db.append_message(&env.session, message, Some("test"), &[json!({"note":"notice"})]).unwrap();
    }
    assert_eq!(db.context_messages(&env.session).unwrap(), history);
    env.sql(r#"update message set parts = '[{"type":"text","text":"a","extra":1}]'"#);
    assert_eq!(db.context_messages(&env.session).unwrap_err().to_string(), "unknown field");
}

#[test]
fn cursor_pages_match_full_history_without_overlaps() {
    let env = env();
    let db = env.store.db();
    let notices = [json!({"note": "read me"})];
    for i in 0..5 {
        db.append_message(&env.session, &text(Role::User, &format!("message {i}")), Some("test"), &notices).unwrap();
    }
    let full = db.messages_json(&env.session).unwrap();
    assert_eq!(full.len(), 5);
    assert_eq!(db.messages_json_body(&env.session).unwrap(), nx_base::json::dumps(&json!(full)));
    assert_eq!(full[0]["notices"], json!(notices));
    assert_eq!(full[0]["origin"], "test");
    let recent = db.messages_page(&env.session, None, 2).unwrap();
    let middle = db.messages_page(&env.session, recent["oldest_seq"].as_i64(), 2).unwrap();
    let oldest = db.messages_page(&env.session, middle["oldest_seq"].as_i64(), 2).unwrap();
    assert_eq!(recent["messages"], json!(full[3..]));
    assert_eq!(middle["messages"], json!(full[1..3]));
    assert_eq!(oldest["messages"], json!(full[..1]));
    assert_eq!(recent["more"], true);
    assert_eq!(middle["more"], true);
    assert_eq!(oldest["more"], false);
    let empty = db.messages_page(&env.session, oldest["oldest_seq"].as_i64(), 2).unwrap();
    assert_eq!(empty, json!({"messages": [], "more": false, "oldest_seq": null}));
}

#[test]
fn full_history_with_a_big_integer_uses_one_format_for_every_row() {
    let env = env();
    let first = env.store.db().append_message(&env.session, &text(Role::User, "first"), None, &[]).unwrap();
    let second = env.store.db().append_message(&env.session, &text(Role::User, "second"), None, &[]).unwrap();
    env.sql(&format!(
        "update message set notices = '[0.00001]' where seq = {}; \
         update message set notices = '[18446744073709551616]' where seq = {};",
        first.seq, second.seq
    ));
    let db = env.store.db();
    let full = db.messages_json(&env.session).unwrap();
    let body = db.messages_json_body(&env.session).unwrap();
    assert_eq!(body, nx_base::json::dumps(&json!(full)));
    assert!(String::from_utf8(body).unwrap().contains("[1e-05]"));
}

#[test]
fn a_child_session_uses_its_directory_or_its_parents() {
    let env = env();
    let db = env.store.db();
    let parent = db.session(&env.session).unwrap().unwrap();
    let custom = env.dir.path().join("custom");
    let with_directory = db
        .create_session(
            &env.project,
            NewSession {
                parent: Some(parent.clone()),
                directory: Some(custom.to_string_lossy().into_owned()),
                ..NewSession::new("with directory", "build")
            },
        )
        .unwrap();
    assert_eq!(with_directory.directory, custom.to_string_lossy());
    let without_directory = db
        .create_session(
            &env.project,
            NewSession { parent: Some(parent.clone()), ..NewSession::new("without directory", "build") },
        )
        .unwrap();
    assert_eq!(without_directory.directory, parent.directory);
}

#[test]
fn session_links_keep_child_order_and_the_last_continuation() {
    let env = env();
    let db = env.store.db();
    let parent = db.session(&env.session).unwrap().unwrap();
    let mut child_ids = Vec::new();
    for title in ["first child", "second child"] {
        let new = NewSession { parent: Some(parent.clone()), ..NewSession::new(title, "build") };
        child_ids.push(db.create_session(&env.project, new).unwrap().id);
    }
    db.create_session(&env.project, NewSession::new("unrelated", "build")).unwrap();
    let mut continuations = Vec::new();
    for title in ["old continuation", "new continuation"] {
        let new = NewSession { continued_from: Some(env.session.clone()), ..NewSession::new(title, "build") };
        continuations.push(db.create_session(&env.project, new).unwrap().id);
    }
    drop(db);
    env.sql("update session set created = 1");
    let (children, continued) = env.store.db().session_links().unwrap();
    assert_eq!(children, [(env.session.clone(), child_ids)].into());
    assert_eq!(continued, [(env.session, continuations.pop().unwrap())].into());
}
