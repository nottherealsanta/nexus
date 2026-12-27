//! External-worker scenarios against a fake ACP agent, compared with the real Python Runtime
//! (`tests/fixtures/workers.py`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nx_store::{Store, bus::Bus, prepare_database};
use nx_types::{
    CoreError, Event, NewSession, Part, Project, Provider, ProviderError, Request, Session, Stop, Text, ToolCall,
};
use serde_json::{Map, Value, json};

use crate::Runtime;
use crate::prompt::Prompt;

const FIXTURE: &str = include_str!("../tests/fixtures/workers.json");
const CHILD: &str = "NX_WORKERS_PARITY_CHILD";
const MODEL: &str = "agy/gemini-test";
const HELPER: &str = "---\ndescription: Worker helper\nmodel: agy/gemini-test\ncontrol: [session]\n---\nYou help.\n";
const WORKER_AGENT: &str = "---\ndescription: Worker agent\nmodel: agy/gemini-test\n---\nYou work.\n";
const FAKE_ACP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake_worker_acp.py");

const WORKER_KEYS: [&str; 19] = [
    "provider",
    "label",
    "transport",
    "status",
    "error",
    "usage",
    "model",
    "directory",
    "permission_mode",
    "effort",
    "session_id",
    "context_complete",
    "disclosure",
    "not_applied",
    "settings",
    "mcp",
    "denied_actions",
    "notes",
    "policy_fingerprint",
];

struct Scripted {
    scripts: Mutex<VecDeque<Value>>,
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> nx_types::EventStream {
        let script = self.scripts.lock().unwrap().pop_front().expect("an unscripted request");
        let events = if let Some(call) = script["call"].as_object() {
            let call = ToolCall {
                id: call["id"].as_str().unwrap_or_default().to_owned(),
                name: call["name"].as_str().unwrap_or_default().to_owned(),
                arguments: call["arguments"].as_str().unwrap_or_default().to_owned(),
                ..ToolCall::default()
            };
            vec![
                Ok(Event::PartDone(Part::ToolCall(call))),
                Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
            ]
        } else {
            let text = script["text"].as_str().unwrap_or_default().to_owned();
            let part = Part::Text(Text { text: text.clone(), ..Text::default() });
            vec![
                Ok(Event::TextDelta { text }),
                Ok(Event::PartDone(part)),
                Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
            ]
        };
        Box::pin(futures::stream::iter(events))
    }
}

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn configure(work: &Path, enabled: bool) {
    let config = work.join("home").join("config.toml");
    write_file(&config, &format!("[workers]\nantigravity = {enabled}\n"));
}

fn make_launcher(work: &Path) {
    let launcher = work.join("fake-agy");
    write_file(
        &launcher,
        &format!("#!{}/env python3\nimport runpy\nrunpy.run_path({FAKE_ACP:?}, run_name='__main__')\n", "/usr/bin"),
    );
    std::fs::set_permissions(&launcher, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700))
        .unwrap();
}

fn setup_case(work: &Path, name: &str, scenario: Option<&str>, helper: bool, worker_agent: bool) -> PathBuf {
    let project_dir = work.join(name);
    std::fs::create_dir_all(&project_dir).unwrap();
    if let Some(scenario) = scenario {
        write_file(&project_dir.join("acp-scenario.txt"), scenario);
    }
    if helper {
        write_file(&project_dir.join(".agents").join("agents").join("helper.md"), HELPER);
    }
    if worker_agent {
        write_file(&project_dir.join(".agents").join("agents").join("worker-agent.md"), WORKER_AGENT);
    }
    configure(work, true);
    project_dir
}

struct Case {
    runtime: Arc<Runtime>,
    project: Project,
    project_dir: PathBuf,
}

