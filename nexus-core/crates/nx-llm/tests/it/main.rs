//! Parity with the Python adapters (`fixtures/generate.py`), the shared `auth.lock`, and behaviour ported
//! from Core's tests.

mod auth;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, Once};

use async_trait::async_trait;
use futures::StreamExt;
use nx_llm::anthropic::{AnthropicProvider, MessagesOptions};
use nx_llm::auth::store::CredentialStore;
use nx_llm::auth::{AuthError, HeaderSource};
use nx_llm::cache_warmer::{CacheWarmer, Refresh, WarmerTimes};
use nx_llm::chat::ChatProvider;
use nx_llm::http::Headers;
use nx_llm::providers::{self, COPILOT_RESPONSES, Dialect};
use nx_llm::responses::ResponsesProvider;
use nx_llm::retry::{Retry, is_network};
use nx_types::*;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// No test may read the real Nexus home (the model catalog is cached there).
fn scratch_home() {
    static HOME: Once = Once::new();
    HOME.call_once(|| {
        let dir = std::env::temp_dir().join(format!("nx-llm-it-{}", std::process::id()));
        // SAFETY: every test that reads the environment calls this first, so no reader is running yet.
        unsafe {
            std::env::set_var("NEXUS10_HOME", dir);
            std::env::set_var("NEXUS10_DEV", "1");
            std::env::remove_var("NEXUS_DEV_PROVIDER_BASE");
            std::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
            std::env::remove_var("OPENAI_API_KEY");
            std::env::remove_var("OPENDESIGN_API_KEY");
        }
    });
}

struct Auth;

#[async_trait]
impl HeaderSource for Auth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        Ok(vec![("authorization".into(), "Bearer secret-token".into()), ("x-extra".into(), "1".into())])
    }
}

struct Sent {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Answer one request with `status`, `headers` and `body`, a few bytes at a time.
async fn serve(status: u64, headers: Map<String, Value>, body: String) -> (String, Arc<Mutex<Option<Sent>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let sent = Arc::new(Mutex::new(None));
    let record = sent.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.set_nodelay(true).unwrap();
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        let head_end = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            data.extend_from_slice(&chunk[..n]);
            if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
        };
        let head = String::from_utf8(data[..head_end].to_vec()).unwrap();
        let request: Vec<(String, String)> = head
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once(": "))
            .map(|(k, v)| (k.to_lowercase(), v.to_string()))
            .collect();
        let length: usize = request.iter().find(|(k, _)| k == "content-length").map_or(0, |(_, v)| v.parse().unwrap());
        while data.len() < head_end + length {
            let n = socket.read(&mut chunk).await.unwrap();
            data.extend_from_slice(&chunk[..n]);
        }
        *record.lock().unwrap() = Some(Sent { headers: request, body: data[head_end..].to_vec() });
        let mut head = format!("HTTP/1.1 {status} X\r\nconnection: close\r\n");
        for (k, v) in &headers {
            head.push_str(&format!("{k}: {}\r\n", v.as_str().unwrap()));
        }
        head.push_str("\r\n");
        socket.write_all(head.as_bytes()).await.unwrap();
        // Small pieces so lines and UTF-8 characters arrive split; large bodies go in bigger ones.
        for piece in body.as_bytes().chunks(if body.len() < 2000 { 7 } else { 1001 }) {
            if socket.write_all(piece).await.is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let _ = socket.shutdown().await;
    });
    (url, sent)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(String::from)
}

fn raw(value: &Value) -> Option<Value> {
    value.get("raw").filter(|r| !r.is_null()).cloned()
}

