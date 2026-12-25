//! The behavior the Python tests of the store, bus, event log, payloads, inputs, retention and export state.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nx_base::time::now;
use nx_store::bus::{Bus, QUEUE_MAX};
use nx_store::db_maintenance::compact_database;
use nx_store::eventlog::{CursorKind, Stream, parse_cursor};
use nx_store::export::ExportView;
use nx_store::inputs::Inputs;
use nx_store::retention::{Retention, Settings};
use nx_store::{NewSession, SCHEMA_VERSION, Store, artifacts, prepare_database};
use nx_types::{EventSink, Publish};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::common::home;

struct Env {
    dir: TempDir,
    store: Store,
    bus: Bus,
    session: String,
}

fn env() -> Env {
    home();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("nexus.db")).unwrap();
    let project = store.db().project_for_path(dir.path().to_str().unwrap(), None, false).unwrap().0;
    let session = store.db().create_session(&project, NewSession::new("mine", "build")).unwrap().id;
    let bus = Bus::new(Some(store.clone()), QUEUE_MAX);
    Env { dir, store, bus, session }
}

impl Env {
    fn publish(&self, kind: &str, data: Value, turn: Option<&str>) -> Value {
        let to = Publish { turn_id: turn.map(str::to_owned), ..Publish::session(&self.session) };
        self.bus.publish(kind, data, to).unwrap()
    }

    fn events(&self) -> Vec<Value> {
        self.store.db().events(&self.session, 0, 1000, None).unwrap()
    }

    /// A finished turn with one wire request and one semantic event.
    fn wire_turn(&self) -> (String, Value) {
        let turn = self.store.db().start_turn(&self.session, None, None, None, None, None).unwrap();
        let turn = turn["id"].as_str().unwrap().to_owned();
        let body = wire_body();
        self.publish("wire_request", body.clone(), Some(&turn));
        self.publish("turn.finished", json!({"text": "kept"}), Some(&turn));
        self.store.db().finish_turn(&turn, "completed", 1, None).unwrap();
        (turn, body)
    }
}

fn wire_body() -> Value {
    let items: Vec<Value> =
        (0..70).map(|n| json!({"role": "user", "content": format!("{n} é ") + &"x".repeat(2000)})).collect();
    json!({"headers": {"authorization": "Bearer secret-token-value"}, "body": {"messages": items}})
}

fn files(dir: &Path, suffix: &str) -> usize {
    std::fs::read_dir(dir).unwrap().filter(|e| e.as_ref().unwrap().path().to_string_lossy().ends_with(suffix)).count()
}

#[test]
fn other_schema_versions_are_backed_up_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    assert!(prepare_database(&path).unwrap().is_none());
    assert!(prepare_database(&path).unwrap().is_none());

    let old = || {
        let _ = std::fs::remove_file(&path);
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("create table session (id text); insert into session values ('old')").unwrap();
    };
    for count in 1..=2 {
        old();
        let backup = prepare_database(&path).unwrap().unwrap();
        assert!(backup.to_string_lossy().contains(".v0-"));
        let kept = rusqlite::Connection::open(backup).unwrap();
        let id: String = kept.query_row("select id from session", [], |r| r.get(0)).unwrap();
        assert_eq!((id.as_str(), files(dir.path(), ".bak")), ("old", count));
    }

    std::fs::write(&path, b"not a database".repeat(100)).unwrap();
    let backup = prepare_database(&path).unwrap().unwrap();
    assert!(backup.to_string_lossy().contains(".vunreadable-"));
    assert_eq!(std::fs::read(backup).unwrap(), b"not a database".repeat(100));

    let db = rusqlite::Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    assert!(prepare_database(&path).unwrap_err().to_string().contains("schema version"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!dir.path().join("nexus.db.new").exists());
}

