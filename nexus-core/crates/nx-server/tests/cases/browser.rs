//! Browser, extension and language-server routes (`test_browser_ext.py`, `test_browser_shared.py`,
//! `test_session_image.py`, `test_lsp_api.py`). No browser or language server is started.

use futures::SinkExt;
use nx_types::{Message, Role};
use tokio_tungstenite::tungstenite::{Message as Frame, protocol::frame::coding::CloseCode};

use super::*;

fn body(value: Value) -> Vec<u8> {
    value.to_string().into_bytes()
}

fn bearer(token: &str) -> Vec<(String, String)> {
    vec![("authorization".into(), format!("Bearer {token}"))]
}

async fn post(app: &Arc<App>, target: &str, value: Value) -> (u16, Value) {
    let response = call(app, "POST", target, auth(), body(value)).await;
    let json = response.body_bytes().and_then(|bytes| serde_json::from_slice(bytes).ok()).unwrap_or(Value::Null);
    (response.status, json)
}

/// The token a launch would hand to the extension.
fn launch(env: &Env) -> String {
    env.runtime.browser().ext.new_launch()["token"].as_str().unwrap().to_owned()
}

async fn within<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future).await.expect("no answer in time")
}

fn comment(target: &str) -> Value {
    json!({"target": target, "url": "https://shop.example/cart", "title": "Cart",
           "pins": [{"selector": "#pay", "role": "button", "name": "Pay now", "x": 40, "y": 132, "w": 121, "h": 49,
                     "comment": "Make it green"}]})
}

