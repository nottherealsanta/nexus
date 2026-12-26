//! `test_payloads`, `test_artifacts` and the store parts of `test_inputs_integration`.

use std::collections::HashSet;

use nx_store::artifacts;
use nx_store::inputs::Inputs;
use nx_store::payloads::{body_sha, encode_body, prepare_body, read_body, write_body};
use nx_types::{EventSink, Publish};
use serde_json::{Value, json};

use crate::common::{env, home};

fn request(count: usize) -> Value {
    let messages: Vec<Value> = (0..count)
        .map(|i| {
            let mut content = vec![json!({"type": "text", "text": format!("message {i} é 🚀")})];
            if i % 11 == 0 {
                content.push(json!({"type": "image", "source": {"data": format!("data:image/png;base64,QUJD{i}")}}));
            }
            json!({"role": "user", "content": content})
        })
        .collect();
    json!({"model": "m", "instructions": "system prompt ".repeat(10), "messages": messages,
           "tools": (0..33).map(|j| json!({"name": format!("tool_{j}")})).collect::<Vec<_>>(),
           "floats": [1.5, 1e16, 1e-7, 0.1]})
}

#[test]
fn bodies_round_trip_at_every_chunk_boundary() {
    let env = env();
    let db = rusqlite::Connection::open(env.dir.path().join("nexus.db")).unwrap();
    for count in [0, 31, 32, 33, 64, 400] {
        for is_request in [false, true] {
            let data = request(count);
            let prepared = prepare_body(&data, is_request);
            assert_eq!(prepared.raw_bytes, nx_base::json::dumps(&data).len());
            let sha = write_body(&db, &prepared).unwrap();
            assert_eq!(read_body(&db, &sha).unwrap(), Some(data), "{count} {is_request}");
        }
    }
    for key in ["input", "messages", "contents", "tools"] {
        let data = json!({key: (0..70).map(|i| json!({"i": i})).collect::<Vec<_>>()});
        let sha = write_body(&db, &prepare_body(&data, true)).unwrap();
        assert_eq!(read_body(&db, &sha).unwrap(), Some(data), "{key}");
    }
    // A body stored by the stdlib encoder (ASCII escapes) still reads.
    let raw = br#"{"text":"h\u00e9llo","big":1267650600228229401496703205376}"#;
    let (encoding, body) = encode_body(raw).unwrap();
    db.execute(
        "insert into event_body (sha, encoding, body, raw_bytes, stored_bytes, refs, created) values (?, ?, ?, ?, ?, 0, 0)",
        rusqlite::params![body_sha(raw), encoding, body, raw.len(), body.len()],
    )
    .unwrap();
    assert_eq!(read_body(&db, &body_sha(raw)).unwrap().unwrap()["text"], "héllo");
}

#[test]
fn consecutive_requests_share_groups_and_expiry_frees_only_unshared_ones() {
    let env = env();
    let nodes = || env.count("select count(*) from event_body");
    let edges = || env.count("select count(*) from event_body_child");
    let refs_match = "select count(*) from event_body b where refs != (select count(*) from event_body_child c where c.child = b.sha) + (select count(*) from event e where e.body_sha = b.sha)";
    let mut growth = Vec::new();
    let mut events = Vec::new();
    for count in [70, 71, 200, 201] {
        let before = (nodes(), edges());
        events.push(env.publish("wire_request", request(count), None)["id"].as_i64().unwrap());
        growth.push((nodes() - before.0, edges() - before.1));
        assert_eq!(env.count(refs_match), 0);
    }
    // One more item writes the item, its manifest and the parent's edges, however long the history is.
    assert!(growth[1].0 <= 3 && growth[3].0 <= 3, "{growth:?}");
    assert!(growth[3].1 < growth[1].1 + 16, "{growth:?}");
    assert_eq!(env.events()[0]["data"], request(70));
    for event in &events[..3] {
        env.sql(&format!(
            "pragma foreign_keys = on; update event set body_sha = null, payload_state = 'expired' where id = {event}"
        ));
        assert_eq!(env.count(refs_match), 0);
    }
    assert_eq!(env.events()[3]["data"], request(201));
    env.sql("pragma foreign_keys = on; pragma recursive_triggers = on; delete from event");
    assert_eq!((nodes(), edges()), (0, 0));
}

