//! `test_retention` and `test_retention_lock_holds`: what is deleted, what is kept and what is announced.
//! Names follow the Python tests.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use nx_base::time::now;
use nx_store::bus::{Bus, QUEUE_MAX};
use nx_store::eventlog::{Stream, parse_cursor};
use nx_store::export::ExportView;
use nx_store::retention::{Retention, RetentionHost, Settings};
use nx_store::{NewMutation, Store};
use nx_types::{CancellationToken, EventSink, Message, Part, Publish, Role, ToolCall, ToolResult, Usage};
use serde_json::{Value, json};

use crate::common::{Env, block_on, env, text, wire_body};

const NOW: f64 = 100_000.0;
const HOUR: f64 = 3600.0;
const DAY: f64 = 24.0 * 3600.0;

fn none() -> HashSet<String> {
    HashSet::new()
}

fn render(env: &Env, session: &str, format: &str) -> (Value, String) {
    let mut view = ExportView::open(&env.dir.path().join("nexus.db"), session, "session", &none()).unwrap();
    let meta = view.meta();
    let mut out = String::new();
    view.stream(format, &mut |chunk| {
        out.push_str(chunk);
        Ok(())
    })
    .unwrap();
    (meta, out)
}

fn state_of(env: &Env, session: &str, id: &Value) -> Value {
    env.events_of(session).into_iter().find(|e| e["id"] == id["id"]).unwrap()["payload_state"].clone()
}

/// A terminal turn that finished at `finished`, with one wire request and one semantic event.
fn terminal(env: &Env, session: &str, status: &str, finished: f64) -> (Value, Value) {
    let turn = env.start_turn(session, None);
    let wire = env.publish_to(session, "wire_request", wire_body(3), Some(&turn));
    let semantic = env.publish_to(session, "text_delta", json!({"text": "kept"}), Some(&turn));
    env.store.db().finish_turn(&turn, status, 1, None).unwrap();
    env.store.db().set_turn_recovery(&turn, "none", false).unwrap();
    env.sql(&format!("update turn set finished = {finished} where id = '{turn}'"));
    (wire, semantic)
}

fn schedule(store: &Store, debug: f64) -> Value {
    store.schedule_wire_expiry(HOUR, DAY, debug, 1000).unwrap()
}

fn expire(store: &Store, budget: i64, protect: &HashSet<String>, batch: usize) -> Value {
    store.db().expire_wire_payloads(NOW, Some(budget), protect, batch).unwrap()
}

fn prune(store: &Store, at: f64, age: Option<f64>, bytes: Option<i64>, protect: &HashSet<String>) -> Value {
    store.db().prune_events(at, age, bytes, protect, 1000).unwrap()
}

#[test]
fn age_pruning_moves_the_floor_but_keeps_the_head_and_generation() {
    let env = env();
    let ids: Vec<i64> = (0..5).map(|i| env.publish("probe", json!({"i": i}), None)["id"].as_i64().unwrap()).collect();
    env.sql("update event set time = 1000");
    let generation = env.store.log_generation().to_owned();
    let result = prune(&env.store, 2000.0, Some(500.0), None, &none());
    assert_eq!((result["removed"].as_i64(), result["floor"].as_i64()), (Some(5), Some(ids[4])));
    assert!(env.store.db().replay(0, ids[4], 10).unwrap().is_empty());
    let parse = |id: i64| parse_cursor(&format!("{generation}:{id}"), &generation, ids[4], ids[4]);
    assert_eq!(parse(ids[4]).unwrap(), ids[4]);
    assert_eq!(parse(ids[4] - 1).unwrap_err().status(), 410);
    env.store.close();

    let reopened = Store::open(env.dir.path().join("nexus.db")).unwrap();
    assert_eq!(reopened.log_generation(), generation);
    assert_eq!((reopened.db().log_floor().unwrap(), reopened.db().log_head().unwrap()), (ids[4], ids[4]));
    let bus = Bus::new(Some(reopened.clone()), QUEUE_MAX);
    assert_eq!(bus.publish("probe", json!({}), Publish::default()).unwrap()["id"], ids[4] + 1);
}

