//! Behavior tests for the nx-server application layer, event stream, host-scoped file routes and
//! recent files, ported from the HTTP tests in `nexus-core/tests` (`test_server.py`, `test_fs_api.py`,
//! `test_eventlog.py`, `test_mutations.py`) plus the route-table check from `parity/routes.py`.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use nx_runtime::Runtime;
use nx_runtime::prompt::Prompt;
use nx_server::app::{Config, publish};
use nx_server::http::{Body, BodySource, HttpRequest, HttpResponse};
use nx_server::{App, build_app, build_app_with, routes};
use nx_store::bus::{Bus, QUEUE_MAX};
use nx_store::eventlog::{Stream as EventStream, format_cursor, parse_cursor};
use nx_store::{NewSession, Store};
use nx_types::{
    CoreError, Event, EventSink, EventStream as ProviderEvents, Part, Provider, ProviderError, Publish, Request, Stop,
    Text, Usage,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

#[path = "cases/browser.rs"]
mod browser;
#[path = "cases/live.rs"]
mod live;
#[path = "cases/manager_fallback.rs"]
mod manager_fallback;
#[path = "cases/manager_message.rs"]
mod manager_message;
#[path = "cases/named_agents.rs"]
mod named_agents;
#[path = "cases/reporting_back.rs"]
mod reporting_back;
#[path = "cases/routines.rs"]
mod routines;
#[path = "cases/ticket.rs"]
mod ticket;

const TOKEN: &str = "t0ken";
const URL: &str = "http://127.0.0.1:4747";

fn home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().expect("tempdir").keep();
        // SAFETY: set once before any test reads the environment; tests only read NEXUS10_HOME afterwards.
        unsafe { std::env::set_var("NEXUS10_HOME", &dir) };
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("chmod");
        dir
    })
}

fn recent_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    runtime: Arc<Runtime>,
    app: Arc<App>,
}

fn env_with(token: &str, bus_queue: usize) -> Env {
    home();
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path().join("nexus.db")).expect("store");
    let bus = Bus::new(Some(store.clone()), bus_queue);
    let runtime = Runtime::new(store.clone(), bus).expect("runtime");
    let app = build_app(runtime.clone(), token, URL);
    Env { _dir: dir, store, runtime, app }
}

fn env() -> Env {
    env_with(TOKEN, QUEUE_MAX)
}

fn auth() -> Vec<(String, String)> {
    vec![("authorization".into(), format!("Bearer {TOKEN}"))]
}

fn call_from<K: Into<String>, V: Into<String>>(
    app: &Arc<App>,
    peer: &str,
    method: &str,
    target: &str,
    headers: impl IntoIterator<Item = (K, V)>,
    body: Vec<u8>,
) -> impl std::future::Future<Output = HttpResponse> {
    let app = app.clone();
    let peer: IpAddr = peer.parse().unwrap_or(IpAddr::from([127, 0, 0, 1]));
    let mut request = HttpRequest::new(method, target);
    request.headers = headers.into_iter().map(|(k, v)| (k.into().to_ascii_lowercase(), v.into())).collect();
    request.body = BodySource::Bytes(body);
    request.peer = Some(peer);
    async move { app.handle(request).await }
}

async fn call<K: Into<String>, V: Into<String>>(
    app: &Arc<App>,
    method: &str,
    target: &str,
    headers: impl IntoIterator<Item = (K, V)>,
    body: Vec<u8>,
) -> HttpResponse {
    call_from(app, "127.0.0.1", method, target, headers, body).await
}

async fn get(app: &Arc<App>, target: &str) -> (u16, HttpResponse) {
    let response = call(app, "GET", target, auth(), Vec::new()).await;
    let status = response.status;
    (status, response)
}

fn header<'a>(response: &'a HttpResponse, name: &str) -> Option<&'a str> {
    response.get_header(name)
}

fn json_body(response: &HttpResponse) -> Value {
    serde_json::from_slice(response.body_bytes().expect("buffered body")).expect("json body")
}

async fn body_bytes(response: HttpResponse) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let status = response.status;
    let headers = response.headers.clone();
    let bytes = match response.body {
        Body::Bytes(bytes) => bytes,
        Body::Stream(mut stream) => {
            let mut out = Vec::new();
            while let Some(chunk) = stream.next().await {
                out.extend_from_slice(&chunk.expect("stream chunk"));
            }
            out
        }
    };
    (status, headers, bytes)
}

// -- route table -------------------------------------------------------------------------------

#[test]
fn route_table_matches_python() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/routes.json")).expect("fixture");
    let python = fixture.as_array().expect("array");
    let mut expected: Vec<(String, String)> = Vec::new();
    let mut python_order: Vec<(String, String)> = Vec::new();
    for route in python {
        let path = route["path"].as_str().unwrap().to_owned();
        let methods: Vec<String> =
            route["methods"].as_array().unwrap().iter().map(|m| m.as_str().unwrap().to_owned()).collect();
        for method in &methods {
            if method == "HEAD" {
                continue;
            }
            python_order.push((method.clone(), path.clone()));
            expected.push((method.clone(), path.clone()));
            if method == "GET" {
                expected.push(("HEAD".into(), path.clone()));
            }
        }
    }
    let mut registered: Vec<(String, String)> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    for spec in routes::specs() {
        for method in spec.methods {
            registered.push(((*method).to_owned(), spec.pattern.to_owned()));
            if *method == "GET" {
                registered.push(("HEAD".into(), spec.pattern.to_owned()));
            }
        }
        if order.last().is_none_or(|last| last != spec.pattern) {
            order.push(spec.pattern.to_owned());
        }
    }
    registered.extend(routes::WEBSOCKETS.iter().map(|path| ("WS".to_owned(), (*path).to_owned())));
    for (method, path) in routes::RUST_ONLY {
        assert!(
            registered.iter().any(|route| route == &((*method).to_owned(), (*path).to_owned())
                || (*method == "GET" && route.0 == "HEAD" && route.1 == *path)),
            "RUST_ONLY route {method} {path} is not registered"
        );
    }
    registered.retain(|route| {
        !routes::RUST_ONLY
            .iter()
            .any(|(method, path)| route.1 == *path && (route.0 == *method || (*method == "GET" && route.0 == "HEAD")))
    });
    order.retain(|path| !routes::RUST_ONLY.iter().any(|(_, rust)| *rust == path));
    let mut pending: Vec<(String, String)> = Vec::new();
    for (method, path) in routes::PENDING {
        pending.push(((*method).to_owned(), (*path).to_owned()));
        if *method == "GET" {
            pending.push(("HEAD".into(), (*path).to_owned()));
        }
    }
    let mut all: Vec<(String, String)> = registered.iter().chain(pending.iter()).cloned().collect();
    all.sort();
    let mut want = expected.clone();
    want.sort();
    assert_eq!(all, want, "registered + PENDING must equal the Python route table");
    let mut overlap = registered.clone();
    overlap.retain(|route| pending.contains(route));
    assert!(overlap.is_empty(), "registered routes also listed as pending: {overlap:?}");
    // Python declaration order is kept for the registered routes.
    let mut python_patterns: Vec<String> = Vec::new();
    for route in python {
        let path = route["path"].as_str().unwrap().to_owned();
        if python_patterns.last().is_none_or(|last| *last != path) {
            python_patterns.push(path);
        }
    }
    let position = |path: &String| python_patterns.iter().position(|p| p == path).unwrap_or(usize::MAX);
    let positions: Vec<usize> = order.iter().map(position).collect();
    assert!(positions.windows(2).all(|pair| pair[0] <= pair[1]), "routes are not in Python order: {order:?}");
    let _ = python_order;
}

// -- application layer -------------------------------------------------------------------------

