//! Approvals, questions, handoff tail and recovery against the behavior of the Python tests.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use nx_store::bus::Bus;
use nx_store::{NewSession, Store, prepare_database};
use nx_types::{CoreError, Message, Part, ReplyOptions, Role, Session, Text, ToolCall, ToolResult};

use crate::Runtime;

/// A runtime whose bus stores events, on a database that lives as long as the test process.
fn new_runtime() -> Arc<Runtime> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    prepare_database(&path).unwrap();
    let store = Store::open(&path).unwrap();
    let bus = Bus::new(Some(store.clone()), 1000);
    std::mem::forget(dir);
    Runtime::new(store, bus).unwrap()
}

fn session(runtime: &Runtime, permission: &str, parent: Option<&Session>) -> Session {
    let work = std::env::temp_dir();
    let db = runtime.store.db();
    let project = db.project_for_path(&work.to_string_lossy(), None, false).unwrap().0;
    let mut new = NewSession::new("t", "build");
    new.parent = parent.cloned();
    new.permission = permission.to_owned();
    db.create_session(&project, new).unwrap()
}

fn call(name: &str) -> ToolCall {
    ToolCall { id: "call_1".into(), name: name.into(), arguments: "{}".into(), origin: None, raw: None }
}

/// Start an approval and return it with its request id once it is waiting.
async fn asked(
    runtime: &Arc<Runtime>,
    session: &str,
    tool: &str,
    args: Value,
) -> (tokio::task::JoinHandle<Result<bool, nx_types::ToolError>>, Value) {
    let (inner, sid, tool) = (runtime.clone(), session.to_owned(), tool.to_owned());
    let task = tokio::spawn(async move { inner.approve(&sid, &call(&tool), &args, false).await });
    loop {
        if let Some(request) = runtime.pending_approvals(session).pop() {
            return (task, request);
        }
        assert!(!task.is_finished(), "ran without asking");
        tokio::task::yield_now().await;
    }
}

fn answer(scope: &str, note: &str) -> ReplyOptions {
    ReplyOptions { scope: scope.into(), note: note.into(), ..ReplyOptions::default() }
}

#[tokio::test]
async fn bash_grants_are_exact_commands_of_one_session_and_a_second_reply_conflicts() {
    let runtime = new_runtime();
    let parent = session(&runtime, "ask", None);
    let child = session(&runtime, "ask", Some(&parent));
    let args = json!({"command": "make test"});
    let (task, request) = asked(&runtime, &parent.id, "bash", args.clone()).await;
    let id = request["id"].as_str().unwrap().to_owned();
    assert_eq!(request["grant"], "bash: make test");
    assert!(matches!(runtime.reply(&child.id, &id, true, answer("once", "")), Err(CoreError::NotFound(_))));
    assert!(runtime.reply(&parent.id, &id, false, answer("session", "")).is_err());
    assert!(runtime.reply(&parent.id, &id, true, answer("once", "why")).is_err());
    runtime.reply(&parent.id, &id, true, answer("session", "")).unwrap();
    assert!(matches!(runtime.reply(&parent.id, &id, true, answer("once", "")), Err(CoreError::Conflict { .. })));
    assert!(task.await.unwrap().unwrap());
    assert!(matches!(runtime.reply(&parent.id, &id, true, answer("once", "")), Err(CoreError::NotFound(_))));
    assert!(runtime.approve(&parent.id, &call("bash"), &args, false).await.unwrap());
    // Neither another command nor a child session is covered.
    for (sid, args) in [(&parent.id, json!({"command": "make test && rm -rf ."})), (&child.id, args)] {
        let (task, request) = asked(&runtime, sid, "bash", args).await;
        runtime.reply(sid, request["id"].as_str().unwrap(), false, answer("once", "no")).unwrap();
        assert_eq!(task.await.unwrap().unwrap_err().0, "the user declined this tool call: no");
    }
}

#[tokio::test]
async fn an_interrupted_wait_is_announced_and_a_fork_is_refused() {
    let runtime = new_runtime();
    let s = session(&runtime, "ask", None);
    let (task, _) = asked(&runtime, &s.id, "bash", json!({"command": "ls"})).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(runtime.pending_approvals(&s.id).is_empty());
    let events = runtime.store.db().events(&s.id, 0, 100, None).unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["type"], "permission.replied");
    assert_eq!(last["data"]["outcome"], "cancelled");

    let open = session(&runtime, "allow", None);
    assert!(runtime.approve(&open.id, &call("bash"), &json!({"command": "ls"}), false).await.unwrap());
    assert!(runtime.approve(&open.id, &call("browser_exec"), &json!({"browser": "user"}), false).await.is_err());
    // Changing an automation asks even in an allow session, and is refused when it cannot be checked.
    let automation = json!({"action": "create", "name": "x", "content": "y"});
    assert!(runtime.approve(&open.id, &call("automation"), &automation, false).await.is_err());
    let (task, request) = asked(&runtime, &open.id, "automation", json!({"action": "run", "name": "x"})).await;
    runtime.reply(&open.id, request["id"].as_str().unwrap(), false, answer("once", "")).unwrap();
    assert!(!task.await.unwrap().unwrap());
}