#[test]
fn a_replay_pins_its_range_until_it_reaches_live() {
    let env = env();
    for i in 0..4 {
        env.publish("probe", json!({"i": i}), None);
    }
    env.sql("update event set time = 1000");
    let mut stream = Stream::open(&env.store, &env.bus, Some(0), None).unwrap();
    let result = prune(&env.store, 2000.0, Some(1.0), None, &none());
    assert_eq!((result["removed"].as_i64(), result["pinned"].as_bool()), (Some(0), Some(true)));
    stream.close();
    assert_eq!(prune(&env.store, 2000.0, Some(1.0), None, &none())["removed"], 4);

    // A subscriber that has caught up pins nothing.
    let first = env.publish("probe", json!({"i": 4}), None);
    let floor = env.store.db().log_floor().unwrap();
    let mut stream = Stream::open(&env.store, &env.bus, Some(floor), None).unwrap();
    let mut next = || block_on(stream.next()).unwrap().unwrap();
    assert_eq!(next()["id"], first["id"]);
    let second = env.publish("probe", json!({"i": 5}), None);
    assert_eq!(next()["id"], second["id"]);
    assert_eq!(env.store.pinned_count(), 0);
}

#[test]
fn unfinished_work_protects_a_session() {
    let env = env();
    env.publish("probe", json!({}), None);
    let protected = || env.store.db().protected_sessions().unwrap().contains(&env.session);
    let turn = env.start_turn(&env.session, None);
    env.store.db().finish_turn(&turn, "interrupted", 0, None).unwrap();
    assert!(protected(), "recovery is still pending");
    env.store.db().set_turn_recovery(&turn, "done", false).unwrap();
    assert!(!protected());
    for (open, close) in [("bash.started", "bash.finished"), ("permission.asked", "permission.replied")] {
        env.publish(open, json!({"id": "x1", "call_id": "c1"}), None);
        assert!(protected(), "{open}");
        assert!(env.store.protected_sessions_snapshot().unwrap().contains(&env.session));
        env.publish(close, json!({"id": "x1", "outcome": "allowed"}), None);
        assert!(!protected(), "{close}");
    }
    env.store.db().keep_diagnostics(&env.session, true).unwrap();
    assert!(protected());
}

#[test]
fn byte_budgets_remove_only_a_prefix_in_bounded_batches() {
    let env = env();
    let ids: Vec<i64> =
        (0..5).map(|_| env.publish("probe", json!({"pad": "é".repeat(1000)}), None)["id"].as_i64().unwrap()).collect();
    // Nothing is old: the byte limit alone applies.
    let result = prune(&env.store, 0.0, Some(1000.0), Some(7000), &none());
    assert_eq!(result["removed"], 4);
    assert_eq!(result["floor"], ids[3]);
    assert!(result["retained_bytes"].as_i64().unwrap() <= 7000);
    assert_eq!(result["over_budget"], false);

    for _ in 0..9 {
        env.publish("probe", json!({}), None);
    }
    env.sql("update event set time = 1000");
    let one = env.store.db().prune_events(2000.0, Some(1.0), None, &none(), 4).unwrap();
    assert_eq!((one["removed"].as_i64(), one["batches"].as_i64()), (Some(4), Some(1)));
    assert!(env.store.db().log_floor().unwrap() < env.store.db().log_head().unwrap());
}