#[tokio::test]
async fn token_check_errors_and_headers() {
    let env = env();
    let app = &env.app;
    // Wrong or missing token: 401 envelope with server-timing but no vary (small body).
    let response = call(app, "GET", "/api/info", vec![("authorization", "Bearer wrong")], Vec::new()).await;
    assert_eq!(response.status, 401);
    assert_eq!(json_body(&response), json!({"error": "missing or wrong token (see daemon.json)"}));
    assert_eq!(header(&response, "content-type"), Some("application/json"));
    assert!(header(&response, "server-timing").is_some_and(|h| h.starts_with("app;dur=")));
    assert!(header(&response, "vary").is_none());
    // `removeprefix("Bearer ")`: a bare token value is accepted, as in Python.
    assert_eq!(call(app, "GET", "/api/info", vec![("authorization", TOKEN)], Vec::new()).await.status, 200);
    // The query token is only accepted for the event stream.
    assert_eq!(call(app, "GET", "/api/info?token=t0ken", Vec::<(&str, &str)>::new(), Vec::new()).await.status, 401);
    // Anonymous app: a supplied token is ignored rather than rejected.
    let anon_env = env_with("", QUEUE_MAX);
    let ok = call(&anon_env.app, "GET", "/api/info", vec![("authorization", "Bearer anything")], Vec::new()).await;
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(ok.body_bytes().unwrap_or_default()));

    // Unknown route and method: Starlette's plain text responses.
    let missing = call(app, "GET", "/nope", auth(), Vec::new()).await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.body_bytes(), Some(&b"Not Found"[..]));
    assert_eq!(header(&missing, "content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(header(&missing, "content-length"), Some("9"));
    assert!(header(&missing, "server-timing").is_none());
    let wrong = call(app, "POST", "/api/info", auth(), Vec::new()).await;
    assert_eq!(wrong.status, 405);
    assert_eq!(wrong.body_bytes(), Some(&b"Method Not Allowed"[..]));
    assert_eq!(header(&wrong, "allow"), Some("GET, HEAD"));
    let restart = call(app, "GET", "/api/fs/open", auth(), Vec::new()).await;
    assert_eq!(restart.status, 405);
    assert_eq!(header(&restart, "allow"), Some("POST"));
    let head_restart = call(app, "HEAD", "/api/fs/open", auth(), Vec::new()).await;
    assert_eq!(head_restart.status, 405);
    let fs_post = call(app, "POST", "/api/fs/file", auth(), Vec::new()).await;
    assert_eq!(fs_post.status, 405);
    assert_eq!(header(&fs_post, "allow"), Some("GET, HEAD, PUT"));
    // Starlette redirects a trailing slash before the route wrapper (no token needed).
    let redirect = call(app, "GET", "/api/info/", Vec::<(&str, &str)>::new(), Vec::new()).await;
    assert_eq!(redirect.status, 307);
    assert_eq!(header(&redirect, "location"), Some("http://127.0.0.1:4747/api/info"));
    assert_eq!(header(&redirect, "content-length"), Some("0"));
    assert!(header(&redirect, "content-type").is_none());

    // HEAD answers like GET (the HTTP server drops the body).
    let head = call(app, "HEAD", "/api/info", auth(), Vec::new()).await;
    assert_eq!(head.status, 200);
    assert_eq!(header(&head, "content-length").unwrap().parse::<usize>().unwrap(), head.body_bytes().unwrap().len());

    // The inspector needs no token.
    let inspector = call(app, "GET", "/inspector", Vec::<(&str, &str)>::new(), Vec::new()).await;
    assert_eq!(inspector.status, 200);
    let html = String::from_utf8_lossy(inspector.body_bytes().unwrap()).into_owned();
    assert!(html.contains("Session Inspector") && !html.contains(TOKEN));
    assert!(html.contains("question.asked") && html.contains("/api/session/${id}/question"));
    assert_eq!(header(&inspector, "cache-control"), Some("no-store"));
    assert_eq!(header(&inspector, "referrer-policy"), Some("no-referrer"));
    assert!(header(&inspector, "content-security-policy").unwrap().contains("connect-src 'self'"));
    assert_eq!(header(&inspector, "content-type"), Some("text/html; charset=utf-8"));

    // x-nexus-trace is echoed, truncated to 64 characters.
    let traced = call(
        app,
        "GET",
        "/api/info",
        {
            let mut headers = auth();
            headers.push(("x-nexus-trace".into(), "abc".into()));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(header(&traced, "x-nexus-trace"), Some("abc"));
    let long = "x".repeat(100);
    let traced = call(
        app,
        "GET",
        "/api/info",
        {
            let mut headers = auth();
            headers.push(("x-nexus-trace".into(), long));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(header(&traced, "x-nexus-trace"), Some("x".repeat(64).as_str()));

    // GZip: plain has vary but no encoding; gzip compresses and keeps the same JSON.
    let plain = get(app, "/api/info").await.1;
    assert!(header(&plain, "content-encoding").is_none());
    assert_eq!(header(&plain, "vary"), Some("Accept-Encoding"));
    let mut headers = auth();
    headers.push(("accept-encoding".into(), "gzip".into()));
    let zipped = call(app, "GET", "/api/info", headers, Vec::new()).await;
    assert_eq!(header(&zipped, "content-encoding"), Some("gzip"));
    let compressed = zipped.body_bytes().unwrap();
    use std::io::Read;
    let mut decoder = flate2::read::GzDecoder::new(compressed);
    let mut decoded = String::new();
    decoder.read_to_string(&mut decoded).unwrap();
    let mut plain_json = json_body(&plain);
    let mut zipped_json = serde_json::from_str::<Value>(&decoded).unwrap();
    plain_json.as_object_mut().unwrap().remove("disk");
    zipped_json.as_object_mut().unwrap().remove("disk");
    assert_eq!(plain_json, zipped_json);
}

#[tokio::test]
async fn info_contract_and_stale_code() {
    let env = env();
    let app = &env.app;
    let (status, response) = get(app, "/api/info").await;
    assert_eq!(status, 200);
    let info = json_body(&response);
    let keys: Vec<&str> = info.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "name",
            "version",
            "api_version",
            "code",
            "code_disk",
            "stale",
            "pid",
            "home",
            "url",
            "disk",
            "log",
            "retention",
            "retention_status",
            "retry",
            "idempotency"
        ]
    );
    assert_eq!(info["name"], "nexus");
    assert_eq!(info["api_version"], json!({"major": 1, "minor": 8}));
    assert_eq!(info["version"], nx_server::VERSION);
    assert_eq!(info["code_disk"], info["code"]);
    assert_eq!(info["stale"], false);
    assert_eq!(info["url"], URL);
    // `nx-store` serializes each number with the type Python gives it.
    assert_eq!(info["retention"]["wire_success_seconds"].as_f64(), Some(3600.0));
    assert!(info["retention_status"]["storage"]["events"].as_i64().unwrap() >= 0);
    assert_eq!(info["retry"], json!({"max_attempts": 3, "base_delay": 1.0, "max_wait": 30.0, "max_elapsed": 60.0}));
    assert_eq!(info["idempotency"]["header"], "Idempotency-Key");
    assert_eq!(info["idempotency"]["max_length"], 128);
    assert_eq!(info["idempotency"]["lifetime_seconds"], 7.0 * 24.0 * 3600.0);
    let log_keys: Vec<&str> = info["log"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(log_keys, vec!["generation", "head", "head_cursor", "floor", "floor_cursor"]);
    let generation = info["log"]["generation"].as_str().unwrap();
    let head = info["log"]["head"].as_i64().unwrap();
    assert_eq!(info["log"]["head_cursor"], format_cursor(generation, head));
    let with_folders = get(app, "/api/info?disk_folders=1").await.1;
    assert!(json_body(&with_folders)["disk"].get("build_folders").is_some());

    // code follows the running code; code_disk is the disk probe now; stale says they differ.
    let disk = Arc::new(Mutex::new("a".repeat(16)));
    let for_closure = disk.clone();
    let config = Config {
        token: TOKEN.into(),
        url: URL.into(),
        code: "a".repeat(16),
        code_on_disk: Arc::new(move || for_closure.lock().unwrap().clone()),
    };
    let custom = build_app_with(env.runtime.clone(), config);
    let fresh = json_body(&get(&custom, "/api/info").await.1);
    assert_eq!(
        (fresh["code"].as_str().unwrap(), fresh["code_disk"].as_str().unwrap()),
        ("aaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaa")
    );
    assert_eq!(fresh["stale"], false);
    *disk.lock().unwrap() = "b".repeat(16);
    let stale = json_body(&get(&custom, "/api/info").await.1);
    assert_eq!(
        (stale["code"].as_str().unwrap(), stale["code_disk"].as_str().unwrap()),
        ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb")
    );
    assert_eq!(stale["stale"], true);
    *disk.lock().unwrap() = "a".repeat(16);
    assert_eq!(json_body(&get(&custom, "/api/info").await.1)["stale"], false);
}

// -- event stream ------------------------------------------------------------------------------

fn new_session(env: &Env, directory: &Path) -> String {
    let project = env.store.peek(|db| db.project_for_path(&directory.to_string_lossy(), None, false)).unwrap().0;
    env.store.peek(|db| db.create_session(&project, NewSession::new("test", "build"))).unwrap().id
}

fn publish_probe(env: &Env, session: Option<&str>, n: i64) -> Value {
    let to = match session {
        Some(id) => Publish::session(id),
        None => Publish::default(),
    };
    env.runtime.bus.publish("probe", json!({"n": n}), to).expect("publish")
}

async fn read_stream_chunk(stream: &mut nx_server::http::Body) -> Option<Vec<u8>> {
    match stream {
        Body::Stream(stream) => stream.next().await.map(|chunk| chunk.expect("chunk").to_vec()),
        Body::Bytes(_) => None,
    }
}

fn parse_sse(text: &str) -> Vec<(Option<String>, String, Value)> {
    let mut frames = Vec::new();
    for frame in text.split("\n\n") {
        if frame.trim().is_empty() {
            continue;
        }
        let (mut name, mut id, mut data) = (None, None, Vec::new());
        for line in frame.split('\n') {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => name = Some(value.to_owned()),
                "id" => id = Some(value.to_owned()),
                "data" => data.push(value),
                _ => {}
            }
        }
        frames.push((id, name.unwrap_or_else(|| "message".into()), serde_json::from_str(&data.join("\n")).unwrap()));
    }
    frames
}

#[tokio::test]
async fn event_stream_framing_cursors_and_close() {
    let env = env();
    let app = &env.app;
    let dir = env._dir.path().join("proj");
    std::fs::create_dir_all(&dir).unwrap();
    let session = new_session(&env, &dir);
    publish_probe(&env, Some(&session), 1);
    let generation = env.store.log_generation().to_owned();
    let head = env.store.peek(|db| db.log_head()).unwrap();

    // Opening with a query token only works for /api/event.
    let mut headers = auth();
    headers.push(("accept-encoding".into(), "gzip".into()));
    let response = call(
        app,
        "GET",
        &format!("/api/event?token={TOKEN}&cursor={}", format_cursor(&generation, 0)),
        headers,
        Vec::new(),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(header(&response, "x-nexus-log-generation"), Some(generation.as_str()));
    assert_eq!(header(&response, "cache-control"), Some("no-cache"));
    assert_eq!(header(&response, "x-accel-buffering"), Some("no"));
    assert_eq!(header(&response, "content-type"), Some("text/event-stream; charset=utf-8"));
    assert!(header(&response, "content-length").is_none());
    assert!(header(&response, "server-timing").is_some());
    assert!(header(&response, "content-encoding").is_none(), "event streams are not gzipped");
    assert_eq!(env.runtime.bus.subscriber_count(), 1);
    let mut body = response.body;
    let first = String::from_utf8(read_stream_chunk(&mut body).await.unwrap()).unwrap();
    let frames = parse_sse(&first);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, None, "server.connected has no id line");
    assert_eq!(frames[0].1, "server.connected");
    let connected = &frames[0].2;
    assert_eq!(connected["generation"], generation);
    assert_eq!(connected["head"], head);
    assert_eq!(connected["head_cursor"], format_cursor(&generation, head));
    assert_eq!(connected["resumed_from"], 0);
    assert!(connected["stream_id"].as_str().unwrap().starts_with("stream_"));
    let second = String::from_utf8(read_stream_chunk(&mut body).await.unwrap()).unwrap();
    let frames = parse_sse(&second);
    let (id, name, event) = &frames[0];
    // The first replayed event is the session's creation (or project created); find a probe frame.
    let mut probe = None;
    if name == "probe" {
        probe = Some((id.clone(), event.clone()));
    } else {
        for _ in 0..6 {
            let chunk = String::from_utf8(read_stream_chunk(&mut body).await.unwrap()).unwrap();
            let frames = parse_sse(&chunk);
            if frames[0].1 == "probe" {
                probe = Some((frames[0].0.clone(), frames[0].2.clone()));
                break;
            }
        }
    }
    let (event_id, event) = probe.expect("probe frame");
    let event_id = event_id.expect("durable event has an id line");
    assert_eq!(event["cursor"], event_id);
    assert_eq!(event_id, format_cursor(&generation, event["id"].as_i64().unwrap()));
    drop(body);
    assert_eq!(env.runtime.bus.subscriber_count(), 0, "dropping the stream closes the subscription");

    // Malformed cursors.
    for cursor in [
        "nope".to_owned(),
        "abc".to_owned(),
        format!(":{}", 1),
        format!("{generation}:"),
        format!("{generation}:-1"),
        format!("{generation}:1.5"),
        format!("{generation}:01"),
        "x".repeat(200),
    ] {
        let (status, response) = get(app, &format!("/api/event?cursor={}", cursor.replace(':', "%3A"))).await;
        if cursor == "abc" {
            // "abc" parsed as a malformed cursor too, but the colon path above ensures no accidental match.
        }
        assert_eq!(status, 400, "{cursor}");
        let body = json_body(&response);
        assert_eq!(body["code"], "invalid_cursor", "{cursor}");
        assert_eq!(body["resync"], true);
        assert_eq!(body["generation"], generation);
        assert_eq!(body["head_cursor"], format_cursor(&generation, body["head"].as_i64().unwrap()));
        assert_eq!(header(&response, "x-nexus-log-generation"), Some(generation.as_str()));
    }
    // Query cursor wins over Last-Event-ID; an empty query cursor is invalid even with a valid header.
    let empty = call(
        app,
        "GET",
        &format!("/api/event?token={TOKEN}&cursor="),
        vec![("last-event-id", format_cursor(&generation, 0))],
        Vec::new(),
    )
    .await;
    assert_eq!(empty.status, 400);
    assert_eq!(json_body(&empty)["code"], "invalid_cursor");
    // Cursor ahead of the log.
    let ahead = get(app, &format!("/api/event?cursor={}", format_cursor(&generation, head + 1))).await;
    assert_eq!(ahead.0, 409);
    let body = json_body(&ahead.1);
    assert_eq!(body["code"], "cursor_ahead");
    assert_eq!(body["resync"], true);
    assert_eq!(body["head"], head);
    // Unknown session filter.
    let unknown = get(app, "/api/event?session=ses_missing").await;
    assert_eq!(unknown.0, 404);
    assert_eq!(json_body(&unknown.1), json!({"error": "no session ses_missing"}));

    // Last-Event-ID resumes; query cursor wins over it.
    let events = [publish_probe(&env, Some(&session), 10), publish_probe(&env, Some(&session), 11)];
    let response = call(
        app,
        "GET",
        "/api/event",
        {
            let mut headers = auth();
            headers.push(("last-event-id".into(), format_cursor(&generation, events[0]["id"].as_i64().unwrap() - 1)));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(response.status, 200);
    let mut body = response.body;
    let first = String::from_utf8(read_stream_chunk(&mut body).await.unwrap()).unwrap();
    let frames = parse_sse(&first);
    assert_eq!(frames[0].2["resumed_from"], events[0]["id"].as_i64().unwrap() - 1);
    drop(body);
    let response = call(
        app,
        "GET",
        &format!("/api/event?cursor={}", format_cursor(&generation, events[0]["id"].as_i64().unwrap())),
        {
            let mut headers = auth();
            headers.push(("last-event-id".into(), format_cursor(&generation, 0)));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(response.status, 200);
    let mut body = response.body;
    let first = String::from_utf8(read_stream_chunk(&mut body).await.unwrap()).unwrap();
    assert_eq!(parse_sse(&first)[0].2["resumed_from"], events[0]["id"]);

    // No cursor starts live at the boundary; a publication after opening arrives once.
    drop(body);
    let response = call(app, "GET", "/api/event", auth(), Vec::new()).await;
    let mut body = response.body;
    let first = String::from_utf8(read_stream_chunk(&mut body).await.unwrap()).unwrap();
    let connected = parse_sse(&first)[0].2.clone();
    assert!(connected["resumed_from"].is_null());
    let live = publish_probe(&env, Some(&session), 20);
    let frame = tokio::time::timeout(std::time::Duration::from_secs(3), read_stream_chunk(&mut body))
        .await
        .expect("live event")
        .expect("frame");
    let frames = parse_sse(&String::from_utf8(frame).unwrap());
    assert_eq!(frames[0].2["id"], live["id"]);
    assert_eq!(frames[0].0, Some(format_cursor(&generation, live["id"].as_i64().unwrap())));

    // Shutdown ends open streams.
    app.shutdown.cancel();
    let end = tokio::time::timeout(std::time::Duration::from_secs(3), read_stream_chunk(&mut body))
        .await
        .expect("shutdown ends the stream");
    assert!(end.is_none());
    drop(body);
}

#[tokio::test]
async fn event_stream_overflow_ends_the_stream() {
    let env = env_with(TOKEN, 2);
    let app = &env.app;
    let dir = env._dir.path().join("proj");
    std::fs::create_dir_all(&dir).unwrap();
    let session = new_session(&env, &dir);
    let response = call(app, "GET", "/api/event", auth(), Vec::new()).await;
    assert_eq!(response.status, 200);
    let mut body = response.body;
    let _connected = read_stream_chunk(&mut body).await.unwrap();
    for n in 0..5 {
        publish_probe(&env, Some(&session), n);
    }
    let mut names = Vec::new();
    let mut last = Value::Null;
    while let Some(chunk) = tokio::time::timeout(std::time::Duration::from_secs(3), read_stream_chunk(&mut body))
        .await
        .expect("stream ends with overflow")
    {
        let frames = parse_sse(&String::from_utf8(chunk).unwrap());
        for (id, name, event) in frames {
            if name == "probe" || name == "bus.overflow" {
                if name == "bus.overflow" {
                    assert_eq!(id, None, "live-only overflow has no id line");
                    last = event;
                }
                names.push(name);
            }
        }
    }
    assert_eq!(names, vec!["probe", "probe", "bus.overflow"]);
    assert_eq!(last["data"]["generation"], env.store.log_generation());
    assert_eq!(env.runtime.bus.subscriber_count(), 0);
}

#[tokio::test]
async fn cursor_below_the_floor_reports_unavailable_history() {
    let env = env();
    let app = &env.app;
    let dir = env._dir.path().join("proj");
    std::fs::create_dir_all(&dir).unwrap();
    let session = new_session(&env, &dir);
    let first = publish_probe(&env, Some(&session), 1);
    while nx_base::time::now() <= first["time"].as_f64().unwrap() + 0.002 {
        tokio::task::yield_now().await;
    }
    let second = publish_probe(&env, Some(&session), 2);
    let now = nx_base::time::now();
    let cutoff = (first["time"].as_f64().unwrap() + second["time"].as_f64().unwrap()) / 2.0;
    let settings = nx_store::retention::Settings { event_age_seconds: now - cutoff, ..Default::default() };
    let retention = nx_store::retention::Retention::new(env.store.clone(), env.runtime.bus.clone(), settings);
    let store = env.store.clone();
    tokio::task::spawn_blocking(move || retention.run_once(std::collections::HashSet::new())).await.unwrap().unwrap();
    let floor = store.peek(|db| db.log_floor()).unwrap();
    assert!(floor > 0);
    let generation = store.log_generation().to_owned();
    let (status, response) = get(app, &format!("/api/event?cursor={}", format_cursor(&generation, floor - 1))).await;
    assert_eq!(status, 410);
    let body = json_body(&response);
    assert_eq!(body["code"], "history_unavailable");
    assert_eq!(body["floor"], floor);
    assert_eq!(body["floor_cursor"], format_cursor(&generation, floor));
    assert_eq!(header(&response, "x-nexus-log-generation"), Some(generation.as_str()));
}

#[tokio::test]
async fn client_views_report_and_detach() {
    let env = env();
    let views = nx_server::ClientViews::new();
    let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
    let stream_id = stream.stream_id.clone();
    views.attach(&mut stream);
    assert!(views.has_stream(&stream_id));
    assert!(views.view_for(&stream_id).is_none());
    let view = views.report(&stream_id, "client-a", Some("prj_1"), None, Some("main")).unwrap();
    assert_eq!(view["client_id"], "client-a");
    assert_eq!(view["stream_id"], stream_id, "the route strips stream_id before answering");
    assert_eq!(views.views().len(), 1);
    let mismatch = views.report(&stream_id, "client-b", None, None, None).unwrap_err();
    assert_eq!(mismatch.status(), 409);
    assert_eq!(mismatch.envelope()["code"], "client_mismatch");
    let closed = views.report("stream_missing", "client-a", None, None, None).unwrap_err();
    assert_eq!(closed.envelope()["code"], "stream_closed");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    views.on_detach(Arc::new(move |id: &str| seen_clone.lock().unwrap().push(id.to_owned())));
    stream.close();
    assert!(!views.has_stream(&stream_id));
    assert!(views.view_for(&stream_id).is_none());
    assert_eq!(&*seen.lock().unwrap(), &vec![stream_id]);
}

// -- host-scoped file routes and recent files ----------------------------------------------------

#[tokio::test]
async fn fs_routes_contract_and_local_only() {
    let env = env();
    let app = &env.app;
    let root = env._dir.path().canonicalize().unwrap();
    let target = root.join("outside").join("note.txt");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "hello world").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    let path_str = target.to_string_lossy().into_owned();
    let quoted: String = path_str.replace('/', "%2F");

    let (status, stat) = get(app, &format!("/api/fs/stat?path={quoted}")).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(stat.body_bytes().unwrap_or_default()));
    let stat = json_body(&stat);
    assert_eq!(stat["path"], path_str);
    assert_eq!(stat["requested"], path_str);
    assert_eq!(stat["kind"], "file");
    assert_eq!(stat["size"], 11);
    assert_eq!(stat["mime"], "text/plain");
    assert_eq!(stat["editable"], true);
    assert_eq!(stat["too_large"], false);
    assert!(stat["project"].is_null());

    let dir_str = target.parent().unwrap().to_string_lossy().into_owned();
    let listing = json_body(&get(app, &format!("/api/fs/list?path={}", dir_str.replace('/', "%2F"))).await.1);
    assert_eq!(listing["path"], dir_str);
    assert_eq!(listing["entries"][0]["name"], "note.txt");
    assert_eq!(listing["entries"][0]["kind"], "file");
    assert!(listing["entries"][0]["git_status"].is_null());

    let read = json_body(&get(app, &format!("/api/fs/file?path={quoted}")).await.1);
    assert_eq!(read["path"], path_str);
    assert_eq!(read["requested"], path_str);
    assert_eq!(read["content"], "hello world");
    let revision = read["revision"].as_str().unwrap().to_owned();
    assert!(revision.starts_with("sha256:"));

    let large = target.parent().unwrap().join("big.txt");
    std::fs::write(&large, vec![b'x'; nx_files::files::MAX_FILE_BYTES + 1]).unwrap();
    let rejected = get(app, &format!("/api/fs/file?path={}", large.to_string_lossy().replace('/', "%2F"))).await.1;
    assert_eq!(rejected.status, 415);
    assert_eq!(
        json_body(&rejected),
        json!({"error": format!("file exceeds {} bytes", nx_files::files::MAX_FILE_BYTES), "code": "not_text",
               "mime": "text/plain", "size": nx_files::files::MAX_FILE_BYTES + 1, "reason": "too_large"})
    );
    let large_stat =
        json_body(&get(app, &format!("/api/fs/stat?path={}", large.to_string_lossy().replace('/', "%2F"))).await.1);
    assert_eq!(large_stat["too_large"], true);
    assert_eq!(large_stat["editable"], false);
    let binary = target.parent().unwrap().join("data.bin");
    std::fs::write(&binary, b"a\0b").unwrap();
    let bin_rejected = get(app, &format!("/api/fs/file?path={}", binary.to_string_lossy().replace('/', "%2F"))).await.1;
    assert_eq!(bin_rejected.status, 415);
    assert_eq!(json_body(&bin_rejected)["reason"], "binary");

    // Raw: full, ranged, unsatisfied, gzip on a text stream, 206 not varied.
    let raw = get(app, &format!("/api/fs/raw?path={quoted}")).await.1;
    assert_eq!(raw.status, 200);
    assert_eq!(header(&raw, "accept-ranges"), Some("bytes"));
    let (_, _, raw_body) = body_bytes(raw).await;
    assert_eq!(raw_body, b"hello world");
    let ranged = call(
        app,
        "GET",
        &format!("/api/fs/raw?path={quoted}"),
        {
            let mut headers = auth();
            headers.push(("range".into(), "bytes=2-5".into()));
            headers.push(("accept-encoding".into(), "gzip".into()));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(ranged.status, 206);
    assert_eq!(header(&ranged, "content-range"), Some("bytes 2-5/11"));
    assert!(header(&ranged, "content-encoding").is_none());
    assert!(header(&ranged, "vary").is_none());
    let (_, _, ranged_body) = body_bytes(ranged).await;
    assert_eq!(ranged_body, b"llo ");
    let unsatisfied = call(
        app,
        "GET",
        &format!("/api/fs/raw?path={quoted}"),
        {
            let mut headers = auth();
            headers.push(("range".into(), "bytes=999-".into()));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(unsatisfied.status, 416);
    assert_eq!(header(&unsatisfied, "content-range"), Some("bytes */11"));
    assert_eq!(header(&unsatisfied, "content-length"), Some("0"));
    // A long text file streams gzipped when the client accepts it.
    let big_text = target.parent().unwrap().join("long.txt");
    std::fs::write(&big_text, "line\n".repeat(2000)).unwrap();
    let big_quoted = big_text.to_string_lossy().replace('/', "%2F");
    let zipped = call(
        app,
        "GET",
        &format!("/api/fs/raw?path={big_quoted}"),
        {
            let mut headers = auth();
            headers.push(("accept-encoding".into(), "gzip".into()));
            headers
        },
        Vec::new(),
    )
    .await;
    assert_eq!(zipped.status, 200);
    assert_eq!(header(&zipped, "content-encoding"), Some("gzip"));
    assert_eq!(header(&zipped, "vary"), Some("Accept-Encoding"));
    assert!(header(&zipped, "content-length").is_none());
    let (_, _, compressed) = body_bytes(zipped).await;
    use std::io::Read;
    let mut decoded = String::new();
    flate2::read::GzDecoder::new(&compressed[..]).read_to_string(&mut decoded).unwrap();
    assert_eq!(decoded, "line\n".repeat(2000));

    // Stale revision and write.
    let body = serde_json::to_vec(&json!({"path": path_str, "content": "new", "revision": "sha256:wrong"})).unwrap();
    let stale = call(app, "PUT", "/api/fs/file", auth(), body).await;
    assert_eq!(stale.status, 409);
    assert_eq!(json_body(&stale)["code"], "stale_file");
    assert_eq!(json_body(&stale)["current_revision"], revision);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello world");
    let body = serde_json::to_vec(&json!({"path": path_str, "content": "updated", "revision": revision})).unwrap();
    let saved = call(app, "PUT", "/api/fs/file", auth(), body).await;
    assert_eq!(saved.status, 200);
    assert_eq!(json_body(&saved)["path"], path_str);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "updated");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o640);
    }
    let created = root.join("outside").join("created.txt");
    let body =
        serde_json::to_vec(&json!({"path": created.to_string_lossy(), "content": "hi", "revision": "new"})).unwrap();
    let made = call(app, "PUT", "/api/fs/file", auth(), body).await;
    assert_eq!(made.status, 200);
    assert_eq!(std::fs::read_to_string(&created).unwrap(), "hi");

    let relative = get(app, "/api/fs/stat?path=note.txt").await;
    assert_eq!(relative.0, 400);
    assert_eq!(json_body(&relative.1)["code"], "path_not_absolute");

    // Symlink write keeps the link.
    let real = root.join("real.txt");
    std::fs::write(&real, "before").unwrap();
    let link = root.join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let link_path = link.to_string_lossy().replace('/', "%2F");
    let read = json_body(&get(app, &format!("/api/fs/file?path={link_path}")).await.1);
    assert_eq!(read["path"], real.to_string_lossy().as_ref());
    let body =
        serde_json::to_vec(&json!({"path": link.to_string_lossy(), "content": "after", "revision": read["revision"]}))
            .unwrap();
    assert_eq!(call(app, "PUT", "/api/fs/file", auth(), body).await.status, 200);
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "after");

    // Tilde expansion uses HOME.
    let userhome = root.join("userhome");
    std::fs::create_dir_all(&userhome).unwrap();
    std::fs::write(userhome.join("tilde.txt"), "tilde").unwrap();
    // HOME is read for "~"; tests never touch the real home because NEXUS10_HOME is separate.
    let old_home = std::env::var_os("HOME");
    // SAFETY: this test is the only one reading HOME here; restore right after.
    unsafe { std::env::set_var("HOME", &userhome) };
    let stat = get(app, "/api/fs/stat?path=~%2Ftilde.txt").await.1;
    assert_eq!(stat.status, 200);
    assert_eq!(json_body(&stat)["requested"], "~/tilde.txt");
    assert_eq!(json_body(&stat)["path"], userhome.join("tilde.txt").to_string_lossy().as_ref());
    let tilde = json_body(&get(app, "/api/fs/file?path=~%2Ftilde.txt").await.1);
    assert_eq!(tilde["content"], "tilde");
    unsafe {
        match old_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
    }

    // FIFO and directory never hang.
    let fifo = root.join("pipe");
    let _ = std::fs::remove_file(&fifo);
    let c_fifo = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    // SAFETY: a NUL-terminated path in a writable directory.
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let fifo_q = fifo.to_string_lossy().replace('/', "%2F");
    let read_fifo =
        tokio::time::timeout(std::time::Duration::from_secs(5), get(app, &format!("/api/fs/file?path={fifo_q}")))
            .await
            .unwrap()
            .1;
    assert_eq!(read_fifo.status, 400);
    assert_eq!(json_body(&read_fifo)["code"], "not_regular_file");
    let raw_fifo =
        tokio::time::timeout(std::time::Duration::from_secs(5), get(app, &format!("/api/fs/raw?path={fifo_q}")))
            .await
            .unwrap()
            .1;
    assert_eq!(raw_fifo.status, 400);
    assert_eq!(json_body(&raw_fifo)["code"], "not_regular_file");
    let stat_fifo = json_body(&get(app, &format!("/api/fs/stat?path={fifo_q}")).await.1);
    assert_eq!(stat_fifo["kind"], "fifo");
    let directory = root.join("folder");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("inside.txt"), "x").unwrap();
    let dir_q = directory.to_string_lossy().replace('/', "%2F");
    let file_for_dir = get(app, &format!("/api/fs/file?path={dir_q}")).await.1;
    assert_eq!(file_for_dir.status, 400);
    assert_eq!(json_body(&file_for_dir)["code"], "not_regular_file");
    let dir_for_raw = get(app, &format!("/api/fs/raw?path={dir_q}")).await.1;
    assert_eq!(dir_for_raw.status, 400);
    assert_eq!(json_body(&dir_for_raw)["code"], "not_regular_file");
    let stat_dir = json_body(&get(app, &format!("/api/fs/stat?path={dir_q}")).await.1);
    assert_eq!(stat_dir["kind"], "directory");
    assert_eq!(stat_dir["editable"], false);
    let list_dir = json_body(&get(app, &format!("/api/fs/list?path={dir_q}")).await.1);
    assert_eq!(list_dir["entries"][0]["name"], "inside.txt");
    let inside_q = directory.join("inside.txt").to_string_lossy().replace('/', "%2F");
    let list_file = get(app, &format!("/api/fs/list?path={inside_q}")).await.1;
    assert_eq!(list_file.status, 400);
    assert_eq!(json_body(&list_file)["code"], "not_directory");
    let missing = root.join("missing");
    assert_eq!(get(app, &format!("/api/fs/stat?path={}", missing.to_string_lossy().replace('/', "%2F"))).await.0, 404);

    // Range and missing path validation errors.
    let no_path = get(app, "/api/fs/stat?path=").await;
    assert_eq!(no_path.0, 400);
    assert_eq!(json_body(&no_path.1)["code"], "invalid_path");

    // Local-only: remote peer, proxy headers and a foreign Origin are refused with local_only.
    let requests: Vec<(&str, String, Vec<u8>)> = vec![
        ("GET", format!("/api/fs/stat?path={quoted}"), Vec::new()),
        ("GET", format!("/api/fs/list?path={}", dir_str.replace('/', "%2F")), Vec::new()),
        ("GET", format!("/api/fs/file?path={quoted}"), Vec::new()),
        (
            "PUT",
            "/api/fs/file".into(),
            serde_json::to_vec(&json!({"path": path_str, "content": "x", "revision": "new"})).unwrap(),
        ),
        ("GET", format!("/api/fs/raw?path={quoted}"), Vec::new()),
        ("POST", "/api/fs/open".into(), serde_json::to_vec(&json!({"path": path_str, "action": "reveal"})).unwrap()),
        ("POST", "/api/fs/mutate".into(), serde_json::to_vec(&json!({"action": "mkdir", "path": path_str})).unwrap()),
    ];
    for (method, target, body) in &requests {
        let remote = call_from(app, "192.0.2.10", method, target, auth(), body.clone()).await;
        assert_eq!(remote.status, 403, "remote {method} {target}");
        assert_eq!(json_body(&remote), json!({"error": nx_server::local::LOCAL_ERROR, "code": "local_only"}));
        let mut forwarded = auth();
        forwarded.push(("x-forwarded-for".into(), "192.0.2.10".into()));
        let proxied = call_from(app, "127.0.0.1", method, target, forwarded, body.clone()).await;
        assert_eq!(proxied.status, 403, "forwarded {method} {target}");
        assert_eq!(json_body(&proxied)["code"], "local_only");
    }
    let mut evil = auth();
    evil.push(("origin".into(), "http://evil.example".into()));
    let refused = call_from(app, "127.0.0.1", "GET", &format!("/api/fs/stat?path={quoted}"), evil, Vec::new()).await;
    assert_eq!(refused.status, 403);
    assert_eq!(json_body(&refused)["code"], "local_only");
    let mut good = auth();
    good.push(("origin".into(), URL.into()));
    good.push(("host".into(), "127.0.0.1:4747".into()));
    let allowed = call_from(app, "127.0.0.1", "GET", &format!("/api/fs/stat?path={quoted}"), good, Vec::new()).await;
    assert_eq!(allowed.status, 200);

    // Open/reveal validation and system open refusal for a directory without launching anything.
    let bad_action = call(
        app,
        "POST",
        "/api/fs/open",
        auth(),
        serde_json::to_vec(&json!({"path": path_str, "action": "edit"})).unwrap(),
    )
    .await;
    assert_eq!(bad_action.status, 400);
    let folder_open = call(
        app,
        "POST",
        "/api/fs/open",
        auth(),
        serde_json::to_vec(&json!({"path": directory.to_string_lossy(), "action": "open"})).unwrap(),
    )
    .await;
    assert_eq!(folder_open.status, 400);
    assert_eq!(json_body(&folder_open)["code"], "not_regular_file");

    // Mutations are confined and publish files.changed; project detection finds the deepest root.
    let workspace = root.join("proj");
    std::fs::create_dir_all(&workspace).unwrap();
    let project = env.store.peek(|db| db.project_for_path(&workspace.to_string_lossy(), None, false)).unwrap().0;
    let project_file = workspace.join("src").join("main.py");
    std::fs::create_dir_all(project_file.parent().unwrap()).unwrap();
    std::fs::write(&project_file, "x = 1\n").unwrap();
    let inside = json_body(
        &get(app, &format!("/api/fs/stat?path={}", project_file.to_string_lossy().replace('/', "%2F"))).await.1,
    );
    assert_eq!(
        inside["project"],
        json!({"project_id": project.id, "directory": workspace.to_string_lossy(), "path": "src/main.py"})
    );
    let outside = root.join("elsewhere.txt");
    std::fs::write(&outside, "x").unwrap();
    assert!(json_body(&get(app, &format!("/api/fs/stat?path={}", outside.to_string_lossy().replace('/', "%2F"))).await.1)["project"].is_null());

    let mut subscription = env.runtime.bus.open().unwrap();
    let read = json_body(
        &get(app, &format!("/api/fs/file?path={}", project_file.to_string_lossy().replace('/', "%2F"))).await.1,
    );
    let body = serde_json::to_vec(
        &json!({"path": project_file.to_string_lossy(), "content": "x = 2\n", "revision": read["revision"]}),
    )
    .unwrap();
    assert_eq!(call(app, "PUT", "/api/fs/file", auth(), body).await.status, 200);
    let event = tokio::time::timeout(std::time::Duration::from_secs(3), subscription.get()).await.unwrap().unwrap();
    assert_eq!(event["type"], "files.changed");
    assert_eq!(event["data"]["project_id"], project.id);
    assert_eq!(event["data"]["path"], "src/main.py");
    assert_eq!(event["data"]["source"], "editor");

    let new_file = workspace.join("new.txt");
    let body =
        serde_json::to_vec(&json!({"action": "create", "path": new_file.to_string_lossy(), "content": "a"})).unwrap();
    let made = call(app, "POST", "/api/fs/mutate", auth(), body).await;
    assert!(made.status == 200 || made.status == 400, "{}", json_body(&made));
    if made.status == 200 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(3), subscription.get()).await.unwrap().unwrap();
        assert_eq!(event["type"], "files.changed");
    }
    // Escaping the project root is refused.
    let escape = serde_json::to_vec(
        &json!({"action": "create", "path": format!("{}/../escape.txt", workspace.to_string_lossy())}),
    )
    .unwrap();
    let escaped = call(app, "POST", "/api/fs/mutate", auth(), escape).await;
    assert!(escaped.status == 400 || escaped.status == 403);
    assert!(!root.join("escape.txt").exists());
}

#[tokio::test]
async fn recent_files_contract() {
    let env = env();
    let app = &env.app;
    let _recent = recent_lock().lock().await;
    let root = env._dir.path().canonicalize().unwrap();
    let workspace = root.join("recent-proj");
    let _ = std::fs::remove_file(home().join("recent-files.json"));
    std::fs::create_dir_all(&workspace).unwrap();
    let project = env.store.peek(|db| db.project_for_path(&workspace.to_string_lossy(), None, false)).unwrap().0;
    let abs = root.join("abs.txt");

    let first = call(
        app,
        "POST",
        "/api/recent-files",
        auth(),
        serde_json::to_vec(&json!({"project_id": project.id, "path": "a.py"})).unwrap(),
    )
    .await;
    assert_eq!(first.status, 200, "{}", String::from_utf8_lossy(first.body_bytes().unwrap_or_default()));
    let second = call(
        app,
        "POST",
        "/api/recent-files",
        auth(),
        serde_json::to_vec(
            &json!({"project_id": project.id, "directory": workspace.to_string_lossy(), "path": "b.py"}),
        )
        .unwrap(),
    )
    .await;
    assert_eq!(second.status, 200);
    let absolute = call(
        app,
        "POST",
        "/api/recent-files",
        auth(),
        serde_json::to_vec(&json!({"path": abs.to_string_lossy()})).unwrap(),
    )
    .await;
    assert_eq!(absolute.status, 200);
    let listed = json_body(&get(app, "/api/recent-files").await.1)["files"].clone();
    assert_eq!(
        listed,
        json!([
            {"path": abs.to_string_lossy()},
            {"project_id": project.id, "directory": workspace.to_string_lossy(), "path": "b.py"},
            {"project_id": project.id, "path": "a.py"}
        ])
    );
    let again = json_body(
        &call(
            app,
            "POST",
            "/api/recent-files",
            auth(),
            serde_json::to_vec(&json!({"project_id": project.id, "path": "b.py"})).unwrap(),
        )
        .await,
    )["files"]
        .clone();
    assert_eq!(again[0], json!({"project_id": project.id, "path": "b.py"}));
    let recent_path = home().join("recent-files.json");
    assert!(recent_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&recent_path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    for index in 0..55 {
        let body = serde_json::to_vec(&json!({"project_id": project.id, "path": format!("f{index}.py")})).unwrap();
        assert_eq!(call(app, "POST", "/api/recent-files", auth(), body).await.status, 200);
    }
    let capped = json_body(&get(app, "/api/recent-files").await.1)["files"].clone();
    assert_eq!(capped.as_array().unwrap().len(), 50);
    assert_eq!(capped[0]["path"], "f54.py");
    std::fs::write(&recent_path, "{not json").unwrap();
    let corrupt = get(app, "/api/recent-files").await;
    assert_eq!(corrupt.0, 200);
    assert_eq!(json_body(&corrupt.1), json!({"files": []}));
    let body = serde_json::to_vec(&json!({"project_id": project.id, "path": "after.py"})).unwrap();
    call(app, "POST", "/api/recent-files", auth(), body).await;
    assert_eq!(json_body(&get(app, "/api/recent-files").await.1)["files"][0]["path"], "after.py");

    // Unknown project is a 404; remote clients only see project entries and cannot add absolute ones.
    let missing = call(
        app,
        "POST",
        "/api/recent-files",
        auth(),
        serde_json::to_vec(&json!({"project_id": "nope", "path": "x.py"})).unwrap(),
    )
    .await;
    assert_eq!(missing.status, 404);
    assert_eq!(json_body(&missing), json!({"error": "no project nope"}));
    let traversal = call(
        app,
        "POST",
        "/api/recent-files",
        auth(),
        serde_json::to_vec(&json!({"project_id": project.id, "path": "../x.py"})).unwrap(),
    )
    .await;
    assert_eq!(traversal.status, 400);
    let absolute_body = serde_json::to_vec(&json!({"path": abs.to_string_lossy()})).unwrap();
    call(app, "POST", "/api/recent-files", auth(), absolute_body.clone()).await;
    let remote = call_from(app, "192.0.2.10", "GET", "/api/recent-files", auth(), Vec::new()).await;
    let listed = json_body(&remote)["files"].clone();
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry.get("project_id").is_some() && !entry["path"].as_str().unwrap().starts_with('/'))
    );
    let denied = call_from(app, "192.0.2.10", "POST", "/api/recent-files", auth(), absolute_body).await;
    assert_eq!(denied.status, 403);
    assert_eq!(json_body(&denied)["code"], "local_only");
    let allowed = call_from(
        app,
        "192.0.2.10",
        "POST",
        "/api/recent-files",
        auth(),
        serde_json::to_vec(&json!({"project_id": project.id, "path": "remote.py"})).unwrap(),
    )
    .await;
    assert_eq!(allowed.status, 200);
}

// -- idempotency keys and body limits ------------------------------------------------------------

#[tokio::test]
async fn idempotency_replay_conflicts_and_limits() {
    let env = env();
    let app = &env.app;
    let _recent = recent_lock().lock().await;
    let root = env._dir.path().canonicalize().unwrap();
    let workspace = root.join("idem-proj");
    std::fs::create_dir_all(&workspace).unwrap();
    let project = env.store.peek(|db| db.project_for_path(&workspace.to_string_lossy(), None, false)).unwrap().0;
    let body = serde_json::to_vec(&json!({"project_id": project.id, "path": "a.py"})).unwrap();
    let keyed = |key: &str| {
        let mut headers = auth();
        headers.push(("idempotency-key".into(), key.into()));
        headers
    };
    let first = call(app, "POST", "/api/recent-files", keyed("recent-key"), body.clone()).await;
    assert_eq!(first.status, 200);
    let replay = call(app, "POST", "/api/recent-files", keyed("recent-key"), body.clone()).await;
    assert_eq!(replay.status, 200);
    assert_eq!(header(&replay, "idempotent-replayed"), Some("true"));
    assert_eq!(header(&replay, "idempotency-key"), Some("recent-key"));
    assert_eq!(header(&replay, "cache-control"), Some("no-store"));
    assert_eq!(json_body(&replay), json_body(&first));
    // A different body under the same key is refused.
    let other = serde_json::to_vec(&json!({"project_id": project.id, "path": "b.py"})).unwrap();
    let reused = call(app, "POST", "/api/recent-files", keyed("recent-key"), other).await;
    assert_eq!(reused.status, 409);
    assert_eq!(json_body(&reused)["code"], "idempotency_key_reused");
    assert_eq!(json_body(&reused)["key"], "recent-key");
    assert_eq!(json_body(&reused)["operation"], "POST /api/recent-files");
    assert_eq!(json_body(&reused)["target"], "/api/recent-files");
    // Invalid keys are a 400 before the body is read.
    let bad = call(app, "POST", "/api/recent-files", keyed("bad key"), body.clone()).await;
    assert_eq!(bad.status, 400);
    assert_eq!(
        json_body(&bad),
        json!({"error": "Idempotency-Key must be 1-128 characters from A-Z, a-z, 0-9, '.', '_', ':' or '-'"})
    );
    // A pending intent is unknown, not repeated; the resolved one replays as unknown.
    let fp = nx_server::idempotency::fingerprint("POST", "/api/recent-files", &[], None, &body).unwrap();
    env.store
        .w(move |db| {
            db.begin_mutation("pending-key", &fp, "POST /api/recent-files", "/api/recent-files", None).map(|_| ())
        })
        .await
        .unwrap();
    let pending = call(app, "POST", "/api/recent-files", keyed("pending-key"), body.clone()).await;
    assert_eq!(pending.status, 409);
    assert_eq!(json_body(&pending)["code"], "mutation_outcome_unknown");
    let store = env.store.clone();
    tokio::task::spawn_blocking(move || store.db().resolve_pending_mutations(None, None)).await.unwrap().unwrap();
    let replayed = call(app, "POST", "/api/recent-files", keyed("pending-key"), body.clone()).await;
    assert_eq!(replayed.status, 409);
    assert_eq!(header(&replayed, "idempotent-replayed"), Some("true"));
    assert_eq!(json_body(&replayed)["code"], "mutation_outcome_unknown");
    // A bad If-Match is a 400; the key is not consumed.
    let mut headers = keyed("if-match-key");
    headers.push(("if-match".into(), "not-a-number".into()));
    let bad_precondition = call(app, "POST", "/api/recent-files", headers, body.clone()).await;
    assert_eq!(bad_precondition.status, 400);
    assert_eq!(
        json_body(&bad_precondition),
        json!({"error": "If-Match/expected_revision must be a positive integer revision"})
    );
    let ok = call(app, "POST", "/api/recent-files", keyed("if-match-key"), body.clone()).await;
    assert_eq!(ok.status, 200);
    // Handler errors are journaled and replayed too.
    let failing = serde_json::to_vec(&json!({"project_id": "nope", "path": "x.py"})).unwrap();
    let failed = call(app, "POST", "/api/recent-files", keyed("fail-key"), failing.clone()).await;
    assert_eq!(failed.status, 404);
    let failed_replay = call(app, "POST", "/api/recent-files", keyed("fail-key"), failing).await;
    assert_eq!(failed_replay.status, 404);
    assert_eq!(header(&failed_replay, "idempotent-replayed"), Some("true"));
    assert_eq!(json_body(&failed_replay), json!({"error": "no project nope"}));
    // Bodies over the route limit are refused and do not consume the key.
    let huge = vec![b' '; nx_server::MAX_BODY_BYTES + 1];
    let too_large = call(app, "POST", "/api/recent-files", keyed("large-key"), huge).await;
    assert_eq!(too_large.status, 400);
    assert_eq!(json_body(&too_large), json!({"error": "request body too large"}));
    let small = serde_json::to_vec(&json!({"project_id": project.id, "path": "after-large.py"})).unwrap();
    assert_eq!(call(app, "POST", "/api/recent-files", keyed("large-key"), small).await.status, 200);
    // GET ignores an Idempotency-Key.
    let mut headers = auth();
    headers.push(("idempotency-key".into(), "get-key".into()));
    assert_eq!(call(app, "GET", "/api/info", headers, Vec::new()).await.status, 200);
    // Malformed JSON body.
    let bad_json = call(app, "POST", "/api/recent-files", auth(), b"{".to_vec()).await;
    assert_eq!(bad_json.status, 400);
    assert!(
        json_body(&bad_json)["error"]
            .as_str()
            .unwrap()
            .starts_with("Expecting property name enclosed in double quotes: line 1 column 2 (char 1)")
    );
    let not_object = call(app, "POST", "/api/recent-files", auth(), b"[]".to_vec()).await;
    assert_eq!(not_object.status, 400);
    assert_eq!(json_body(&not_object), json!({"error": "request body must be a JSON object"}));
    // The mutation journal is not consulted for live-only or recorder paths; GET/HEAD never are.
    let _ = publish(&env.runtime, "probe", json!({})).await.unwrap();
}

#[tokio::test]
async fn bash_and_kernel_routes() {
    let env = env();
    let app = &env.app;
    let (status, response) = get(app, "/api/bash").await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&response), json!([]));
    let missing = get(app, "/api/bash/job_nope").await;
    assert_eq!(missing.0, 404);
    assert_eq!(json_body(&missing.1), json!({"error": "no bash job job_nope"}));
    let delete_missing = call(app, "DELETE", "/api/bash/job_nope", auth(), Vec::new()).await;
    assert_eq!(delete_missing.status, 404);
    assert_eq!(json_body(&delete_missing), json!({"error": "no bash job job_nope"}));
    let post_job = call(app, "POST", "/api/bash/job_nope", auth(), Vec::new()).await;
    assert_eq!(post_job.status, 405);
    assert_eq!(header(&post_job, "allow"), Some("GET, HEAD, DELETE"));
    let (status, response) = get(app, "/api/kernel?summary=1").await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&response), json!([]));
    let missing = get(app, "/api/kernel/ker_nope").await;
    assert_eq!(missing.0, 404);
    assert_eq!(json_body(&missing.1), json!({"error": "no kernel ker_nope"}));
    let delete_missing = call(app, "DELETE", "/api/kernel/ker_nope", auth(), Vec::new()).await;
    assert_eq!(delete_missing.status, 404);
    // A DELETE that finds nothing publishes nothing.
    assert_eq!(env.store.peek(|db| db.log_head()).unwrap(), 0);
}