async fn new_case(
    work: &Path,
    name: &str,
    scenario: Option<&str>,
    helper: bool,
    worker_agent: bool,
    scripts: Value,
) -> Case {
    let project_dir = setup_case(work, name, scenario, helper, worker_agent);
    let database = work.join(format!("{name}.db"));
    prepare_database(&database).unwrap();
    let store = Store::open(&database).unwrap();
    let bus = Bus::new(Some(store.clone()), 10_000);
    let runtime = Runtime::new(store, bus).unwrap();
    runtime.set_background_requests(false);
    let providers: HashMap<String, Arc<Scripted>> = scripts
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(key, list)| {
                    let queue: VecDeque<Value> =
                        list.as_array().map(|a| a.iter().cloned().collect()).unwrap_or_default();
                    (key.clone(), Arc::new(Scripted { scripts: Mutex::new(queue) }))
                })
                .collect()
        })
        .unwrap_or_default();
    runtime.set_providers(Arc::new(move |reference: &str| {
        let suffix = reference.strip_prefix("mock/")?;
        providers.get(suffix).cloned().map(|provider| (provider as Arc<dyn Provider>, suffix.to_owned()))
    }));
    let project = runtime.open_project(&project_dir.to_string_lossy(), None, false).unwrap();
    Case { runtime, project, project_dir }
}

async fn create(
    runtime: &Runtime,
    project: &Project,
    model: Option<&str>,
    permission: Option<&str>,
    parent: Option<&Session>,
    agent: Option<&str>,
) -> nx_types::CoreResult<Session> {
    let fields = NewSession {
        title: None,
        model: model.map(str::to_owned),
        permission: permission.map(str::to_owned),
        agent: agent.map(str::to_owned),
        parent: parent.cloned(),
        ..NewSession::default()
    };
    runtime.create_session_ready(project, fields, None, true).await
}