fn part(p: &Value) -> Part {
    let s = |key| text(p, key).unwrap_or_default();
    match p["kind"].as_str().unwrap() {
        "text" => Part::Text(Text {
            text: s("text"),
            origin: text(p, "origin"),
            raw: raw(p),
            collapsed: p["collapsed"] == true,
            label: text(p, "label"),
        }),
        "reasoning" => Part::Reasoning(Reasoning { summary: s("summary"), origin: text(p, "origin"), raw: raw(p) }),
        "tool_call" => Part::ToolCall(ToolCall {
            id: s("id"),
            name: s("name"),
            arguments: s("arguments"),
            origin: text(p, "origin"),
            raw: raw(p),
        }),
        "tool_result" => Part::ToolResult(ToolResult {
            call_id: s("call_id"),
            output: s("output"),
            is_error: p["is_error"] == true,
            media: p["media"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| Media {
                    artifact: text(m, "artifact").unwrap(),
                    mime: text(m, "mime").unwrap(),
                    name: text(m, "name").unwrap(),
                    data_url: text(m, "data_url"),
                })
                .collect(),
            ..ToolResult::default()
        }),
        _ => Part::Image(Image { data_url: text(p, "data_url"), name: s("name"), ..Image::default() }),
    }
}

fn request(spec: &Value) -> Request {
    let list = |key: &str| spec[key].as_array().unwrap().clone();
    Request {
        model: text(spec, "model").unwrap(),
        instructions: text(spec, "instructions").unwrap(),
        messages: list("messages")
            .iter()
            .map(|m| {
                let role = match m["role"].as_str().unwrap() {
                    "user" => Role::User,
                    "assistant" => Role::Assistant,
                    _ => Role::Tool,
                };
                Message::new(role, m["parts"].as_array().unwrap().iter().map(part).collect())
            })
            .collect(),
        tools: list("tools")
            .iter()
            .map(|t| ToolSpec {
                name: text(t, "name").unwrap(),
                description: text(t, "description").unwrap(),
                parameters: t["parameters"].clone(),
            })
            .collect(),
        reasoning_effort: text(spec, "reasoning_effort"),
        conversation_id: text(spec, "conversation_id"),
        thread_id: text(spec, "thread_id"),
        direct: spec.get("direct").filter(|d| !d.is_null()).map(|d| DirectOptions {
            cache_retention: text(d, "cache_retention"),
            prewarm: d["prewarm"] == true,
            tool_choice: text(d, "tool_choice"),
            forced_tool: text(d, "forced_tool"),
            stable_system_chars: d["stable_system_chars"].as_u64().map(|n| n as usize),
            task_budget: d
                .get("task_budget")
                .filter(|b| !b.is_null())
                .map(|b| TokenTaskBudget { total: b["total"].as_i64().unwrap(), remaining: b["remaining"].as_i64() }),
        }),
    }
}

fn dump_part(p: &Part) -> Value {
    match p {
        Part::Text(t) => json!({"kind": "text", "text": t.text, "origin": t.origin, "raw": t.raw}),
        Part::Reasoning(r) => {
            json!({"kind": "reasoning", "summary": r.summary, "origin": r.origin, "raw": r.raw})
        }
        Part::ToolCall(c) => json!({"kind": "tool_call", "id": c.id, "name": c.name, "arguments": c.arguments,
                                    "origin": c.origin, "raw": c.raw}),
        other => panic!("a provider produced {other:?}"),
    }
}

fn dump(event: Event) -> Value {
    match event {
        Event::WireRequest { body, .. } => json!({"t": "wire_request", "body": body}),
        Event::WireResponse { status, .. } => json!({"t": "wire_response", "status": status}),
        Event::WireEvent { name, data } => json!({"t": "wire_event", "name": name, "data": data}),
        Event::TextDelta { text } => json!({"t": "text", "text": text}),
        Event::ReasoningDelta { text } => json!({"t": "reasoning", "text": text}),
        Event::ToolCallStarted { id, name } => json!({"t": "tool_started", "id": id, "name": name}),
        Event::ToolArgsDelta { id, delta } => json!({"t": "tool_args", "id": id, "delta": delta}),
        Event::PartDone(part) => json!({"t": "part", "part": dump_part(&part)}),
        Event::Usage(u) => json!({"t": "usage",
            "v": [u.input_tokens, u.cached_input_tokens, u.output_tokens, u.reasoning_tokens]}),
        Event::Done { stop, response_id, detail } => {
            json!({"t": "done", "stop": stop.as_str(), "response_id": response_id, "detail": detail})
        }
    }
}