#[test]
fn terminal_turns_and_resolved_mutations_are_pruned() {
    let env = env();
    let db = env.store.db();
    let finish = |id: &str| {
        db.finish_turn(id, "completed", 0, None).unwrap();
        db.set_turn_recovery(id, "done", false).unwrap();
    };
    let old = env.start_turn(&env.session, Some(1000.0));
    finish(&old);
    let keep = env.start_turn(&env.session, None);
    finish(&keep);
    env.sql(&format!("update turn set started = 1000, finished = 1000 where id = '{old}'"));
    assert_eq!(db.prune_turns(5000.0, 1000.0, 1).unwrap()["turns_removed"], 1);
    let left: Vec<Value> = db.turns_for_session(&env.session).unwrap();
    assert_eq!(left.iter().map(|t| t["id"].as_str().unwrap()).collect::<Vec<_>>(), [keep.as_str()]);

    let mutation = |key: &str| NewMutation {
        key: key.into(),
        fingerprint: "fp".into(),
        operation: "op".into(),
        target: "/x".into(),
        status: Some(204),
        ..NewMutation::default()
    };
    db.record_mutation(mutation("old"), Some(-10.0)).unwrap();
    db.record_mutation(mutation("new"), Some(10_000.0)).unwrap();
    let accepted = NewMutation { state: Some("accepted".into()), ..mutation("accepted") };
    let turn = db.start_turn(&env.session, None, None, None, Some(accepted), None).unwrap();
    assert_eq!(db.prune_mutations(None).unwrap(), 1);
    assert!(db.mutation("new").unwrap().is_some() && db.mutation("accepted").unwrap().is_some());
    let turn = turn["id"].as_str().unwrap();
    db.finish_turn(turn, "interrupted", 0, None).unwrap();
    db.resolve_mutations_for_turn(turn, Some(-1.0)).unwrap();
    assert_eq!(db.prune_mutations(None).unwrap(), 1);
    assert!(db.mutation("accepted").unwrap().is_none());
}

#[test]
fn a_dangling_tool_call_keeps_its_turn_until_the_result_is_in_context() {
    let env = env();
    let db = env.store.db();
    let turn = env.start_turn(&env.session, None);
    let request = db.start_request(&turn, &env.session, 1, None, None).unwrap();
    let request = request["id"].as_str().unwrap();
    let call = ToolCall { id: "c1".into(), name: "bash".into(), arguments: "{}".into(), ..ToolCall::default() };
    let message = Message::new(Role::Assistant, vec![Part::ToolCall(call.clone())]);
    db.save_assistant_message(&env.session, &message, &turn, Some(request)).unwrap();
    db.mark_tool_started(&turn, &env.session, &call).unwrap();
    db.finish_turn(&turn, "completed", 1, None).unwrap();
    db.set_turn_recovery(&turn, "done", false).unwrap();
    env.sql(&format!("update turn set started = 1000, finished = 1000 where id = '{turn}'"));
    assert_eq!(db.prune_turns(5000.0, 1000.0, 0).unwrap()["turns_removed"], 0);
    assert!(db.protected_sessions().unwrap().contains(&env.session));
    let result = ToolResult { call_id: "c1".into(), output: "done".into(), ..ToolResult::default() };
    db.save_tool_message(&env.session, &Message::new(Role::Tool, vec![Part::ToolResult(result)]), Some(&turn)).unwrap();
    db.interrupt_request(request, None, Some("finished test"), None).unwrap();
    assert_eq!(db.prune_turns(5000.0, 1000.0, 0).unwrap()["turns_removed"], 1);
    assert!(db.turn(&turn).unwrap().is_none());
    assert!(db.requests_for_turn(&turn).unwrap().is_empty() && db.tools_for_turn(&turn).unwrap().is_empty());
}

#[test]
fn an_export_keeps_its_snapshot_and_says_that_earlier_events_expired() {
    let env = env();
    for i in 0..3 {
        env.publish("probe", json!({"i": i}), None);
    }
    env.sql("update event set time = 1000");
    let path = env.dir.path().join("nexus.db");
    let mut before = ExportView::open(&path, &env.session, "session", &none()).unwrap();
    assert_eq!(prune(&env.store, 2000.0, Some(1.0), None, &none())["removed"], 3);
    let mut out = String::new();
    before
        .stream("json", &mut |chunk| {
            out.push_str(chunk);
            Ok(())
        })
        .unwrap();
    let document: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(document["sessions"][0]["events"].as_array().unwrap().len(), 3);

    let (meta, markdown) = render(&env, &env.session, "markdown");
    assert_eq!(meta["boundary"]["floor"], env.store.db().log_floor().unwrap());
    assert_eq!(meta["boundary"]["history_truncated"], true);
    assert_eq!(meta["boundary"]["event_id"], env.store.db().log_head().unwrap());
    assert_eq!(meta["boundary"]["counts"][&env.session]["events"], 0);
    assert!(markdown.contains("earlier diagnostic events expired"), "{markdown}");
}

