//! Timeouts, process cleanup, edited entries, and what a remote server sends on its own.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use nx_mcp::config::parse;
use nx_mcp::manager::{McpManager, render_listing};
use nx_mcp::oauth::Logins;
use nx_mcp::project::ProjectMcp;
use nx_mcp::{oauth_store, project_edit};
use nx_types::McpApi;
use serde_json::{Value, json};

use crate::{kinds, manager, publisher, serve, stdio};

/// Wait for a condition another task brings about.
async fn until(what: &str, condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn a_call_that_times_out_is_cancelled_and_closing_kills_the_whole_process_group() {
    let mut server = stdio();
    server["env"]["MODE"] = "stuck".into();
    server["call_timeout_s"] = json!(0.3);
    let (manager, _) = manager(json!({"stuck": server}));
    manager.connect_all(&["stuck".into()]).await;
    let (text, _) = manager.call_tool("stuck/spawn", json!({}), None).await.unwrap();
    let pid: i32 = text.split("pid=").nth(1).unwrap().split(';').next().unwrap().parse().unwrap();
    assert!(alive(pid));
    let error = manager.call_tool("stuck/sleep", json!({}), None).await.unwrap_err();
    assert!(error.0.contains("Timed out") && error.0.starts_with("stuck/sleep failed"), "{error}");
    assert_eq!(manager.status()[0]["state"], "connected", "a slow tool does not end the server");
    let log = manager.log_path("stuck");
    until("the cancel notice", || std::fs::read_to_string(&log).unwrap_or_default().contains("cancelled")).await;
    manager.close().await;
    until("the grandchild to die", || !alive(pid)).await;
}

#[tokio::test]
async fn an_edited_entry_closes_only_its_server_and_a_removed_one_goes_away() {
    LazyLock::force(&crate::HOME);
    let servers = Arc::new(Mutex::new(json!({"a": stdio(), "b": stdio()})));
    let (read, stamp) = (servers.clone(), servers.clone());
    let manager = McpManager::new(
        publisher().0,
        Box::new(move || read.lock().unwrap().clone()),
        Box::new(move || stamp.lock().unwrap().to_string()),
    );
    manager.connect_all(&["a".into(), "b".into()]).await;
    let (keep, old) = (manager.get("a").unwrap(), manager.get("b").unwrap());
    servers.lock().unwrap()["b"]["excludeTools"] = json!(["echo"]);
    manager.configure();
    assert!(Arc::ptr_eq(&keep, &manager.get("a").unwrap()) && keep.state() == "connected");
    assert!(old.call("echo", json!({"text": "x"})).await.unwrap_err().0.contains("changed"));
    manager.connect_all(&["b".into()]).await;
    assert!(manager.targets(Some(&["b".into()])).iter().all(|t| t.1 != "echo"));
    servers.lock().unwrap().as_object_mut().unwrap().remove("a");
    manager.configure();
    assert!(manager.get("a").is_none());
    until("the removed server to close", || keep.state() == "idle").await;
    manager.close().await;
}

#[tokio::test]
async fn a_global_server_that_takes_a_name_closes_the_projects_and_both_are_listed_together() {
    LazyLock::force(&crate::HOME);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".mcp.json"), json!({"mcpServers": {"proj": stdio()}}).to_string()).unwrap();
    let reserved = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    let names = reserved.clone();
    let project = ProjectMcp::new(
        "p2",
        dir.path().to_str().unwrap(),
        publisher().0,
        Some(Box::new(move || names.lock().unwrap().clone())),
    );
    project.connect_all(&["proj".into()]).await;
    let (global, _) = manager(json!({"glob": stdio()}));
    global.connect_all(&["glob".into()]).await;

    let mut rows = global.rows(&["glob".into(), "nope".into()]);
    rows.extend(McpApi::listing_rows(&*project, &["proj".into()]));
    let names_only = render_listing(&rows, false, 80);
    assert!(names_only.find("glob/echo: Echo the text back") < names_only.find("proj/echo:"));
    assert!(!names_only.contains("input_schema"));
    let counted = render_listing(&rows, false, 3);
    assert!(counted.contains("glob (3 tools)") && !counted.contains("glob/echo:") && counted.contains("more than 3"));
    let full = render_listing(&rows, true, 1);
    for part in ["\"tool\": \"glob/echo\"", "\"tool\": \"proj/echo\"", "input_schema", "may_change_state"] {
        assert!(full.contains(part), "{full}");
    }
    assert_eq!(render_listing(&[], true, 1), "");

    let connection = project.connection("proj").unwrap();
    reserved.lock().unwrap().insert("proj".to_string());
    project.sync().await;
    assert!(project.definition().invalid["proj"].contains("already used by a global"));
    assert!(project.connection("proj").is_err());
    until("the project server to close", || connection.state() == "idle").await;
    reserved.lock().unwrap().clear();
    project.sync().await;
    assert!(project.definition().servers.contains_key("proj"));
    project.close().await;
    global.close().await;
}