fn options(value: &Value) -> (String, MessagesOptions) {
    let mut options = MessagesOptions::default();
    let names =
        |key: &str| value[key].as_array().into_iter().flatten().map(|v| v.as_str().unwrap().to_string()).collect();
    options.eager_tools = names("eager_tools");
    options.strict_tools = names("strict_tools");
    options.cache = value["cache"].as_bool().unwrap_or(true);
    options.max_tokens = value["max_tokens"].as_i64();
    options.request_encoding = text(value, "request_encoding");
    if let Some(retention) = text(value, "cache_retention") {
        options.cache_retention = retention;
    }
    if let Some(version) = text(value, "api_version") {
        options.api_version = version;
    }
    (text(value, "name").unwrap_or_else(|| "claude".into()), options)
}

fn adapter(case: &Value, url: &str) -> Box<dyn Provider> {
    let id = case["provider"].as_str().unwrap();
    let info = providers::info(id).unwrap();
    let model = case["request"]["model"].as_str().unwrap();
    match info.dialect {
        Dialect::Messages => {
            let (name, options) = options(&case["options"]);
            let made = AnthropicProvider::new(&name, Arc::new(Auth), options).unwrap();
            Box::new(made.with_url(format!("{url}/v1/messages")))
        }
        _ if id == "copilot" && model.starts_with("gpt-5") => {
            Box::new(ResponsesProvider::new(id, url, Arc::new(Auth), COPILOT_RESPONSES))
        }
        Dialect::Responses(quirks) => Box::new(ResponsesProvider::new(id, url, Arc::new(Auth), quirks)),
        Dialect::Chat(quirks) => Box::new(ChatProvider::new(id, url, Arc::new(Auth), quirks)),
        Dialect::Scripted => unreachable!(),
    }
}

/// Where two long strings part ways.
fn differ(a: &str, b: &str) -> String {
    let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count().saturating_sub(60);
    let cut = |s: &str| s.chars().skip(at).take(200).collect::<String>();
    format!("\n  python: {}\n  rust:   {}", cut(a), cut(b))
}

#[tokio::test]
async fn adapters_send_and_yield_what_python_does() {
    scratch_home();
    let fixtures: Value = serde_json::from_str(include_str!("../fixtures/adapters.json")).unwrap();
    let mut failures = Vec::new();
    for case in fixtures["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let (url, sent) = serve(
            case["status"].as_u64().unwrap(),
            case["response_headers"].as_object().unwrap().clone(),
            case["response"].as_str().unwrap().to_string(),
        )
        .await;
        let mut stream = adapter(case, &url).stream(request(&case["request"]));
        let (mut events, mut error) = (Vec::new(), None);
        while let Some(item) = stream.next().await {
            match item {
                Ok(event) => events.push(dump(event)),
                Err(e) => {
                    error = Some(json!({"message": e.message, "status": e.status, "phase": e.phase.as_str(),
                                        "body": e.body, "retry_after": e.retry_after}));
                }
            }
        }
        let want = &case["error"];
        let got = error.unwrap_or(Value::Null);
        if &got != want {
            failures.push(format!("{name}: error {}", differ(&want.to_string(), &got.to_string())));
            continue;
        }
        let sent = sent.lock().unwrap().take();
        let sent = sent.map(|mut s| {
            if s.headers.iter().any(|(k, v)| k == "content-encoding" && v == "gzip") {
                let mut plain = Vec::new();
                flate2::read::GzDecoder::new(s.body.as_slice()).read_to_end(&mut plain).unwrap();
                s.body = plain;
            }
            s
        });
        if let Some(expected) = case["sent"].as_str() {
            // The fixture holds the body bytes as latin-1.
            let expected: Vec<u8> = expected.chars().map(|c| c as u8).collect();
            let actual = sent.as_ref().map(|s| s.body.clone()).unwrap_or_default();
            if actual != expected {
                let (a, b) = (String::from_utf8_lossy(&expected), String::from_utf8_lossy(&actual));
                failures.push(format!("{name}: body {}", differ(&a, &b)));
            }
        }
        if let Some(expected) = case["sent_headers"].as_object() {
            let sent = sent.unwrap_or(Sent { headers: Vec::new(), body: Vec::new() });
            let skip = ["host", "content-length", "user-agent", "accept-encoding", "connection", "accept"];
            let actual: Map<String, Value> = sent
                .headers
                .iter()
                .filter(|(k, _)| !skip.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone().into()))
                .collect();
            let mut expected = expected.clone();
            expected.retain(|k, _| !skip.contains(&k.as_str()));
            if actual != expected {
                failures.push(format!("{name}: headers {actual:?} != {expected:?}"));
            }
        }
        if let Some(expected) = case["events"].as_array() {
            let (a, b) = (serde_json::to_string(expected).unwrap(), serde_json::to_string(&events).unwrap());
            if expected != &events {
                failures.push(format!("{name}: events {}", differ(&a, &b)));
            }
        }
    }
    assert!(failures.is_empty(), "{} differ:\n{}", failures.len(), failures[..failures.len().min(8)].join("\n"));
}

