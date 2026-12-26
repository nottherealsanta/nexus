//! Child, MCP and skill scenarios against a scripted provider, compared with the real Python Runtime
//! (`tests/fixtures/features.py`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use futures::StreamExt;
use nx_store::{Store, bus::Bus, prepare_database};
use nx_types::{Event, NewSession, Part, Provider, ProviderError, Request, Stop, Text, ToolCall};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::Runtime;
use crate::prompt::Prompt;

const FIXTURE: &str = include_str!("../tests/fixtures/features.json");
const CHILD: &str = "NX_FEATURES_PARITY_CHILD";
const HELPER: &str = "---\ndescription: Helps\nmodel: mock/child\ncontrol: [session]\n---\nYou help.\n";
const MCP_SERVER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp_server.py");

#[derive(Clone)]
struct Gate {
    entered: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

impl Gate {
    fn new() -> Self {
        Self { entered: Arc::new(Semaphore::new(0)), release: Arc::new(Semaphore::new(0)) }
    }
}

#[derive(Clone)]
struct Shared {
    runtime: Weak<Runtime>,
    root: Arc<Mutex<Option<String>>>,
}

struct Scripted {
    scripts: Mutex<VecDeque<Value>>,
    gate: Gate,
    shared: Shared,
}

impl Scripted {
    fn resolve(&self, text: &str) -> String {
        let root_id = self.shared.root.lock().unwrap().clone().expect("root session id is not set yet");
        let mut out = text.to_owned();
        if out.contains("{{child}}") {
            let runtime = self.shared.runtime.upgrade().expect("runtime is gone");
            let child = runtime
                .store
                .peek(|db| db.children(&root_id, "include"))
                .unwrap()
                .into_iter()
                .next()
                .expect("the parent has no child session yet");
            out = out.replace("{{child}}", &child.id);
        }
        out.replace("{{root}}", &root_id)
    }

    fn script(&self) -> Value {
        self.scripts.lock().unwrap().pop_front().expect("an unscripted request")
    }
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> nx_types::EventStream {
        let script = self.script();
        let events = if let Some(call) = script["call"].as_object() {
            let field = |key: &str| call[key].as_str().expect("scripted call field");
            let call = ToolCall {
                id: field("id").to_owned(),
                name: field("name").to_owned(),
                arguments: self.resolve(field("arguments")),
                ..ToolCall::default()
            };
            vec![
                Ok(Event::PartDone(Part::ToolCall(call))),
                Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
            ]
        } else {
            let text = self.resolve(script["text"].as_str().unwrap_or_default());
            let part = Part::Text(Text { text: text.clone(), ..Text::default() });
            vec![
                Ok(Event::TextDelta { text }),
                Ok(Event::PartDone(part)),
                Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
            ]
        };
        if script["gate"].as_bool() == Some(true) {
            let gate = self.gate.clone();
            let wait = async move {
                gate.entered.add_permits(1);
                let _permit = gate.release.acquire().await.expect("release semaphore");
                futures::stream::iter(events)
            };
            return Box::pin(futures::stream::once(wait).flatten());
        }
        Box::pin(futures::stream::iter(events))
    }
}

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn setup_scenario(work: &Path, project_dir: &Path, scenario: &Value) {
    let config = work.join("home").join("config.toml");
    if config.exists() {
        std::fs::remove_file(&config).unwrap();
    }
    let skills_root = work.join("user").join(".agents").join("skills");
    if skills_root.exists() {
        std::fs::remove_dir_all(&skills_root).unwrap();
    }
    std::fs::create_dir_all(project_dir).unwrap();
    write_file(&project_dir.join("README.md"), "hello\n");
    if scenario["helper"].as_bool() == Some(true) {
        write_file(&project_dir.join(".agents").join("agents").join("helper.md"), HELPER);
    }
    if scenario["mcp"].as_bool() == Some(true) {
        let command = serde_json::to_string("python3").unwrap();
        let script = serde_json::to_string(MCP_SERVER).unwrap();
        write_file(&config, &format!("[mcp.servers.fx]\ncommand = {command}\nargs = [{script}]\n"));
    }
    if let Some(skills) = scenario["skills"].as_array() {
        for skill in skills {
            let folder = skills_root.join(skill["name"].as_str().unwrap());
            let body = format!(
                "---\nname: {}\ndescription: {}\n---\n\n{}",
                skill["name"].as_str().unwrap(),
                skill["description"].as_str().unwrap(),
                skill["body"].as_str().unwrap()
            );
            write_file(&folder.join("SKILL.md"), &body);
            if let Some(files) = skill["files"].as_object() {
                for (relative, content) in files {
                    write_file(&folder.join(relative), content.as_str().unwrap());
                }
            }
        }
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
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| replace_ids(item, replacements, work)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter().map(|(key, item)| (key.clone(), replace_ids(item, replacements, work))).collect(),
        ),
        other => other.clone(),
    }
}

