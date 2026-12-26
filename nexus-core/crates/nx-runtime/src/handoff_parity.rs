//! Titles, `/btw`, manual, automatic and stopped handoffs store and publish what the Python Runtime does for the
//! same scripts (`tests/fixtures/handoffs.py`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use nx_store::{Store, bus::Bus, prepare_database};
use nx_types::{
    CoreError, Event, EventSink, NewSession, Part, Provider, ProviderError, Request, Role, Stop, Text, Usage,
};
use serde_json::{Map, Value, json};
use tokio::sync::Notify;

use crate::Runtime;
use crate::prompt::Prompt;

const FIXTURE: &str = include_str!("../tests/fixtures/handoffs.json");
const CHILD: &str = "NX_HANDOFF_PARITY_CHILD";
const HANDOFF_EVENTS: [&str; 7] = [
    "session.handoff_started",
    "session.handoff_stopping",
    "session.handoff_stopped",
    "session.handoff_failed",
    "session.handoff_removed",
    "session.handoff",
    "oneshot",
];

static ID_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\b(ses|msg|trn|req|att|hnd|btw|prj|call)_[0-9a-f]{6,}").unwrap());

#[derive(Default)]
struct Gate {
    entered: Notify,
    release: Notify,
}

struct Scripted {
    steps: Mutex<VecDeque<Value>>,
    seen: Mutex<Vec<Value>>,
    first_instructions: Mutex<Option<String>>,
    first_tools: Mutex<Option<usize>>,
    gate: Arc<Gate>,
}

impl Scripted {
    fn new(steps: Vec<Value>, gate: Arc<Gate>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen: Mutex::new(Vec::new()),
            first_instructions: Mutex::new(None),
            first_tools: Mutex::new(None),
            gate,
        }
    }

    fn facts(&self, request: &Request) -> Value {
        let mut first = self.first_instructions.lock().unwrap();
        let instructions_match = first.as_ref().is_none_or(|first| first == &request.instructions);
        if first.is_none() {
            *first = Some(request.instructions.clone());
        }
        drop(first);
        let mut tools = self.first_tools.lock().unwrap();
        let tools_match = tools.is_none_or(|first| first == request.tools.len());
        if tools.is_none() {
            *tools = Some(request.tools.len());
        }
        drop(tools);
        let last_user = request.messages.iter().rev().find(|m| m.role == Role::User).map(|m| {
            let text: String =
                m.parts.iter().filter_map(|p| match p { Part::Text(t) => Some(t.text.as_str()), _ => None }).collect();
            Value::String(norm_string(&text))
        });
        json!({
            "model": request.model,
            "instructions_matches_first": instructions_match,
            "tools": request.tools.len(),
            "tools_matches_first": tools_match,
            "message_count": request.messages.len(),
            "last_user": last_user.unwrap_or(Value::Null),
        })
    }
}

fn stream_events(script: &Value) -> Vec<Result<Event, ProviderError>> {
    let text = script["text"].as_str().unwrap().to_owned();
    let mut events = vec![
        Ok(Event::TextDelta { text: text.clone() }),
        Ok(Event::PartDone(Part::Text(Text { text: text.clone(), ..Text::default() }))),
    ];
    if let Some(input_tokens) = script["usage"].as_i64() {
        events.push(Ok(Event::Usage(Usage { input_tokens, output_tokens: 5, ..Usage::default() })));
    }
    events.push(Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }));
    events
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }
    fn stream(&self, request: Request) -> nx_types::EventStream {
        let script = self.steps.lock().unwrap().pop_front().expect("an unscripted request");
        self.seen.lock().unwrap().push(self.facts(&request));
        if script["gate"] == true {
            let events = stream_events(&script);
            let gate = self.gate.clone();
            let wait = async move {
                gate.entered.notify_one();
                gate.release.notified().await;
                futures::stream::iter(events)
            };
            return Box::pin(futures::stream::once(wait).flatten());
        }
        Box::pin(futures::stream::iter(stream_events(&script)))
    }
}