#[tokio::test]
async fn transport_failures_are_network_errors_and_statuses_are_not() {
    scratch_home();
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let hello = Request {
        model: "m".into(),
        messages: vec![Message::new(Role::User, vec![Part::Text(Text::new("hi"))])],
        ..Request::default()
    };
    for chat in [true, false] {
        for down in [true, false] {
            let url = if down { closed.clone() } else { serve(503, Map::new(), "busy".into()).await.0 };
            let provider: Box<dyn Provider> = if chat {
                Box::new(ChatProvider::new("p", &url, Arc::new(Auth), Default::default()))
            } else {
                Box::new(ResponsesProvider::new("p", &url, Arc::new(Auth), Default::default()))
            };
            let error =
                provider.stream(hello.clone()).filter_map(|item| async { item.err() }).boxed().next().await.unwrap();
            assert_eq!(is_network(&error), down, "{error:?}");
            assert_eq!(error.network_kind.as_deref(), down.then_some("ConnectError"));
            assert_eq!(error.status, (!down).then_some(503));
        }
    }
    let policy = RetryPolicy::default();
    assert_eq!(policy.delay(1, Some(7.0), Some(60.0), None), Some(7.0));
    assert_eq!(policy.delay(1, Some(31.0), None, None), None);
    assert_eq!(policy.delay(3, None, None, None), None);
    assert_eq!(policy.delay(2, None, Some(1.0), Some(0.5)), None);
    assert_eq!(policy.delay(2, None, None, Some(0.5)), Some(1.5));
    assert_eq!(policy.network_delay(40, Some(1.0)), 30.0);
}

/// Every step's request extends the previous one, on every dialect.
#[test]
fn history_only_grows() {
    scratch_home();
    let fixtures: Value = serde_json::from_str(include_str!("../fixtures/adapters.json")).unwrap();
    for case in fixtures["cases"].as_array().unwrap() {
        if !case["name"].as_str().unwrap().ends_with("/full") {
            continue;
        }
        let provider = adapter(case, "http://unused");
        let full = request(&case["request"]);
        let mut earlier: Option<Value> = None;
        // Steps end where the model is asked next: after a user message or tool results.
        for end in [1, 3, full.messages.len()] {
            let step = Request { messages: full.messages[..end].to_vec(), ..full.clone() };
            let Ok(mut body) = provider.body(&step) else { break };
            let consumed = provider.body_owned(step).unwrap();
            assert_eq!(consumed.to_string(), body.to_string(), "{} at step {end}", case["name"]);
            let key = if body.get("input").is_some() { "input" } else { "messages" };
            let mut history = body[key].take();
            strip_cache_marks(&mut history);
            if let Some(mut before) = earlier.replace(json!({"rest": body, "history": history})) {
                let now = earlier.as_ref().unwrap();
                assert_eq!(before["rest"].to_string(), now["rest"].to_string(), "{}", case["name"]);
                let old = before["history"].as_array_mut().unwrap();
                let new = &now["history"].as_array().unwrap()[..old.len()];
                assert_eq!(serde_json::to_string(old).unwrap(), serde_json::to_string(new).unwrap());
            }
        }
    }
}