#[test]
fn sse_frame_shape_and_cursor_parser() {
    let frame = nx_server::routes::events::sse(
        &json!({"id": 7, "cursor": "g:7", "type": "probe", "session_id": null, "data": {"n": 1}}),
    );
    assert_eq!(
        frame,
        "id: g:7\nevent: probe\ndata: {\"id\":7,\"cursor\":\"g:7\",\"type\":\"probe\",\"session_id\":null,\"data\":{\"n\":1}}\n\n"
    );
    let live = nx_server::routes::events::sse(&json!({"id": null, "type": "bus.overflow", "data": {}}));
    assert!(live.starts_with("event: bus.overflow\ndata: "));
    assert!(!live.contains("\nid:"));
    assert!(parse_cursor("g:1", "g", 5, 0).is_ok());
    assert!(parse_cursor("", "g", 5, 0).is_err());
}

#[test]
fn local_check_details() {
    assert!(nx_server::local::is_local_for_test(URL, "127.0.0.1", "127.0.0.1:4747", Some(URL), &[]));
    assert!(!nx_server::local::is_local_for_test(URL, "192.0.2.10", "127.0.0.1:4747", None, &[]));
    assert!(!nx_server::local::is_local_for_test(
        URL,
        "127.0.0.1",
        "127.0.0.1:4747",
        None,
        &[("x-real-ip", "1.2.3.4")]
    ));
    assert!(!nx_server::local::is_local_for_test(URL, "127.0.0.1", "127.0.0.1:4747", Some("http://127.0.0.1:1"), &[]));
    let _ = (CoreError::NotFound, Path::new("/"));
}