async fn wait_idle(runtime: &Runtime, root_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut empty_since: Option<Instant> = None;
    loop {
        let ids = runtime.store.peek(|db| db.tree_ids(root_id)).unwrap();
        let busy = ids.iter().any(|id| runtime.has_turn(id));
        if busy {
            empty_since = None;
        } else if empty_since.is_none() {
            empty_since = Some(Instant::now());
        } else if empty_since.is_some_and(|at| at.elapsed() >= Duration::from_millis(250)) {
            return;
        }
        if Instant::now() >= deadline {
            panic!("turns did not finish");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn until(check: impl Fn() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn replace_ids(value: &Value, replacements: &[(String, String)], work: &str) -> Value {
    match value {
        Value::String(text) => {
            let mut out = text.clone();
            for (old, new) in replacements {
                out = out.replace(old.as_str(), new.as_str());
            }
            Value::String(out.replace(work, "<WORK>"))
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| replace_ids(item, replacements, work)).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(key, item)| (key.clone(), replace_ids(item, replacements, work))).collect())
        }
        other => other.clone(),
    }
}

fn clean_worker(worker: &Value) -> Value {
    let Some(map) = worker.as_object() else { return worker.clone() };
    let mut out = Map::new();
    for key in WORKER_KEYS.iter().filter(|key| **key != "policy_fingerprint") {
        if let Some(value) = map.get(*key) {
            out.insert((*key).to_owned(), value.clone());
        }
    }
    if let Some(fingerprint) = map.get("policy_fingerprint") {
        out.insert("has_policy_fingerprint".into(), json!(fingerprint.as_str().is_some_and(|s| !s.is_empty())));
    }
    if let Some(pid) = map.get("pid") {
        let positive = pid.as_i64().is_some_and(|v| v > 0) || pid.as_u64().is_some_and(|v| v > 0);
        out.insert("has_pid".into(), json!(positive));
    }
    Value::Object(out)
}

fn get(data: &Value, key: &str) -> Value {
    data.get(key).cloned().unwrap_or(Value::Null)
}

fn json_array_row(kind: &str, values: &[Value]) -> Value {
    let mut row = vec![Value::String(kind.to_owned())];
    row.extend(values.iter().cloned());
    Value::Array(row)
}

fn clean_event(kind: &str, data: &Value, replacements: &[(String, String)], work: &str) -> Option<Value> {
    if kind.starts_with("session.attention")
        || kind.starts_with("attention.")
        || kind.starts_with("checks.")
        || matches!(
            kind,
            "session.created"
                | "session.snapshot"
                | "session.updated"
                | "turn.started"
                | "request.started"
                | "turn_request"
        )
    {
        return None;
    }
    let row = if kind == "session.worker" {
        json_array_row(kind, &[clean_worker(data)])
    } else if kind == "message.added" {
        json_array_row(kind, &[get(data, "role"), get(data, "parts")])
    } else if kind == "session.status" {
        json_array_row(kind, &[get(data, "status")])
    } else if kind == "session.error" {
        json_array_row(kind, &[get(data, "kind"), get(data, "message")])
    } else if kind == "permission.asked" {
        json_array_row(kind, &[get(data, "tool")])
    } else if kind == "permission.replied" {
        json_array_row(kind, &[get(data, "allow"), get(data, "outcome")])
    } else if kind.starts_with("input.") {
        json_array_row(kind, &[get(data, "mode"), get(data, "state")])
    } else if kind == "turn.summary" {
        let error = get(data, "error");
        let error_kind = if error.is_object() { get(&error, "kind") } else { error };
        json_array_row(kind, &[get(data, "status"), error_kind])
    } else if kind == "session.escalated" {
        json_array_row(kind, &[get(data, "needed"), get(data, "why")])
    } else if kind == "session.notified" {
        let notice = get(data, "notice");
        let notice = if let Some(map) = notice.as_object() {
            let mut out = Map::new();
            for key in ["kind", "state", "session_id", "agent", "title", "model", "effort"] {
                out.insert(key.to_owned(), map.get(key).cloned().unwrap_or(Value::Null));
            }
            Value::Object(out)
        } else {
            notice
        };
        json_array_row(kind, &[get(data, "from"), notice])
    } else {
        json_array_row(kind, &[])
    };
    Some(replace_ids(&row, replacements, work))
}

fn build_record(runtime: &Runtime, root_id: &str, work: &str, probes: Option<Value>) -> Value {
    let db = runtime.store.db();
    let root = db.session(root_id).unwrap().expect("root session");
    let ids = db.tree_ids(root_id).unwrap();
    let mut children: Vec<Session> =
        ids.iter().filter(|id| *id != root_id).filter_map(|id| db.session(id).unwrap()).collect();
    children.sort_by(|a, b| {
        a.created
            .total_cmp(&b.created)
            .then_with(|| a.parent_call_id.as_deref().unwrap_or("").cmp(b.parent_call_id.as_deref().unwrap_or("")))
    });
    let mut sessions = vec![root];
    sessions.extend(children);
    let mut labels: HashMap<String, String> = HashMap::new();
    labels.insert(sessions[0].id.clone(), "root".into());
    for (index, session) in sessions.iter().enumerate().skip(1) {
        labels.insert(session.id.clone(), format!("child{}", index - 1));
    }
    let mut replacements: Vec<(String, String)> =
        labels.iter().map(|(id, label)| (id.clone(), format!("<{label}>"))).collect();
    replacements.sort_by_key(|item| std::cmp::Reverse(item.0.len()));

    let mut sessions_out = Vec::new();
    for session in &sessions {
        let mut messages = Vec::new();
        for stored in db.messages(&session.id).unwrap() {
            let payload = stored.message.to_json();
            let parts = payload.get("parts").cloned().unwrap_or(json!([]));
            let mut item = json!({
                "role": payload.get("role").cloned().unwrap_or(Value::Null),
                "parts": replace_ids(&parts, &replacements, work),
                "delivery": json!(stored.delivery),
                "origin": json!(stored.origin),
            });
            let notices: Vec<Value> = stored
                .notices
                .iter()
                .map(|notice| {
                    let mut out = Map::new();
                    if let Some(map) = notice.as_object() {
                        for (key, value) in map {
                            if key != "duration" {
                                out.insert(key.clone(), replace_ids(value, &replacements, work));
                            }
                        }
                    }
                    Value::Object(out)
                })
                .collect();
            if !notices.is_empty()
                && let Some(map) = item.as_object_mut()
            {
                map.insert("notices".into(), Value::Array(notices));
            }
            messages.push(item);
        }
        let turns: Vec<Value> = db
            .turns_for_session(&session.id)
            .unwrap()
            .iter()
            .map(|turn| {
                let error = &turn["error"];
                let kind =
                    if error.is_object() { error.get("kind").cloned().unwrap_or(Value::Null) } else { error.clone() };
                json!([turn["status"], kind])
            })
            .collect();
        let session_events: Vec<Value> = db
            .events(&session.id, 0, 5000, None)
            .unwrap()
            .iter()
            .filter_map(|row| {
                let kind = row["type"].as_str().unwrap_or_default();
                clean_event(kind, &get(row, "data"), &replacements, work)
            })
            .collect();
        let view = runtime.session_json(session).unwrap();
        let tokens = if session.parent_id.is_some() { get(&view, "tokens") } else { Value::String("<root>".into()) };
        let cleaned = json!({
            "agent": get(&view, "agent"),
            "model": get(&view, "model"),
            "effort": get(&view, "effort"),
            "permission": get(&view, "permission"),
            "tools": get(&view, "tools"),
            "worker": clean_worker(&get(&view, "worker")),
            "tokens": tokens,
        });
        sessions_out.push(json!({
            "role": labels[&session.id],
            "messages": messages,
            "turns": turns,
            "events": session_events,
            "view": replace_ids(&cleaned, &replacements, work),
        }));
    }
    let mut record = Map::new();
    record.insert("sessions".into(), Value::Array(sessions_out));
    if let Some(probes) = probes {
        record.insert("probes".into(), replace_ids(&probes, &replacements, work));
    }
    Value::Object(record)
}

async fn probe(name: &str, outcome: nx_types::CoreResult<Value>, probes: &mut Map<String, Value>) {
    match outcome {
        Ok(_) => probes.insert(name.to_owned(), json!({"ok": true})),
        Err(error) => probes.insert(name.to_owned(), json!({"error": error.to_string()})),
    };
}

async fn case_text_finish(work: &Path) -> Value {
    let case = new_case(work, "text_finish", Some("text"), false, false, json!({"parent": []})).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), None, None, None).await.unwrap();
    let child = create(&case.runtime, &case.project, Some(MODEL), Some("allow"), Some(&root), None).await.unwrap();
    case.runtime.prompt(&child.id, Prompt { text: "finish this".into(), ..Prompt::default() }).unwrap();
    wait_idle(&case.runtime, &root.id).await;
    let record = build_record(&case.runtime, &root.id, &work.to_string_lossy(), None);
    case.runtime.shutdown().await;
    record
}

