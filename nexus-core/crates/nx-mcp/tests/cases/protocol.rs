//! The stateless protocol's header annotations and version retry, redirects, and whose credentials go
//! to which authorization server.

use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use nx_mcp::oauth_store;
use serde_json::{Value, json};

use crate::manager;

async fn listen(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

#[derive(Clone, Default)]
struct Modern {
    /// The first request is refused with `-32022`: `server/discover`, or the `initialize` fallback.
    refuse_handshake: bool,
    methods: Arc<Mutex<Vec<String>>>,
    call: Arc<Mutex<HeaderMap>>,
}

async fn modern(headers: HeaderMap, State(server): State<Modern>, Json(request): Json<Value>) -> Response {
    let method = request["method"].as_str().unwrap_or("").to_string();
    server.methods.lock().unwrap().push(method.clone());
    let discovers = server.methods.lock().unwrap().iter().filter(|m| *m == "server/discover").count();
    let reply = |body: Value| {
        let mut message = json!({"jsonrpc": "2.0", "id": request["id"]});
        message.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        Json(message).into_response()
    };
    let unsupported = json!({"error": {"code": -32022, "message": "Unsupported protocol version",
        "data": {"supported": ["2026-07-28"], "requested": "x"}}});
    let property = |kind: &str, token: &str| json!({"type": kind, "x-mcp-header": token});
    let tool = |name: &str, properties: Value| json!({"name": name, "inputSchema": {"type": "object", "properties": properties}});
    match method.as_str() {
        "server/discover" if discovers == 1 && server.refuse_handshake => {
            reply(json!({"error": {"code": -32601, "message": "Method not found"}}))
        }
        "server/discover" if discovers == 1 => reply(unsupported),
        "server/discover" => reply(json!({"result": {"supportedVersions": ["2026-07-28"], "capabilities": {}}})),
        "initialize" => reply(unsupported),
        "tools/list" => reply(json!({"result": {"tools": [
            tool("good", json!({"region": property("string", "Region"), "flag": property("boolean", "Flag"),
                "nested": {"type": "object", "properties": {"n": property("integer", "Count")}},
                "note": property("string", "Note"), "absent": property("string", "Absent")})),
            tool("a_number", json!({"x": property("number", "X")})),
            tool("not_a_token", json!({"x": property("string", "a b")})),
            tool("twice", json!({"x": property("string", "A"), "y": property("string", "a")})),
            tool("in_items", json!({"x": {"type": "array", "items": property("string", "X")}})),
        ]}})),
        "tools/call" => {
            *server.call.lock().unwrap() = headers;
            reply(json!({"result": {"content": [{"type": "text", "text": "ok"}]}}))
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

#[tokio::test]
async fn annotated_arguments_become_headers_and_an_unsupported_version_is_retried() {
    for refuse_handshake in [false, true] {
        let server = Modern { refuse_handshake, ..Modern::default() };
        let url = listen(Router::new().route("/mcp", post(modern)).with_state(server.clone())).await;
        let (manager, _) = manager(json!({"m": {"url": format!("{url}/mcp"), "oauth": false}}));
        manager.connect_all(&["m".into()]).await;
        assert_eq!(manager.targets(None), [("m".to_string(), "good".to_string())]);
        let arguments = json!({"region": "eu-1", "flag": true, "nested": {"n": 7}, "note": " caf\u{e9}"});
        manager.call_tool("m/good", arguments, None).await.unwrap();
        let headers = server.call.lock().unwrap().clone();
        let header = |name: &str| headers.get(name).map(|v| v.to_str().unwrap().to_string());
        assert_eq!(header("mcp-param-region").unwrap(), "eu-1");
        assert_eq!(header("mcp-param-flag").unwrap(), "true");
        assert_eq!(header("mcp-param-count").unwrap(), "7");
        assert_eq!(header("mcp-param-note").unwrap(), "=?base64?IGNhZsOp?=");
        assert!(header("mcp-param-absent").is_none());
        assert_eq!((header("mcp-method").unwrap(), header("mcp-name").unwrap()), ("tools/call".into(), "good".into()));
        let expected: &[&str] = if refuse_handshake {
            &["server/discover", "initialize", "server/discover"]
        } else {
            &["server/discover", "server/discover"]
        };
        assert_eq!(server.methods.lock().unwrap()[..expected.len()], *expected);
        manager.close().await;
    }
}

#[tokio::test]
async fn redirects_stay_on_the_origin() {
    let elsewhere = Arc::new(Mutex::new(0));
    let hits = elsewhere.clone();
    let other = listen(Router::new().route("/mcp", any(move || async move { *hits.lock().unwrap() += 1 }))).await;
    let away = format!("{other}/mcp");
    let app = Router::new()
        .route("/moved", post(|| async { (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/mcp")]) }))
        .route("/found", post(|| async { (StatusCode::FOUND, [(header::LOCATION, "/mcp")]) }))
        .route("/away", post(move || async move { (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, away)]) }))
        .route("/mcp", post(modern))
        .with_state(Modern::default());
    let url = listen(app).await;
    let entry = |path: &str| json!({"url": format!("{url}{path}"), "headers": {"X-Key": "secret"}});
    let (manager, _) = manager(json!({"moved": entry("/moved"), "found": entry("/found"), "away": entry("/away")}));
    let failed = manager.connect_all(&["moved".into(), "found".into(), "away".into()]).await;
    assert!(failed["moved"].is_null(), "{failed:?}");
    // A 302 would turn the request into a GET, and another origin would receive the header.
    assert!(failed["found"].is_string() && failed["away"].is_string(), "{failed:?}");
    assert_eq!(*elsewhere.lock().unwrap(), 0);
    manager.close().await;
}

/// What the current authorization server was sent.
#[derive(Clone, Default)]
struct Authorization {
    base: Arc<Mutex<String>>,
    forms: Arc<Mutex<Vec<String>>>,
    broken: bool,
}

async fn protected(uri: Uri, State(server): State<Authorization>) -> Response {
    if server.broken {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let base = server.base.lock().unwrap().clone();
    if uri.path().contains("oauth-protected-resource") {
        return Json(json!({"resource": format!("{base}/mcp"), "authorization_servers": [base]})).into_response();
    }
    Json(json!({"issuer": base, "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"), "registration_endpoint": format!("{base}/register")}))
    .into_response()
}

async fn authorization_server(broken: bool) -> (Authorization, String) {
    let server = Authorization { broken, ..Authorization::default() };
    let app = Router::new()
        .route(
            "/mcp",
            post(|State(server): State<Authorization>| async move {
                let base = server.base.lock().unwrap().clone();
                let challenge = format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"");
                (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, challenge)])
            }),
        )
        .route("/.well-known/oauth-protected-resource", get(protected))
        .route("/.well-known/oauth-protected-resource/mcp", get(protected))
        .route("/.well-known/oauth-authorization-server", get(protected))
        .route(
            "/token",
            post(|State(server): State<Authorization>, Form(form): Form<Vec<(String, String)>>| async move {
                server.forms.lock().unwrap().push(format!("{form:?}"));
                Json(json!({"access_token": "new", "token_type": "Bearer"}))
            }),
        )
        .with_state(server.clone());
    let url = listen(app).await;
    *server.base.lock().unwrap() = url.clone();
    (server, url)
}

#[tokio::test]
async fn a_changed_issuer_gets_neither_the_client_secret_nor_the_refresh_token() {
    LazyLock::force(&crate::HOME);
    let (server, url) = authorization_server(false).await;
    let (manager, _) = manager(json!({
        "moved": {"url": format!("{url}/mcp")},
        "moved-preset": {"url": format!("{url}/mcp"), "oauth": {"client_id": "c", "client_secret": "hush"}},
        "same": {"url": format!("{url}/mcp")},
        "python": {"url": format!("{url}/mcp")},
    }));
    let store = |name: &str, extra: Value| {
        let config = manager.config_for(name).unwrap();
        let mut entry = json!({"tokens": {"access_token": "old", "token_type": "Bearer", "refresh_token": "refresh"},
            "expires_at": 1.0, "client": {"client_id": "c", "client_secret": "hush"}});
        for (key, value) in extra.as_object().unwrap() {
            entry[key.as_str()] = value.clone();
        }
        oauth_store::update(&oauth_store::key("global", &config), entry.as_object().unwrap().clone()).unwrap();
    };
    let old = "https://old.example";
    // As both Cores record a registered client, and as this one records a sign-in.
    store("moved", json!({"client": {"client_id": "c", "client_secret": "hush", "issuer": old}}));
    store("moved-preset", json!({"issuer": old}));
    for name in ["moved", "moved-preset"] {
        manager.connect_all(&[name.into()]).await;
    }
    assert!(server.forms.lock().unwrap().is_empty(), "{:?}", server.forms.lock().unwrap());
    store("same", json!({"client": {"client_id": "c", "client_secret": "hush", "issuer": format!("{url}/")}}));
    // An entry the Python Core wrote without an issuer is refreshed as before.
    store("python", json!({}));
    for name in ["same", "python"] {
        manager.connect_all(&[name.into()]).await;
    }
    let forms = server.forms.lock().unwrap().clone();
    assert_eq!(forms.len(), 2, "{forms:?}");
    assert!(forms.iter().all(|f| f.contains("refresh") && f.contains("hush")));
    manager.close().await;
}

#[tokio::test]
async fn a_server_error_from_resource_metadata_fails_the_sign_in() {
    LazyLock::force(&crate::HOME);
    let (_, url) = authorization_server(true).await;
    let (manager, _) = manager(json!({"broken": {"url": format!("{url}/mcp")}}));
    let config = manager.config_for("broken").unwrap();
    let error = nx_mcp::oauth::login("global", &config, &|_| panic!("no sign-in link")).await.unwrap_err();
    assert!(error.0.contains("Protected resource metadata request failed: HTTP 503"), "{error}");
}
