//! Real Python writes a database with `store.py`; Rust reads it back equal and appends; Python reads both.

use std::path::Path;
use std::process::Command;

use nx_store::bus::Bus;
use nx_store::inputs::Inputs;
use nx_store::{Store, prepare_database};
use nx_types::{EventSink, Message, Part, Publish, Role, Text};
use serde_json::{Value, json};

use crate::common::home;

fn python(args: &[&str], out: &Path) -> Value {
    python_script("interop.py", args, out)
}

/// Run a script of this directory with real Python; `out` is its last argument and its result.
pub fn python_script(name: &str, args: &[&str], out: &Path) -> Value {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/suite").join(name);
    let status = Command::new("uv")
        .args(["run", "--quiet", "--project"])
        .arg(&core)
        .arg("python")
        .arg(&script)
        .args(args)
        .arg(out)
        .env("PYTHONPATH", &core)
        .env("NEXUS10_HOME", home())
        .status()
        .expect("uv runs");
    assert!(status.success(), "python failed: {args:?}");
    serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap()
}

fn views(store: &Store, ids: &Value) -> Value {
    let session = ids["session"].as_str().unwrap();
    let turn = ids["turn"].as_str().unwrap();
    let inputs = Inputs::new(store.clone()).unwrap();
    let db = store.db();
    json!({
        "snapshot": db.state_snapshot(Some(session), 200).unwrap(),
        "events": db.events(session, 0, 1000, None).unwrap(),
        "page": db.messages_page(session, None, 100).unwrap(),
        "search": db.search("needle", None, "include", 30, "user").unwrap(),
        "turns": db.turns_for_session(session).unwrap(),
        "requests": db.requests_for_turn(turn).unwrap(),
        "tools": db.tools_for_turn(turn).unwrap(),
        "inputs": inputs.list(Some(session), None).unwrap(),
        "preference": db.preference("theme").unwrap(),
    })
}

/// Python writes `1e-06` where Rust writes `1e-6`; int against float still differs. The last digit of a search
/// rank depends on the platform's SQLite and maths library.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Number(n) if n.to_string().contains(['.', 'e', 'E']) => json!(n.as_f64().unwrap()),
        Value::Array(items) => items.iter().map(canonical).collect(),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| match v.as_f64() {
                    Some(rank) if k == "rank" && v.is_f64() => (k.clone(), json!(format!("{rank:.12e}"))),
                    _ => (k.clone(), canonical(v)),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn assert_same(rust: &Value, python: &Value) {
    for (name, expected) in python.as_object().unwrap() {
        // Compared as text: key order is part of the contract.
        assert_eq!(canonical(&rust[name]).to_string(), canonical(expected).to_string(), "{name}");
    }
}

pub fn assert_json(rust: &Value, python: &Value, what: &str) {
    assert_eq!(canonical(rust).to_string(), canonical(python).to_string(), "{what}");
}

#[test]
fn a_python_database_is_read_appended_to_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("nexus.db");
    let db_arg = database.to_str().unwrap();
    let out = dir.path().join("out.json");

    let created = python(&["create", db_arg, dir.path().to_str().unwrap()], &out);
    let ids = created["ids"].clone();
    let session = ids["session"].as_str().unwrap();

    let store = Store::open(&database).unwrap();
    assert!(store.backup().is_none());
    assert_same(&views(&store, &ids), &created["views"]);

    let bus = Bus::new(Some(store.clone()), 100);
    let reply = Message::new(Role::User, vec![Part::Text(Text { text: "rust needle".into(), ..Text::default() })]);
    store.db().append_message(session, &reply, None, &[]).unwrap();
    // Shares every item Python stored, plus one of its own.
    let mut body = created["views"]["events"][1]["data"]["body"].clone();
    body["messages"].as_array_mut().unwrap().push(json!({"role": "user", "content": "z".repeat(9000)}));
    let turn = ids["turn"].as_str().unwrap();
    let to = Publish { session_id: Some(session.into()), turn_id: Some(turn.into()), durable: true };
    bus.publish("wire_request", json!({"request_id": "rust", "body": body}), to).unwrap();
    Inputs::new(store.clone())
        .unwrap()
        .add(session, "queue", &json!([{"type": "text", "text": "from rust"}]), None, None)
        .unwrap();
    store.db().set_preference("theme", Some("light")).unwrap();
    store.db().finish_turn(turn, "completed", 1, None).unwrap();
    let written = views(&store, &ids);
    assert_eq!(written["events"][3]["data"]["body"], body);
    store.close();
    drop((bus, store));

    let read = python(&["read", db_arg, &ids.to_string()], &out);
    assert_same(&written, &read["views"]);
}