#[test]
fn wire_payloads_are_deduplicated_compressed_and_lossless() {
    let env = env();
    let body = wire_body(3);
    let first = env.publish("wire_request", body.clone(), None);
    let second = env.publish("wire_request", body.clone(), None);
    assert_eq!((first["data"].clone(), second["data"].clone()), (body.clone(), body.clone()));
    assert_eq!(env.events().iter().map(|e| &e["data"]).collect::<Vec<_>>(), [&body, &body]);
    assert_eq!(env.count("select count(*) from event_body where refs = 2 and stored_bytes < raw_bytes"), 1);
    let inventory = env.store.db().storage_inventory().unwrap();
    assert_eq!(inventory["events"], 2);
    assert_eq!(
        inventory["stored_event_bytes"],
        env.count("select sum(length(cast(data as blob))) from event"),
        "{inventory}"
    );
    assert_eq!(inventory["body_bytes"], env.count("select sum(stored_bytes) from event_body"));
    assert!(inventory["body_bytes"].as_i64() < inventory["payload_bytes"].as_i64());
}

#[test]
fn expiry_follows_the_turn_outcome_and_leaves_an_explained_marker() {
    let env = env();
    let failed_session = env.new_session("failed");
    let (wire, semantic) = terminal(&env, &env.session, "completed", NOW - 2.0 * HOUR);
    let (failed, _) = terminal(&env, &failed_session, "failed", NOW - 2.0 * HOUR);
    assert_eq!(schedule(&env.store, 0.0)["scheduled"], 2);
    let result = expire(&env.store, 1_000_000_000, &none(), 100);
    assert_eq!(result["expired"], 1);
    assert!(result["expired_bytes"].as_i64().unwrap() > 0);
    assert_eq!(state_of(&env, &env.session, &semantic), "full");
    assert_eq!(state_of(&env, &failed_session, &failed), "full");

    let shown = env.events()[0].clone();
    assert_eq!(shown["id"], wire["id"]);
    assert_eq!((shown["payload_state"].as_str(), shown["expired"].as_bool()), (Some("expired"), Some(true)));
    assert!(shown["data"]["note"].as_str().unwrap().contains("full payload is no longer recoverable"));
    assert_eq!(shown["data"]["resync"], "/api/snapshot");
    // The row stores only the compact marker.
    let stored = format!(
        "select count(*) from event where id = {} and data not like '%note%' and data not like '%resync%' and stored_bytes = length(cast(data as blob))",
        wire["id"]
    );
    assert_eq!(env.count(&stored), 1);

    let (meta, markdown) = render(&env, &env.session, "markdown");
    assert_eq!(meta["boundary"]["expired_payloads"], 1);
    assert!(markdown.contains("Wire payload retention: 1 diagnostic event payload"), "{markdown}");
    // The notice is scoped to the sessions exported.
    let (meta, markdown) = render(&env, &failed_session, "markdown");
    assert_eq!(meta["boundary"]["expired_payloads"], 0);
    assert!(!markdown.contains("Wire payload retention"));
}