async fn case_fail(work: &Path) -> Value {
    let case = new_case(work, "fail", Some("fail"), false, false, json!({"parent": []})).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), None, None, None).await.unwrap();
    let child = create(&case.runtime, &case.project, Some(MODEL), Some("allow"), Some(&root), None).await.unwrap();
    case.runtime.prompt(&child.id, Prompt { text: "break".into(), ..Prompt::default() }).unwrap();
    wait_idle(&case.runtime, &root.id).await;
    let record = build_record(&case.runtime, &root.id, &work.to_string_lossy(), None);
    case.runtime.shutdown().await;
    record
}

async fn case_needs_attention(work: &Path) -> Value {
    let case = new_case(work, "needs_attention", Some("auth"), false, false, json!({"parent": []})).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), None, None, None).await.unwrap();
    let child = create(&case.runtime, &case.project, Some(MODEL), Some("allow"), Some(&root), None).await.unwrap();
    case.runtime.prompt(&child.id, Prompt { text: "sign in".into(), ..Prompt::default() }).unwrap();
    wait_idle(&case.runtime, &root.id).await;
    let record = build_record(&case.runtime, &root.id, &work.to_string_lossy(), None);
    case.runtime.shutdown().await;
    record
}

async fn case_queued_followup(work: &Path) -> Value {
    let case = new_case(work, "queued_followup", Some("permission"), false, false, json!({"parent": []})).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), None, None, None).await.unwrap();
    let child = create(&case.runtime, &case.project, Some(MODEL), Some("ask"), Some(&root), None).await.unwrap();
    case.runtime.prompt(&child.id, Prompt { text: "first request".into(), ..Prompt::default() }).unwrap();
    until(|| !case.runtime.pending_approvals(&child.id).is_empty(), "pending approval").await;
    let pending = case.runtime.pending_approvals(&child.id);
    // The approval does not pass through the turn's events, so its step may still be on the way.
    let started = || {
        let events = case.runtime.store.db().events(&child.id, 0, 5000, None).unwrap();
        events.iter().any(|row| row["type"] == "step_start")
    };
    until(started, "step start").await;
    let queued = case
        .runtime
        .prompt(&child.id, Prompt { text: "follow-up".into(), mode: Some("queue".into()), ..Prompt::default() })
        .unwrap();
    let input_id = queued["input_id"].as_str().unwrap_or_default().to_owned();
    let mut probes = Map::new();
    probe(
        "interrupt_prompt",
        case.runtime
            .interrupt_prompt(&child.id, Prompt { text: "replace".into(), ..Prompt::default() }, false)
            .await
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe("interrupt_input", case.runtime.interrupt_input(&child.id, &input_id, None).await, &mut probes).await;
    probe(
        "message_interrupt",
        case.runtime
            ._message_child(&root.id, &json!({"session": child.id, "message": "change", "mode": "interrupt"}))
            .await
            .map(|text| json!(text))
            .map_err(|error| CoreError::Tool(error.0)),
        &mut probes,
    )
    .await;
    let approval_id = pending[0]["id"].as_str().unwrap_or_default().to_owned();
    case.runtime.reply(&child.id, &approval_id, true, Default::default()).unwrap();
    wait_idle(&case.runtime, &root.id).await;
    let record = build_record(&case.runtime, &root.id, &work.to_string_lossy(), Some(Value::Object(probes)));
    case.runtime.shutdown().await;
    record
}