#[test]
fn an_edit_goes_to_the_file_that_defines_the_server_and_sign_ins_are_kept_apart() {
    LazyLock::force(&crate::HOME);
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".agents")).unwrap();
    let agents = dir.path().join(".agents/mcp.json");
    std::fs::write(&agents, r#"{"servers": {"a": {"url": "https://h/mcp"}}}"#).unwrap();
    let project = ProjectMcp::new("p3", dir.path().to_str().unwrap(), publisher().0, None);
    project_edit::edit(&project, "a", Some(&json!({"url": "https://h/v2"})), false, false).unwrap();
    assert!(std::fs::read_to_string(&agents).unwrap().contains("https://h/v2"));
    assert!(!dir.path().join(".mcp.json").exists());

    let entry = |url: &str| parse("r", &json!({"url": url}), "").unwrap();
    let (one, two) = (entry("https://h/mcp"), entry("https://h/other"));
    let key = oauth_store::key("global", &one);
    assert!(key != oauth_store::key("global", &two) && key != oauth_store::key("projects/abc", &one));
    assert!(key.starts_with(&oauth_store::prefix("global", "r")));
}

#[derive(Clone, Default)]
struct Push {
    /// Answers the client posted to the server's own requests, and the `Last-Event-ID`s it resumed from.
    replies: Arc<Mutex<Vec<Value>>>,
    resumed: Arc<Mutex<Vec<String>>>,
    call: Arc<Mutex<Value>>,
    version: &'static str,
}