#[test]
fn running_and_recovering_turns_block_expiry_without_blocking_older_ones() {
    let env = env();
    let (old, _) = terminal(&env, &env.session, "completed", NOW - 2.0 * HOUR);
    let turn = env.start_turn(&env.session, Some(NOW - 10_000.0));
    let active = env.publish("wire_request", wire_body(2), Some(&turn));
    env.sql(&format!("update event set expires = {} where id = {}", NOW - 1.0, active["id"]));
    let protect = env.store.db().protected_sessions().unwrap();
    schedule(&env.store, 0.0);
    let result = expire(&env.store, 0, &protect, 100);
    assert_eq!((result["expired"].as_i64(), result["blocked"].as_bool()), (Some(1), Some(true)));
    assert_eq!(state_of(&env, &env.session, &old), "expired");
    assert_eq!(state_of(&env, &env.session, &active), "full");
    env.store.db().finish_turn(&turn, "interrupted", 0, None).unwrap();
    assert_eq!(expire(&env.store, 0, &protect, 100)["expired"], 0, "recovery is still pending");
    env.store.db().set_turn_recovery(&turn, "done", false).unwrap();
    assert_eq!(expire(&env.store, 0, &none(), 100)["expired"], 1);
}

#[test]
fn budget_pressure_expires_the_oldest_eligible_payload_first() {
    let env = env();
    let sessions = [env.session.clone(), env.new_session("b"), env.new_session("c")];
    let wires: Vec<Value> = sessions.iter().map(|s| terminal(&env, s, "completed", NOW - 100.0).0).collect();
    schedule(&env.store, 0.0);
    let budget = env.store.db().storage_inventory().unwrap()["wire_bytes"].as_i64().unwrap() - 1;
    assert_eq!(expire(&env.store, budget, &none(), 100)["over_budget"], true);
    let states: Vec<Value> = sessions.iter().zip(&wires).map(|(s, w)| state_of(&env, s, w)).collect();
    assert_eq!(states, ["expired", "full", "full"]);
}

#[test]
fn debug_retention_and_replay_pins_hold_payloads() {
    let env = env();
    let (wire, _) = terminal(&env, &env.session, "completed", NOW - 2.0 * HOUR);
    schedule(&env.store, 48.0 * HOUR);
    assert_eq!(expire(&env.store, 1_000_000_000, &none(), 100)["expired"], 0);
    env.sql(&format!("update event set expires = {} where id = {}", NOW - 1.0, wire["id"]));
    let mut stream = Stream::open(&env.store, &env.bus, Some(0), None).unwrap();
    assert_eq!(expire(&env.store, 1_000_000_000, &none(), 100)["expired"], 0);
    stream.close();
    assert_eq!(expire(&env.store, 1_000_000_000, &none(), 100)["expired"], 1);
}

#[test]
fn excluded_payloads_do_not_starve_later_eligible_ones() {
    let env = env();
    let other = env.new_session("protected");
    let running = env.start_turn(&other, None);
    for _ in 0..3 {
        env.publish_to(&other, "wire_request", wire_body(2), Some(&running));
    }
    let pinned: Vec<i64> =
        (0..3).map(|_| env.publish("wire_request", wire_body(2), None)["id"].as_i64().unwrap()).collect();
    let (later, _) = terminal(&env, &env.session, "completed", NOW - 2.0 * HOUR);
    let (global, _) = (env.bus.publish("wire_request", wire_body(2), Publish::default()).unwrap(), ());
    env.sql(&format!("update event set expires = {} where id != {}", NOW - 1.0, later["id"]));
    schedule(&env.store, 0.0);
    let token = env.store.pin_events(pinned[0], pinned[2]);
    let protect = HashSet::from([other.clone()]);
    let mut expired = 0;
    for _ in 0..2 {
        expired += expire(&env.store, 1_000_000_000, &protect, 1)["expired"].as_i64().unwrap();
    }
    assert_eq!(expired, 2);
    assert_eq!(state_of(&env, &env.session, &later), "expired");
    // A global event survives no protected set.
    assert_eq!(
        env.count(&format!("select count(*) from event where id = {} and payload_state = 'expired'", global["id"])),
        1
    );
    env.store.unpin_events(token);
}