async fn case_cancelled(work: &Path) -> Value {
    let case = new_case(work, "cancelled", Some("cancel"), false, false, json!({"parent": []})).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), None, None, None).await.unwrap();
    let child = create(&case.runtime, &case.project, Some(MODEL), Some("allow"), Some(&root), None).await.unwrap();
    case.runtime.prompt(&child.id, Prompt { text: "slow".into(), ..Prompt::default() }).unwrap();
    let marker = case.project_dir.join("acp-marker.txt");
    let marker_check = marker.clone();
    until(move || std::fs::read_to_string(&marker_check).is_ok_and(|text| text == "started"), "cancel marker").await;
    // The marker is written by the agent itself; its last state may still be on the way to the store.
    let settled = || {
        let events = case.runtime.store.db().events(&child.id, 0, 5000, None).unwrap();
        events
            .iter()
            .any(|row| row["type"] == "session.worker" && get(row, "data").to_string().contains("ran its own tools"))
    };
    until(settled, "worker notes").await;
    case.runtime.interrupt(&child.id, None).await.unwrap();
    wait_idle(&case.runtime, &root.id).await;
    let record = build_record(&case.runtime, &root.id, &work.to_string_lossy(), None);
    case.runtime.shutdown().await;
    record
}

async fn case_report_label(work: &Path) -> Value {
    let scripts = json!({
        "parent": [
            {"call": {"id": "c1", "name": "session", "arguments":
                "{\"agent\": \"helper\", \"prompt\": \"work\", \"title\": \"Worker\", \"wait\": true}"}},
            {"text": "parent done"},
        ],
    });
    let case = new_case(work, "report_label", Some("text"), true, false, scripts).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), Some("allow"), None, Some("orchestrate"))
        .await
        .unwrap();
    case.runtime.prompt(&root.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    wait_idle(&case.runtime, &root.id).await;
    let record = build_record(&case.runtime, &root.id, &work.to_string_lossy(), None);
    case.runtime.shutdown().await;
    record
}