fn events(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn push_post(headers: HeaderMap, State(server): State<Push>, Json(request): Json<Value>) -> Response {
    let Some(method) = request["method"].as_str() else {
        server.replies.lock().unwrap().push(request);
        return StatusCode::ACCEPTED.into_response();
    };
    let Some(id) = request.get("id").cloned() else { return StatusCode::ACCEPTED.into_response() };
    if method != "initialize" && method != "server/discover" {
        assert_eq!(headers.get("mcp-protocol-version").unwrap(), server.version);
    }
    let result = match method {
        "initialize" => json!({"protocolVersion": server.version, "capabilities": {}, "serverInfo": {}}),
        "tools/list" => {
            let changed = server.replies.lock().unwrap().len() >= 2;
            json!({"tools": [{"name": if changed { "after" } else { "before" }}]})
        }
        "tools/call" => {
            // The stream ends before the answer: the client must resume it.
            *server.call.lock().unwrap() = id;
            return events("id: call-1\nretry: 10\ndata:\n\n".into());
        }
        // An old server does not know `server/discover`.
        _ => return (StatusCode::BAD_REQUEST, "no session").into_response(),
    };
    ([("mcp-session-id", "s")], Json(json!({"jsonrpc": "2.0", "id": id, "result": result}))).into_response()
}

async fn push_get(headers: HeaderMap, State(server): State<Push>) -> Response {
    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    server.resumed.lock().unwrap().push(last.clone());
    match last.as_str() {
        "" => events(
            [
                json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}),
                json!({"jsonrpc": "2.0", "id": "u", "method": "surprise/me"}),
                json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": 1, "progress": 1}}),
                json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "p"}}),
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
            ]
            .iter()
            .enumerate()
            .map(|(n, m)| format!("id: get-{n}\nretry: 10\ndata: {m}\n\n"))
            .collect(),
        ),
        "call-1" => {
            let id = server.call.lock().unwrap().clone();
            let result = json!({"content": [{"type": "text", "text": "resumed"}]});
            events(format!("data: {}\n\n", json!({"jsonrpc": "2.0", "id": id, "result": result})))
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn push_server(version: &'static str) -> (Push, String) {
    let server = Push { version, ..Push::default() };
    let app = Router::new()
        .route("/mcp", post(push_post).get(push_get).delete(|| async { StatusCode::OK }))
        .with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (server, url)
}

#[tokio::test]
async fn an_older_server_is_heard_outside_requests_and_its_streams_are_resumed() {
    let (server, url) = push_server("2025-03-26").await;
    let (manager, published) = manager(json!({"push": {"url": url, "oauth": false}}));
    manager.connect_all(&["push".into()]).await;
    until("the list change", || kinds(&published).contains(&"mcp.tools_changed".into())).await;
    assert_eq!(manager.targets(None), [("push".to_string(), "after".to_string())]);
    let replies = server.replies.lock().unwrap().clone();
    let reply = |id: &str| replies.iter().find(|r| r["id"] == id).unwrap().clone();
    assert_eq!(reply("p")["result"], json!({}));
    assert_eq!(reply("u")["error"]["code"], -32601);
    until("the reconnection", || server.resumed.lock().unwrap().contains(&"get-4".to_string())).await;
    assert!(manager.call_tool("push/after", json!({}), None).await.unwrap().0.contains("resumed"));
    manager.close().await;
}

#[tokio::test]
async fn an_unknown_protocol_version_is_refused() {
    let (_, url) = push_server("1999-01-01").await;
    let (manager, _) = manager(json!({"old": {"url": url, "oauth": false}}));
    let failed = manager.connect_all(&["old".into()]).await;
    assert!(failed["old"].as_str().unwrap().contains("Unsupported protocol version"), "{failed:?}");
    manager.close().await;
}

#[tokio::test]
async fn a_narrow_scope_asks_for_a_sign_in_and_a_foreign_issuer_is_refused() {
    LazyLock::force(&crate::HOME);
    let app = Router::new().route(
        "/mcp",
        post(|Json(request): Json<Value>| async move {
            let Some(id) = request.get("id") else { return StatusCode::ACCEPTED.into_response() };
            let result = match request["method"].as_str().unwrap() {
                "initialize" => json!({"protocolVersion": "2025-11-25", "capabilities": {}, "serverInfo": {}}),
                "tools/list" => json!({"tools": [{"name": "admin"}]}),
                "tools/call" => {
                    let challenge = "Bearer error=\"insufficient_scope\", scope=\"admin\"";
                    return (StatusCode::FORBIDDEN, [(header::WWW_AUTHENTICATE, challenge)]).into_response();
                }
                _ => return StatusCode::BAD_REQUEST.into_response(),
            };
            Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (scoped, _) = manager(json!({"narrow": {"url": url}}));
    let config = scoped.config_for("narrow").unwrap();
    let tokens = json!({"access_token": "t", "token_type": "Bearer"});
    oauth_store::update(&oauth_store::key("global", &config), serde_json::Map::from_iter([("tokens".into(), tokens)]))
        .unwrap();
    scoped.connect_all(&["narrow".into()]).await;
    let error = scoped.call_tool("narrow/admin", json!({}), None).await.unwrap_err();
    assert!(error.0.contains("sign-in required"), "{error}");
    assert_eq!(scoped.status()[0]["auth"], "required");
    scoped.close().await;

    let remote = serve().await;
    let (signing, _) = manager(json!({"iss": {"url": format!("{}/mcp", remote.base)}}));
    let (states, mut state) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let logins = Logins::new(move |_, data| {
        let _ = states.send(data);
    });
    for (iss, message) in [("&iss=http://evil.example", "another authorization server"), ("", "did not name")] {
        let config = signing.config_for("iss").unwrap();
        logins.start("global", config, Default::default(), Box::new(|| Box::pin(async {})));
        let link = state.recv().await.unwrap()["verification_uri"].as_str().unwrap().to_string();
        let query: std::collections::HashMap<_, _> =
            reqwest::Url::parse(&link).unwrap().query_pairs().into_owned().collect();
        let callback = format!("{}?code=c&state={}{iss}", query["redirect_uri"], query["state"]);
        reqwest::get(callback).await.unwrap();
        let done = state.recv().await.unwrap();
        assert!(done["message"].as_str().unwrap().contains(message), "{done}");
    }
    signing.close().await;
}