#[tokio::test]
async fn writes_run_in_order_and_readers_cannot_write() {
    let env = env();
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let jobs = (0..50).map(|n| {
        let order = order.clone();
        env.store.w(move |db| {
            order.lock().unwrap().push(n);
            db.set_preference("last", Some(&n.to_string()))
        })
    });
    for result in futures::future::join_all(jobs).await {
        result.unwrap();
    }
    assert_eq!(*order.lock().unwrap(), (0..50).collect::<Vec<_>>());
    assert_eq!(env.store.r(|db| db.preference("last")).await.unwrap().as_deref(), Some("49"));
    assert!(env.store.r(|db| db.set_preference("last", None)).await.is_err());

    // A queued write runs even when its caller goes away.
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let mut job = Box::pin(env.store.w(move |_| {
        flag.store(true, Ordering::SeqCst);
        Ok(())
    }));
    futures::FutureExt::now_or_never(&mut job);
    drop(job);
    env.store.w(|_| Ok(())).await.unwrap();
    assert!(done.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_stream_replays_then_follows_without_gaps_or_repeats() {
    let env = env();
    let first = env.publish("note", json!({"n": 1}), None);
    env.publish("note", json!({"n": 2}), None);
    let mut stream = Stream::open(&env.store, &env.bus, first["id"].as_i64(), Some(&env.session)).unwrap();
    env.publish("note", json!({"n": 3}), None);
    let live = env.bus.publish("delta", json!({"n": 4}), Publish::session(&env.session).live()).unwrap();
    assert!(live["id"].is_null());
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.push(stream.next().await.unwrap().unwrap()["data"]["n"].as_i64().unwrap());
    }
    assert_eq!(seen, [2, 3, 4]);
    stream.close();
    assert_eq!(env.bus.subscriber_count(), 0);

    let small = Bus::new(Some(env.store.clone()), 2);
    let mut slow = small.open().unwrap();
    for n in 0..4 {
        small.publish("note", json!({"n": n}), Publish::default()).unwrap();
    }
    let mut kinds = Vec::new();
    while let Some(event) = slow.get().await {
        kinds.push(event["type"].as_str().unwrap().to_owned());
    }
    assert_eq!(kinds, ["note", "note", "bus.overflow"]);
}

#[test]
fn unusable_cursors_say_why() {
    let kind = |text: &str| parse_cursor(text, "gen", 10, 3).map_err(|e| (e.kind, e.status()));
    assert_eq!(kind("gen:5"), Ok(5));
    for text in ["nope", ":1", "gen:", "gen:-1", "gen:1.5", "gen:01", &"x".repeat(200)] {
        assert_eq!(kind(text), Err((CursorKind::Invalid, 400)), "{text}");
    }
    assert_eq!(kind("old:5"), Err((CursorKind::Generation, 409)));
    assert_eq!(kind("gen:11"), Err((CursorKind::Ahead, 409)));
    assert_eq!(kind("gen:1"), Err((CursorKind::HistoryUnavailable, 410)));
}

#[test]
fn wire_payloads_round_trip_and_expire_with_a_marker_after_the_turn() {
    let env = env();
    let (turn, body) = env.wire_turn();
    let again = env.publish("wire_request", body.clone(), Some(&turn));
    let events = env.events();
    assert_eq!(events[0]["data"], body);
    assert_eq!(events.last().unwrap()["data"], body);
    assert_eq!(events.last().unwrap()["id"], again["id"]);

    let settings = Settings { wire_success_seconds: 0.0, ..Settings::default() };
    let retention = Retention::new(env.store.clone(), env.bus.clone(), settings);
    // The turn still owes its recovery pass, so nothing may go yet.
    retention.run_once(HashSet::new()).unwrap();
    assert_eq!(env.events()[0]["data"], body);
    env.store.db().set_turn_recovery(&turn, "done", false).unwrap();
    let summary = retention.run_once(HashSet::new()).unwrap();
    assert_eq!(summary["wire"]["expired"], 2, "{summary}");
    let events = env.events();
    assert_eq!(events[0]["payload_state"], "expired");
    assert_eq!(events[0]["data"]["$nexus_payload"], "expired");
    assert_eq!(events[1]["data"]["text"], "kept");
    assert_eq!(retention.metrics().unwrap()["last"]["wire"]["expired"], 2);
}

#[test]
fn an_idle_session_compacts_once_with_an_announcement_unless_it_is_busy() {
    let env = env();
    env.publish("note", json!({"n": 1}), None);
    let settings = Settings { session_idle_seconds: 0.0, ..Settings::default() };
    let retention = Retention::new(env.store.clone(), env.bus.clone(), settings);
    let busy = retention.run_once(HashSet::from([env.session.clone()])).unwrap();
    assert_eq!(busy["compacted"], json!([]));
    let summary = retention.run_once(HashSet::new()).unwrap();
    assert_eq!(summary["compacted"][0]["session_id"], env.session.as_str(), "{summary}");
    let kinds: Vec<String> = env.events().iter().map(|e| e["type"].as_str().unwrap().to_owned()).collect();
    assert_eq!(kinds, ["session.compacted"]);
}

#[test]
fn inputs_are_queued_changed_and_delivered() {
    let env = env();
    let inputs = Inputs::new(env.store.clone()).unwrap();
    let parts = |text: &str| json!([{"type": "text", "text": text}]);
    let add = |text: &str| inputs.add(&env.session, "queue", &parts(text), None, None).unwrap();
    let id = |v: &Value| v["id"].as_str().unwrap().to_owned();
    let (one, two) = (add("one"), add("two"));
    inputs.move_before(&env.session, &id(&two), &id(&one)).unwrap();
    assert_eq!(inputs.list(Some(&env.session), None).unwrap()[0]["id"], two["id"]);

    inputs.reserve(&env.session, &id(&one)).unwrap();
    assert!(inputs.is_reserved(&id(&one)));
    inputs.release(&id(&one));
    inputs.update(&env.session, &id(&one), Some("steer"), Some(&parts("now"))).unwrap();
    assert!(inputs.update(&env.session, &id(&one), Some("queue"), None).is_err());
    inputs.remove(&env.session, &id(&two)).unwrap();

    let turn = env.store.db().start_turn(&env.session, None, None, None, None, None).unwrap();
    let message = inputs.deliver(&env.session, &id(&one), turn["id"].as_str().unwrap()).unwrap();
    assert_eq!(message.delivery.as_deref(), Some("steer"));
    assert!(inputs.list(Some(&env.session), None).unwrap().is_empty());
    assert!(inputs.remove(&env.session, &id(&one)).is_err());
}

#[test]
fn exports_contain_the_events_and_redact_transport_headers() {
    let env = env();
    env.wire_turn();
    let path = env.dir.path().join("nexus.db");
    for format in ["json", "markdown"] {
        let mut view = ExportView::open(&path, &env.session, "tree", &HashSet::new()).unwrap();
        let mut out = String::new();
        view.stream(format, &mut |chunk| {
            out.push_str(chunk);
            Ok(())
        })
        .unwrap();
        assert!(out.contains("mine") && !out.contains("secret-token-value"), "{format}");
        if format == "json" {
            let document: Value = serde_json::from_str(&out).unwrap();
            let events = document["sessions"][0]["events"].as_array().unwrap();
            assert_eq!(events[0]["data"]["headers"]["authorization"], "***");
            assert_eq!(events[1]["data"]["text"], "kept");
        }
    }
    let missing = ExportView::open(&path, "ses_none", "tree", &HashSet::new());
    assert!(missing.err().unwrap().to_string().contains("no session ses_none"));
}

#[test]
fn offline_compaction_is_a_dry_run_until_applied() {
    let env = env();
    env.publish("note", json!({"n": 1}), None);
    let path = env.dir.path().join("nexus.db");
    let generation = env.store.log_generation().to_owned();
    env.store.close();
    drop((env.bus, env.store));

    assert_eq!(compact_database(&path, false).unwrap()["dry_run"], true);
    assert_eq!(files(env.dir.path(), ".new"), 0);
    let done = compact_database(&path, true).unwrap();
    assert_eq!((done["removed_events"].as_i64(), done["integrity_check"].as_str()), (Some(1), Some("ok")));
    assert!(Path::new(done["backup"].as_str().unwrap()).exists());
    assert_eq!(done["generation"], generation.as_str());
}

#[test]
fn artifacts_are_content_addressed() {
    home();
    let sha = artifacts::write_blob(b"payload").unwrap();
    assert_eq!(sha, artifacts::sha256(b"payload"));
    assert_eq!(artifacts::write_blob(b"payload").unwrap(), sha);
    assert_eq!(artifacts::read_blob(&sha).unwrap(), b"payload");
    artifacts::remove_blob(&sha).unwrap();
    assert!(artifacts::read_blob(&sha).is_err());
    assert!(artifacts::blob_path("../../etc").is_err());
    assert!(now() > 0.0);
}