fn get(data: &Value, key: &str) -> Value {
    data.get(key).cloned().unwrap_or(Value::Null)
}

fn clean_event(kind: &str, data: &Value, replacements: &[(String, String)], work: &str) -> Option<Value> {
    if kind.starts_with("session.attention") || kind.starts_with("attention.") || kind.starts_with("checks.") {
        return None;
    }
    let row = if kind == "message.added" {
        json!([kind, get(data, "role"), get(data, "parts")])
    } else if kind == "session.status" {
        json!([kind, get(data, "status")])
    } else if kind == "session.error" {
        json!([kind, get(data, "kind"), get(data, "message")])
    } else if kind == "permission.replied" {
        json!([kind, get(data, "allow")])
    } else if kind.starts_with("input.") {
        json!([kind, get(data, "mode"), get(data, "state")])
    } else if kind == "turn.summary" {
        json!([kind, get(data, "status")])
    } else if kind == "artifact.added" {
        json!([
            kind,
            get(data, "mime"),
            get(data, "name"),
            get(data, "bytes"),
            get(data, "source")
        ])
    } else {
        json!([kind])
    };
    Some(replace_ids(&row, replacements, work))
}

fn build_record(runtime: &Runtime, root_id: &str, work: &str) -> Value {
    let db = runtime.store.db();
    let root = db.session(root_id).unwrap().expect("root session");
    let ids = db.tree_ids(root_id).unwrap();
    let mut children: Vec<nx_types::Session> = ids
        .iter()
        .filter(|id| *id != root_id)
        .filter_map(|id| db.session(id).unwrap())
        .collect();
    children.sort_by(|a, b| {
        a.created
            .total_cmp(&b.created)
            .then_with(|| a.parent_call_id.as_deref().unwrap_or("").cmp(b.parent_call_id.as_deref().unwrap_or("")))
    });
    let mut sessions: Vec<nx_types::Session> = vec![root];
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
                    let mut out = serde_json::Map::new();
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
                let kind = if error.is_object() {
                    error.get("kind").cloned().unwrap_or(Value::Null)
                } else {
                    error.clone()
                };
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
        sessions_out.push(json!({
            "role": labels[&session.id],
            "messages": messages,
            "turns": turns,
            "events": session_events,
        }));
    }
    json!({"sessions": sessions_out})
}