fn column(path: &Path, sql: &str) -> Vec<String> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut statement = db.prepare(sql).unwrap();
    statement.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

#[test]
fn equal_values_hash_and_encode_as_in_python() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("nexus.db");
    let out = dir.path().join("out.json");
    let made = python(&["numbers", database.to_str().unwrap(), dir.path().to_str().unwrap()], &out);
    let session = made["session"].as_str().unwrap();

    let events = "select data from event order by id";
    let parts = "select parts from message order by seq";
    let nodes = "select sha from event_body order by sha";
    let (python_events, python_parts, python_nodes) =
        (column(&database, events), column(&database, parts), column(&database, nodes));

    // Built here from Rust floats, not from Python's text.
    let small = json!([1e-6, 1.5e-7, 1e16, -0.0, 1.0, 1e22, 1e300, 5e-324, 0.1, 1_u64 << 63, i64::MIN, u64::MAX]);
    let mut big: Value =
        serde_json::from_str("[18446744073709551616,-9223372036854775809,1267650600228229401496703205376]").unwrap();
    big.as_array_mut().unwrap().extend([json!(1e-6), json!(1e16)]);

    let store = Store::open(&database).unwrap();
    let bus = Bus::new(Some(store.clone()), 100);
    for values in [small, big] {
        let items: Vec<Value> = (0..40).map(|_| json!({"role": "user", "content": values})).collect();
        for (kind, data) in [
            ("wire_request", json!({"temperature": values, "messages": items})),
            ("wire_response", json!({"usage": values})),
            ("note", json!({"values": values})),
        ] {
            bus.publish(kind, data, Publish::session(session)).unwrap();
        }
        let text = Text { text: "n".into(), raw: Some(json!({"values": values})), ..Text::default() };
        store.db().append_message(session, &Message::new(Role::User, vec![Part::Text(text)]), None, &[]).unwrap();
    }
    store.close();

    // Every event and message text is Python's, and every payload and manifest hash was already there.
    assert_eq!(column(&database, events), [python_events.clone(), python_events].concat());
    assert_eq!(column(&database, parts), [python_parts.clone(), python_parts].concat());
    assert_eq!(column(&database, nodes), python_nodes);
}

#[test]
fn a_fresh_database_has_the_python_schema() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.json");
    let theirs = python(&["schema", dir.path().join("python.db").to_str().unwrap()], &out);

    let path = dir.path().join("rust.db");
    assert!(prepare_database(&path).unwrap().is_none());
    let store = Store::open(&path).unwrap();
    Inputs::new(store.clone()).unwrap();
    store.close();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    let mut statement = db.prepare("select type, name, tbl_name, sql from sqlite_master order by type, name").unwrap();
    let objects: Vec<Value> = statement
        .query_map([], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?
            ]))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let version: i64 = db.query_row("pragma user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, theirs["version"].as_i64().unwrap());
    // Rust adds `manager_audit.agent` (which General agent acted) on top of the Python schema.
    let mut expected = theirs["objects"].clone();
    let mut adjusted = false;
    if let Some(rows) = expected.as_array_mut() {
        for row in rows {
            if row.get(0).and_then(Value::as_str) == Some("table")
                && row.get(1).and_then(Value::as_str) == Some("manager_audit")
                && let Some(sql) = row.get(3).and_then(Value::as_str)
            {
                let with_chain = sql.replacen(
                    "turn_id text,\n  tool text not null",
                    "turn_id text,\n  agent text,\n  chain text,\n  tool text not null",
                    1,
                );
                assert_ne!(with_chain, sql, "manager_audit schema changed shape: {sql}");
                row[3] = json!(with_chain);
                adjusted = true;
            }
        }
    }
    assert!(adjusted, "Python schema has no manager_audit table: {}", theirs["objects"]);
    assert_eq!(Value::Array(objects), expected);
}
