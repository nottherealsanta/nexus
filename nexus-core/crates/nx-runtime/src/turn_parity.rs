//! Whole turns store and publish what the Python Runtime does for the same script
//! (`tests/fixtures/turns.py`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use nx_store::{Store, bus::Bus, prepare_database};
use nx_types::{
    Event, EventSink, NewSession, Part, Phase, Provider, ProviderError, ReplyOptions, Request, Stop, Text, ToolCall,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::Runtime;
use crate::prompt::Prompt;

const FIXTURE: &str = include_str!("../tests/fixtures/turns.json");
const CHILD: &str = "NX_TURN_PARITY_CHILD";

#[derive(Default)]
struct Gate {
    entered: Notify,
    release: Notify,
}

struct Scripted(Mutex<VecDeque<Value>>, Arc<Gate>);

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }
    fn stream(&self, _: Request) -> nx_types::EventStream {
        let script = self.0.lock().unwrap().pop_front().expect("an unscripted request");
        if let Some(status) = script["error"].as_u64() {
            let error =
                ProviderError { status: Some(status as u16), phase: Phase::Response, ..ProviderError::new("boom") };
            return Box::pin(futures::stream::iter([Err(error)]));
        }
        let done = |stop| Ok(Event::Done { stop, response_id: None, detail: None });
        let events = match script["call"].as_object() {
            Some(call) => {
                let field = |key: &str| call[key].as_str().unwrap().to_owned();
                let call = ToolCall {
                    id: field("id"),
                    name: field("name"),
                    arguments: field("arguments"),
                    ..ToolCall::default()
                };
                vec![Ok(Event::PartDone(Part::ToolCall(call))), done(Stop::ToolCalls)]
            }
            None => {
                let text = script["text"].as_str().unwrap().to_owned();
                let part = Part::Text(Text { text: text.clone(), ..Text::default() });
                vec![Ok(Event::TextDelta { text }), Ok(Event::PartDone(part)), done(Stop::EndTurn)]
            }
        };
        let gate = self.1.clone();
        if script["hang"] == true {
            // Only the delta, then nothing.
            let first = futures::stream::iter(events.into_iter().take(1));
            let hang = futures::stream::once(async move {
                gate.entered.notify_one();
                std::future::pending().await
            });
            return Box::pin(first.chain(hang));
        }
        if script["gate"] == true {
            let wait = async move {
                gate.entered.notify_one();
                gate.release.notified().await;
                futures::stream::iter(events)
            };
            return Box::pin(futures::stream::once(wait).flatten());
        }
        Box::pin(futures::stream::iter(events))
    }
}

/// The same facts `clean` in the generator keeps.
fn clean(kind: &str, data: &Value) -> Option<Value> {
    if ["session.attention", "attention.", "checks."].iter().any(|p| kind.starts_with(p)) {
        return None;
    }
    Some(match kind {
        "message.added" => json!([kind, data["role"], data["parts"]]),
        "session.status" => json!([kind, data["status"]]),
        "session.error" => json!([kind, data["kind"], data["message"]]),
        "permission.replied" => json!([kind, data["allow"]]),
        "turn.summary" => json!([kind, data["status"]]),
        _ if kind.starts_with("input.") => json!([kind, data["mode"], data["state"]]),
        _ => json!([kind]),
    })
}

async fn until<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(found) = ready() {
                return found;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("timed out")
}

async fn play(work: &std::path::Path, scenario: &Value) -> Value {
    let name = scenario["name"].as_str().unwrap();
    let folder = work.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "alpha\n").unwrap();
    let database = work.join(format!("{name}.db"));
    prepare_database(&database).unwrap();
    let store = Store::open(&database).unwrap();
    let bus = Bus::new(Some(store.clone()), 10_000);
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    bus.observe(Arc::new(move |kind: &str, data: &Value| {
        seen.lock().unwrap().extend(clean(kind, data));
    }));
    let runtime = Runtime::new(store.clone(), bus.clone()).unwrap();
    runtime.set_background_requests(false);
    let gate = Arc::new(Gate::default());
    let requests = scenario["requests"].as_array().unwrap().iter().cloned().collect();
    let provider = Arc::new(Scripted(Mutex::new(requests), gate.clone()));
    runtime.set_providers(Arc::new(move |_| Some((provider.clone() as Arc<dyn Provider>, "scripted".into()))));
    let project = runtime.open_project(&folder.to_string_lossy(), None, false).unwrap();
    let fields = NewSession {
        title: Some("t".into()),
        model: Some("mock/scripted".into()),
        permission: Some("ask".into()),
        ..NewSession::default()
    };
    let session = runtime.create_session(&project, &fields, None, None).unwrap();
    let id = session.id.as_str();
    bus.flush_observers();
    events.lock().unwrap().clear();
    let prompt = |text: &str, mode: Option<&str>| {
        let args = Prompt { text: text.into(), mode: mode.map(str::to_owned), ..Prompt::default() };
        runtime.prompt(id, args).unwrap();
    };
    prompt("go", None);
    if let Some(allow) = scenario["reply"].as_bool() {
        let approval = until(|| runtime.pending_approvals(id).into_iter().next()).await;
        runtime.reply(id, approval["id"].as_str().unwrap(), allow, ReplyOptions::default()).unwrap();
    }
    if scenario["interrupt"] == true {
        gate.entered.notified().await;
        let (first, second) = tokio::join!(runtime.interrupt(id, None), runtime.interrupt(id, None));
        assert!(first.unwrap() | second.unwrap());
    }
    if let Some(mode) = scenario["add"].as_str() {
        gate.entered.notified().await;
        prompt("also", Some(mode));
        gate.release.notify_one();
    }
    tokio::time::timeout(Duration::from_secs(10), runtime.turns_settled()).await.expect("turns did not end");
    runtime.shutdown().await;
    bus.flush_observers();
    let db = store.db();
    let messages: Vec<Value> = db
        .messages(id)
        .unwrap()
        .into_iter()
        .map(|m| json!({"role": m.message.role.as_str(), "parts": m.message.to_json()["parts"]}))
        .collect();
    let turns: Vec<Value> =
        db.turns_for_session(id).unwrap().iter().map(|t| json!([t["status"], t["error"]["kind"]])).collect();
    let events = events.lock().unwrap().clone();
    json!({"messages": messages, "events": events, "turns": turns})
}

#[test]
fn turns_match_python() {
    if let Some(work) = std::env::var_os(CHILD) {
        let work = std::path::PathBuf::from(work);
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut differences = Vec::new();
        for scenario in fixture.as_array().unwrap() {
            let got = runtime.block_on(play(&work, scenario));
            for key in ["turns", "messages", "events"] {
                if got[key] != scenario["expected"][key] {
                    differences.push(format!(
                        "{} {key}\n python {}\n   rust {}",
                        scenario["name"], scenario["expected"][key], got[key]
                    ));
                }
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
        // A turn that dies (here: nothing left to stream, which panics) is still closed in the database.
        let died = runtime.block_on(play(&work, &json!({"name": "died", "requests": []})));
        assert_eq!(died["turns"], json!([["failed", "internal"]]), "{died}");
        return;
    }
    // A process of its own: the home directory comes from the environment, which tests share.
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(work.join("home")).unwrap();
    let name = format!("{}::turns_match_python", module_path!().split_once("::").unwrap().1);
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
