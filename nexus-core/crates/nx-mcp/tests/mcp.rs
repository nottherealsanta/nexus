//! Local stdio and HTTP servers, project files and entry parsing.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use nx_mcp::config::{ServerConfig, name_from_url, parse};
use nx_mcp::manager::{McpManager, Publish};
use nx_mcp::oauth::Logins;
use nx_mcp::project::ProjectMcp;
use nx_mcp::{oauth_store, project_edit};
use nx_types::McpApi;
use serde_json::{Value, json};

#[path = "cases/config.rs"]
mod config_cases;
#[path = "cases/lifecycle.rs"]
mod lifecycle;
#[path = "cases/protocol.rs"]
mod protocol;
#[path = "cases/sdk.rs"]
mod sdk;

static HOME: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    // The credential file is only used in a private home.
    let private = <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700);
    std::fs::set_permissions(dir.path(), private).unwrap();
    // SAFETY: every test forces this before it reads the environment.
    unsafe {
        std::env::set_var("NEXUS10_HOME", dir.path());
        std::env::set_var("HOME_SECRET", "not for servers");
    }
    dir
});

type Events = Arc<Mutex<Vec<(String, Value)>>>;

fn publisher() -> (Publish, Events) {
    let events = Events::default();
    let sink = events.clone();
    (Arc::new(move |kind, data| sink.lock().unwrap().push((kind.to_string(), data))), events)
}

fn kinds(events: &Events) -> Vec<String> {
    events.lock().unwrap().iter().map(|e| e.0.clone()).collect()
}

fn manager(servers: Value) -> (Arc<McpManager>, Events) {
    LazyLock::force(&HOME);
    let (publish, events) = publisher();
    let text = servers.to_string();
    let manager = McpManager::new(publish, Box::new(move || servers.clone()), Box::new(move || text.clone()));
    (manager, events)
}

fn stdio() -> Value {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stdio_server.py");
    json!({"command": "python3", "args": [script], "env": {"GREETING": "hi "}})
}

#[tokio::test]
async fn a_stdio_server_connects_lazily_calls_and_dies_without_failing_the_caller() {
    let (manager, events) =
        manager(json!({"t": stdio(), "bad": {"nope": 1}, "off": {"command": "x", "disabled": true}}));
    assert_eq!(manager.names(true), ["t"]);
    assert_eq!(manager.status()[0]["state"], "disabled");
    assert!(kinds(&events).is_empty(), "nothing starts before it is needed");

    let found = manager.search("echo text", &["t".into()], None, 5).await;
    assert_eq!(found.matches[0].name(), "t/echo");
    assert_eq!((found.total, found.errors.len()), (3, 0));
    assert_eq!(manager.approval_of("t/echo"), ("mcp__t__echo".into(), true));
    assert!(!manager.approval_of("t/count").1);
    let listing = McpApi::listing(&*manager, &McpApi::listing_rows(&*manager, &["t".into()]), false, 2);
    assert!(listing.contains("t (3 tools): Test  server") && listing.starts_with("<untrusted-mcp-data>"));

    let save = |_: &str, _: &str, kind: &str| Ok::<_, String>(format!("art_{kind}"));
    let (text, is_error) = manager.call_tool("t/echo", json!({"text": "yo"}), Some(&save)).await.unwrap();
    assert!(!is_error && text.contains("yo hi False"), "{text}");
    assert!(text.contains("[image result (image/png, 3 bytes) saved as artifact art_image]"));
    assert!(manager.call_tool("t/count", json!({"n": 2}), None).await.unwrap().0.contains("\"n\": 2"));
    let error = manager.call_tool("t/count", json!({"n": "x"}), None).await.unwrap_err();
    assert!(error.0.starts_with("t/count failed: RuntimeError: Invalid structured content"), "{error}");
    assert_eq!(manager.resources("t").await.unwrap()[0]["uri"], "mem://a");
    assert!(manager.prompts("t").await.unwrap_err().0.contains("Method not found"));

    let error = manager.call_tool("t/die", json!({}), None).await.unwrap_err();
    assert!(error.0.starts_with("server t is unavailable: "), "{error}");
    assert!(manager.connect_all(&["t".into()]).await["t"].is_string(), "backs off after a failure");
    assert_eq!(manager.restart("t").await.unwrap()["state"], "connected");
    manager.close().await;
    let seen = kinds(&events);
    assert!(seen.contains(&"mcp.failed".into()) && seen.contains(&"mcp.disconnected".into()), "{seen:?}");
    assert!(std::fs::read_to_string(manager.log_path("t")).unwrap().contains("starting"));
}