/// An `mcp_call` grant and allow rule must not cover another target whose qualified name is the same.
///
/// Only the config file can allow, so the test runs itself again with a scratch home holding the allow rule.
#[tokio::test]
async fn colliding_mcp_targets_are_granted_and_allowed_separately() {
    if std::env::var_os("NX_COLLISION_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[tools.permission]\nmcp__s__count = \"allow\"\n").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recovery::section_tests::colliding_mcp_targets_are_granted_and_allowed_separately"])
            .env("NEXUS10_HOME", home.path())
            .env("NX_COLLISION_CHILD", "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    assert_eq!(Runtime::grant_key("mcp__s__echo", "mcp_call", &json!({"tool": "s/echo"})), "mcp: s/echo");
    assert_ne!(
        Runtime::grant_key("mcp__s__echo", "mcp_call", &json!({"tool": "s/echo"})),
        Runtime::grant_key("mcp__s__echo", "mcp_call", &json!({"tool": "s_/echo"})),
    );
    let runtime = new_runtime();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../nx-mcp/tests/fixtures/stdio_server.py");
    let server = json!({"type": "stdio", "command": "python3", "args": [script]});
    let servers = json!({"s": server, "s_": server});
    let manager = nx_mcp::McpManager::new(
        Arc::new(|_: &str, _: Value| {}),
        Box::new(move || servers.clone()),
        Box::new(String::new),
    );
    let up = nx_types::McpApi::connect_all(manager.as_ref(), vec!["s".into(), "s_".into()]).await.unwrap();
    assert_eq!(up, json!({"s": null, "s_": null}));
    assert!(runtime.mcp_manager.set(manager).is_ok());
    let s = session(&runtime, "ask", None);
    let snapshot =
        |servers: Value| json!({"agent": {}, "mcp": {"servers": servers, "scopes": {"s": "global", "s_": "global"}}});
    let args = json!({"tool": "s/count"});
    // Only one of the two is known to the session: the allow rule applies.
    runtime.store.db().set_snapshot(&s.id, &snapshot(json!(["s"]))).unwrap();
    let first = call("mcp_call");
    let allowed = runtime.approve(&s.id, &first, &args, false);
    let allowed = tokio::time::timeout(std::time::Duration::from_secs(5), allowed).await;
    assert!(allowed.expect("asked although one target is known").unwrap());
    // Both are known: the rule cannot say which, so the user is asked, and the grant names one of them.
    runtime.store.db().set_snapshot(&s.id, &snapshot(json!(["s", "s_"]))).unwrap();
    let (task, request) = asked(&runtime, &s.id, "mcp_call", args.clone()).await;
    assert_eq!(request["grant"], "mcp: s/count");
    runtime.reply(&s.id, request["id"].as_str().unwrap(), true, answer("session", "")).unwrap();
    assert!(task.await.unwrap().unwrap());
    let (task, request) = asked(&runtime, &s.id, "mcp_call", json!({"tool": "s_/count"})).await;
    assert_eq!(request["grant"], "mcp: s_/count");
    task.abort();
}

/// Lists read snapshots without their large parts and look columns up in batches: a row must still be the session.
#[tokio::test]
async fn a_listed_session_equals_the_session_itself() {
    let runtime = new_runtime();
    let root = session(&runtime, "ask", None);
    let child = session(&runtime, "yolo", Some(&root));
    let snapshot = json!({
        "version": 1, "origin": "created", "created": 1.5, "directory": "/elsewhere",
        "agent": {"name": "build", "source": "builtin", "model": "a/b", "effort": "low", "prompt": "long"},
        "agent_prompt": "long", "system_prompt": "long", "tool_definitions": {"read": {"name": "read"}},
        "tool_order": ["read"], "granted_tools": ["read"], "child_agents": [{"name": "scout"}],
        "skills": {"items": {"s": {"description": "d", "scope": "global"}}},
        "mcp": {"servers": ["m"], "tools": {"m": 2}, "scopes": {"m": "global"}, "warnings": {}},
    });
    for s in [&root, &child] {
        runtime.store.db().set_snapshot(&s.id, &snapshot).unwrap();
    }
    let alone = |s: &Session| runtime.session_json(s).unwrap();
    assert_eq!(runtime.sessions_json_body(&[]).unwrap(), b"[]");
    for _ in 0..2 {
        let listed = runtime.sessions_json_body(&[root.clone(), child.clone()]).unwrap();
        assert_eq!(listed, nx_base::json::dumps(&json!([alone(&root), alone(&child)])));
    }
    assert_eq!(runtime.store.db().snapshot(&root.id).unwrap(), Some(snapshot));
    let mut first = root;
    first.updated = 0.00001;
    let mut last = child;
    last.fork = Some(r#"{"large":18446744073709551616}"#.into());
    let expected = nx_base::json::dumps(&json!([alone(&first), alone(&last)]));
    assert!(std::str::from_utf8(&expected).unwrap().contains("1e-05"));
    assert_eq!(runtime.sessions_json_body(&[first, last]).unwrap(), expected);
}

#[tokio::test]
async fn a_question_resolves_once_and_closing_says_why() {
    let runtime = new_runtime();
    let s = session(&runtime, "ask", None);
    let questions =
        nx_types::questions::normalize_request(&json!({"questions": [{"id": "a", "question": "?"}]})).unwrap();
    for close in [false, true] {
        let (inner, sid, asked) = (runtime.clone(), s.id.clone(), questions.clone());
        let task = tokio::spawn(async move { inner.ask_user(&sid, Some("call_1"), asked).await });
        let request = loop {
            if let Some(request) = runtime.pending_questions(Some(&s.id)).pop() {
                break request;
            }
            tokio::task::yield_now().await;
        };
        let id = request["id"].as_str().unwrap();
        if close {
            runtime.close_questions(None, "the daemon is shutting down");
            assert_eq!(task.await.unwrap().unwrap_err().0, "the daemon is shutting down");
        } else {
            let answers = json!([{"question_id": "a", "text": "yes"}]);
            assert!(runtime.reply_question("other", id, &answers, None, None).is_err());
            runtime.reply_question(&s.id, id, &answers, None, None).unwrap();
            assert!(task.await.unwrap().unwrap().contains("yes"));
        }
        let again = runtime.reply_question(&s.id, id, &json!([]), None, None);
        assert!(matches!(again, Err(CoreError::Conflict { .. })));
    }
}

#[test]
fn the_tail_keeps_calls_with_their_results() {
    let text =
        |role, text: &str| Message { role, parts: vec![Part::Text(Text { text: text.into(), ..Text::default() })] };
    let calls = Message { role: Role::Assistant, parts: vec![Part::ToolCall(call("bash"))] };
    let done = Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult(ToolResult { call_id: "call_1".into(), ..ToolResult::default() })],
    };
    let messages = [text(Role::User, "one"), calls.clone(), done.clone(), text(Role::User, "two"), calls.clone()];
    let tail = crate::handoff_tail::select_tail(&messages, 2, 10_000);
    assert_eq!(tail.messages, [text(Role::User, "one"), calls.clone(), done.clone(), text(Role::User, "two")]);
    assert_eq!((tail.turns, tail.steps, tail.partial), (2, 1, false));
    assert_eq!(crate::handoff_tail::select_tail(&messages, 1, 1).omitted, Some("oversized"));
    assert_eq!(crate::handoff_tail::select_tail(&messages, 0, 1).omitted, Some("disabled"));
}

