//! `test_eventlog`: identity, the replay/live boundary, filtering, cursors and overflow. The HTTP framing
//! cases belong to the server.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nx_store::Store;
use nx_store::bus::{Bus, QUEUE_MAX};
use nx_store::eventlog::{CursorKind, REPLAY_PAGE, SessionFilter, Stream, format_cursor, parse_cursor};
use nx_store::export::ExportView;
use nx_types::{EventSink, Publish};
use serde_json::{Value, json};

use crate::common::{Env, block_on, env};

fn take(stream: &mut Stream, count: usize) -> Vec<Value> {
    block_on(async {
        let mut out = Vec::new();
        for _ in 0..count {
            out.push(stream.next().await.unwrap().expect("the stream is open"));
        }
        out
    })
}

fn ids(events: &[Value]) -> Vec<i64> {
    events.iter().map(|e| e["id"].as_i64().unwrap()).collect()
}

fn child_of(env: &Env, parent: &str) -> String {
    let parent = env.store.db().session(parent).unwrap().unwrap();
    let new = nx_store::NewSession { parent: Some(parent), ..nx_store::NewSession::new("child", "build") };
    env.store.db().create_session(&env.project, new).unwrap().id
}

fn id(event: &Value) -> i64 {
    event["id"].as_i64().unwrap()
}

#[test]
fn ids_and_the_generation_survive_a_restart_and_another_database_refuses_old_cursors() {
    let env = env();
    let first = env.publish("probe", json!({"n": 1}), None);
    let generation = env.store.log_generation().to_owned();
    assert!(generation.starts_with("log_"));
    let cursor = format_cursor(&generation, id(&first));
    env.store.close();

    let store = Store::open(env.dir.path().join("nexus.db")).unwrap();
    assert_eq!(store.log_generation(), generation);
    let head = store.db().log_head().unwrap();
    let bus = Bus::new(Some(store.clone()), QUEUE_MAX);
    let again = bus.publish("probe", json!({"n": 2}), Publish::session(&env.session)).unwrap();
    assert_eq!((again["id"].as_i64(), again["seq"].as_i64()), (Some(head + 1), Some(1)));
    let after = parse_cursor(&cursor, &generation, head + 1, 0).unwrap();
    let mut stream = Stream::open(&store, &bus, Some(after), None).unwrap();
    let replayed = take(&mut stream, 1).remove(0);
    assert_eq!(replayed["cursor"], format_cursor(&generation, head + 1));

    let other = crate::common::env();
    let head = other.store.db().log_head().unwrap();
    let error = parse_cursor(&cursor, other.store.log_generation(), head, 0).unwrap_err();
    assert_eq!((error.kind, error.status(), error.code()), (CursorKind::Generation, 409, "cursor_generation"));
    let payload = error.payload(&other.store.db()).unwrap();
    assert_eq!(payload["resync"], true);
    assert_eq!(payload["generation"], other.store.log_generation());
    assert_eq!(payload["head_cursor"], format_cursor(other.store.log_generation(), head));
}

#[test]
fn unusable_cursors_say_why() {
    let kind = |text: &str| parse_cursor(text, "gen", 10, 3).map_err(|e| (e.kind, e.status()));
    assert_eq!(kind("gen:5"), Ok(5));
    for text in ["", "nope", "abc", ":1", "gen:", "gen:-1", "gen:1.5", "gen:01", &"x".repeat(200)] {
        assert_eq!(kind(text), Err((CursorKind::Invalid, 400)), "{text}");
    }
    assert_eq!(kind("old:5"), Err((CursorKind::Generation, 409)));
    assert_eq!(kind("gen:11"), Err((CursorKind::Ahead, 409)));
    assert_eq!(kind("gen:1"), Err((CursorKind::HistoryUnavailable, 410)));
}

#[test]
fn a_publication_during_replay_is_delivered_exactly_once() {
    let env = env();
    let start = env.store.db().log_head().unwrap();
    let count = REPLAY_PAGE * 2 + 10;
    for n in 0..count {
        env.publish("probe", json!({"n": n}), None);
    }
    let mut stream = Stream::open(&env.store, &env.bus, Some(start), None).unwrap();
    let head = stream_head(&env);
    let mut events = take(&mut stream, 1);
    env.publish("probe", json!({"n": count}), None); // between two replay pages
    events.extend(take(&mut stream, count));
    let numbers: Vec<u64> = events.iter().map(|e| e["data"]["n"].as_u64().unwrap()).collect();
    assert_eq!(numbers, (0..=count as u64).collect::<Vec<_>>());
    assert!(ids(&events).is_sorted());
    assert!(head >= start + count as i64);
    // After the last replayed event, before the live read.
    let live = env.publish("probe", json!({"n": "live"}), None);
    assert_eq!(take(&mut stream, 1)[0]["id"], live["id"]);
}

fn stream_head(env: &Env) -> i64 {
    env.store.db().log_head().unwrap()
}