/// The Messages adapter moves its breakpoint to the newest turn.
fn strip_cache_marks(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.shift_remove("cache_control");
            map.values_mut().for_each(strip_cache_marks);
        }
        Value::Array(list) => list.iter_mut().for_each(strip_cache_marks),
        _ => {}
    }
}

fn python() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.venv/bin/python")
}

const HOLDER: &str = r#"
import fcntl, os, sys
from pathlib import Path
from nexus.llmhub.auth.store import CredentialStore
store = CredentialStore(Path(sys.argv[1]))

def bump(who):
    with store.locked():
        entry = store.read("x") or {"n": 0}
        store.write("x", {"n": entry["n"] + 1, who: True})

with store.locked():
    store.write("x", {"n": 1, "note": "é"})
    print("locked", flush=True)
    sys.stdin.readline()
    store.write("x", {"n": 2, "note": "é"})
sys.stdin.readline()
fd = os.open(store.path.parent / "auth.lock", os.O_RDWR)
try:
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    print("free", flush=True)
except BlockingIOError:
    print("held", flush=True)
os.close(fd)
for _ in range(40):
    bump("python")
"#;

#[tokio::test]
async fn python_and_rust_share_the_credential_lock() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let store = CredentialStore::at(home.join("auth.json"));
    store.write("seed", Some(json!({}))).unwrap();
    let mut child = Command::new(python())
        .args(["-c", HOLDER])
        .arg(home.join("auth.json"))
        .env("PYTHONPATH", Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("NEXUS10_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut said = || {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        line.trim().to_string()
    };
    assert_eq!(said(), "locked");

    // Python holds the lock: Rust waits for it, then reads what Python wrote last.
    let waiting = store.clone();
    let mut lock = tokio::spawn(async move { waiting.alocked().await });
    assert!(tokio::time::timeout(std::time::Duration::from_millis(100), &mut lock).await.is_err());
    input.write_all(b"\n").unwrap();
    let held = lock.await.unwrap().unwrap();
    assert_eq!(store.read("x").unwrap().unwrap()["n"], 2);

    // Rust holds it: Python cannot take it.
    input.write_all(b"\n").unwrap();
    assert_eq!(said(), "held");
    drop(held);

    for _ in 0..40 {
        let _held = store.alocked().await.unwrap();
        let n = store.read("x").unwrap().unwrap()["n"].as_u64().unwrap();
        store.write("x", Some(json!({"n": n + 1}))).unwrap();
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(store.read("x").unwrap().unwrap()["n"], 82);

    use std::os::unix::fs::PermissionsExt;
    let path = home.join("auth.json");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.read("x").unwrap_err().message.ends_with("must be private (chmod 600)"));
    std::fs::rename(&path, home.join("real")).unwrap();
    std::os::unix::fs::symlink(home.join("real"), &path).unwrap();
    assert!(store.read("x").is_err());
}

#[derive(Default)]
struct FakeClock {
    now: f64,
    waiters: Vec<(f64, tokio::sync::oneshot::Sender<()>)>,
}

async fn settle() {
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
}

async fn advance(clock: &Arc<Mutex<FakeClock>>, seconds: f64) {
    settle().await;
    {
        let mut c = clock.lock().unwrap();
        c.now += seconds;
        let now = c.now;
        let (due, later): (Vec<_>, Vec<_>) = c.waiters.drain(..).partition(|w| w.0 <= now);
        c.waiters = later;
        for (_, wake) in due {
            let _ = wake.send(());
        }
    }
    settle().await;
}

/// The warmer, its clock, when it refreshed, and the refresh to arm it with.
type Warming = (CacheWarmer, Arc<Mutex<FakeClock>>, Arc<Mutex<Vec<f64>>>, Refresh);