#[test]
fn messages_and_usage_outlive_wire_payloads() {
    let env = env();
    let turn = env.start_turn(&env.session, None);
    let request = env.store.db().start_request(&turn, &env.session, 1, None, None).unwrap();
    let request = request["id"].as_str().unwrap();
    let usage = Usage { input_tokens: 10, output_tokens: 3, ..Usage::default() };
    env.store.db().record_usage(request, None, &usage).unwrap();
    env.store.db().append_message(&env.session, &text(Role::User, "keep me"), None, &[]).unwrap();
    env.publish("wire_request", wire_body(3), Some(&turn));
    env.store.db().finish_turn(&turn, "completed", 1, None).unwrap();
    env.store.db().set_turn_recovery(&turn, "none", false).unwrap();
    env.sql(&format!("update turn set finished = {} where id = '{turn}'", NOW - 2.0 * HOUR));
    schedule(&env.store, 0.0);
    assert_eq!(expire(&env.store, 1_000_000_000, &none(), 100)["expired"], 1);
    let db = env.store.db();
    assert_eq!(db.messages(&env.session).unwrap().len(), 1);
    assert_eq!(db.session_usage(&env.session).unwrap()["models"]["unknown"]["input"], 10);
    assert_eq!(db.request(request).unwrap().unwrap()["usage"]["output"], 3);
}

#[test]
fn old_event_rows_gain_payload_storage_in_resumable_batches() {
    let env = env();
    let body = wire_body(3);
    let ids = [env.publish("wire_request", body.clone(), None), env.publish("wire_request", body.clone(), None)];
    env.store.close();
    {
        let db = rusqlite::Connection::open(env.dir.path().join("nexus.db")).unwrap();
        for event in &ids {
            let data = nx_base::json::py_dumps(&body, &Default::default());
            db.execute("update event set data = ? where id = ?", (data, event["id"].as_i64())).unwrap();
        }
        let triggers: Vec<String> = db
            .prepare("select name from sqlite_master where type = 'trigger'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for name in triggers {
            db.execute_batch(&format!("drop trigger {name}")).unwrap();
        }
        for name in ["event_time", "event_wire_expiry", "event_turn", "event_wire_order", "event_lifecycle"] {
            db.execute_batch(&format!("drop index if exists {name}")).unwrap();
        }
        for column in
            ["expires", "turn_id", "body_sha", "payload_state", "stored_bytes", "payload_bytes", "turn_link_checked"]
        {
            db.execute_batch(&format!("alter table event drop column {column}")).unwrap();
        }
        db.execute_batch("drop table event_body; drop table storage_metrics").unwrap();
    }
    let store = Store::open(env.dir.path().join("nexus.db")).unwrap();
    assert!(store.backup().is_none());
    let db = store.db();
    let inventory = db.storage_inventory().unwrap();
    assert_eq!((inventory["unmeasured_events"].as_i64(), inventory["indexes_ready"].as_bool()), (Some(2), Some(false)));
    assert_eq!(db.ensure_payload_indexes(1).unwrap()["built"], 1);
    for _ in 0..8 {
        db.ensure_payload_indexes(1).unwrap();
    }
    assert_eq!(db.storage_inventory().unwrap()["indexes_ready"], true);
    assert_eq!(db.backfill_event_payloads(1).unwrap()["rows"], 1);
    assert_eq!(db.storage_inventory().unwrap()["unmeasured_events"], 1);
    assert_eq!(db.backfill_event_payloads(1).unwrap()["remaining"], 0);
    let replayed = db.replay(0, db.log_head().unwrap(), 10).unwrap();
    assert_eq!(replayed.iter().map(|e| &e["data"]).collect::<Vec<_>>(), [&body, &body]);
    assert_eq!(env.count("select sum(refs) from event_body where refs = 2"), 2);
    env.sql(&format!("delete from event where id = {}", ids[0]["id"]));
    assert_eq!(
        env.count("select count(*) from event_body where refs = 1"),
        env.count("select count(*) from event_body")
    );
    assert_eq!(db.replay(0, db.log_head().unwrap(), 10).unwrap()[0]["data"], body);
}