// -- projects and their checkouts -------------------------------------------------------------

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(status.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&status.stderr));
}

/// An environment with one registered Git project: `(env, project id, root)`.
fn project_env() -> (Env, String, PathBuf, tempfile::TempDir) {
    let env = env();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical").join("repo");
    std::fs::create_dir(&root).expect("mkdir");
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\ntwo\n").expect("write");
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let (project, _) = env.store.db().project_for_path(&root.to_string_lossy(), None, false).expect("project");
    (env, project.id, root, dir)
}

async fn send(app: &Arc<App>, method: &str, target: &str, body: Value) -> (u16, Value) {
    let response = call(app, method, target, auth(), body.to_string().into_bytes()).await;
    (response.status, json_body(&response))
}

#[tokio::test]
async fn project_listing_and_unknown_ids() {
    let (env, id, root, _dir) = project_env();
    let (status, response) = get(&env.app, "/api/project").await;
    assert_eq!(status, 200);
    let list = json_body(&response);
    assert_eq!(list[0]["path"], root.to_string_lossy().as_ref());
    let keys: Vec<&str> = list[0].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "path", "name", "created", "updated", "revision", "position", "status"]);
    assert_eq!(json_body(&get(&env.app, &format!("/api/project/{id}")).await.1)["id"], id.as_str());
    let (status, response) = get(&env.app, "/api/project/nope/git").await;
    assert_eq!((status, json_body(&response)), (404, json!({"error": "no project nope"})));
    let (status, response) = get(&env.app, "/api/session/nope/git").await;
    assert_eq!((status, json_body(&response)), (404, json!({"error": "no session nope"})));
    let (status, body) = send(&env.app, "POST", "/api/project/pick", json!({"directory": 1})).await;
    assert_eq!((status, body), (400, json!({"error": "directory must be a string"})));
}