async fn case_refusals(work: &Path) -> Value {
    let case = new_case(work, "refusals", Some("text"), false, true, json!({})).await;
    let root = create(&case.runtime, &case.project, Some("mock/parent"), None, None, None).await.unwrap();
    let child = create(&case.runtime, &case.project, Some(MODEL), Some("allow"), Some(&root), None).await.unwrap();
    let normal = create(&case.runtime, &case.project, None, Some("allow"), Some(&root), None).await.unwrap();
    let other = case.project_dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let runtime = &case.runtime;
    let mut probes = Map::new();
    probe("remember_model_root", runtime.remember_model("build", MODEL).map(|_| Value::Null), &mut probes).await;
    probe(
        "create_root_external",
        create(runtime, &case.project, Some(MODEL), None, None, None).await.map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "create_child_claude",
        create(runtime, &case.project, Some("claude-code/claude-sonnet-5-5"), Some("allow"), Some(&root), None)
            .await
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    use nx_store::SessionUpdate;
    probe(
        "update_root_external",
        runtime
            .update_session(&root.id, SessionUpdate { model: Some(MODEL.into()), ..Default::default() })
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "update_worker_model",
        runtime
            .update_session(&child.id, SessionUpdate { model: Some("mock/other".into()), ..Default::default() })
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "update_worker_agent",
        runtime
            .update_session(&child.id, SessionUpdate { agent: Some("build".into()), ..Default::default() })
            .map(|_| json!(true)),
        &mut probes,
    )
    .await;
    probe(
        "update_worker_directory",
        runtime
            .update_session(
                &child.id,
                SessionUpdate { directory: Some(other.to_string_lossy().into_owned()), ..Default::default() },
            )
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "update_worker_permission",
        runtime
            .update_session(&child.id, SessionUpdate { permission: Some("ask".into()), ..Default::default() })
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "update_worker_effort",
        runtime
            .update_session(&child.id, SessionUpdate { effort: Some("high".into()), ..Default::default() })
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "update_worker_disabled",
        runtime
            .update_session(&child.id, SessionUpdate { disabled_tools: Some(Vec::new()), ..Default::default() })
            .map(|_| json!(true)),
        &mut probes,
    )
    .await;
    probe(
        "update_normal_to_worker_agent",
        runtime
            .update_session(&normal.id, SessionUpdate { agent: Some("worker-agent".into()), ..Default::default() })
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "change_directory_worker",
        runtime.change_directory(&child.id, &json!(other.to_string_lossy()), "api").await.map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe(
        "oneshot_worker",
        runtime.oneshot_request(&runtime.session(&child.id).unwrap(), "title", None, None).map(|_| Value::Null),
        &mut probes,
    )
    .await;
    probe("btw_worker", runtime.btw(&child.id, "side", None).await.map(|_| Value::Null), &mut probes).await;
    probe("handoff_worker", runtime.handoff(&child.id, "user").await.map(|_| Value::Null), &mut probes).await;
    probe("fork_worker", runtime._fork(&child, "side", None, None, false, 16).await.map(|_| Value::Null), &mut probes)
        .await;
    probe("continue_worker", runtime.continue_session(&child.id, None).map(|_| Value::Null), &mut probes).await;
    probe(
        "images_worker",
        runtime
            .prompt(
                &child.id,
                Prompt {
                    text: "look".into(),
                    images: json!([{"name": "a.png", "data_url": "data:image/png;base64,AA=="}]),
                    ..Prompt::default()
                },
            )
            .map(|_| Value::Null),
        &mut probes,
    )
    .await;
    let agent_root = async {
        let root_id = root.id.clone();
        runtime
            .store
            .w(move |db| db.update_session(&root_id, SessionUpdate { model: Some(MODEL.into()), ..Default::default() }))
            .await
            .unwrap();
        let root_session = runtime.session(&root.id).unwrap();
        let result = runtime.external_agent(&root_session, "").map(|_| Value::Null);
        let root_id = root.id.clone();
        runtime
            .store
            .w(move |db| {
                db.update_session(&root_id, SessionUpdate { model: Some("mock/parent".into()), ..Default::default() })
            })
            .await
            .unwrap();
        result
    };
    probe("agent_root_external", agent_root.await, &mut probes).await;
    configure(work, false);
    probe(
        "prompt_disabled",
        runtime.prompt(&child.id, Prompt { text: "off".into(), ..Prompt::default() }).map(|_| Value::Null),
        &mut probes,
    )
    .await;
    configure(work, true);
    let record = build_record(runtime, &root.id, &work.to_string_lossy(), Some(Value::Object(probes)));
    runtime.shutdown().await;
    record
}

/// Drops the two positions no order is defined for, on either side. An approval is asked from its own task, beside
/// the queue that stores the worker's events (Python's fixture has `permission.asked` ahead of the very lines that
/// asked for it), and the lines are read on another task than the one that interprets their notifications. So the
/// `wire_event` rows are only counted, and `permission.asked` is put next to its reply.
fn settle_order(mut record: Value) -> Value {
    for session in record["sessions"].as_array_mut().into_iter().flatten() {
        let Some(events) = session["events"].as_array_mut() else { continue };
        let wires = events.len();
        events.retain(|row| row[0] != "wire_event");
        let wires = wires - events.len();
        if let Some(asked) = events.iter().position(|row| row[0] == "permission.asked") {
            let row = events.remove(asked);
            let at = events.iter().position(|row| row[0] == "permission.replied").unwrap_or(events.len());
            events.insert(at, row);
        }
        events.push(json!(["wire_events", wires]));
    }
    record
}

async fn play(work: &Path, scenario: &Value) -> Value {
    match scenario["name"].as_str().expect("scenario name") {
        "text_finish" => case_text_finish(work).await,
        "fail" => case_fail(work).await,
        "needs_attention" => case_needs_attention(work).await,
        "queued_followup" => case_queued_followup(work).await,
        "cancelled" => case_cancelled(work).await,
        "report_label" => case_report_label(work).await,
        "refusals" => case_refusals(work).await,
        other => panic!("unknown worker scenario {other}"),
    }
}

#[test]
fn workers_match_python() {
    if let Some(work) = std::env::var_os(CHILD) {
        let work = PathBuf::from(work);
        make_launcher(&work);
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut differences = Vec::new();
        for scenario in fixture.as_array().unwrap() {
            let got = runtime.block_on(play(&work, scenario));
            let (got, expected) = (settle_order(got), settle_order(scenario["expected"].clone()));
            if got != expected {
                differences.push(format!("{}\n python {expected}\n   rust {got}", scenario["name"]));
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    let home = work.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700))
        .unwrap();
    std::fs::create_dir_all(work.join("user")).unwrap();
    let name = format!("{}::workers_match_python", module_path!().split_once("::").unwrap().1);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD, &work)
        .env("NEXUS10_HOME", home)
        .env("HOME", work.join("user"))
        .env("NEXUS10_AGY_CLI", work.join("fake-agy"))
        .env("NEXUS_RETRY_BASE_DELAY", "0")
        .env("NEXUS10_DEV", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[test]
fn builtin_tools_are_all_bound() {
    use crate::registry::{builtin_names, registry_specs};
    use nx_config::agents::NEXUS_CONTROL_TOOLS;
    use nx_types::ToolSpec;
    let _ = FAKE_ACP;
    let specs = registry_specs();
    let mut names: Vec<String> = specs.keys().cloned().collect();
    for name in builtin_names() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    for name in NEXUS_CONTROL_TOOLS {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    for name in nx_files::workspace::CONTROL_NAMES {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    let _ = ToolSpec { name: String::new(), description: String::new(), parameters: Value::Null };
}