#[test]
fn a_dropped_deferred_index_is_built_by_maintenance_and_not_on_open() {
    let env = env();
    while env.store.db().ensure_payload_indexes(1).unwrap()["ready"] != true {}
    env.store.close();
    for name in ["message_user_created", "event_body_child_child"] {
        env.sql(&format!("drop index {name}"));
    }
    let store = Store::open(env.dir.path().join("nexus.db")).unwrap();
    let missing =
        "select 2 - count(*) from sqlite_master where name in ('message_user_created', 'event_body_child_child')";
    assert_eq!(env.count(missing), 2);
    for _ in 0..8 {
        store.db().ensure_payload_indexes(1).unwrap();
    }
    assert_eq!(env.count(missing), 0);
    assert_eq!(store.db().storage_inventory().unwrap()["indexes_ready"], true);
}

#[test]
fn migrations_walk_one_bounded_window_per_call() {
    let env = env();
    let db = env.store.db();
    env.sql("pragma foreign_keys = off; begin;");
    let mut rows = String::from("pragma foreign_keys = off; begin;");
    for n in 0..30 {
        rows += &format!(
            "insert into turn_tool (turn_id, session_id, call_id, name, state) values ('t', 's', 'c{n}', 'x', 'inserted');
             insert into message (id, session_id, seq, role, parts, created) values ('m{n}', 's', {n}, 'user', '[]', 1.0);
             insert into event (session_id, seq, time, type, data) values (null, {n}, 1, 'x', '{{}}');"
        );
    }
    env.sql(&(rows + "commit;"));
    let cursor = |name: &str| env.count(&format!("select {name} from storage_metrics where id = 1"));
    assert_eq!(db.dedupe_tool_outputs(5, Some(10)).unwrap(), 0);
    assert_eq!(cursor("tool_output_cursor"), 10);
    db.dedupe_tool_outputs(5, Some(10)).unwrap();
    db.dedupe_tool_outputs(5, Some(10)).unwrap();
    assert_eq!(cursor("tool_output_cursor"), 20, "never past the newest rows");
    assert_eq!(db.externalize_message_images(5, Some(10)).unwrap(), 0);
    assert_eq!(cursor("image_cursor"), 10);
    assert_eq!(db.backfill_wire_turn_ids(5, Some(10)).unwrap(), 0);
    assert_eq!(cursor("turn_link_cursor"), 10);
}

#[test]
fn unlinked_turn_backfill_retires_rows_and_stays_inside_the_request_range() {
    let env = env();
    for _ in 0..5 {
        env.publish("wire_request", wire_body(2), None);
    }
    let db = env.store.db();
    let counts: Vec<usize> = (0..4).map(|_| db.backfill_wire_turn_ids(2, None).unwrap()).collect();
    assert_eq!(counts, [2, 2, 1, 0]);
    assert_eq!(env.count("select count(*) from event where turn_link_checked = 1 and turn_id is null"), 5);

    let turn = env.start_turn(&env.session, None);
    db.start_request(&turn, &env.session, 1, None, None).unwrap();
    let inside = env.publish("wire_request", wire_body(2), None);
    env.sql(&format!("insert into event (session_id, seq, time, type, data, payload_bytes, stored_bytes, turn_link_checked) values ('{}', 0, 0, 'wire_request', '{{}}', 2, 2, 0)", env.session));
    assert_eq!(db.backfill_wire_turn_ids(10, None).unwrap(), 2);
    let linked = format!("select count(*) from event where id = {} and turn_id = '{turn}'", inside["id"]);
    assert_eq!(env.count(&linked), 1);
    assert_eq!(env.count("select count(*) from event where time = 0 and turn_id is null and turn_link_checked = 1"), 1);
}

#[test]
fn compaction_waits_for_messages_to_be_announced() {
    let env = env();
    env.publish("probe", json!({}), None);
    env.store.db().append_message(&env.session, &text(Role::User, "late"), None, &[]).unwrap();
    env.sql("update message set event_id = null");
    let at = now() + 10.0;
    assert!(env.store.compact_session(&env.session, at, 0.0, &none(), 100).unwrap().is_none());
    assert_eq!(env.kinds(&env.session), ["probe"]);
}