#[tokio::test(flavor = "multi_thread")]
async fn extension_routes_take_the_extension_token_only_and_from_loopback() {
    let env = env();
    let project = tempfile::tempdir().unwrap();
    let sid = new_session(&env, project.path());
    const STATE: &str = "/api/browser/ext/state";
    const COMMENT: &str = "/api/browser/ext/comment";
    let none: [(&str, &str); 0] = [];
    // No browser launched: nothing opens the routes.
    for headers in [bearer(""), bearer("None"), auth()] {
        assert_eq!(call(&env.app, "GET", STATE, headers, Vec::new()).await.status, 401);
    }
    let token = launch(&env);
    env.runtime.browser().nexus.adopt(&sid, "T1");
    assert_eq!(call(&env.app, "POST", COMMENT, none, body(comment("T1"))).await.status, 401);
    for (headers, status) in [(auth(), 401), (bearer("wrong"), 401)] {
        assert_eq!(call(&env.app, "POST", COMMENT, headers, body(comment("T1"))).await.status, status);
    }
    for (method, path) in [("GET", STATE), ("POST", COMMENT), ("POST", "/api/browser/ext/transcribe")] {
        let refused = call_from(&env.app, "10.1.2.3", method, path, bearer(&token), Vec::new()).await;
        assert_eq!(refused.status, 403, "{path}");
        assert_eq!(json_body(&refused), json!({"error": "the extension channel is loopback only"}));
    }
    assert!(env.store.peek(|db| db.messages(&sid)).unwrap().is_empty());
    let state = call(&env.app, "GET", STATE, bearer(&token), Vec::new()).await;
    assert_eq!((state.status, json_body(&state)["targets"]["T1"]["session"].as_str()), (200, Some(sid.as_str())));
    let unowned = call(&env.app, "POST", COMMENT, bearer(&token), body(comment("T9"))).await;
    assert_eq!(unowned.status, 404);

    // The extension's token does not open the main API.
    for (method, path) in [("GET", "/api/session"), ("GET", "/api/browser"), ("POST", "/api/browser/show")] {
        assert_eq!(call(&env.app, method, path, bearer(&token), Vec::new()).await.status, 401, "{path}");
    }
    // A new launch, or none, ends the old token.
    let next = launch(&env);
    assert_ne!(token, next);
    assert_eq!(call(&env.app, "GET", STATE, bearer(&token), Vec::new()).await.status, 401);
    env.runtime.browser().ext.revoke();
    assert_eq!(call(&env.app, "GET", STATE, bearer(&next), Vec::new()).await.status, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn extension_audio_is_checked_before_any_model() {
    let env = env();
    let token = launch(&env);
    let send = |query: &str, data: &[u8]| {
        let target = format!("/api/browser/ext/transcribe{query}");
        let (app, headers, data) = (env.app.clone(), bearer(&token), data.to_vec());
        async move {
            let response = call(&app, "POST", &target, headers, data).await;
            (response.status, json_body(&response))
        }
    };
    assert_eq!(send("?partial=2", b"x").await, (400, json!({"error": "partial must be 0 or 1"})));
    let (status, refused) = send("?partial=1", b"not a wav").await;
    assert_eq!((status, refused.as_object().unwrap().len()), (400, 1), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_extension_socket_needs_a_hello_with_the_token() {
    let env = env();
    let token = launch(&env);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = nx_server::router(env.app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let url = format!("ws://{address}/api/browser/ext/connect");

    for hello in [
        json!({"type": "hello", "token": "nope"}),
        json!({"type": "ping"}),
        json!({"type": "hello"}),
        json!({"type": "hello", "token": TOKEN}),
    ] {
        let (mut socket, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        socket.send(Frame::text(hello.to_string())).await.unwrap();
        match within(socket.next()).await {
            Some(Ok(Frame::Close(Some(frame)))) => assert_eq!(frame.code, CloseCode::from(4401)),
            other => panic!("{hello}: {other:?}"),
        }
    }
    assert!(!env.runtime.browser().ext.connected());

    let (mut socket, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    socket.send(Frame::text(json!({"type": "hello", "token": token}).to_string())).await.unwrap();
    let state = within(socket.next()).await.unwrap().unwrap();
    let state: Value = serde_json::from_str(state.to_text().unwrap()).unwrap();
    assert_eq!(state["type"], "state");
    assert!(env.runtime.browser().ext.connected());
    socket.send(Frame::text(json!({"type": "ping"}).to_string())).await.unwrap();
    // The first periodic push may come before the pong.
    while within(socket.next()).await.unwrap().unwrap().to_text().unwrap() != r#"{"type":"pong"}"# {}
    drop(socket);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while env.runtime.browser().ext.connected() {
        assert!(tokio::time::Instant::now() < deadline, "the hub kept a closed socket");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // A plain request is not an upgrade.
    let mut plain = TcpStream::connect(address).await.unwrap();
    let request = format!("GET /api/browser/ext/connect HTTP/1.1\r\nhost: {address}\r\nconnection: close\r\n\r\n");
    plain.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    plain.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 404") && answer.ends_with("Not Found"), "{answer}");
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_control_is_local_and_only_for_owned_tabs() {
    let env = env();
    let project = tempfile::tempdir().unwrap();
    let sid = new_session(&env, project.path());
    env.runtime.browser().nexus.adopt(&sid, "T1");
    let point = json!({"x": 1, "y": 2});
    for path in ["input", "comment", "inspect", "hit-test/point", "selection", "animations"] {
        let target = format!("/api/browser/tabs/T1/{path}");
        let sent = if path.starts_with("hit") { point.clone() } else { json!({}) };
        for (peer, extra) in [("10.1.2.3", None), ("127.0.0.1", Some(("x-forwarded-for", "10.1.2.3")))] {
            let mut headers = auth();
            headers.extend(extra.map(|(k, v)| (k.to_owned(), v.to_owned())));
            let refused = call_from(&env.app, peer, "POST", &target, headers, body(sent.clone())).await;
            assert_eq!((refused.status, json_body(&refused)), (404, json!({"error": "not found"})), "{path} {peer}");
        }
        let none: [(&str, &str); 0] = [];
        assert_eq!(call(&env.app, "POST", &target, none, body(sent)).await.status, 401, "{path}");
    }
    assert_eq!(env.runtime.browser().last_input("T1"), None);
    for path in ["viewer", "client"] {
        let method = if path == "viewer" { "GET" } else { "POST" };
        let target = format!("/api/browser/{path}");
        assert_eq!(call_from(&env.app, "10.1.2.3", method, &target, auth(), Vec::new()).await.status, 404);
    }

    let unowned = (404, json!({"error": "no session owns that tab"}));
    assert_eq!(post(&env.app, "/api/browser/tabs/T9/input", json!({})).await, unowned);
    assert_eq!(post(&env.app, "/api/browser/tabs/T9/inspect", json!({})).await, unowned);
    assert_eq!(post(&env.app, "/api/browser/tabs/T9/hit-test/point", point).await.0, 404);
    let (status, input) = post(&env.app, "/api/browser/tabs/T1/input", json!({})).await;
    assert_eq!((status, input["target"].as_str(), input["input"].is_number()), (200, Some("T1"), true));

    let error = |text: &str| (400, json!({"error": text}));
    let hit = |path: &'static str, sent: Value| {
        let app = env.app.clone();
        async move { post(&app, &format!("/api/browser/tabs/T1/{path}"), sent).await }
    };
    for x in [json!(true), json!("1"), json!(1e7), Value::Null] {
        assert_eq!(
            hit("hit-test/point", json!({"x": x, "y": 1})).await,
            error("x must be a number of viewport CSS pixels")
        );
    }
    assert_eq!(
        hit("hit-test/rect", json!({"x": 1, "y": 1, "w": 0, "h": 1})).await,
        error("w must be a positive number of viewport CSS pixels")
    );
    let points = error("start and end must both be {x, y} points");
    assert_eq!(hit("selection", json!({"start": {"x": 1, "y": 1}})).await, points);
    assert_eq!(hit("animations", json!({"action": "stop"})).await, error("action must be pause, resume or state"));
}

#[tokio::test(flavor = "multi_thread")]
async fn windows_tabs_and_clients_answer_without_a_running_browser() {
    let env = env();
    let project = tempfile::tempdir().unwrap();
    let sid = new_session(&env, project.path());
    let (status, response) = get(&env.app, "/api/browser").await;
    let found = json_body(&response);
    assert_eq!(status, 200, "{found}");
    for key in ["ok", "engine", "uvx", "problems", "install", "profile", "window", "extension", "extension_connected"] {
        assert!(found.get(key).is_some(), "{key}: {found}");
    }
    assert_eq!(found["extension_connected"], false);
    assert_eq!(json_body(&get(&env.app, "/api/browser/tabs").await.1), json!({"tabs": []}));
    assert_eq!(get(&env.app, "/api/browser/viewer").await.0, 404);
    assert_eq!(post(&env.app, "/api/browser/show", json!({"tab": 1})).await.0, 400);
    assert_eq!(post(&env.app, "/api/browser/show", json!({})).await.0, 503);
    assert_eq!(post(&env.app, "/api/browser/hide", json!({})).await.0, 503);
    assert_eq!(call(&env.app, "DELETE", "/api/browser/tabs/T9", auth(), Vec::new()).await.status, 404);
    assert_eq!(get(&env.app, "/api/browser/tabs/T9/screenshot").await.0, 404);
    let absent = post(&env.app, "/api/browser/client", json!({"stream_id": "s1"})).await;
    assert_eq!(absent, (409, json!({"error": "the event stream is not connected"})));
    for url in ["file:///etc/passwd", "javascript:alert(1)", "https://", "shop.example"] {
        let refused = post(&env.app, "/api/browser/tabs", json!({"session_id": sid, "url": url})).await;
        assert_eq!(refused, (400, json!({"error": "url must be an HTTP or HTTPS URL"})), "{url}");
    }
    let missing = json!({"session_id": "ses_nope", "url": "https://a.example"});
    assert_eq!(post(&env.app, "/api/browser/tabs", missing).await.0, 404);
    let used = json_body(&get(&env.app, &format!("/api/session/{sid}/browser")).await.1);
    assert_eq!(used["browsers"], json!([]));
    let revoked = format!("/api/session/{sid}/browser/user");
    assert_eq!(call(&env.app, "DELETE", &revoked, auth(), Vec::new()).await.status, 204);
    assert_eq!(call(&env.app, "DELETE", "/api/session/ses_nope/browser/user", auth(), Vec::new()).await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_serves_only_local_images_its_messages_name() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nimage";
    let env = env();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let (root, sibling) = (dir.join("root"), dir.join("other images"));
    std::fs::create_dir_all(root.join("dir.png")).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    for name in ["preview.png", "résumé.PNG", "secret.png", "notes.txt"] {
        std::fs::write(sibling.join(name), PNG).unwrap();
    }
    std::fs::File::create(root.join("big.png")).unwrap().set_len(64 * 1024 * 1024 + 1).unwrap();
    let sid = new_session(&env, &root);
    let absolute = sibling.join("preview.png").to_string_lossy().into_owned();
    let encoded = format!("file://{}/pre%76iew.png", sibling.to_string_lossy().replace(' ', "%20"));
    let good = ["../other images/preview.png", "../other images/résumé.PNG", &absolute, &encoded];
    let bad = [
        ("../other images/notes.txt", 415),
        ("../other images/missing.png", 404),
        ("dir.png", 400),
        ("https://example.com/a.png", 400),
        ("data:image/png;base64,AAAA", 400),
        ("big.png", 413),
    ];
    let text = good.iter().copied().chain(bad.iter().map(|b| b.0)).map(|s| format!("![x]({s})")).collect::<String>();
    let message = Message::new(Role::Assistant, vec![Part::Text(Text { text, ..Text::default() })]);
    env.store.peek(|db| db.append_message(&sid, &message, None, &[])).unwrap();
    let image = |session: &str, src: &str| {
        let quoted: String = src.bytes().map(|b| format!("%{b:02x}")).collect();
        let (app, target) = (env.app.clone(), format!("/api/session/{session}/image?src={quoted}"));
        async move { body_bytes(call(&app, "GET", &target, auth(), Vec::new()).await).await }
    };
    for src in good {
        let (status, headers, bytes) = image(&sid, src).await;
        assert_eq!((status, bytes.as_slice()), (200, PNG), "{src}");
        for wanted in [
            ("content-type", "image/png"),
            ("x-content-type-options", "nosniff"),
            ("cache-control", "private, max-age=60"),
            ("content-security-policy", "sandbox"),
        ] {
            assert!(headers.iter().any(|(k, v)| (k.as_str(), v.as_str()) == wanted), "{wanted:?} {headers:?}");
        }
    }
    for (src, status) in bad {
        assert_eq!(image(&sid, src).await.0, status, "{src}");
    }
    assert_eq!(image(&sid, "../other images/secret.png").await.0, 403);
    assert_eq!(image(&sid, "").await.0, 400);
    assert_eq!(image("ses_nope", "a.png").await.0, 404);
}

/// Streams one reply naming an image and never finishes it.
struct Unfinished;

impl Provider for Unfinished {
    fn name(&self) -> &str {
        "unfinished"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> ProviderEvents {
        use futures::StreamExt;
        let text = ["Here: ![shot](sho", "t.png) and more"].map(|text| Ok(Event::TextDelta { text: text.into() }));
        Box::pin(futures::stream::iter(text).chain(futures::stream::pending()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_image_is_served_while_the_reply_naming_it_still_streams() {
    let env = env();
    env.runtime.set_providers(Arc::new(|_| Some((Arc::new(Unfinished) as Arc<dyn Provider>, "m".to_owned()))));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("shot.png"), b"image").unwrap();
    std::fs::write(dir.path().join("other.png"), b"image").unwrap();
    let project = env.runtime.open_project(&dir.path().to_string_lossy(), None, false).unwrap();
    let fields = nx_types::NewSession { model: Some("claude/m".into()), ..nx_types::NewSession::default() };
    let sid = env.runtime.create_session(&project, &fields, None, None).unwrap().id;
    let image = |src: &str| {
        let (app, target) = (env.app.clone(), format!("/api/session/{sid}/image?src={src}"));
        async move { call(&app, "GET", &target, auth(), Vec::new()).await.status }
    };
    assert_eq!(image("shot.png").await, 403);
    let (status, answer) = post(&env.app, &format!("/api/session/{sid}/prompt"), json!({"text": "show me"})).await;
    assert!(status < 300, "{status} {answer}");
    within(async {
        while image("shot.png").await != 200 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let stored = env.store.peek(|db| db.messages(&sid)).unwrap();
    assert!(stored.iter().all(|m| m.message.role != Role::Assistant), "the reply was already stored");
    assert_eq!(image("other.png").await, 403);
    env.runtime.interrupt(&sid, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn language_server_switches_write_only_that_switch() {
    let _guard = settings_lock().lock().await;
    let path = home().join("config.toml");
    let before = std::fs::read(&path).ok();
    const ORIGINAL: &str = "# top\n[lsp]\nenabled = false   # keep me\n\n[lsp.servers.python]\ncommand = [\"ty\", \"server\"]\n\
                            env = { API_TOKEN = \"s3cret-value\" }\nenabled = true # switch\n";
    std::fs::write(&path, ORIGINAL).unwrap();
    let env = env();
    let (status, response) = get(&env.app, "/api/lsp").await;
    let found = json_body(&response);
    assert_eq!((status, &found["enabled"]), (200, &Value::Bool(false)));
    let rows = found["servers"].as_array().unwrap();
    assert_eq!(rows.iter().map(|r| r["language"].as_str().unwrap()).collect::<Vec<_>>(), ["python", "rust"]);
    assert!(rows.iter().all(|row| row["state"] == "disabled" && row["pid"].is_null()));
    let patch = |language: &str, value: Value| {
        let (app, target) = (env.app.clone(), format!("/api/lsp/{language}"));
        async move { call(&app, "PATCH", &target, auth(), body(value)).await }
    };
    assert_eq!(patch("cobol", json!({"enabled": true})).await.status, 404);
    assert_eq!(post(&env.app, "/api/lsp/cobol/stop", json!({})).await.0, 404);
    for bad in [json!({"enabled": "no"}), json!({"enabled": 0}), json!({})] {
        assert_eq!(patch("python", bad).await.status, 400);
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), ORIGINAL);
    let changed = patch("python", json!({"enabled": false})).await;
    assert_eq!(changed.status, 200);
    assert!(!String::from_utf8_lossy(changed.body_bytes().unwrap()).contains("s3cret-value"));
    assert_eq!(json_body(&changed)["servers"][0]["enabled"], false);
    let wanted = ORIGINAL.replace("enabled = true # switch", "enabled = false # switch");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), wanted);
    let (status, stopped) = post(&env.app, "/api/lsp/python/stop", json!({})).await;
    assert_eq!((status, &stopped["stopped"]), (200, &json!(0)));
    match before {
        Some(before) => std::fs::write(&path, before).unwrap(),
        None => std::fs::remove_file(&path).unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn installing_a_skill_for_a_session_tells_it() {
    let env = env();
    let project = tempfile::tempdir().unwrap();
    let sid = new_session(&env, project.path());
    let model = nx_store::SessionUpdate { model: Some("mock/gpt-test".into()), ..Default::default() };
    env.store.peek(|db| db.update_session(&sid, model.clone())).unwrap();
    // An archived session keeps the notice for later, without a model call.
    assert_eq!(post(&env.app, &format!("/api/session/{sid}/archive"), json!({})).await.0, 200);
    let source = tempfile::tempdir().unwrap();
    let skill = source.path().join("tidy");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: tidy\ndescription: Tidy up.\n---\nTidy.\n").unwrap();
    let mut sent = json!({"source": skill.to_string_lossy(), "session": sid, "scope": "project"});
    sent["project"] = env.store.peek(|db| db.session(&sid)).unwrap().unwrap().project_id.into();
    let (status, result) = post(&env.app, "/api/skill/install", sent).await;
    assert_eq!((status, &result["installed"][0]["name"]), (200, &json!("tidy")), "{result}");
    let messages = env.store.peek(|db| db.messages(&sid)).unwrap();
    let text = messages.iter().map(|m| m.message.to_json().to_string()).collect::<String>();
    assert!(text.contains("[Nexus notice: skills added] New skills: tidy (in "), "the session was not told: {text}");
}