#[test]
fn artifacts_are_content_addressed_and_removed_with_their_last_session() {
    home();
    let env = env();
    let other = env.new_session("other");
    let raw = b"\x89PNG\r\n\x1a\nartifact test";
    let sha = artifacts::write_blob(raw).unwrap();
    assert_eq!(artifacts::write_blob(raw).unwrap(), sha);
    assert_eq!(artifacts::read_blob(&sha).unwrap(), raw);
    let db = env.store.db();
    let size = raw.len() as i64;
    let first = db.add_artifact(&env.session, &sha, "image/png; charset=x", "a.png", size, "test").unwrap();
    db.add_artifact(&other, &sha, "text/html<script>", "b", size, "test").unwrap();
    assert_eq!(artifacts::clean_mime(Some("text/html<script>")), "application/octet-stream");
    assert_eq!(db.artifacts(&env.session).unwrap()[0]["id"], first["id"]);
    let shas = [sha.clone()];
    db.delete_session(&env.session).unwrap();
    assert!(db.orphan_blobs(&shas).unwrap().is_empty(), "still named by the other session");
    db.delete_session(&other).unwrap();
    assert_eq!(db.orphan_blobs(&shas).unwrap(), shas);
    artifacts::remove_blob(&sha).unwrap();
    assert!(artifacts::read_blob(&sha).is_err());
    assert!(artifacts::blob_path("../../etc").is_err());
    for bad in ["%%%", ""] {
        assert!(artifacts::decode(bad).and_then(|raw| artifacts::write_blob(&raw)).is_err(), "{bad:?}");
    }
}

fn parts(body: &str) -> Value {
    json!([{"type": "text", "text": body}])
}

fn id(value: &Value) -> String {
    value["id"].as_str().unwrap().to_owned()
}

fn order(inputs: &Inputs, session: &str) -> Vec<String> {
    inputs.list(Some(session), None).unwrap().iter().map(id).collect()
}

#[test]
fn inputs_keep_their_order_holds_and_reservations() {
    let env = env();
    let inputs = Inputs::new(env.store.clone()).unwrap();
    let add = |mode: &str, body: &str| id(&inputs.add(&env.session, mode, &parts(body), None, None).unwrap());
    let (one, two, three) = (add("queue", "one"), add("queue", "two"), add("steer", "three"));
    inputs.move_before(&env.session, &two, &one).unwrap();
    assert_eq!(order(&inputs, &env.session), [two.clone(), one.clone(), three.clone()]);
    assert_eq!(inputs.queued(&env.session).unwrap().len(), 2);

    inputs.hold(&env.session, true).unwrap();
    assert!(inputs.held(&env.session).unwrap() && inputs.queued(&env.session).unwrap().is_empty());
    // A restart keeps pending input and its hold, and forgets in-memory reservations.
    inputs.reserve(&env.session, &one).unwrap();
    assert!(inputs.is_reserved(&one));
    assert!(inputs.update(&env.session, &one, None, Some(&parts("x"))).is_err());
    assert!(inputs.remove(&env.session, &one).is_err());
    let restarted = Inputs::new(env.store.clone()).unwrap();
    assert!(!restarted.is_reserved(&one) && restarted.held(&env.session).unwrap());
    inputs.release(&one);

    let changed = inputs.update(&env.session, &one, Some("steer"), Some(&parts("now"))).unwrap();
    assert_eq!((id(&changed), changed["mode"].as_str()), (one.clone(), Some("steer")));
    assert!(inputs.update(&env.session, &one, Some("queue"), None).is_err());
    let removed = inputs.remove(&env.session, &two).unwrap();
    assert_eq!(removed["parts"], parts("two"));

    let turn = env.start_turn(&env.session, None);
    let message = inputs.deliver(&env.session, &three, &turn).unwrap();
    assert_eq!(message.delivery.as_deref(), Some("steer"));
    assert_eq!(order(&inputs, &env.session), std::slice::from_ref(&one));
    assert!(inputs.remove(&env.session, &three).is_err(), "delivered input is no longer pending");

    // Removing the last pending input releases the hold.
    inputs.remove(&env.session, &one).unwrap();
    assert!(!inputs.held(&env.session).unwrap());
    assert!(HashSet::<String>::new().is_empty() && !inputs.has_pending(&env.session, None).unwrap());
}

#[test]
fn inputs_transfer_behind_the_targets_own() {
    let env = env();
    let inputs = Inputs::new(env.store.clone()).unwrap();
    let other = env.new_session("next");
    let add = |session: &str, body: &str| id(&inputs.add(session, "queue", &parts(body), None, None).unwrap());
    let theirs = add(&other, "theirs");
    let mine = add(&env.session, "mine");
    inputs.transfer(&env.session, &other).unwrap();
    assert_eq!(order(&inputs, &other), [theirs, mine]);
    assert!(order(&inputs, &env.session).is_empty());
    env.bus.publish("probe", json!({}), Publish::default()).unwrap();
}