#[test]
fn an_idle_session_compacts_once_and_announces_what_went() {
    let env = env();
    for n in 0..3 {
        env.publish("note", json!({"n": n}), None);
    }
    let mut live = env.bus.open().unwrap();
    let settings = Settings { session_idle_seconds: 0.0, ..Settings::default() };
    let retention = Retention::new(env.store.clone(), env.bus.clone(), settings);
    let busy = retention.run_once(HashSet::from([env.session.clone()])).unwrap();
    assert_eq!(busy["compacted"], json!([]));
    let summary = retention.run_once(none()).unwrap();
    assert_eq!(summary["compacted"][0]["session_id"], env.session.as_str(), "{summary}");
    assert_eq!(summary["compacted"][0]["removed"], 3);
    assert_eq!(env.kinds(&env.session), ["session.compacted"]);
    let announced = block_on(live.get()).unwrap();
    assert_eq!((announced["type"].as_str(), &announced["data"]["removed"]), (Some("session.compacted"), &json!(3)));
    assert_eq!(retention.run_once(none()).unwrap()["compacted"], json!([]));
}

#[test]
fn one_pass_catches_up_in_bounded_batches() {
    let env = env();
    env.sql("with recursive n(i) as (select 1 union all select i + 1 from n where i < 3000)
             insert into event (session_id, seq, time, type, data, payload_bytes, stored_bytes) select null, i, 1, 'probe', '{}', 2, 2 from n;
             update log set head_high = (select max(id) from event)");
    let settings = Settings { event_age_seconds: 1.0, batch_size: 500, event_batches: 2, ..Settings::default() };
    let retention = Retention::new(env.store.clone(), env.bus.clone(), settings);
    let first = retention.run_once(none()).unwrap();
    assert_eq!(first["events"]["removed"], 1000, "{first}");
    assert_eq!(first["worked"], true);
    retention.run_once(none()).unwrap();
    retention.run_once(none()).unwrap();
    assert!(env.store.db().log_floor().unwrap() >= 3000);
    assert_eq!(env.count("select count(*) from event where type = 'probe'"), 0);
    // Rate limited: one announcement for the three passes.
    assert_eq!(env.count("select count(*) from event where type = 'log.retention'"), 1);
}

#[test]
fn budget_pressure_wakes_retention_once() {
    let env = env();
    assert!(Settings::default().interval_seconds <= 60.0);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    env.store.db().set_pressure(
        Some(1),
        Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })),
    );
    env.publish("wire_request", wire_body(2), None);
    env.publish("wire_request", wire_body(3), None);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

struct Host {
    passes: AtomicUsize,
    idle: tokio::sync::Notify,
}

#[async_trait]
impl RetentionHost for Host {
    fn busy_sessions(&self) -> HashSet<String> {
        self.passes.fetch_add(1, Ordering::SeqCst);
        self.idle.notify_one();
        HashSet::new()
    }
    async fn session_compacted(&self, _: &str) {}
}

#[tokio::test(start_paused = true)]
async fn the_loop_goes_idle_when_nothing_progresses() {
    let env = env();
    env.store.db().ensure_payload_indexes(16).unwrap();
    let settings = Settings {
        startup_delay_seconds: 0.0,
        catchup_delay_seconds: 0.01,
        interval_seconds: 30.0,
        reclaim_threshold_bytes: 0,
        ..Settings::default()
    };
    let retention = Arc::new(Retention::new(env.store.clone(), env.bus.clone(), settings));
    let host = Arc::new(Host { passes: AtomicUsize::new(0), idle: tokio::sync::Notify::new() });
    let cancel = CancellationToken::new();
    let task = tokio::spawn(retention.clone().run_forever(host.clone(), cancel.clone()));
    host.idle.notified().await;
    // The store works on a real thread, so wait for the result rather than for the paused clock.
    while retention.metrics().unwrap()["last"].is_null() {
        std::thread::yield_now();
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    task.await.unwrap();
    assert!(host.passes.load(Ordering::SeqCst) <= 2);
    assert_eq!(retention.metrics().unwrap()["last"]["worked"], false);
}