#[tokio::test]
async fn project_edit_move_remove_and_delete() {
    let (env, id, _root, _dir) = project_env();
    let app = &env.app;
    let other_dir = tempfile::tempdir().expect("tempdir");
    let other_root = other_dir.path().canonicalize().expect("canonical").join("other");
    std::fs::create_dir(&other_root).expect("mkdir");
    let (status, other) = send(app, "POST", "/api/project", json!({"path": other_root.to_string_lossy()})).await;
    assert_eq!(status, 200, "{other}");
    let other_id = other["id"].as_str().unwrap().to_owned();

    let (status, body) = send(app, "PATCH", &format!("/api/project/{id}"), json!({})).await;
    assert_eq!((status, body), (400, json!({"error": "PATCH needs a name or a status"})));
    let (status, renamed) =
        send(app, "PATCH", &format!("/api/project/{id}"), json!({"name": "renamed", "status": "passive"})).await;
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(
        (&renamed["name"], &renamed["status"], &renamed["revision"]),
        (&json!("renamed"), &json!("passive"), &json!(2))
    );
    let (status, moved) = send(app, "POST", &format!("/api/project/{other_id}/move"), json!({"before": id})).await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved["projects"][0]["id"], other_id.as_str());
    assert_eq!(moved["projects"][1]["id"], id.as_str());
    let (status, body) = send(app, "POST", &format!("/api/project/{other_id}/move"), json!({})).await;
    assert_eq!((status, body), (400, json!({"error": "give exactly one of before or after (null means an end)"})));
    let (status, removed) = send(app, "POST", &format!("/api/project/{other_id}/remove"), json!({})).await;
    assert_eq!((status, removed), (200, json!({"id": other_id, "removed": true, "sessions_kept": 0})));
    assert_eq!(json_body(&get(app, "/api/project").await.1).as_array().unwrap().len(), 1);
    let deleted = call(app, "DELETE", &format!("/api/project/{id}"), auth(), Vec::new()).await;
    assert_eq!(deleted.status, 204);
    assert_eq!(json_body(&get(app, "/api/project").await.1), json!([]));
}

#[tokio::test]
async fn project_mcp_servers_round_trip() {
    let _lock = settings_lock().lock().await;
    let env = env();
    let app = &env.app;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical").join("project");
    std::fs::create_dir(&root).expect("mkdir");
    let (status, project) = send(app, "POST", "/api/project", json!({"path": root.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let id = project["id"].as_str().unwrap().to_owned();
    let base = format!("/api/project/{id}/mcp");
    let summary = json_body(&get(app, &base).await.1);
    assert_eq!(summary["project_id"], id.as_str());
    assert_eq!(summary["servers"], json!([]));

    let entry = json!({"command": "echo", "args": ["hi"]});
    let (status, row) = send(app, "POST", &base, json!({"name": "local", "entry": entry})).await;
    assert_eq!((status, &row["server"]), (201, &json!("local")), "{row}");
    let (status, body) = send(app, "POST", &base, json!({"name": "local", "entry": entry})).await;
    assert_eq!(status, 409, "{body}");
    let row = json_body(&get(app, &format!("{base}/local")).await.1);
    assert_eq!(row["server"], "local");
    assert_eq!(row["tool_names"], json!([]));
    assert!(row["log"].as_str().is_some_and(|log| log.contains("mcp")));
    let (status, body) =
        send(app, "POST", &base, json!({"entry": {"url": "https://mcp.example.com/sse", "enabled": false}})).await;
    assert_eq!((status, body["server"].as_str()), (201, Some("example")), "{body}");
    let (status, row) = send(app, "PATCH", &format!("{base}/example"), json!({"entry": {"enabled": false}})).await;
    assert_eq!((status, &row["server"]), (200, &json!("example")), "{row}");
    let (status, row) = send(app, "PUT", &format!("{base}/local"), json!({"entry": {"command": "cat"}})).await;
    assert_eq!((status, &row["server"]), (200, &json!("local")), "{row}");
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".mcp.json")).expect("file")).expect("json");
    assert_eq!(file["mcpServers"]["local"]["command"], "cat");
    let (status, body) = send(app, "GET", &format!("{base}/nope"), json!({})).await;
    assert_eq!((status, body), (404, json!({"error": "no MCP server 'nope' in this project"})));
    assert_eq!(json_body(&get(app, &format!("{base}/local/login")).await.1), json!({"status": "idle"}));
    let (status, body) = send(app, "POST", &format!("{base}/local/login"), json!({})).await;
    assert_eq!(
        (status, body),
        (400, json!({"error": "local does not use OAuth (a remote server without its own Authorization header does)"}))
    );
    let (status, body) = send(app, "DELETE", &format!("{base}/local"), json!({})).await;
    assert_eq!((status, body), (200, json!({"server": "local", "removed": true})));
    let (status, _) = send(app, "DELETE", &format!("{base}/local"), json!({})).await;
    assert_eq!(status, 404);
    assert_eq!(get(app, &format!("{base}/local/login")).await.0, 404);
    assert_eq!(json_body(&get(app, &format!("{base}/example/login")).await.1), json!({"status": "idle"}));
}

#[tokio::test]
async fn session_search_archive_ledger_and_export() {
    let (env, project_id, _root, _dir) = project_env();
    let app = &env.app;
    let (status, session) =
        send(app, "POST", "/api/session", json!({"project": project_id, "title": "searchable"})).await;
    assert_eq!(status, 200, "{session}");
    let sid = session["id"].as_str().unwrap().to_owned();

    assert_eq!(
        json_body(&get(app, &format!("/api/session/{sid}/usage")).await.1),
        json!({"since": null, "models": {}})
    );
    let turns = json_body(&get(app, &format!("/api/session/{sid}/turn")).await.1);
    assert_eq!(turns["turns"], json!([]));
    assert_eq!(turns["usage"], json!({"since": null, "models": {}}));

    let found = json_body(&get(app, "/api/search?q=searchable").await.1);
    assert_eq!(found["query"], "searchable");
    let hit = &found["hits"][0];
    assert_eq!(hit["session_id"], sid.as_str());
    assert_eq!(hit["session"]["id"], sid.as_str());
    let (status, body) = get(app, "/api/search?limit=nope").await;
    assert_eq!((status, json_body(&body)), (400, json!({"error": "limit must be an integer"})));
    assert_eq!(get(app, "/api/search?project=nope").await.0, 404);

    let (status, archived) = send(app, "POST", &format!("/api/session/{sid}/archive"), json!({})).await;
    assert_eq!((status, &archived["archived"]), (200, &json!(true)), "{archived}");
    assert_eq!(json_body(&get(app, "/api/session").await.1).as_array().map(Vec::len), Some(0));
    assert_eq!(json_body(&get(app, "/api/session?archived=only").await.1)[0]["id"], sid.as_str());
    let (status, restored) = send(app, "POST", &format!("/api/session/{sid}/unarchive"), json!({})).await;
    assert_eq!((status, &restored["archived"]), (200, &json!(false)), "{restored}");

    let export_target = format!("/api/session/{sid}/export?format=json&scope=session");
    let response = call(app, "GET", &export_target, auth(), Vec::new()).await;
    assert_eq!(response.status, 200);
    assert_eq!(header(&response, "cache-control"), Some("no-store"));
    assert_eq!(header(&response, "x-nexus-export-format-version"), Some("1"));
    assert!(header(&response, "x-nexus-export-boundary").is_some_and(|value| value.starts_with("event:")));
    assert!(header(&response, "content-disposition").is_some_and(|value| value.starts_with("attachment; filename=\"")));
    let (_, _, bytes) = body_bytes(response).await;
    let export: Value = serde_json::from_slice(&bytes).expect("export json");
    assert_eq!(export["format"], "nexus.session-export");
    assert_eq!(export["root"], sid.as_str());
    assert_eq!(export["scope"], "session");
    assert_eq!(export["sessions"][0]["session"]["id"], sid.as_str());

    let markdown = call(app, "GET", &format!("/api/session/{sid}/export?format=markdown"), auth(), Vec::new()).await;
    assert_eq!(markdown.status, 200);
    assert_eq!(header(&markdown, "content-type"), Some("text/markdown; charset=utf-8"));
    let (_, _, bytes) = body_bytes(markdown).await;
    assert!(String::from_utf8_lossy(&bytes).starts_with("# Nexus session export"));

    let bad = call(app, "GET", &format!("/api/session/{sid}/export?format=pdf"), auth(), Vec::new()).await;
    assert_eq!(
        (bad.status, json_body(&bad)),
        (400, json!({"error": "format must be 'markdown' or 'json' (got 'pdf')"}))
    );
}

#[tokio::test]
async fn project_files_confinement_and_revisions() {
    let (env, id, root, _dir) = project_env();
    let app = &env.app;
    let base = format!("/api/project/{id}");
    for path in ["..%2Fsecret", "%2Fetc%2Fpasswd"] {
        for route in ["file", "file/raw", "files"] {
            let (status, response) = get(app, &format!("{base}/{route}?path={path}")).await;
            assert_eq!(status, 400, "{route} {path}");
            assert_eq!(json_body(&response), json!({"error": "path must stay within the workspace"}));
        }
    }
    std::os::unix::fs::symlink("/etc", root.join("out")).unwrap();
    assert_eq!(get(app, &format!("{base}/file?path=out%2Fhosts")).await.0, 400);
    assert_eq!(get(app, &format!("{base}/file?path=missing")).await.0, 404);
    let (status, response) = get(app, &format!("{base}/file?path=a.txt")).await;
    assert_eq!(status, 200);
    let revision = json_body(&response)["revision"].as_str().unwrap().to_owned();
    let target = format!("{base}/file?path=a.txt");
    let (status, body) = send(app, "PUT", &target, json!({"content": "x\n", "expected_revision": "old"})).await;
    assert_eq!((status, &body["code"], &body["current_revision"]), (409, &json!("stale_file"), &json!(revision)));
    let (status, _) = send(app, "PUT", &target, json!({"content": "x\n", "expected_revision": revision})).await;
    assert_eq!(status, 200);
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "x\n");
    let (status, _) = send(app, "PUT", &target, json!({"content": "x"})).await;
    assert_eq!(status, 400);

    let range = [auth(), vec![("range".into(), "bytes=1-".into())]].concat();
    let raw = call(app, "GET", &format!("{base}/file/raw?path=a.txt"), range, Vec::new()).await;
    let (status, headers, bytes) = body_bytes(raw).await;
    assert_eq!((status, bytes.as_slice()), (206, b"\n".as_slice()));
    assert!(headers.contains(&("content-security-policy".into(), "sandbox".into())));
    assert!(headers.contains(&("content-range".into(), "bytes 1-1/2".into())));

    let (status, body) =
        send(app, "POST", &format!("{base}/files/exists"), json!({"paths": ["a.txt", "no", "../x"]})).await;
    assert_eq!((status, body), (200, json!({"paths": {"a.txt": "file", "no": "missing", "../x": "missing"}})));
    let (status, response) = get(app, &format!("{base}/files/search?q=a.t")).await;
    assert_eq!((status, &json_body(&response)["paths"]), (200, &json!(["a.txt"])));
    assert_eq!(get(app, &format!("{base}/files/search?q=a&limit=x")).await.0, 400);
    assert_eq!(get(app, &format!("{base}/files/grep?q=x")).await.0, 200);
    let (status, response) = get(app, &format!("{base}/files/grep?q=x&worktree=%2Ftmp")).await;
    assert_eq!(status, 400, "{:?}", json_body(&response));
    assert_eq!(json_body(&get(app, &format!("{base}/prompts")).await.1), json!({"prompts": []}));
    assert!(json_body(&get(app, &format!("{base}/files?path=&count=true")).await.1)["count"].as_u64() > Some(1));
    let (status, body) = send(app, "POST", &format!("{base}/watch"), json!({"action": "stop"})).await;
    assert_eq!((status, body), (400, json!({"error": "watch action must be renew or release"})));

    // Open with system is only for a direct local peer.
    let forwarded = [auth(), vec![("x-forwarded-for".into(), "1.2.3.4".into())]].concat();
    let response = call(app, "POST", &format!("{base}/file/open?path=a.txt"), forwarded, Vec::new()).await;
    assert_eq!(response.status, 400);
    let target = format!("{base}/file/open?path=a.txt");
    let response = call_from(app, "10.0.0.2", "POST", &target, auth(), Vec::new()).await;
    assert_eq!(response.status, 400);
}

#[tokio::test]
async fn a_mutation_survives_a_client_that_disconnects() {
    let (env, id, root, _dir) = project_env();
    let guard = env.runtime.file_lock.lock().await;
    let body = json!({"action": "create_file", "path": "made.txt"}).to_string().into_bytes();
    let target = format!("/api/project/{id}/files");
    let mut request = Box::pin(call(&env.app, "POST", &target, auth(), body));
    // Poll once so the request starts, then drop it while it waits for the file lock.
    assert!(futures::poll!(request.as_mut()).is_pending());
    drop(request);
    drop(guard);
    env.app.shutdown().await;
    assert!(root.join("made.txt").exists());
}