#[tokio::test]
async fn a_server_that_cannot_start_says_why() {
    let (manager, _) = manager(json!({"gone": {"command": "/no/such/server"}}));
    let result = McpApi::connect_all(&*manager, vec!["gone".into(), "other".into()]).await.unwrap();
    assert!(result["gone"].as_str().unwrap().contains("FileNotFoundError"));
    assert_eq!(result["other"], "no MCP server named 'other'");
}

// -- HTTP, SSE and OAuth ------------------------------------------------------

#[derive(Clone)]
struct Server {
    base: String,
    refreshed: Arc<Mutex<u32>>,
}

async fn rpc(headers: HeaderMap, State(server): State<Server>, Json(request): Json<Value>) -> Response {
    let token = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !token.starts_with("Bearer good") {
        let challenge = format!("Bearer resource_metadata=\"{}/meta\"", server.base);
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, challenge)]).into_response();
    }
    let Some(id) = request.get("id") else { return StatusCode::ACCEPTED.into_response() };
    let result = match request["method"].as_str().unwrap() {
        "initialize" => json!({"protocolVersion": "2025-11-25", "capabilities": {}, "serverInfo": {}}),
        "tools/list" => json!({"tools": [{"name": "who", "inputSchema": {"type": "object"}}]}),
        _ => json!({"content": [{"type": "text", "text": token}]}),
    };
    let message = json!({"jsonrpc": "2.0", "id": id, "result": result});
    // Calls answer as an event stream, the rest as JSON.
    if request["method"] == "tools/call" {
        let body = format!("event: message\ndata: {message}\n\n");
        return ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response();
    }
    ([("mcp-session-id", "s")], Json(message)).into_response()
}

async fn token(State(server): State<Server>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let field = |name: &str| form.iter().find(|f| f.0 == name).map(|f| f.1.clone()).unwrap_or_default();
    let access = if field("grant_type") == "refresh_token" {
        *server.refreshed.lock().unwrap() += 1;
        "good-refreshed"
    } else {
        assert!(!field("code_verifier").is_empty() && field("code") == "c");
        "good"
    };
    Json(json!({"access_token": access, "token_type": "Bearer", "expires_in": 3600, "refresh_token": "r"}))
        .into_response()
}

async fn serve() -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = Server { base: base.clone(), refreshed: Default::default() };
    let meta = base.clone();
    let authorization = base.clone();
    let app = Router::new()
        .route("/mcp", post(rpc).delete(|| async { StatusCode::OK }))
        .route("/meta", get(move || async move { Json(json!({"authorization_servers": [meta]})) }))
        .route(
            "/.well-known/oauth-authorization-server",
            get(move || async move {
                Json(json!({"issuer": authorization.clone(), "authorization_response_iss_parameter_supported": true,
                    "authorization_endpoint": format!("{authorization}/authorize"),
                    "token_endpoint": format!("{authorization}/token"),
                    "registration_endpoint": format!("{authorization}/register")}))
            }),
        )
        .route("/register", post(|| async { Json(json!({"client_id": "cid"})) }))
        .route("/token", post(token))
        .with_state(server.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    server
}

#[tokio::test]
async fn a_remote_server_with_its_own_header_connects_and_a_wrong_one_fails() {
    let server = serve().await;
    let url = format!("{}/mcp", server.base);
    let (manager, _) = manager(json!({
        "good": {"url": url, "headers": {"Authorization": "Bearer good"}},
        "wrong": {"url": url, "headers": {"Authorization": "Bearer no"}},
    }));
    let (text, _) = {
        manager.connect_all(&["good".into()]).await;
        manager.call_tool("good/who", json!({}), None).await.unwrap()
    };
    assert!(text.contains("Bearer good"));
    let failed = manager.connect_all(&["wrong".into()]).await;
    assert!(failed["wrong"].as_str().unwrap().contains("401"), "{failed:?}");
    assert!(manager.status()[1].get("auth").is_none());
    manager.close().await;
}