async fn wait_all(runtime: &Runtime, root_id: &str, settle_ms: u64, timeout_s: u64) {
    let deadline = Instant::now() + Duration::from_secs(timeout_s);
    let mut empty_since: Option<Instant> = None;
    loop {
        let ids = runtime.store.peek(|db| db.tree_ids(root_id)).unwrap();
        let busy = ids.iter().any(|id| runtime.has_turn(id));
        if busy {
            empty_since = None;
        } else if empty_since.is_none() {
            empty_since = Some(Instant::now());
        } else if empty_since.is_some_and(|at| at.elapsed() >= Duration::from_millis(settle_ms)) {
            return;
        }
        if Instant::now() >= deadline {
            panic!("turns did not settle");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_parent_idle(runtime: &Runtime, root_id: &str, timeout_s: u64) {
    let deadline = Instant::now() + Duration::from_secs(timeout_s);
    while runtime.has_turn(root_id) {
        if Instant::now() >= deadline {
            panic!("the parent turn did not end");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn play(work: &Path, scenario: &Value) -> Value {
    let name = scenario["name"].as_str().expect("scenario name");
    let project_dir = work.join(name);
    setup_scenario(work, &project_dir, scenario);
    let database = work.join(format!("{name}.db"));
    prepare_database(&database).unwrap();
    let store = Store::open(&database).unwrap();
    let bus = Bus::new(Some(store.clone()), 10_000);
    let runtime = Runtime::new(store.clone(), bus).unwrap();
    runtime.set_background_requests(false);
    let shared = Shared { runtime: Arc::downgrade(&runtime), root: Arc::new(Mutex::new(None)) };
    let providers: HashMap<String, Arc<Scripted>> = scenario["scripts"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, list)| {
            let queue: VecDeque<Value> = list.as_array().unwrap().iter().cloned().collect();
            (
                key.clone(),
                Arc::new(Scripted {
                    scripts: Mutex::new(queue),
                    gate: Gate::new(),
                    shared: shared.clone(),
                }),
            )
        })
        .collect();
    let lookup = providers.clone();
    runtime.set_providers(Arc::new(move |reference: &str| {
        let suffix = reference.rsplit('/').next()?;
        lookup.get(suffix).cloned().map(|provider| (provider as Arc<dyn Provider>, suffix.to_owned()))
    }));
    let project = runtime.open_project(&project_dir.to_string_lossy(), None, false).unwrap();
    let fields = NewSession {
        title: Some("t".into()),
        model: Some("mock/parent".into()),
        permission: Some("allow".into()),
        agent: scenario["agent"].as_str().map(str::to_owned),
        ..NewSession::default()
    };
    let session = runtime.create_session_ready(&project, fields, None, true).await.unwrap();
    let root_id = session.id.clone();
    *shared.root.lock().unwrap() = Some(root_id.clone());
    runtime.prompt(&root_id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
    for action in scenario["actions"].as_array().unwrap() {
        if action["settle"].as_bool() == Some(true) {
            wait_all(&runtime, &root_id, 250, 20).await;
        } else if action["wait_child_gate"].as_bool() == Some(true) {
            let permit = providers["child"].gate.entered.acquire().await.expect("semaphore");
            drop(permit);
        } else if action["wait_parent_idle"].as_bool() == Some(true) {
            wait_parent_idle(&runtime, &root_id, 20).await;
        } else if action["release_child"].as_bool() == Some(true) {
            providers["child"].gate.release.add_permits(1);
        } else if let Some(text) = action["prompt_parent"].as_str() {
            runtime.prompt(&root_id, Prompt { text: text.to_owned(), ..Prompt::default() }).unwrap();
        } else if action["interrupt_child"].as_bool() == Some(true) {
            let child_id = runtime
                .store
                .peek(|db| db.children(&root_id, "include"))
                .unwrap()
                .into_iter()
                .next()
                .expect("child session")
                .id;
            runtime.interrupt(&child_id, None).await.unwrap();
        }
    }
    wait_all(&runtime, &root_id, 250, 20).await;
    let record = build_record(&runtime, &root_id, &work.to_string_lossy());
    runtime.shutdown().await;
    record
}

#[test]
fn features_match_python() {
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
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    let home = work.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700))
        .unwrap();
    std::fs::create_dir_all(work.join("user")).unwrap();
    let name = format!("{}::features_match_python", module_path!().split_once("::").unwrap().1);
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