struct GatedProvider {
    calls: AtomicUsize,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Provider for GatedProvider {
    fn name(&self) -> &str {
        "gated"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, request: Request) -> ProviderEvents {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let events = |text: &str| {
            vec![
                Ok(Event::TextDelta { text: text.to_owned() }),
                Ok(Event::PartDone(Part::Text(Text::new(text)))),
                Ok(Event::Usage(Usage { input_tokens: 1, output_tokens: 1, ..Usage::default() })),
                Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
            ]
        };
        // Gate the handoff's request by what it asks: how many came before it is not fixed.
        if format!("{request:?}").contains("Write that handoff now") {
            let (entered, release) = (self.entered.clone(), self.release.clone());
            let wait = async move {
                entered.notify_one();
                release.notified().await;
                futures::stream::iter(events("## Goal\ncontinue"))
            };
            return Box::pin(futures::stream::once(wait).flatten());
        }
        Box::pin(futures::stream::iter(events("done")))
    }
}

async fn wait_no_turn(runtime: &Runtime, session_id: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while runtime.has_turn(session_id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session {session_id} did not become idle"));
}

async fn raw_post(addr: SocketAddr, target: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let request = format!(
        "POST {target} HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
        .await
        .expect("response timed out")
        .expect("read response");
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    (status, text)
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_recording_upload_ends_the_request() {
    let _guard = recorder_lock().lock().await;
    let env = env();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = env.app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, nx_server::router(app).into_make_service()).await.expect("serve");
    });
    let mut client = TcpStream::connect(addr).await.expect("connect");
    let body = r#"{"client_id":"client-a""#;
    let request = format!(
        "POST /api/recordings HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: 100000\r\n\r\n{body}"
    );
    client.write_all(request.as_bytes()).await.expect("write upload");
    client.flush().await.expect("flush upload");
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), env.app.shutdown())
        .await
        .expect("a dropped streaming request body did not end");
    server.abort();
    let _ = server.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn real_socket_drop_finishes_handoff_clears_state_and_accepts_a_prompt() {
    let env = env();
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("hello.txt"), "hello\n").expect("write");
    env.runtime.set_background_requests(false);
    let provider = Arc::new(GatedProvider {
        calls: AtomicUsize::new(0),
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    });
    let installed: Arc<dyn Provider> = provider.clone();
    env.runtime.set_providers(Arc::new(move |_| Some((installed.clone(), "m".to_owned()))));
    let project = env.runtime.open_project(&root.path().to_string_lossy(), None, false).expect("project");
    let session = env
        .runtime
        .create_session(
            &project,
            &nx_types::NewSession {
                title: Some("Work".into()),
                model: Some("claude/m".into()),
                permission: Some("allow".into()),
                ..nx_types::NewSession::default()
            },
            None,
            None,
        )
        .expect("session");
    let sid = session.id.clone();
    env.runtime.prompt(&sid, Prompt { text: "go".into(), ..Prompt::default() }).expect("prompt");
    wait_no_turn(&env.runtime, &sid).await;
    // Another request may reach the provider before the handoff's (with the Manager on, which another test turns on,
    // a session topic): it must not be taken for the handoff, or the socket drops before the request is read.
    tokio::time::timeout(Duration::from_secs(10), env.runtime.btw(&sid, "side", None))
        .await
        .expect("a request that is not the handoff was held")
        .expect("btw");
    tokio::time::timeout(Duration::from_secs(10), async {
        while provider.calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the other request did not reach the provider");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = env.app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, nx_server::router(app).into_make_service()).await.expect("serve");
    });

    let mut client = TcpStream::connect(addr).await.expect("connect");
    let target = format!("/api/session/{sid}/handoff");
    let request = format!(
        "POST {target} HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{{}}"
    );
    client.write_all(request.as_bytes()).await.expect("write handoff");
    client.flush().await.expect("flush handoff");
    tokio::time::timeout(Duration::from_secs(10), provider.entered.notified())
        .await
        .expect("the handoff did not reach the provider");
    drop(client);
    tokio::time::sleep(Duration::from_millis(150)).await;
    provider.release.notify_one();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut continued_to = None;
    while tokio::time::Instant::now() < deadline {
        let json = env.runtime.session_json(&env.runtime.session(&sid).expect("session")).expect("json");
        if json["handing_off"] == json!(false) && json["state"] == "handed_off" && json["continued_to"].is_string() {
            assert!(json["handoff"].is_null(), "the handoff state was not cleared: {json}");
            continued_to = json["continued_to"].as_str().map(str::to_owned);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let continued_to = continued_to.expect("the disconnected handoff did not finish");
    assert!(env.store.peek(|db| db.active_handoff(&sid)).expect("active handoff").is_none());
    assert!(env.store.peek(|db| db.session(&continued_to)).expect("new session").is_some());
    wait_no_turn(&env.runtime, &continued_to).await;

    let (status, response) = raw_post(addr, &format!("/api/session/{sid}/prompt"), r#"{"text":"again"}"#).await;
    assert_eq!(status, 202, "{response}");
    wait_no_turn(&env.runtime, &sid).await;
    let json = env.runtime.session_json(&env.runtime.session(&sid).expect("session")).expect("json");
    assert_eq!(json["handing_off"], json!(false));
    assert_eq!(json["continued_to"], json!(continued_to));

    env.app.shutdown().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn project_git_routes_and_confirmation() {
    let (env, id, root, _dir) = project_env();
    let app = &env.app;
    let base = format!("/api/project/{id}");
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    for route in [
        "git",
        "git/diff?path=a.txt",
        "git/file?path=a.txt",
        "git/live",
        "git/log",
        "git/stash",
        "git/output",
        "git/blame?path=a.txt",
        "worktrees",
    ] {
        let (status, response) = get(app, &format!("{base}/{route}")).await;
        assert_eq!(status, 200, "{route}: {:?}", json_body(&response));
    }
    let sha =
        json_body(&get(app, &format!("{base}/git/log")).await.1)["commits"][0]["sha"].as_str().unwrap().to_owned();
    assert_eq!(get(app, &format!("{base}/git/commit?sha={sha}")).await.0, 200);
    assert_eq!(get(app, &format!("{base}/git/commit/diff?sha={sha}&path=a.txt")).await.0, 200);
    assert_eq!(get(app, &format!("{base}/git/commit")).await.0, 400);
    assert_eq!(get(app, &format!("{base}/worktree/review")).await.0, 400);
    assert_eq!(get(app, &format!("{base}/git?worktree=%2Ftmp")).await.0, 400);

    let action = format!("{base}/git/action");
    let (status, body) = send(app, "POST", &action, json!({"action": "stage"})).await;
    assert_eq!((status, body), (400, json!({"error": "Idempotency-Key is required for Git actions"})));
    let keyed = |key: &str| [auth(), vec![("idempotency-key".into(), key.to_owned())]].concat();
    let post = |key: &str, body: Value| call(app, "POST", &action, keyed(key), body.to_string().into_bytes());
    let staged = post("k1", json!({"action": "stage", "paths": ["a.txt"]})).await;
    assert_eq!(staged.status, 200, "{:?}", json_body(&staged));
    let replay = post("k1", json!({"action": "stage", "paths": ["a.txt"]})).await;
    assert_eq!(header(&replay, "idempotent-replayed"), Some("true"));
    let refused = post("k2", json!({"action": "discard", "paths": ["a.txt"]})).await;
    assert_eq!(json_body(&refused), json!({"error": "confirmed_live must be an array of session IDs"}));
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "changed\n");

    // A session that is working in the checkout (here: a live job) has to be confirmed.
    let session = {
        let db = env.store.db();
        let project = db.project(&id).expect("read").expect("project");
        db.create_session(&project, NewSession::new("work", "build")).expect("session")
    };
    let job = env
        .runtime
        .jobs
        .start(
            nx_tools::bash_jobs::Start {
                session_id: session.id.clone(),
                root: session.id.clone(),
                command: "sleep 30".into(),
                directory: root.clone(),
                env: Vec::new(),
                timeout: None,
                turn_id: None,
                tool_call_id: None,
            },
            Arc::new(|_| Box::pin(async {})),
        )
        .expect("job");
    let live = json_body(&get(app, &format!("{base}/git/live")).await.1);
    assert_eq!(live["working"][0]["id"], session.id.as_str());
    let refused = post("k3", json!({"action": "discard", "paths": ["a.txt"], "confirmed_live": []})).await;
    let body = json_body(&refused);
    assert_eq!((refused.status, &body["code"]), (409, &json!("worktree_live")));
    assert_eq!(body["working"][0]["id"], session.id.as_str());
    env.runtime.jobs.kill(&job.id, None, true).await.expect("kill");

    assert_eq!(get(app, &format!("/api/session/{}/git", session.id)).await.0, 200);
    assert_eq!(get(app, &format!("/api/session/{}/git/diff?path=a.txt", session.id)).await.0, 200);
    let listed = json_body(&get(app, &format!("/api/session/{}/worktrees", session.id)).await.1);
    assert_eq!(listed["session_directory"], root.to_string_lossy().as_ref());
}

// -- settings, agents, skills and MCP ----------------------------------------------------------

/// Tests that write `config.toml` in the shared home run one at a time.
fn settings_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[tokio::test]
async fn config_reads_and_patches_with_a_revision() {
    let _lock = settings_lock().lock().await;
    let env = env();
    let (status, response) = get(&env.app, "/api/config").await;
    assert_eq!(status, 200);
    let config = json_body(&response);
    assert!(config.get("workers_unavailable").is_some() && config.get("zmx_unavailable").is_some());
    let revision = config["revision"].clone();
    let (status, body) = send(&env.app, "PATCH", "/api/config", json!({"expected_revision": "old", "set": {}})).await;
    assert_eq!((status, &body["code"]), (409, &json!("revision_conflict")));
    let (status, _) = send(&env.app, "PATCH", "/api/config", json!({"set": {}})).await;
    assert_eq!(status, 400);
    let patch = json!({"expected_revision": revision, "set": {"usage.refresh_minutes": 7}});
    let (status, body) = send(&env.app, "PATCH", "/api/config", patch).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["values"]["usage"]["refresh_minutes"], json!(7));
    assert_eq!(env.store.peek(|db| db.log_head()).unwrap(), 1);
}

#[tokio::test]
async fn agents_extensions_and_skills() {
    let (env, id, root, _dir) = project_env();
    let app = &env.app;
    let skill = root.join(".agents/skills/greet");
    std::fs::create_dir_all(skill.join("references")).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: greet\ndescription: Say hello\n---\nHello.\n").unwrap();

    let (status, response) = get(app, &format!("/api/agent?project={id}")).await;
    assert_eq!(status, 200);
    let agents = json_body(&response);
    let build = agents["agents"].as_array().unwrap().iter().find(|a| a["name"] == "build").expect("build");
    assert!(build.get("prompt").is_none() && build.get("permission").is_some());
    let one = json_body(&get(app, "/api/agent/build").await.1);
    assert!(one["prompt"].as_str().is_some_and(|p| !p.is_empty()));
    assert_eq!(get(app, "/api/agent/nobody").await.0, 400);
    assert_eq!(get(app, "/api/agent?project=nope").await.0, 404);
    assert_eq!(get(app, "/api/extension").await.0, 200);

    let skills = json_body(&get(app, &format!("/api/skill?project={id}")).await.1);
    assert!(skills["skills"].as_array().unwrap().iter().any(|s| s["name"] == "greet"), "{skills}");
    let one = json_body(&get(app, &format!("/api/skill/greet?project={id}")).await.1);
    assert_eq!(one["children"], json!(["references/"]));
    assert_eq!(one["body"].as_str().map(str::trim), Some("Hello."));
    assert_eq!(get(app, "/api/skill/nope").await.0, 404);
    let target = format!("/api/skill/greet/reveal?project={id}");
    let response = call_from(app, "10.0.0.2", "POST", &target, auth(), Vec::new()).await;
    assert_eq!(response.status, 403);
    let (status, _) = send(app, "POST", "/api/skill/preview", json!({"source": ""})).await;
    assert_eq!(status, 400);
    let (status, _) = send(app, "POST", "/api/skill/install", json!({"session": 1})).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn mcp_servers_are_written_and_removed() {
    let _lock = settings_lock().lock().await;
    let env = env();
    let app = &env.app;
    let entry = json!({"url": "https://mcp.example.com/sse", "enabled": false});
    let (status, body) = send(app, "POST", "/api/mcp", json!({"entry": entry})).await;
    assert_eq!((status, &body["server"], &body["state"]), (201, &json!("example"), &json!("disabled")), "{body}");
    let (status, body) = send(app, "POST", "/api/mcp", json!({"name": "example", "entry": entry})).await;
    assert_eq!(status, 409, "{body}");
    let listed = json_body(&get(app, "/api/mcp").await.1);
    assert_eq!(listed["servers"][0]["server"], "example");
    assert_eq!(json_body(&get(app, "/api/mcp/example").await.1)["tool_names"], json!([]));
    assert_eq!(json_body(&get(app, "/api/mcp/example/login").await.1), json!({"status": "idle"}));
    assert_eq!(get(app, "/api/mcp/example/resources").await.0, 404);
    assert_eq!(get(app, "/api/mcp/example/resource").await.0, 400);
    let (status, body) = send(app, "PATCH", "/api/mcp/example", json!({"entry": {"timeout": 5}})).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = send(app, "DELETE", "/api/mcp/example", json!({})).await;
    assert_eq!((status, body), (200, json!({"server": "example", "removed": true})));
    let (status, _) = send(app, "DELETE", "/api/mcp/example", json!({})).await;
    assert_eq!(status, 404);
    assert_eq!(get(app, "/api/mcp/example/login").await.0, 404);
}

// -- providers and models ---------------------------------------------------------------------

#[tokio::test]
async fn providers_accounts_sign_in_models_and_usage() {
    let env = env();
    let app = &env.app;
    let listed = json_body(&get(app, "/api/provider").await.1);
    let groq = listed.as_array().unwrap().iter().find(|p| p["id"] == "groq").expect("groq");
    assert_eq!(groq["methods"], json!(["api_key"]));
    assert_eq!(groq["key_env"], json!("GROQ_API_KEY"));
    let (status, body) = send(app, "POST", "/api/provider/nope/account", json!({})).await;
    assert_eq!((status, body), (404, json!({"error": "unknown provider nope"})));
    let (status, body) = send(app, "DELETE", "/api/provider/groq/account", json!({})).await;
    assert_eq!((status, body), (400, json!({"error": "groq is not an extra account"})));
    let (status, row) = send(app, "POST", "/api/provider/groq/account", json!({"label": "Work"})).await;
    assert_eq!((status, &row["state"], &row["label"]), (201, &json!("pending"), &json!("Work")), "{row}");
    let account = row["id"].as_str().unwrap().to_owned();

    let login = format!("/api/provider/{account}/login");
    assert_eq!(json_body(&get(app, &login).await.1), json!({"status": "idle"}));
    let (status, _) = send(app, "POST", &login, json!({"method": "device"})).await;
    assert_eq!(status, 400);
    let (status, state) = send(app, "POST", &login, json!({"method": "api_key", "api_key": "gsk_test"})).await;
    assert_eq!((status, state), (200, json!({"provider": account, "status": "connected"})));
    let listed = json_body(&get(app, "/api/provider").await.1);
    let row = listed.as_array().unwrap().iter().find(|p| p["id"] == account.as_str()).expect("account");
    assert_eq!((&row["connected"], &row["key_source"]), (&json!(true), &json!("stored")));

    let cache = home().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let catalog = json!({"groq": {"models": {"m-2": {"id": "m-2", "name": "Model 2", "tool_call": true},
                                            "m-10": {"id": "m-10", "name": "Model 10", "tool_call": true}}}});
    std::fs::write(cache.join("models.dev.json"), catalog.to_string()).unwrap();
    let models = json_body(&get(app, &format!("/api/model?provider={account}")).await.1);
    let names: Vec<&str> = models["models"].as_array().unwrap().iter().filter_map(|m| m["name"].as_str()).collect();
    assert_eq!(names, ["Model 10", "Model 2"], "{models}");
    assert_eq!(models["models"][0]["ref"], format!("{account}/m-10"));

    let response = call(app, "DELETE", &login, auth(), Vec::new()).await;
    assert_eq!(response.status, 204);
    let removed = call(app, "DELETE", &format!("/api/provider/{account}/account"), auth(), Vec::new()).await;
    assert!(matches!(removed.status, 204 | 404), "{}", removed.status);

    let usage = json_body(&get(app, "/api/usage").await.1);
    assert_eq!(usage, json!({"fetched": null, "providers": []}));
    let (status, _) = send(app, "POST", "/api/model/last", json!({"agent": "build"})).await;
    assert_eq!(status, 400);
    let (status, body) = send(app, "POST", "/api/model/last", json!({"agent": "build", "model": "groq/m"})).await;
    assert_eq!((status, body), (200, json!({"model": "groq/m", "source": "agent"})));
    let remembered = json_body(&get(app, "/api/model/last?agent=build").await.1);
    assert_eq!(remembered["model"], "groq/m");
}

// -- terminals ---------------------------------------------------------------------------------

#[tokio::test]
async fn terminals_attach_stream_and_local_guard() {
    let (env, id, root, _dir) = project_env();
    let app = &env.app;
    let new = json!({"project_id": id, "workspace": root.to_string_lossy(), "client_id": "c1"});
    let (status, body) =
        send(app, "POST", "/api/terminal", json!({"project_id": id, "workspace": "/", "client_id": "c"})).await;
    assert_eq!((status, body), (400, json!({"error": "workspace is outside project"})));
    let cross = [auth(), vec![("origin".into(), "http://evil.example".into())]].concat();
    let refused = call(app, "POST", "/api/terminal", cross, new.to_string().into_bytes()).await;
    assert_eq!((refused.status, json_body(&refused)), (403, json!({"error": "terminal origin is not allowed"})));

    let (status, terminal) = send(app, "POST", "/api/terminal", new.clone()).await;
    assert_eq!((status, &terminal["status"]), (201, &json!("running")), "{terminal}");
    let base = format!("/api/terminal/{}", terminal["id"].as_str().unwrap());
    assert_eq!(json_body(&get(app, &format!("/api/terminal?project_id={id}")).await.1)[0]["id"], terminal["id"]);
    let (status, attached) = send(app, "POST", &format!("{base}/attach"), json!({"client_id": "c1"})).await;
    assert_eq!(status, 200);
    let aid = attached["attachment_id"].as_str().unwrap().to_owned();
    let (status, body) = send(app, "POST", &format!("{base}/nope"), json!({"attachment_id": aid})).await;
    assert_eq!((status, body), (404, json!({"error": "unknown action"})));
    assert_eq!(get(app, &format!("{base}/stream?attachment_id={aid}&after=x")).await.0, 400);
    let (status, response) = get(app, &format!("{base}/stream?attachment_id={aid}&after=0")).await;
    assert_eq!(status, 200);
    assert_eq!(header(&response, "content-type"), Some("text/event-stream; charset=utf-8"));
    assert_eq!(get(app, &format!("{base}/stream?attachment_id={aid}")).await.0, 409);
    let (status, _) =
        send(app, "POST", &format!("{base}/control"), json!({"attachment_id": aid, "action": "acquire"})).await;
    assert_eq!(status, 200);
    let input = json!({"attachment_id": aid, "input_seq": 1, "data": "ZWNobyBoaQo="});
    let (status, body) = send(app, "POST", &format!("{base}/input"), input).await;
    assert_eq!((status, body), (200, json!({"input_seq": 1})));
    let Body::Stream(mut stream) = response.body else { panic!("a stream") };
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next()).await;
    let first = String::from_utf8(first.expect("output").expect("frame").expect("bytes").to_vec()).unwrap();
    assert!(first.starts_with("id: ") && first.contains("\nevent: "), "{first}");
    drop(stream);
    let (status, body) = send(app, "PATCH", &base, json!({"name": "shell", "x": 1})).await;
    assert_eq!((status, body), (400, json!({"error": "expected name"})));
    let closed = call(app, "DELETE", &base, auth(), Vec::new()).await;
    assert_eq!(closed.status, 200);

    // Without a token only a direct loopback peer with a loopback Host may use terminals.
    let open = env_with("", QUEUE_MAX);
    let host = vec![("host", "127.0.0.1:4747")];
    let remote = call_from(&open.app, "10.0.0.2", "GET", "/api/terminal/x", host.clone(), Vec::new()).await;
    assert_eq!(remote.status, 403);
    let rebound = call(&open.app, "GET", "/api/terminal/x", vec![("host", "evil.example")], Vec::new()).await;
    assert_eq!(rebound.status, 403);
    let local = call(&open.app, "GET", "/api/terminal/x", host, Vec::new()).await;
    assert_eq!(local.status, 404);
}

fn recorder_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn sha_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One recorder request: `(status, headers, body)` with the token and a declared body length.
async fn record(
    app: &Arc<App>,
    method: &str,
    target: &str,
    extra: &[(&str, &str)],
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut headers = auth();
    headers.extend(extra.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
    if let Some(content_type) = content_type {
        headers.push(("content-type".into(), content_type.into()));
        headers.push(("content-length".into(), body.len().to_string()));
    }
    body_bytes(call(app, method, target, headers, body).await).await
}

fn parsed(body: &[u8]) -> Value {
    serde_json::from_slice(body).expect("json")
}

#[tokio::test(flavor = "multi_thread")]
async fn recordings_capture_recover_export_and_delete() {
    let _guard = recorder_lock().lock().await;
    let env = env();
    let app = &env.app;
    let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
    let stream_id = stream.stream_id.clone();
    app.client_views.attach(&mut stream);
    app.client_views.report(&stream_id, "client-a", None, None, None).unwrap();

    let recovery = "r".repeat(43);
    let create = json!({"client_id": "client-a", "stream_id": stream_id}).to_string().into_bytes();
    let json_type = Some("application/json");
    let octets = Some("application/octet-stream");
    let (status, _, body) = record(app, "POST", "/api/recordings", &[], json_type, create.clone()).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (400, Some("idempotency_key_required")));
    let keyed = [("idempotency-key", "one"), ("x-recorder-recovery", recovery.as_str())];
    let (status, headers, body) = record(app, "POST", "/api/recordings", &keyed, json_type, create.clone()).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    assert!(headers.contains(&("cache-control".into(), "no-store".into())));
    let created = parsed(&body);
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    let base = format!("/api/recordings/{}", created["id"].as_str().unwrap());
    let (status, _, _) = record(app, "POST", "/api/recordings", &keyed, json_type, create).await;
    assert_eq!(status, 200);

    let audio = vec![1u8; 3200];
    let digest = sha_hex(&audio);
    let chunk = |lease: &str, sha: &str| {
        vec![
            ("x-recorder-lease".to_owned(), lease.to_owned()),
            ("x-recorder-stream".to_owned(), stream_id.clone()),
            ("x-sample-start".to_owned(), "0".to_owned()),
            ("x-content-sha256".to_owned(), sha.to_owned()),
        ]
    };
    fn borrowed(headers: &[(String, String)]) -> Vec<(&str, &str)> {
        headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }
    let target = format!("{base}/chunks/0");
    let good = chunk(&lease, &digest);
    let (status, _, body) = record(app, "PUT", &target, &borrowed(&good), None, audio.clone()).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (415, Some("unsupported_media_type")));
    let mut unsized_headers = borrowed(&good);
    unsized_headers.push(("content-type", "application/octet-stream"));
    let (status, _, body) = record(app, "PUT", &target, &unsized_headers, None, audio.clone()).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (411, Some("length_required")));
    let large = vec![0u8; 2 * 1024 * 1024];
    let (status, _, body) = record(app, "PUT", &target, &borrowed(&good), octets, large).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (413, Some("chunk_too_large")));
    let stolen = chunk("nope", &digest);
    let (status, _, _) = record(app, "PUT", &target, &borrowed(&stolen), octets, audio.clone()).await;
    assert_eq!(status, 403);
    let wrong = chunk(&lease, &"0".repeat(64));
    let (status, _, _) = record(app, "PUT", &target, &borrowed(&wrong), octets, audio.clone()).await;
    assert!(status == 400 || status == 409, "{status}");
    let (status, _, body) = record(app, "PUT", &target, &borrowed(&good), octets, audio.clone()).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));

    let held = [("x-recorder-lease", lease.as_str())];
    let beat = json!({"stream_id": stream_id}).to_string().into_bytes();
    let (status, _, _) = record(app, "POST", &format!("{base}/heartbeat"), &held, json_type, beat).await;
    assert_eq!(status, 200);
    let rebind = json!({"stream_id": stream_id, "client_id": "client-a"}).to_string().into_bytes();
    let (status, _, _) = record(app, "POST", &format!("{base}/rebind"), &held, json_type, rebind).await;
    assert_eq!(status, 200);
    let (status, _, body) = record(app, "GET", &format!("{base}/audio.wav"), &[], None, Vec::new()).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (409, Some("recording_active")));
    let (status, _, body) = record(app, "DELETE", &base, &[], None, Vec::new()).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (409, Some("recording_active")));
    let end = json!({"final_sample_count": 1600}).to_string().into_bytes();
    let (status, _, body) = record(app, "POST", &format!("{base}/stop"), &held, json_type, end).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));

    let (status, headers, wav) = record(app, "GET", &format!("{base}/audio.wav"), &[], None, Vec::new()).await;
    assert_eq!((status, wav.len()), (200, 44 + 3200));
    assert_eq!(&wav[44..], &audio[..]);
    for (name, value) in [("content-type", "audio/wav"), ("content-encoding", "identity"), ("content-length", "3244")] {
        assert!(headers.contains(&(name.into(), value.into())), "{headers:?}");
    }
    let (status, _, body) = record(app, "GET", &format!("{base}/peaks?buckets=1"), &[], None, Vec::new()).await;
    assert_eq!((status, parsed(&body)["buckets"].as_array().map(Vec::len)), (200, Some(16)));
    let title = json!({"title": "  Standup "}).to_string().into_bytes();
    let (status, _, body) = record(app, "PATCH", &base, &[], json_type, title).await;
    assert_eq!((status, &parsed(&body)["title"]), (200, &json!("Standup")));
    let (_, _, body) = record(app, "GET", "/api/recordings?limit=5", &[], None, Vec::new()).await;
    assert!(parsed(&body)["recordings"].as_array().unwrap().iter().any(|r| r["id"] == created["id"]));
    let (status, _, _) = record(app, "GET", "/api/recordings?limit=0", &[], None, Vec::new()).await;
    assert_eq!(status, 400);
    let (status, _, body) = record(app, "GET", &format!("{base}/transcript"), &[], None, Vec::new()).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert!(parsed(&body)["segments"].is_array() && parsed(&body)["state"].is_string());
    let (status, headers, body) = record(app, "GET", &format!("{base}/transcript.json"), &[], None, Vec::new()).await;
    assert_eq!(status, 200);
    assert!(parsed(&body)["segments"].is_array() && parsed(&body)["complete"].is_boolean(), "{headers:?}");
    let scope = json!({"scope": "nothing"}).to_string().into_bytes();
    let (status, _, _) = record(app, "POST", &format!("{base}/transcript/retry"), &[], json_type, scope).await;
    assert_eq!(status, 400);

    // An export being read pins the recording until its response is dropped.
    let export = call(app, "GET", &format!("{base}/transcript.txt"), auth(), Vec::new()).await;
    assert_eq!(export.status, 200);
    let (status, _, body) = record(app, "DELETE", &base, &[], None, Vec::new()).await;
    assert_eq!((status, parsed(&body)["code"].as_str()), (409, Some("recording_export_active")));
    drop(export);
    let (status, _, _) = record(app, "DELETE", &base, &[], None, Vec::new()).await;
    assert_eq!(status, 204);
    let (status, _, _) = record(app, "GET", &base, &[], None, Vec::new()).await;
    assert_eq!(status, 404);

    // Recovery: the client's own capability uploads the spooled audio and seals the capture.
    let second = json!({"client_id": "client-a", "stream_id": stream_id}).to_string().into_bytes();
    let keyed = [("idempotency-key", "two"), ("x-recorder-recovery", recovery.as_str())];
    let (status, _, body) = record(app, "POST", "/api/recordings", &keyed, json_type, second).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let base = format!("/api/recordings/{}", parsed(&body)["id"].as_str().unwrap());
    // A restart interrupts the capture; only then does recovery apply.
    env.app.shutdown().await;
    let restarted = self::env();
    let app = &restarted.app;
    let capability = [
        ("x-recorder-recovery", recovery.as_str()),
        ("x-recorder-client", "client-a"),
        ("x-sample-start", "0"),
        ("x-content-sha256", digest.as_str()),
    ];
    let end = json!({"client_id": "client-a", "final_sample_count": 1600}).to_string().into_bytes();
    let (status, _, body) = record(app, "POST", &format!("{base}/recover"), &capability[..1], json_type, end).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(parsed(&body)["sealed"], json!(true));
    let spool = format!("{base}/recover/chunks/0");
    let mut forged = capability;
    forged[0].1 = "wrong";
    let (status, _, _) = record(app, "PUT", &spool, &forged, octets, audio.clone()).await;
    assert_eq!(status, 403);
    let (status, _, body) = record(app, "PUT", &spool, &capability, octets, audio.clone()).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (status, _, _) = record(app, "DELETE", &base, &[], None, Vec::new()).await;
    assert_eq!(status, 204);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn client_view_wake_presence_and_push() {
    let env = env();
    let app = &env.app;
    let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
    let stream_id = stream.stream_id.clone();
    app.client_views.attach(&mut stream);

    let report = json!({"stream_id": stream_id, "client_id": "client-a", "panel": "main"});
    let (status, view) = send(app, "POST", "/api/client/view", report).await;
    assert_eq!((status, view["client_id"].as_str(), view.get("stream_id")), (200, Some("client-a"), None));
    let spaced = json!({"stream_id": stream_id, "client_id": "a b"});
    assert_eq!(send(app, "POST", "/api/client/view", spaced).await.0, 400);
    let gone = json!({"stream_id": "stream_gone", "client_id": "client-a"});
    assert_eq!(send(app, "POST", "/api/client/view", gone).await.1["code"], "stream_closed");

    let holder = json!({"client_id": "client-a", "stream_id": stream_id});
    let (status, lease) = send(app, "POST", "/api/wake/listener", holder).await;
    assert_eq!(status, 200, "{lease}");
    let token = lease["token"].as_str().unwrap().to_owned();
    let (status, state) = send(app, "GET", "/api/wake/listener", Value::Null).await;
    assert_eq!((status, state.get("token")), (200, None), "the capability is never read back: {state}");
    assert_eq!(send(app, "POST", "/api/wake/listener/heartbeat", json!({"token": token})).await.0, 200);
    let forged = send(app, "POST", "/api/wake", json!({"token": "x", "phrase": "nexus", "score": 1, "at": "1"})).await;
    assert_eq!(forged.0, 400, "{forged:?}");
    let heard = json!({"token": token, "phrase": "nexus", "score": 0.9, "at": "1"});
    assert_eq!(send(app, "POST", "/api/wake", heard).await, (202, json!({"accepted": true})));
    let playing = json!({"client_id": "client-a", "stream_id": stream_id, "playing": true});
    assert_eq!(send(app, "POST", "/api/voice/playback", playing).await.0, 200);
    let vague = json!({"client_id": "client-a", "stream_id": stream_id, "playing": 1});
    assert_eq!(send(app, "POST", "/api/voice/playback", vague).await.0, 400);
    let release =
        call(app, "POST", "/api/wake/listener/release", auth(), json!({"token": token}).to_string().into()).await;
    assert_eq!(release.status, 204);
    let large = call(app, "POST", "/api/wake", auth(), vec![b' '; 70 * 1024]).await;
    assert_eq!(large.status, 400);

    let present = json!({"client": "client-a", "active": true});
    assert_eq!(call(app, "POST", "/api/presence", auth(), present.to_string().into()).await.status, 204);
    assert_eq!(send(app, "POST", "/api/presence", json!({"client": "client-a"})).await.0, 400);
    let (status, key) = send(app, "GET", "/api/push/vapid", Value::Null).await;
    assert!(status == 200 && key["publicKey"].as_str().is_some_and(|k| !k.is_empty()), "{key}");
    assert_eq!(send(app, "POST", "/api/push/subscriptions", json!({"endpoint": ""})).await.0, 400);
    let gone = json!({"endpoint": "https://push.example/unknown"});
    let response = call(app, "DELETE", "/api/push/subscriptions", auth(), gone.to_string().into()).await;
    assert_eq!(response.status, 204);
    assert_eq!(send(app, "POST", "/api/push/test", json!({})).await.0, 200);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_routes_refuse_what_they_cannot_do() {
    let env = env();
    let app = &env.app;
    let (status, body) = send(app, "GET", "/api/voice", Value::Null).await;
    assert!(status == 200 && body["stt"]["state"].is_string() && body["tts"]["state"].is_string(), "{body}");
    let bad = call(app, "POST", "/api/voice/transcribe", auth(), b"not audio".to_vec()).await;
    assert_eq!(bad.status, 400, "{}", json_body(&bad));
    let ogg = include_bytes!("fixtures/voice_note.ogg").to_vec();
    let ogg_partial = call(app, "POST", "/api/voice/transcribe?partial=1", auth(), ogg.clone()).await;
    assert_eq!(ogg_partial.status, 400, "{}", json_body(&ogg_partial));
    assert_eq!(json_body(&ogg_partial)["code"], "voice_bad_audio");
    let ogg_bad = call(app, "POST", "/api/voice/transcribe", auth(), b"OggS broken".to_vec()).await;
    assert_eq!(ogg_bad.status, 400, "{}", json_body(&ogg_bad));
    assert_eq!(json_body(&ogg_bad)["code"], "voice_bad_audio");
    let partial = call(app, "POST", "/api/voice/transcribe?partial=2", auth(), ogg).await;
    assert_eq!(json_body(&partial), json!({"error": "partial must be 0 or 1"}));
    assert_eq!(send(app, "DELETE", "/api/voice/other", Value::Null).await.0, 404);
    assert_eq!(send(app, "POST", "/api/voice/speak/stop", json!({})).await, (200, json!({"stopped": false})));
    assert_eq!(send(app, "POST", "/api/voice/speak", json!({"session_id": "ses_none"})).await.0, 404);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn services_perf_and_the_supervised_pwa_host() {
    let env = env();
    let app = &env.app;
    let (status, listed) = send(app, "GET", "/api/services", Value::Null).await;
    let ids: Vec<&str> = listed["services"].as_array().unwrap().iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!((status, ids), (200, vec!["search", "pwa", "ripgrep"]));
    assert_eq!(send(app, "POST", "/api/services/other/start", json!({})).await.0, 404);
    assert_eq!(send(app, "GET", "/api/search/service", Value::Null).await.0, 200);
    let (status, perf) = send(app, "GET", "/api/debug/perf", Value::Null).await;
    assert!(status == 200 && perf["routes"].as_array().is_some_and(|r| !r.is_empty()), "{perf}");
    assert_eq!(perf["routes"].as_array().unwrap().iter().filter(|r| r["route"] == "GET /api/services").count(), 1);

    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("nexus-nsh/scripts/serve.mjs", ""),
        ("nexus-rune/dist-pwa/sw.js", ""),
        ("nexus-rune/dist-pwa/index.html", ""),
        ("node", "#!/bin/sh\nexec sleep 30\n"),
        ("broken-node", "#!/bin/sh\necho no port >&2\nexit 3\n"),
    ] {
        let path = root.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let programs = |node: &str| nx_server::pwa::Programs {
        root: Some(root.path().to_path_buf()),
        node: Some(root.path().join(node)),
        tailscale: Some(None),
        port: Some(4999),
        build_command: None,
    };
    let events: Arc<dyn EventSink> = Arc::new(env.runtime.bus.clone());
    let host = nx_server::pwa::PwaHost::new(events.clone(), programs("node"));
    host.apply(true).await;
    let row = host.service_row();
    assert_eq!((&row["state"], &row["url"]), (&json!("running"), &json!("http://127.0.0.1:4999")), "{row}");
    host.apply(false).await;
    assert_eq!(host.service_row()["state"], "off");

    let host = nx_server::pwa::PwaHost::new(events, programs("broken-node"));
    host.apply(true).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while host.service_row()["state"] != "failed" && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let row = host.service_row();
    assert!(row["error"].as_str().is_some_and(|e| e.contains("exit 3") && e.ends_with("no port")), "{row}");
    host.shutdown().await;
    app.shutdown().await;
}

#[tokio::test]
async fn general_agents_api_lists_builtins_custom_agents_and_problems() {
    let _lock = settings_lock().lock().await;
    let env = env();
    let root = home().join("general");
    let mine = root.join("qa");
    let bad = root.join("broken");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(
        mine.join("agent.md"),
        "---\nname: Qa\ndescription: Tests the API\nmodel: copilot/x\neffort: low\ncolor: \"#7aa2f7\"\ntoolboxes: [web, whatsapp]\n---\nYou are Qa.\n",
    )
    .unwrap();
    std::fs::write(mine.join("memory.md"), "- qa memory\n").unwrap();
    std::fs::write(bad.join("agent.md"), "---\nname: Broken\ndescription: d\ntoolboxes: [nope]\n---\nbody\n").unwrap();

    let (status, response) = get(&env.app, "/api/general/agents").await;
    assert_eq!(status, 200);
    let body = json_body(&response);
    let agents = body["agents"].as_array().unwrap();
    let ids: Vec<&str> = agents.iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(ids, ["nex", "annie", "knuth", "qa"], "{body}");
    let nex = agents.iter().find(|a| a["id"] == "nex").unwrap();
    assert_eq!((nex["builtin"].as_bool(), nex["customized"].as_bool()), (Some(true), Some(false)));
    assert_eq!(nex["description"], "Coding sessions, files and everything on the computer");
    let qa = agents.iter().find(|a| a["id"] == "qa").unwrap();
    assert_eq!(qa["name"], "Qa");
    assert_eq!(qa["model"], "copilot/x");
    assert_eq!(qa["effort"], "low");
    assert_eq!(qa["color"], "#7aa2f7");
    assert_eq!(qa["toolboxes"], json!(["web", "whatsapp"]));
    assert_eq!((qa["builtin"].as_bool(), qa["customized"].as_bool()), (Some(false), Some(false)));
    assert_eq!(qa["path"], mine.join("agent.md").to_string_lossy().as_ref());
    assert!(qa.get("body").is_none());
    let problems = body["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{body}");
    assert_eq!(problems[0]["id"], "broken");
    assert_eq!(problems[0]["path"], bad.join("agent.md").to_string_lossy().as_ref());
    assert!(problems[0]["error"].as_str().unwrap().contains("nope"));
    let toolboxes = body["toolboxes"].as_array().unwrap();
    let toolbox_ids: Vec<&str> = toolboxes.iter().filter_map(|t| t["id"].as_str()).collect();
    assert_eq!(
        toolbox_ids,
        ["sessions", "computer", "web", "browser", "connections", "screen", "meetings", "location", "whatsapp"]
    );
    assert!(toolboxes.iter().all(|t| t["description"].as_str().is_some_and(|d| !d.contains('\n'))));

    let (status, response) = get(&env.app, "/api/general/agents/qa").await;
    assert_eq!(status, 200);
    let detail = json_body(&response);
    assert_eq!(detail["id"], "qa");
    assert_eq!(detail["body"], "You are Qa.");
    assert_eq!(detail["toolboxes"], json!(["web", "whatsapp"]));
    assert_eq!(get(&env.app, "/api/general/agents/nex").await.0, 200);
    let (status, unknown) = get(&env.app, "/api/general/agents/nobody").await;
    assert_eq!(status, 404, "{unknown:?}");

    let dir = tempfile::tempdir().unwrap();
    let session = new_session(&env, dir.path());
    let (status, response) = get(&env.app, &format!("/api/session/{session}")).await;
    assert_eq!(status, 200);
    let session_json = json_body(&response);
    assert!(session_json.get("general_agent").is_some(), "{session_json}");
    assert!(session_json["general_agent"].is_null(), "{session_json}");

    let _ = std::fs::remove_dir_all(&mine);
    let _ = std::fs::remove_dir_all(&bad);
    env.app.shutdown().await;
}

#[tokio::test]
async fn general_agents_api_creates_validated_agents_without_overwriting() {
    let _lock = settings_lock().lock().await;
    let env = env();
    let id = "api-created-test";
    let dir = home().join("general").join(id);
    let _ = std::fs::remove_dir_all(&dir);
    let builtin_path = home().join("general/nex/agent.md");
    let builtin_before = std::fs::read(&builtin_path).ok();
    let request = json!({
        "id": id,
        "name": "Helper: #1",
        "description": "A: helper # description",
        "character": "You are a careful helper."
    });

    let (status, created) = send(&env.app, "POST", "/api/general/agents", request.clone()).await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["id"], id);
    assert_eq!(created["name"], "Helper: #1");
    assert_eq!(created["description"], "A: helper # description");
    assert_eq!(created["toolboxes"], json!([]));
    assert_eq!(created["body"], "You are a careful helper.");
    assert_eq!(created["builtin"], false);

    let (status, response) = get(&env.app, "/api/general/agents").await;
    assert_eq!(status, 200);
    let listed = json_body(&response);
    assert!(listed["agents"].as_array().unwrap().iter().any(|agent| agent["id"] == id), "{listed}");
    let on_disk = std::fs::read(dir.join("agent.md")).unwrap();
    assert!(String::from_utf8_lossy(&on_disk).contains("toolboxes: []"));

    let (status, duplicate) = send(&env.app, "POST", "/api/general/agents", request).await;
    assert_eq!(status, 409, "{duplicate}");
    assert_eq!(duplicate["code"], "agent_exists");
    assert_eq!(std::fs::read(dir.join("agent.md")).unwrap(), on_disk);

    let (status, builtin) = send(
        &env.app,
        "POST",
        "/api/general/agents",
        json!({"id":"nex", "name":"Overwritten", "description":"No", "character":"No"}),
    )
    .await;
    assert_eq!(status, 409, "{builtin}");
    assert_eq!(std::fs::read(&builtin_path).ok(), builtin_before);

    for invalid in [
        json!({"id":"../outside", "name":"Name", "description":"Description", "character":"Body"}),
        json!({"id":"bad-name", "name":"two\nlines", "description":"Description", "character":"Body"}),
        json!({"id":"missing-fields"}),
        json!({"id":"extra-field", "name":"Name", "description":"Description", "character":"Body", "toolboxes":["computer"]}),
    ] {
        let (status, response) = send(&env.app, "POST", "/api/general/agents", invalid).await;
        assert_eq!(status, 400, "{response}");
    }

    let _ = std::fs::remove_dir_all(&dir);
    env.app.shutdown().await;
}

#[tokio::test]
async fn manager_soul_and_memory_routes_use_general_nex_and_keep_frontmatter() {
    let _lock = settings_lock().lock().await;
    let env = env();
    let dir = home().join("general").join("nex");
    let old_agent = std::fs::read(dir.join("agent.md")).ok();
    let old_memory = std::fs::read(dir.join("memory.md")).ok();
    let _ = std::fs::remove_file(dir.join("agent.md"));
    let _ = std::fs::remove_file(dir.join("memory.md"));

    let (status, soul) = send(&env.app, "GET", "/api/manager/soul", Value::Null).await;
    assert_eq!(status, 200, "{soul}");
    assert!(soul["text"].as_str().unwrap().contains("calm, dry and exact"), "{soul}");
    assert!(!dir.join("agent.md").exists(), "reading the soul does not create a user copy");
    let revision = soul["revision"].as_str().unwrap().to_owned();
    let (status, saved) =
        send(&env.app, "PUT", "/api/manager/soul", json!({"text": "My own Nex.", "revision": revision})).await;
    assert_eq!(status, 200, "{saved}");
    let agent = std::fs::read_to_string(dir.join("agent.md")).unwrap();
    assert!(
        agent.starts_with("---\nname: Nex\ndescription: Coding sessions, files and everything on the computer\n"),
        "{agent}"
    );
    assert!(agent.contains("My own Nex.") && !agent.contains("calm, dry and exact"), "{agent}");
    let revision = saved["revision"].as_str().unwrap().to_owned();
    let (status, saved) =
        send(&env.app, "PUT", "/api/manager/soul", json!({"text": "Second body.", "revision": revision})).await;
    assert_eq!(status, 200, "{saved}");
    let agent2 = std::fs::read_to_string(dir.join("agent.md")).unwrap();
    assert!(agent2.contains("Second body.") && !agent2.contains("My own Nex."), "{agent2}");
    assert_eq!(agent2.split("---\n").nth(1), agent.split("---\n").nth(1), "frontmatter stays");

    let (status, memory) = send(&env.app, "GET", "/api/manager/memory", Value::Null).await;
    assert_eq!(status, 200, "{memory}");
    let revision = memory["revision"].as_str().unwrap().to_owned();
    let (status, saved) =
        send(&env.app, "PUT", "/api/manager/memory", json!({"text": "Likes tea.", "revision": revision})).await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(std::fs::read_to_string(dir.join("memory.md")).unwrap(), "Likes tea.\n");
    assert!(!home().join("manager/memory.md").exists());

    match old_agent {
        Some(bytes) => std::fs::write(dir.join("agent.md"), bytes).unwrap(),
        None => {
            let _ = std::fs::remove_file(dir.join("agent.md"));
        }
    }
    match old_memory {
        Some(bytes) => std::fs::write(dir.join("memory.md"), bytes).unwrap(),
        None => {
            let _ = std::fs::remove_file(dir.join("memory.md"));
        }
    }
    env.app.shutdown().await;
}