#[tokio::test]
async fn oauth_signs_in_stores_tokens_privately_and_refreshes_them() {
    let server = serve().await;
    let (manager, _) = manager(json!({"o": {"url": format!("{}/mcp", server.base)}}));
    let failed = manager.connect_all(&["o".into()]).await;
    assert!(failed["o"].as_str().unwrap().contains("sign-in required"), "{failed:?}");
    assert_eq!(manager.status()[0]["auth"], "required");

    let (publish, events) = publisher();
    let (urls, mut url) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (dones, mut done) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let logins = Logins::new(move |kind, data: Value| {
        if let Some(link) = data["verification_uri"].as_str() {
            let _ = urls.send(link.to_string());
        } else {
            let _ = dones.send(data.clone());
        }
        publish(kind, data);
    });
    let config: ServerConfig = manager.config_for("o").unwrap();
    logins.start("global", config.clone(), Default::default(), Box::new(|| Box::pin(async {})));
    let link = tokio::select! {
        link = url.recv() => reqwest::Url::parse(&link.unwrap()).unwrap(),
        state = done.recv() => panic!("sign-in ended early: {state:?}"),
    };
    let query: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
    assert_eq!(query["code_challenge_method"], "S256");
    let callback = format!("{}?code=c&state={}&iss={}", query["redirect_uri"], query["state"], server.base);
    assert!(reqwest::get(callback).await.unwrap().text().await.unwrap().contains("Signed in"));
    assert_eq!(done.recv().await.unwrap()["status"], "signed_in");
    assert!(kinds(&events).contains(&"mcp.login".into()));
    let auth = HOME.path().join("auth.json");
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&auth).unwrap().permissions()) & 0o777,
        0o600
    );
    assert!(oauth_store::signed_in("global", &config));

    let expired = serde_json::Map::from_iter([("expires_at".to_string(), json!(1.0))]);
    oauth_store::update(&oauth_store::key("global", &config), expired).unwrap();
    assert_eq!(manager.restart("o").await.unwrap()["auth"], "signed_in");
    let (text, _) = manager.call_tool("o/who", json!({}), None).await.unwrap();
    assert!(text.contains("good-refreshed"));
    assert_eq!(*server.refreshed.lock().unwrap(), 1);
    oauth_store::forget_server("global", "o").unwrap();
    assert!(!oauth_store::signed_in("global", &config));
    manager.close().await;
}