#[test]
fn a_filtered_stream_has_the_tree_and_globals_with_gaps() {
    let env = env();
    let root = env.session.clone();
    let child = child_of(&env, &root);
    let other = env.new_session("other");
    let head = stream_head(&env);
    let e1 = env.publish_to(&root, "probe", json!({}), None);
    let skipped = env.publish_to(&other, "probe", json!({}), None);
    let e3 = env.publish_to(&child, "probe", json!({}), None);
    let e4 = env.bus.publish("project.updated", json!({"id": env.project.id}), Publish::default()).unwrap();
    let mut stream = Stream::open(&env.store, &env.bus, Some(head), Some(&root)).unwrap();
    let events = take(&mut stream, 3);
    assert_eq!(ids(&events), [id(&e1), id(&e3), id(&e4)]);
    assert!(!ids(&events).contains(&id(&skipped)));

    let mut membership = SessionFilter::new(&env.store.db(), &root).unwrap();
    let probe = |session: &str| json!({"session_id": session, "type": "probe", "data": {}});
    assert!(membership.matches(&probe(&root)) && membership.matches(&probe(&child)));
    assert!(!membership.matches(&probe(&other)));
    membership.observe(&json!({"type": "session.created", "session_id": "ses_extra", "data": {"parent_id": child}}));
    assert!(membership.matches(&probe("ses_extra")));
    membership.observe(&json!({"type": "session.deleted", "session_id": null, "data": {"id": child}}));
    assert!(!membership.matches(&probe(&child)) && !membership.matches(&probe("ses_extra")));
    assert!(membership.matches(&probe(&root)));
}

#[test]
fn deletions_are_durable_global_tombstones() {
    let env = env();
    let root = env.session.clone();
    let child = child_of(&env, &root);
    env.publish_to(&child, "probe", json!({}), None);
    let mut live = Stream::open(&env.store, &env.bus, Some(stream_head(&env)), Some(&root)).unwrap();
    let start = stream_head(&env);

    // Global even before the row is deleted.
    let tombstone = env.publish_to(&child, "session.deleted", json!({"id": child}), None);
    assert!(tombstone["session_id"].is_null());
    assert!(env.events_of(&child).iter().all(|e| e["type"] != "session.deleted"));
    env.store.db().delete_session(&child).unwrap();
    let after = env.publish_to(&child, "probe", json!({}), None);
    assert!(after["id"].is_null(), "a deleted session's events are not stored");
    assert_eq!(stream_head(&env), id(&tombstone));

    assert_eq!(take(&mut live, 1)[0]["data"], json!({"id": child}));
    // A cursor in deleted history still resumes, and deleting history is not a continuity failure.
    let mut resumed = Stream::open(&env.store, &env.bus, Some(start - 1), None).unwrap();
    assert_eq!(take(&mut resumed, 1)[0]["type"], "session.deleted");
    assert_eq!(env.count(&format!("select count(*) from event where session_id = '{child}'")), 0);
}

#[test]
fn no_cursor_starts_live_and_closing_unregisters() {
    let env = env();
    env.publish("probe", json!({"n": "old"}), None);
    let mut stream = Stream::open(&env.store, &env.bus, None, None).unwrap();
    let new = env.publish("probe", json!({"n": "new"}), None);
    assert_eq!(take(&mut stream, 1)[0]["id"], new["id"]);
    assert_eq!(env.bus.subscriber_count(), 1);
    let closed = Arc::new(AtomicBool::new(false));
    let flag = closed.clone();
    stream.add_close_listener(move || flag.store(true, Ordering::SeqCst));
    drop(stream);
    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(env.bus.subscriber_count(), 0);
}

#[test]
fn a_slow_subscriber_gets_an_explicit_overflow() {
    let env = env();
    let bus = Bus::new(Some(env.store.clone()), 3);
    let mut subscription = bus.open().unwrap();
    let mut stream = Stream::open(&env.store, &bus, None, None).unwrap();
    let published: Vec<Value> =
        (0..10).map(|_| bus.publish("probe", json!({}), Publish::session(&env.session)).unwrap()).collect();
    let received: Vec<Value> = std::iter::from_fn(|| block_on(subscription.get())).collect();
    assert_eq!(received.len(), 4);
    let overflow = &received[3];
    assert_eq!((overflow["type"].as_str(), overflow["id"].is_null()), (Some("bus.overflow"), true));
    assert_eq!(overflow["data"]["dropped_after"], published[2]["id"]);
    assert_eq!(overflow["data"]["head"], published[3]["id"]);
    assert_eq!(overflow["data"]["generation"], env.store.log_generation());
    let events = take(&mut stream, 4);
    assert_eq!(events[3]["type"], "bus.overflow");
    assert!(block_on(stream.next()).unwrap().is_none(), "the stream ends with the overflow");
    assert_eq!(bus.subscriber_count(), 0);
}

#[test]
fn stored_paging_and_export_keep_the_published_ids() {
    let env = env();
    let published: Vec<Value> = (0..4).map(|n| env.publish("probe", json!({"n": n}), None)).collect();
    env.bus.publish("project.updated", json!({}), Publish::default()).unwrap();
    let db = env.store.db();
    let first = db.events(&env.session, 0, 2, None).unwrap();
    let rest = db.events(&env.session, id(&first[1]), 100, None).unwrap();
    assert_eq!([ids(&first), ids(&rest)].concat(), ids(&published));
    let view =
        ExportView::open(&env.dir.path().join("nexus.db"), &env.session, "session", &Default::default()).unwrap();
    assert_eq!(view.meta()["boundary"]["log_generation"], env.store.log_generation());
    assert_eq!(view.meta()["boundary"]["event_id"], db.log_head().unwrap());
}