fn norm_string(text: &str) -> String {
    ID_RE.replace_all(text, "<$1>").into_owned()
}

fn norm(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(norm_string(text)),
        Value::Array(items) => Value::Array(items.iter().map(norm).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        other => other.clone(),
    }
}

fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sort_keys(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

fn parts_facts(parts: &Value) -> Value {
    let items: Vec<Value> = parts
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| if part["type"] == "text" { norm(&part["text"]) } else { norm(part) })
        .collect();
    Value::Array(items)
}

fn message_facts(stored: &nx_types::StoredMessage) -> Value {
    json!({
        "role": stored.message.role.as_str(),
        "parts": parts_facts(&stored.message.to_json()["parts"]),
        "delivery": stored.delivery,
        "origin": stored.origin,
        "notices": norm(&Value::Array(stored.notices.clone())),
    })
}

fn messages_facts(store: &Store, session_id: &str) -> Vec<Value> {
    store.db().messages(session_id).unwrap().iter().map(message_facts).collect()
}

fn session_facts(j: &Value) -> Value {
    let fork = j.get("fork").filter(|f| f.is_object()).map(|fork| {
        json!({
            "parent_id": fork["parent_id"],
            "inherited": fork["inherited"],
            "btw": fork.get("btw").cloned().unwrap_or(Value::Null),
            "calls": fork.get("calls").cloned().unwrap_or(Value::Null),
            "max_steps": fork.get("max_steps").cloned().unwrap_or(Value::Null),
            "has_cache_key": fork.get("cache_key").and_then(Value::as_str).is_some_and(|k| !k.is_empty()),
        })
    });
    let handoff = if j["handoff"].is_object() {
        json!({"reason": j["handoff"]["reason"], "status": j["handoff"]["status"]})
    } else {
        Value::Null
    };
    let stopped: Vec<Value> = j["stopped_handoffs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| json!({"id": row["id"]}))
        .collect();
    norm(&json!({
        "title": j["title"],
        "kind": j["kind"],
        "agent": j["agent"],
        "model": j["model"],
        "permission": j["permission"],
        "effort": j["effort"],
        "launched_by": j["launched_by"],
        "parent_id": j["parent_id"],
        "parent_call_id": j["parent_call_id"],
        "continued_from": j["continued_from"],
        "continued_to": j["continued_to"],
        "carried_to": j["carried_to"],
        "state": j["state"],
        "handing_off": j["handing_off"],
        "handoff": handoff,
        "stopped_handoffs": stopped,
        "fork": fork.unwrap_or(Value::Null),
        "directory_same_as_starting": j["directory"] == j["starting_directory"],
    }))
}

fn session_facts_for(runtime: &Runtime, session_id: &str) -> Value {
    let session = runtime.session(session_id).unwrap();
    session_facts(&runtime.session_json(&session).unwrap())
}

fn handoff_row_facts(row: Option<Map<String, Value>>) -> Value {
    let Some(row) = row else { return Value::Null };
    let field = |name: &str| row.get(name).cloned().unwrap_or(Value::Null);
    norm(&json!({
        "id": field("id"),
        "session_id": field("session_id"),
        "reason": field("reason"),
        "status": field("status"),
        "to_session_id": field("to_session_id"),
        "error": field("error"),
    }))
}

fn error_facts(error: &CoreError) -> Value {
    match error {
        CoreError::Conflict { message, code, .. } => json!({"code": code, "message": message}),
        other => json!({"code": Value::Null, "message": other.message()}),
    }
}

fn clean(kind: &str, data: &Value) -> Option<Value> {
    if ["session.attention", "attention.", "checks."].iter().any(|p| kind.starts_with(p)) {
        return None;
    }
    let optional = |key: &str| data.get(key).cloned().unwrap_or(Value::Null);
    Some(match kind {
        "message.added" => json!([
            kind,
            data["role"],
            parts_facts(&data["parts"]),
            optional("delivery"),
            optional("origin"),
            norm(&Value::Array(data.get("notices").and_then(Value::as_array).cloned().unwrap_or_default())),
        ]),
        "session.status" => json!([kind, data["status"]]),
        "session.error" => json!([kind, data["kind"], norm(&data["message"])]),
        "turn.summary" => json!([kind, data["status"]]),
        "oneshot" => json!([
            kind,
            data["kind"],
            norm(&data["text"]),
            optional("model"),
            optional("usage"),
            norm(&data["request"]),
        ]),
        "btw.started" => json!([kind, norm(&data["question"]), data["request_id"], data["inherited"]]),
        "session.handoff_started" | "session.handoff" => json!([kind, data["reason"]]),
        "session.handoff_failed" => json!([kind, data["reason"], norm(&data["error"])]),
        "session.handoff_stopping" | "session.handoff_stopped" | "session.handoff_removed" => {
            json!([kind])
        }
        _ if kind.starts_with("input.") => json!([kind, optional("mode"), optional("state")]),
        _ => json!([kind]),
    })
}

async fn idle(runtime: &Runtime) {
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut empty_since: Option<Instant> = None;
        loop {
            if runtime.state().turns.is_empty() {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(150) {
                    break;
                }
            } else {
                empty_since = None;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("turns did not end");
}

fn prompt(runtime: &Runtime, session_id: &str, text: &str) {
    runtime.prompt(session_id, Prompt { text: text.into(), ..Prompt::default() }).unwrap();
}

async fn play(work: &Path, scenario: &Value) -> Value {
    let name = scenario["name"].as_str().unwrap();
    let folder = work.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "alpha\n").unwrap();
    let database = work.join(format!("{name}.db"));
    prepare_database(&database).unwrap();
    let store = Store::open(&database).unwrap();
    let bus = Bus::new(Some(store.clone()), 10_000);
    let events = Arc::new(Mutex::new(Vec::new()));
    let handoff_ids = Arc::new(Mutex::new(Vec::new()));
    let (seen_events, seen_ids) = (events.clone(), handoff_ids.clone());
    bus.observe(Arc::new(move |kind: &str, data: &Value| {
        if kind == "session.handoff_started"
            && let Some(id) = data["handoff_id"].as_str()
        {
            seen_ids.lock().unwrap().push(id.to_owned());
        }
        if let Some(item) = clean(kind, data) {
            seen_events.lock().unwrap().push(item);
        }
    }));
    let runtime = Runtime::new(store.clone(), bus.clone()).unwrap();
    runtime.set_background_requests(scenario["background"].as_bool().unwrap_or(false));
    let gate = Arc::new(Gate::default());
    let requests: Vec<Value> = scenario["requests"].as_array().unwrap().iter().cloned().collect();
    let scripted = Arc::new(Scripted::new(requests, gate.clone()));
    let provider = scripted.clone();
    runtime.set_providers(Arc::new(move |reference: &str| {
        let model = reference.split_once('/').map_or(reference, |(_, model)| model).to_owned();
        Some((provider.clone() as Arc<dyn Provider>, model))
    }));
    let project = runtime.open_project(&folder.to_string_lossy(), None, false).unwrap();
    let session_fields = |title: &str| NewSession {
        title: Some(title.into()),
        model: Some("claude/m".into()),
        permission: Some("allow".into()),
        ..NewSession::default()
    };
    let kind = scenario["kind"].as_str().unwrap();
    let record = match kind {
        "title" => {
            let session = runtime.create_session(&project, &session_fields("New chat"), None, None).unwrap();
            bus.flush_observers();
            events.lock().unwrap().clear();
            runtime.retitle(&session.id, "Fix the login bug in the auth flow", "New chat").await;
            bus.flush_observers();
            json!({
                "kind": kind,
                "title": runtime.session(&session.id).unwrap().title,
                "seen": scripted.seen.lock().unwrap().clone(),
                "events": events.lock().unwrap().clone(),
            })
        }
        "btw" => {
            let parent = runtime.create_session(&project, &session_fields("Parent"), None, None).unwrap();
            prompt(&runtime, &parent.id, "hello");
            idle(&runtime).await;
            let before = messages_facts(&store, &parent.id);
            bus.flush_observers();
            events.lock().unwrap().clear();
            let result =
                runtime.btw(&parent.id, "what does the readme say?", Some("btw_fixed")).await.unwrap();
            idle(&runtime).await;
            bus.flush_observers();
            let child = runtime.session(result["session"].as_str().unwrap()).unwrap();
            json!({
                "kind": kind,
                "result": norm(&json!({
                    "request_id": result["request_id"],
                    "inherited": result["inherited"],
                    "inherited_context": result["inherited_context"],
                })),
                "parent_same": messages_facts(&store, &parent.id) == before,
                "parent_messages": before,
                "child": session_facts(&runtime.session_json(&child).unwrap()),
                "child_messages": messages_facts(&store, &child.id),
                "seen": scripted.seen.lock().unwrap().clone(),
                "events": events.lock().unwrap().clone(),
            })
        }
        "handoff_manual" => {
            let session = runtime.create_session(&project, &session_fields("Work"), None, None).unwrap();
            prompt(&runtime, &session.id, "go");
            idle(&runtime).await;
            bus.flush_observers();
            events.lock().unwrap().clear();
            let result = runtime.handoff(&session.id, "user").await.unwrap();
            idle(&runtime).await;
            bus.flush_observers();
            let new_id = result["to"].as_str().unwrap().to_owned();
            let row_id = result["handoff_id"].as_str().unwrap().to_owned();
            json!({
                "kind": kind,
                "result": norm(&json!({
                    "from": result["from"],
                    "to": result["to"],
                    "reason": result["reason"],
                    "usage": result["usage"],
                    "handoff_id": result["handoff_id"],
                    "summary": result["summary"],
                })),
                "old": session_facts_for(&runtime, &session.id),
                "new": session_facts_for(&runtime, &new_id),
                "old_messages": messages_facts(&store, &session.id),
                "new_messages": messages_facts(&store, &new_id),
                "row": handoff_row_facts(store.db().handoff(&row_id).unwrap()),
                "seen": scripted.seen.lock().unwrap().clone(),
                "events": events.lock().unwrap().clone(),
            })
        }
        "handoff_auto" => {
            let parent = runtime.create_session(&project, &session_fields("Parent"), None, None).unwrap();
            let child_fields = NewSession { parent: Some(parent.clone()), ..session_fields("Child") };
            let child = runtime.create_session(&project, &child_fields, None, None).unwrap();
            prompt(&runtime, &child.id, "go");
            idle(&runtime).await;
            bus.flush_observers();
            let old_json = runtime.session_json(&runtime.session(&child.id).unwrap()).unwrap();
            let new_id = old_json["continued_to"].as_str().unwrap().to_owned();
            let row_id = handoff_ids.lock().unwrap().first().cloned().expect("a handoff started");
            let collected = events.lock().unwrap().clone();
            let handoff_events: Vec<Value> = collected
                .iter()
                .filter(|event| event[0].as_str().is_some_and(|k| HANDOFF_EVENTS.contains(&k)))
                .cloned()
                .collect();
            let mut sorted: Vec<String> =
                collected.iter().map(|event| serde_json::to_string(&sort_keys(event)).unwrap()).collect();
            sorted.sort();
            json!({
                "kind": kind,
                "parent": session_facts_for(&runtime, &parent.id),
                "old": session_facts(&old_json),
                "new": session_facts_for(&runtime, &new_id),
                "old_messages": messages_facts(&store, &child.id),
                "new_messages": messages_facts(&store, &new_id),
                "row": handoff_row_facts(store.db().handoff(&row_id).unwrap()),
                "handoff_events": handoff_events,
                "events_sorted": sorted,
                "seen": scripted.seen.lock().unwrap().clone(),
            })
        }
        "handoff_stopped" => {
            let session = runtime.create_session(&project, &session_fields("Work"), None, None).unwrap();
            prompt(&runtime, &session.id, "go");
            idle(&runtime).await;
            bus.flush_observers();
            events.lock().unwrap().clear();
            let task = {
                let runtime = runtime.clone();
                let session_id = session.id.clone();
                tokio::spawn(async move { runtime.handoff(&session_id, "user").await })
            };
            gate.entered.notified().await;
            let active = store.db().active_handoff(&session.id).unwrap().expect("an active handoff");
            let hid = active.get("id").and_then(Value::as_str).unwrap().to_owned();
            let field = |key: &str| active.get(key).cloned().unwrap_or(Value::Null);
            let stop = runtime.stop_handoff(&session.id, &hid).await.unwrap();
            let task_error = match task.await.unwrap() {
                Ok(_) => Value::Null,
                Err(error) => error_facts(&error),
            };
            let after_stop = session_facts_for(&runtime, &session.id);
            let row_stopped = handoff_row_facts(store.db().handoff(&hid).unwrap());
            let remove = runtime.remove_handoff(&session.id, &hid).unwrap();
            let row_removed = handoff_row_facts(store.db().handoff(&hid).unwrap());
            let after_remove = session_facts_for(&runtime, &session.id);
            let stop_again = runtime.stop_handoff(&session.id, &hid).await.unwrap();
            let remove_again = runtime.remove_handoff(&session.id, &hid).unwrap();
            bus.flush_observers();
            json!({
                "kind": kind,
                "active": norm(&json!({
                    "reason": field("reason"),
                    "status": field("status"),
                })),
                "stop": norm(&stop),
                "task_error": task_error,
                "after_stop": after_stop,
                "row_stopped": row_stopped,
                "remove": norm(&remove),
                "row_removed": row_removed,
                "after_remove": after_remove,
                "stop_again": norm(&stop_again),
                "remove_again": norm(&remove_again),
                "seen": scripted.seen.lock().unwrap().clone(),
                "events": events.lock().unwrap().clone(),
            })
        }
        other => panic!("unknown scenario kind {other}"),
    };
    runtime.shutdown().await;
    record
}

#[test]
fn handoffs_match_python() {
    if let Some(work) = std::env::var_os(CHILD) {
        let work = PathBuf::from(work);
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut differences = Vec::new();
        for scenario in fixture.as_array().unwrap() {
            let got = runtime.block_on(play(&work, scenario));
            if got != scenario["expected"] {
                differences.push(format!(
                    "{}\n python {}\n   rust {}",
                    scenario["name"], scenario["expected"], got
                ));
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
        return;
    }
    // A process of its own: the home directory comes from the environment, which tests share.
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(work.join("home/cache")).unwrap();
    std::fs::write(
        work.join("home/cache/models.dev.json"),
        json!({"anthropic": {"models": {"m": {
            "name": "Test M", "tool_call": true, "reasoning": true,
            "modalities": {"input": ["text"], "output": ["text"]},
            "limit": {"context": 1000, "output": 100},
            "cost": {"input": 1.0, "output": 2.0, "cache_read": 0.5},
        }}}})
        .to_string(),
    )
    .unwrap();
    let name = format!("{}::handoffs_match_python", module_path!().split_once("::").unwrap().1);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD, &work)
        .env("NEXUS10_HOME", work.join("home"))
        .env("HOME", work.join("user"))
        .env("NEXUS_RETRY_BASE_DELAY", "0")
        .env("NEXUS10_DEV", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}