#[tokio::test]
async fn the_older_sse_transport_answers_on_its_event_stream() {
    type Sender = tokio::sync::mpsc::UnboundedSender<String>;
    let stream: Arc<Mutex<Option<Sender>>> = Default::default();
    let (open, post_to) = (stream.clone(), stream);
    let app = Router::new()
        .route(
            "/sse",
            get(move || async move {
                let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<String>();
                sender.send("event: endpoint\ndata: /messages\n\n".into()).unwrap();
                *open.lock().unwrap() = Some(sender);
                let events = futures::stream::unfold(receiver, |mut r| async move {
                    r.recv().await.map(|m| (Ok::<_, std::convert::Infallible>(m), r))
                });
                ([(header::CONTENT_TYPE, "text/event-stream")], axum::body::Body::from_stream(events))
            }),
        )
        .route(
            "/messages",
            post(move |Json(request): Json<Value>| async move {
                if let Some(id) = request.get("id") {
                    let result = match request["method"].as_str().unwrap() {
                        "initialize" => Some(json!({"protocolVersion": "2024-11-05", "capabilities": {},
                            "serverInfo": {"name": "s", "version": "1"}})),
                        "tools/list" => Some(json!({"tools": [{"name": "who"}]})),
                        "tools/call" => Some(json!({"content": [{"type": "text", "text": "over sse"}]})),
                        _ => None,
                    };
                    let message = match result {
                        Some(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                        None => json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "Method not found"}}),
                    };
                    post_to.lock().unwrap().as_ref().unwrap().send(format!("data: {message}\n\n")).unwrap();
                }
                StatusCode::ACCEPTED
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/sse", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (manager, _) = manager(json!({"s": {"url": url, "oauth": false}}));
    manager.connect_all(&["s".into()]).await;
    assert!(manager.call_tool("s/who", json!({}), None).await.unwrap().0.contains("over sse"));
    manager.close().await;
}

#[test]
fn sign_ins_live_in_the_providers_file_under_their_lock() {
    LazyLock::force(&HOME);
    let providers = nx_llm::auth::CredentialStore::new();
    let held = providers.locked().unwrap();
    let writer = std::thread::spawn(|| {
        oauth_store::update("mcp-oauth:test:lock:0", serde_json::Map::from_iter([("a".into(), 1.into())])).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!writer.is_finished(), "a sign-in is written only under auth.lock");
    drop(held);
    writer.join().unwrap();
    assert_eq!(providers.read("mcp-oauth:test:lock:0").unwrap().unwrap()["a"], 1);
    oauth_store::clear("mcp-oauth:test:lock:0").unwrap();
}

// -- entries and project files ------------------------------------------------

#[test]
fn entries_parse_in_every_dialect() {
    LazyLock::force(&HOME);
    let ok = |entry: Value| parse("s", &entry, "").unwrap();
    assert_eq!(ok(json!({"command": ["a", "b"], "timeout": 5000})).call_timeout, 5.0);
    assert_eq!(ok(json!({"command": {"path": "p", "args": ["1"], "env": {"A": 1}}})).env["A"], "1");
    assert_eq!(ok(json!({"url": "https://x/sse"})).transport, "sse");
    assert_eq!(ok(json!({"serverUrl": "https://x/mcp", "type": "streamable-http"})).transport, "http");
    assert_eq!(ok(json!({"command": "${NOPE_UNSET:-d}", "autoApprove": []})).command, "d");
    assert!(ok(json!({"url": "https://x", "headers": {"authorization": "t"}})).oauth.is_none());
    for (entry, message) in [
        (json!({}), "give `command`"),
        (json!({"command": "x", "zz": 1}), "unknown keys: zz"),
        (json!({"command": "${NOPE_UNSET}"}), "environment variable NOPE_UNSET is not set"),
        (json!({"url": "ftp://x"}), "url must start with"),
        (json!({"url": "https://x", "oauth": {"client_secret": "s"}}), "needs oauth.client_id"),
    ] {
        assert!(parse("s", &entry, "").unwrap_err().0.contains(message), "{entry}");
    }
    assert_eq!(name_from_url("https://mcp.linear.app/sse", &["linear".into()]), "linear-2");
    let described = ok(json!({"url": "https://u:p@h:81/x?k=v"})).describe();
    assert_eq!(described["url"], "https://h:81/x");
}

#[test]
fn project_files_are_strict_merged_and_edited_narrowly() {
    LazyLock::force(&HOME);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".mcp.json");
    std::fs::write(&file, r#"{"mcpServers": {"a": {"command": "x"}, "taken": {"command": "y"}}, "other": 1}"#).unwrap();
    std::fs::create_dir(dir.path().join(".agents")).unwrap();
    std::fs::write(dir.path().join(".agents/mcp.json"), r#"{"servers": {"a": {"command": "z"}}}"#).unwrap();
    let (publish, events) = publisher();
    let reserved = Box::new(|| BTreeSet::from(["taken".to_string()]));
    let project = ProjectMcp::new("p1", dir.path().to_str().unwrap(), publish, Some(reserved));
    let definition = project.refresh();
    assert_eq!(definition.servers["a"].command, "x");
    assert_eq!(definition.duplicates.len(), 1);
    assert!(definition.invalid["taken"].contains("already used by a global"));
    assert_eq!(project.names(&HashSet::from(["mcp:a".to_string()]), true), Vec::<String>::new());
    assert_eq!(project.status()[0]["source"], "project");

    let secret = json!({"url": "https://h", "headers": {"X-Token": "abc"}});
    assert!(
        project_edit::edit(&project, "n", Some(&secret), true, false)
            .unwrap_err()
            .to_string()
            .contains("may be committed")
    );
    project_edit::edit(&project, "n", Some(&json!({"command": "${env:LATER}"})), true, false).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.ends_with("\n") && text.contains("\"other\": 1") && text.contains("\"n\": {"), "{text}");
    project.refresh();
    assert!(kinds(&events).contains(&"mcp.changed".into()));

    std::fs::write(&file, r#"{"mcpServers": {}, "mcpServers": {}}"#).unwrap();
    assert!(project.refresh().error.unwrap().contains("duplicate key 'mcpServers'"));
    assert!(project_edit::edit(&project, "a", None, false, false).is_err());
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(dir.path().join(".agents/mcp.json"), &file).unwrap();
    assert!(project.refresh().error.unwrap().contains("not a symlink"));
}