fn warmer(times: WarmerTimes, hits: usize) -> Warming {
    let clock = Arc::new(Mutex::new(FakeClock::default()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (now, sleeper, seen, record) = (clock.clone(), clock.clone(), clock.clone(), calls.clone());
    let warmer = CacheWarmer::new(
        times,
        Arc::new(move || now.lock().unwrap().now),
        Arc::new(move |delay| {
            let (wake, woken) = tokio::sync::oneshot::channel();
            let mut c = sleeper.lock().unwrap();
            let at = c.now + delay;
            c.waiters.push((at, wake));
            Box::pin(async move {
                let _ = woken.await;
            })
        }),
    );
    let refresh: Refresh = Arc::new(move || {
        let mut calls = record.lock().unwrap();
        calls.push(seen.lock().unwrap().now);
        let hit = calls.len() < hits;
        Box::pin(async move { hit })
    });
    (warmer, clock, calls, refresh)
}

#[tokio::test]
async fn warmer_repeats_until_a_miss_an_age_cap_or_expiry() {
    let times = WarmerTimes { long_delay: 10.0, max_age: 100.0, ..WarmerTimes::default() };
    let (warm, clock, calls, refresh) = warmer(times, 2);
    warm.arm("long", 0.0, refresh).await;
    warm.waiting(true).await;
    for seconds in [10.0, 10.0, 50.0] {
        advance(&clock, seconds).await;
    }
    assert_eq!(*calls.lock().unwrap(), [10.0, 20.0]);
    warm.stop().await;

    let times = WarmerTimes { long_delay: 10.0, max_age: 25.0, ..WarmerTimes::default() };
    let (warm, clock, calls, refresh) = warmer(times, 9);
    warm.arm("long", 0.0, refresh).await;
    warm.waiting(true).await;
    advance(&clock, 10.0).await;
    warm.waiting(false).await;
    advance(&clock, 5.0).await;
    warm.waiting(true).await;
    advance(&clock, 5.0).await;
    advance(&clock, 10.0).await;
    assert_eq!(*calls.lock().unwrap(), [10.0, 20.0]);

    for (elapsed, expected) in [(14.0, vec![14.0]), (15.0, vec![])] {
        let times = WarmerTimes { short_delay: 10.0, short_ttl: 15.0, ..WarmerTimes::default() };
        let (warm, clock, calls, refresh) = warmer(times, 9);
        warm.arm("short", 0.0, refresh.clone()).await;
        advance(&clock, elapsed).await;
        warm.waiting(true).await;
        advance(&clock, 0.0).await;
        assert_eq!(*calls.lock().unwrap(), expected);
        warm.arm("none", 0.0, refresh).await;
        advance(&clock, 100.0).await;
        assert_eq!(calls.lock().unwrap().len(), expected.len());
    }
}

#[test]
fn plan_usage_parses_as_in_python() {
    use nx_llm::provider_usage::*;
    let fixtures: Value = serde_json::from_str(include_str!("../fixtures/usage.json")).unwrap();
    for case in fixtures.as_array().unwrap() {
        let name = case["fn"].as_str().unwrap();
        let args = case["args"].as_array().unwrap();
        let data = &args[0];
        let text = |at: usize| args[at].as_str().unwrap();
        let got = match name {
            "parse_codex" => Ok(parse_codex(data)),
            "parse_copilot" => Ok(parse_copilot(data)),
            "parse_opencode" => parse_opencode(data, args[1].as_f64()),
            "parse_xai" => parse_xai(data, text(1), args[2].as_f64()),
            "parse_claude" => parse_claude(text(0), args[1].as_f64()),
            "parse_claude_oauth" => Ok(parse_claude_oauth(data, text(1))),
            "parse_opendesign" => Ok(parse_opendesign(data)),
            "parse_agy" => parse_agy(data),
            "parse_codex_monthly" => parse_codex_monthly(data).map(|v| v.unwrap_or_default()),
            other => panic!("{other}"),
        };
        let got = match got {
            Ok(out) => json!({"fn": name, "args": args, "out": out}),
            Err(e) => json!({"fn": name, "args": args, "error": e.0}),
        };
        assert_eq!(got.to_string(), case.to_string(), "{name}");
    }
}

#[test]
fn context_estimates_price_opaque_payloads_flat() {
    use nx_llm::counting::budget;
    let used = |body: Value| budget(&body, None, None)["used"].as_u64().unwrap();
    let blob = "A".repeat(400_000);
    assert!(used(json!({"input": "hello"})) > 0);
    assert_eq!(budget(&json!({}), Some(200_000), Some(0))["used"], 0);
    assert_eq!(
        budget(&json!({"input": "hello"}), Some(200_000), Some(123)),
        json!({"used": 123, "window": 200_000, "exact": true})
    );
    assert!(used(json!({"input": [{"image_url": format!("data:image/png;base64,{blob}")}]})) < 2000);
    assert!(
        used(json!({"input": [{"type": "reasoning", "id": "r", "summary": [], "encrypted_content": blob}]})) < 1000
    );
    assert_eq!(used(json!({"messages": [], "reasoning_effort": "low"})), used(json!({"messages": []})));
    let image = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": blob}});
    assert!(
        used(json!({"model": "claude-haiku-4-5", "stream": true, "max_tokens": 128,
                        "messages": [{"content": [image]}]}))
            < 2000
    );
    assert!(
        used(json!({"messages": [{"content": [{"type": "image",
                        "source": {"type": "base64", "data": blob}}]}]}))
            > 100_000
    );
}

/// Without a catalog the name decides; with one, its `npm` package, re-read when the file changes.
#[test]
fn copilot_routes_gpt_models_to_responses() {
    scratch_home();
    use nx_llm::providers::copilot_uses_responses as responses;
    assert!(responses(Some("gpt-6-luna")) && !responses(Some("claude-sonnet-5")) && !responses(None));
    let path = nx_llm::catalog::cache_path().unwrap();
    // Other tests keep credentials here, which needs the home to stay private.
    nx_base::files::private_dir(path.parent().unwrap().parent().unwrap()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for (npm, expected) in [("@ai-sdk/openai", true), ("@ai-sdk/openai-compatible", false)] {
        let catalog = json!({"github-copilot": {"models": {"routing-probe": {"provider": {"npm": npm}}}}});
        std::fs::write(&path, catalog.to_string()).unwrap();
        assert_eq!(responses(Some("routing-probe")), expected);
    }
}

#[tokio::test]
async fn the_mock_streams_wire_and_normalized_events() {
    scratch_home();
    let (mock, model) = nx_llm::hub::provider_for("mock/hello", &|_| None).unwrap();
    assert_eq!((mock.name(), model.as_str()), ("mock", "hello"));
    let request = Request {
        model: "hello".into(),
        messages: vec![Message::new(Role::User, vec![Part::Text(Text::new("hi"))])],
        ..Request::default()
    };
    let events: Vec<Event> = mock.stream(request.clone()).map(|e| e.unwrap()).collect().await;
    assert!(matches!(events[0], Event::WireRequest { .. }));
    assert!(events.iter().any(|e| matches!(e, Event::TextDelta { .. })));
    assert!(matches!(events.last(), Some(Event::Done { stop: Stop::EndTurn, .. })));
    let unknown = nx_llm::mock::MockProvider::new("nope").stream(request).next().await.unwrap();
    assert!(unknown.is_ok() || unknown.unwrap_err().message.contains("unknown scenario 'nope'"));
}

/// Every scenario, driven like `converse` in `fixtures/generate.py`.
#[tokio::test]
async fn the_mock_plays_every_scenario_as_python_does() {
    scratch_home();
    let fixtures: Value = serde_json::from_str(include_str!("../fixtures/mock.json")).unwrap();
    let runs = fixtures["runs"].as_array().unwrap();
    let mut names: Vec<&str> = runs.iter().map(|r| r["scenario"].as_str().unwrap()).collect();
    names.dedup();
    let all: Vec<&str> = nx_llm::mock::catalog().iter().map(|s| s.name).collect();
    assert_eq!(names, all);
    for run in runs {
        let (scenario, actor) = (run["scenario"].as_str().unwrap(), run["actor"].as_str().unwrap());
        let provider = nx_llm::mock::MockProvider::new(scenario);
        let tools = match actor {
            "child" => Vec::new(),
            _ => vec![ToolSpec { name: "session".into(), description: String::new(), parameters: json!({}) }],
        };
        let first = if actor == "fork" { "[Nexus fork] side task" } else { "go é" };
        let say = |role, text: &str| Message::new(role, vec![Part::Text(Text::new(text))]);
        let mut messages = vec![say(Role::User, first)];
        for (number, step) in run["steps"].as_array().unwrap().iter().enumerate() {
            let request = Request {
                model: "m".into(),
                instructions: "i".into(),
                messages: messages.clone(),
                tools: tools.clone(),
                ..Request::default()
            };
            let mut stream = provider.stream(request);
            let (mut events, mut parts, mut error) = (Vec::new(), Vec::new(), None);
            loop {
                let wait = std::time::Duration::from_millis(150);
                match tokio::time::timeout(wait, stream.next()).await {
                    Err(_) => error = Some("hang".to_string()),
                    Ok(None) => {}
                    Ok(Some(Err(e))) => error = Some(e.message),
                    Ok(Some(Ok(event))) => {
                        if let Event::PartDone(part) = &event {
                            parts.push(part.clone());
                        }
                        let mut event = dump(event);
                        if event["t"] == "wire_request" {
                            let all = event["body"]["messages"].as_array().unwrap();
                            event["body"]["messages"] = all[all.len().saturating_sub(2)..].to_vec().into();
                        }
                        events.push(event);
                        continue;
                    }
                }
                break;
            }
            let got = json!({"events": events, "error": error});
            assert!(got == *step, "{scenario}/{actor} step {number}: {}", differ(&step.to_string(), &got.to_string()));
            if error.is_some() {
                messages.push(say(Role::User, "again"));
                continue;
            }
            let calls: Vec<Part> = parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolCall(c) => Some(Part::ToolResult(ToolResult {
                        call_id: c.id.clone(),
                        output: format!("ok {}\nid: s1", c.name),
                        ..ToolResult::default()
                    })),
                    _ => None,
                })
                .collect();
            messages.push(Message::new(Role::Assistant, parts));
            match calls.is_empty() {
                true => messages.push(say(Role::User, "more")),
                false => messages.push(Message::new(Role::Tool, calls)),
            }
        }
    }
}

#[test]
fn images_keep_pythons_dimensions_formats_and_refusals() {
    use base64::Engine;
    use nx_llm::image_prep::{prepare_claude_image, prepare_wire_image};
    let shape = |mime: &str, data: &str| {
        let raw = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
        let size = image::load_from_memory(&raw).unwrap();
        json!([mime, size.width(), size.height()])
    };
    let fixtures: Value = serde_json::from_str(include_str!("../fixtures/adapters.json")).unwrap();
    for (number, case) in fixtures["images"].as_array().unwrap().iter().enumerate() {
        let url = case["url"].as_str().unwrap();
        let out = prepare_wire_image(url);
        let wire = match out == url {
            true => Value::Null,
            false => {
                let (header, data) = out.split_once(";base64,").unwrap();
                shape(&header[5..], data)
            }
        };
        assert_eq!(wire, case["wire"], "image {number}");
        for expected in case["claude"].as_array().unwrap() {
            let limit = expected[0].as_u64().unwrap() as u32;
            let got = match prepare_claude_image(url, limit) {
                Ok((mime, data)) if url == format!("data:{mime};base64,{data}") => json!([limit, null, null]),
                Ok((mime, data)) => json!([limit, shape(&mime, &data), null]),
                Err(e) => json!([limit, null, e.message]),
            };
            assert_eq!(&got, expected, "image {number}");
        }
    }
}