// --- Recovery against Python ---------------------------------------------------------------------------------

fn load(path: &std::path::Path, tables: &Value) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("pragma foreign_keys = off").unwrap();
    for (name, table) in tables.as_object().unwrap() {
        if name == "session_seen" {
            continue; // the attention store's, which belongs to the services
        }
        let columns: Vec<&str> = table["columns"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        let marks = vec!["?"; columns.len()].join(",");
        let sql = format!("insert or replace into {name} ({}) values ({marks})", columns.join(","));
        for row in table["rows"].as_array().unwrap() {
            let values = row.as_array().unwrap().iter().map(|value| match value {
                Value::Null => rusqlite::types::Value::Null,
                Value::Number(n) if n.is_i64() => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
                Value::Number(n) => rusqlite::types::Value::Real(n.as_f64().unwrap()),
                Value::String(text) => rusqlite::types::Value::Text(text.clone()),
                other => panic!("{other}"),
            });
            db.execute(&sql, rusqlite::params_from_iter(values)).unwrap();
        }
    }
}

fn dump(path: &std::path::Path, like: &Value) -> Value {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut out = Map::new();
    for name in like.as_object().unwrap().keys().filter(|name| *name != "session_seen") {
        let order = if name == "meta" { "" } else { " order by rowid" };
        let mut statement = db.prepare(&format!("select * from {name}{order}")).unwrap();
        let columns: Vec<String> = statement.column_names().into_iter().map(str::to_owned).collect();
        let rows: Vec<Value> = statement
            .query_map([], |row| {
                (0..columns.len())
                    .map(|i| {
                        use rusqlite::types::ValueRef;
                        Ok(match row.get_ref(i)? {
                            ValueRef::Null => Value::Null,
                            ValueRef::Integer(n) => n.into(),
                            ValueRef::Real(f) => f.into(),
                            ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned().into(),
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map(Value::Array)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        out.insert(name.clone(), json!({"columns": columns, "rows": rows}));
    }
    out.into()
}

/// Rows with new ids renamed in order of appearance, clocks blanked, and JSON columns parsed.
fn normalized(tables: &Value) -> Value {
    let id = regex::Regex::new(r"\b(prj|ses|msg|trn|req|chk)_[0-9a-f]{6,}").unwrap();
    let clock = regex::Regex::new(r"\b1[6-9]\d{8}(\.\d+)?\b").unwrap();
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut out = Map::new();
    let mut names: Vec<&String> = tables.as_object().unwrap().keys().collect();
    names.sort();
    for name in names {
        // Counters, caches and the log's identity are not facts about the recovered session.
        // `preference` is written by the Python test helper that opens the store.
        if ["meta", "storage_metrics", "session_diagnostics", "mutation", "audit", "session_seen", "preference"]
            .contains(&name.as_str())
        {
            continue;
        }
        let table = &tables[name.as_str()];
        let columns = table["columns"].as_array().unwrap();
        let rows: Vec<Value> = table["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let mut object = Map::new();
                for (column, value) in columns.iter().zip(row.as_array().unwrap()) {
                    let column = column.as_str().unwrap();
                    let value = match value {
                        // Sizes follow the printed length of the clocks.
                        _ if column.ends_with("_bytes") && !value.is_null() => 0.into(),
                        Value::String(text) => {
                            let text = clock.replace_all(text, "0");
                            nx_base::json::loads(&text)
                                .ok()
                                .filter(Value::is_object)
                                .unwrap_or_else(|| text.into_owned().into())
                        }
                        Value::Number(n) if n.as_f64().is_some_and(|n| n > 1.6e9) => 0.into(),
                        other => other.clone(),
                    };
                    object.insert(column.to_owned(), value);
                }
                let mut text = serde_json::to_string(&object).unwrap();
                let found: Vec<String> = id.find_iter(&text).map(|m| m.as_str().to_owned()).collect();
                for original in found {
                    let next = format!("{}_{}", &original[..3], seen.len());
                    let renamed = seen.entry(original.clone()).or_insert(next).clone();
                    text = text.replace(&original, &renamed);
                }
                serde_json::from_str(&text).unwrap()
            })
            .collect();
        out.insert(name.clone(), rows.into());
    }
    out.into()
}

/// Written by `tests/fixtures/generate_recovery.py`: each state is recovered by Python there and by Rust here.
#[test]
fn recovery_leaves_what_python_leaves() {
    let data: Value = serde_json::from_str(include_str!("../tests/fixtures/recovery.json")).unwrap();
    for (scenario, case) in data.as_object().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nexus.db");
        prepare_database(&path).unwrap();
        // The check tables exist in the fixture because Python's runtime creates them.
        let store = Store::open(&path).unwrap();
        let bus = Bus::new(Some(store.clone()), 1000);
        let runtime = Runtime::new(store, bus).unwrap();
        runtime.checks();
        load(&path, &case["before"]);
        if scenario == "child_report" {
            runtime.recover_turns().unwrap();
        } else {
            runtime.recover().unwrap();
        }
        let got = normalized(&dump(&path, &case["after"]));
        let expected = normalized(&case["after"]);
        for (table, rows) in expected.as_object().unwrap() {
            let (got, rows) = (got[table].as_array().unwrap(), rows.as_array().unwrap());
            for (at, row) in rows.iter().enumerate() {
                assert_eq!(got.get(at), Some(row), "{scenario}: {table} row {at}");
            }
            assert_eq!(got.len(), rows.len(), "{scenario}: {table}");
        }
        // A second start adds nothing.
        let before = dump(&path, &case["after"]);
        runtime.recover_turns().unwrap();
        assert_eq!(dump(&path, &case["after"])["event"], before["event"], "{scenario}: repeated");
    }
}
