//! The behavior of the Python browser tests, against a fake browser-use and a fake CDP.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use nx_browser::cdp::{Cdp, CdpClient, CdpError, Listeners};
use nx_browser::discovery::{BrowserSettings, Host, requirements_from, user_browser_endpoint};
use nx_browser::ext::{ExtensionHub, Frame, comment_message};
use nx_browser::install::{Build, Dirs, Installer, install_engine};
use nx_browser::launcher::{self, LaunchError, Launched, LaunchedSpec};
use nx_browser::mcp::{Connection, Connector, McpResult, ServerConfig, ServerPublish};
use nx_browser::process::*;
use nx_browser::service::BrowserService;
use nx_browser::snippets;
use nx_browser::tools::*;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const PYTHON: &str = include_str!("fixtures/python.json");

#[test]
fn snippets_and_comments_are_what_python_makes() {
    let python: Value = serde_json::from_str(PYTHON).unwrap();
    let config = snippets::phone_config("s'1", "np\"x", "", "nx\\1é\n");
    let made = [
        ("guard", snippets::guard(&["a".into(), "b'c".into()], true, false, "Google Chrome")),
        ("guard_empty", snippets::guard(&[], false, true, "")),
        ("close_tabs", snippets::close_tabs(&["T1".into(), "T'2".into()])),
        ("front_tab", snippets::front_tab("T1")),
        ("shot_tab", snippets::shot_tab("T1")),
        ("stop_phone", snippets::stop_phone_daemon("npx")),
        ("phone_config", config),
        ("reset_emulation", snippets::reset_emulation("T1")),
        ("overlay", snippets::overlay(true)),
    ];
    for (name, text) in made {
        assert_eq!(text, python[name].as_str().unwrap(), "{name}");
    }
    let comment = &python["comment"];
    let (target, parts, images) = comment_message(&comment["body"], comment["owner"].as_str()).unwrap();
    assert_eq!(target, comment["target"].as_str().unwrap());
    assert_eq!(Value::from(images), comment["images"]);
    let expected = comment["parts"].as_array().unwrap();
    assert_eq!(parts.len(), expected.len());
    for (part, want) in parts.iter().zip(expected) {
        assert_eq!(part.text, want["text"].as_str().unwrap());
        assert_eq!(part.label.as_deref(), want["label"].as_str());
        assert_eq!(part.collapsed, want["collapsed"] == true);
    }
    assert!(comment_message(&json!({"target": "T", "pins": [{"x": 1, "y": 1, "w": 1, "h": 1}]}), None).is_err());
    assert!(comment_message(&json!({"target": "T", "pins": []}), None).is_err());
}

#[test]
fn definitions_and_fixed_texts() {
    let names: Vec<&str> = specs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, BROWSER_TOOLS);
    assert_eq!(definition(SCREENSHOT).unwrap().parameters["properties"]["max_dim"]["maximum"], 1800);
    assert!(error_summary(EXEC, "SyntaxError: line 3").starts_with("SyntaxError (line 3):"));
    assert_eq!(
        error_summary(SCREENSHOT, "Timed Out"),
        "Screenshot timed out; the page may be busy. Retry once with full=false."
    );
    let scrubbed = scrub("No browser, or run `uvx browser-use install` (Playwright's Chromium).");
    assert!(!scrubbed.contains("browser-use install") && scrubbed.contains("nexus browser init"), "{scrubbed}");
    let engine = json!({"selected": "auto", "resolved": null, "name": null, "binary": null, "error": "x"});
    let needs = requirements_from(None, engine, None, Vec::new(), false);
    assert_eq!(needs["ok"], false);
    assert_eq!(needs["problems"].as_array().unwrap().len(), 2);
}

// -- fakes ------------------------------------------------------------------------------------------------------

/// The pages of one stand-in browser and what was run in it.
#[derive(Default)]
struct World {
    tabs: Vec<(String, String)>,
    pins: Vec<String>,
    calls: Vec<String>,
    configs: Vec<ServerConfig>,
    note: Option<String>,
    next: usize,
}

struct FakeConnection {
    world: Arc<Mutex<World>>,
    connected: AtomicBool,
}

fn quoted(code: &str, call: &str) -> Option<String> {
    let rest = &code[code.find(&format!("{call}('"))? + call.len() + 2..];
    Some(rest[..rest.find('\'')?].to_owned())
}

#[async_trait]
impl Connection for FakeConnection {
    fn state(&self) -> String {
        if self.connected.load(Ordering::Relaxed) { "connected" } else { "idle" }.into()
    }
    async fn call(&self, tool: &str, arguments: Value) -> Result<McpResult, String> {
        self.connected.store(true, Ordering::Relaxed);
        let code = arguments["code"].as_str().unwrap_or_default().to_owned();
        let mut world = self.world.lock().unwrap();
        world.calls.push(if tool == EXEC { code.clone() } else { arguments.to_string() });
        let mut out = String::new();
        // The user's own code comes after the phone helpers.
        let user = code.rsplit("except Exception:\n    pass\n\n").next().unwrap_or_default();
        if code.contains("def _nexus_tabs") {
            let rows: Vec<Value> = world.tabs.iter().map(|(t, u)| json!([t, "title", u])).collect();
            out += &format!("NEXUS-TABS {}\n", Value::from(rows));
            if code.contains("def _nexus_pins") {
                out += &format!("NEXUS-PINS {}\n", json!(std::mem::take(&mut world.pins)));
            }
        } else if code.contains("def _nexus_close") {
            world.tabs.retain(|(t, _)| !code.contains(&format!("'{t}'")));
        } else if code.contains("def _nexus_shot") {
            let path = std::env::temp_dir().join(format!("nx-browser-shot-{}", std::process::id()));
            std::fs::write(&path, b"JPEG").unwrap();
            out += &format!("NEXUS-SHOT jpeg {}\n", path.display());
        } else if let Some(url) = quoted(user, "new_tab") {
            world.next += 1;
            let id = format!("T{}", world.next);
            world.tabs.push((id, url));
        } else if let Some(id) = quoted(user, "switch_tab") {
            world.pins.push(id);
        }
        let mut content = vec![json!({"type": "text", "text": out})];
        if let Some(note) = &world.note {
            content.push(json!({"type": "text", "text": note}));
        }
        Ok(McpResult { content, is_error: false })
    }
    fn retire(&self) {}
    async fn close(&self) {
        self.connected.store(false, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct FakeConnector(Arc<Mutex<World>>, Arc<Mutex<World>>);

impl Connector for FakeConnector {
    fn connection(&self, config: ServerConfig, _publish: ServerPublish, _log: PathBuf) -> Arc<dyn Connection> {
        // BU_NAME is `nx<8 of the home><n|c><12>`.
        let chrome = config.env.iter().any(|(k, v)| k == "BU_NAME" && v.as_bytes().get(10) == Some(&b'c'));
        let world = if chrome { self.1.clone() } else { self.0.clone() };
        world.lock().unwrap().configs.push(config);
        Arc::new(FakeConnection { world, connected: AtomicBool::new(false) })
    }
}

#[derive(Default)]
struct FakeHost {
    events: Mutex<Vec<(String, Value)>>,
    notices: Mutex<Vec<(String, String)>>,
    busy: Mutex<Vec<String>>,
}

impl BrowserHost for FakeHost {
    fn publish(&self, kind: &str, data: Value, _session: Option<&str>) {
        self.events.lock().unwrap().push((kind.into(), data));
    }
    fn busy(&self, session: &str) -> bool {
        self.busy.lock().unwrap().iter().any(|s| s == session)
    }
    fn forward_notice(&self, session: &str, text: &str) {
        self.notices.lock().unwrap().push((session.into(), text.into()));
    }
}

struct FakeMachine(Dirs);

#[async_trait]
impl Machine for FakeMachine {
    fn dirs(&self) -> &Dirs {
        &self.0
    }
    fn settings(&self) -> BrowserSettings {
        BrowserSettings::default()
    }
    fn has_display(&self) -> bool {
        false
    }
    async fn launch(&self, _restore: bool, _config: Option<Value>) -> Result<Arc<Launched>, LaunchError> {
        Err(LaunchError("no browser here".into()))
    }
    async fn launch_phone(&self) -> Result<(Arc<Launched>, PathBuf), LaunchError> {
        let profile = self.0.home.join("phone-profile");
        std::fs::create_dir_all(&profile).unwrap();
        Ok((Launched::new(LaunchedSpec::new(Arc::new(FakeCdp::default()))), profile))
    }
    async fn requirements(&self) -> Value {
        json!({"ok": false, "uvx": null, "problems": ["no uvx"]})
    }
    async fn user_browser_endpoint(&self) -> Result<(String, String), String> {
        Err("off".into())
    }
}

#[derive(Default)]
struct FakeCdp(Listeners, Mutex<Vec<String>>);

#[async_trait]
impl Cdp for FakeCdp {
    async fn send_to(&self, method: &str, _: Value, _: Option<&str>, _: Duration) -> Result<Value, CdpError> {
        self.1.lock().unwrap().push(method.into());
        Ok(json!({}))
    }
    fn listeners(&self) -> &Listeners {
        &self.0
    }
}

struct Env {
    service: Arc<BrowserService>,
    host: Arc<FakeHost>,
    nexus: Arc<Mutex<World>>,
    chrome: Arc<Mutex<World>>,
    clock: Arc<Mutex<f64>>,
    _home: tempfile::TempDir,
}

fn env() -> Env {
    let home = tempfile::tempdir().unwrap();
    let dirs = Dirs { home: home.path().into(), engine_root: home.path().join("engine") };
    let host = Arc::new(FakeHost::default());
    let connector = Arc::new(FakeConnector::default());
    let (nexus, chrome) = (connector.0.clone(), connector.1.clone());
    let clock = Arc::new(Mutex::new(0.0));
    let time = clock.clone();
    let service = BrowserService::new(host.clone(), Arc::new(FakeMachine(dirs)), connector, move |_| {
        let time = time.clone();
        Options { command: vec!["fake".into()], clock: Arc::new(move || *time.lock().unwrap()), ..Options::default() }
    });
    Env { service, host, nexus, chrome, clock, _home: home }
}

impl Env {
    async fn exec(&self, session: &str, code: &str) -> Result<(McpResult, Option<String>), BrowserError> {
        self.service.call(session, EXEC, json!({"code": code}), |_| false).await
    }
    fn urls(&self) -> Vec<String> {
        self.nexus.lock().unwrap().tabs.iter().map(|(_, u)| u.clone()).collect()
    }
}

#[tokio::test]
async fn sessions_own_their_tabs_and_only_those_close() {
    let env = env();
    env.nexus.lock().unwrap().tabs.push(("user".into(), "https://mine".into()));
    env.exec("a", "new_tab('https://a')").await.unwrap();
    env.exec("b", "new_tab('https://b')").await.unwrap();
    let tabs = env.service.tabs().await;
    assert_eq!(tabs.iter().map(|t| t["session"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(tabs[0]["mode"], "own");
    env.service.release(&["a".into()]).await;
    assert_eq!(env.urls(), ["https://mine", "https://b"]);
    env.service.close().await;
    assert_eq!(env.urls(), ["https://mine"]);
}

#[tokio::test]
async fn takeover_moves_an_idle_tab_and_is_refused_while_busy() {
    let env = env();
    env.exec("a", "new_tab('https://a')").await.unwrap();
    env.host.busy.lock().unwrap().push("a".into());
    let refused = env.exec("b", "switch_tab('T1')").await.unwrap_err();
    assert!(matches!(refused, BrowserError::TabBusy(_)), "{refused}");
    env.host.busy.lock().unwrap().clear();
    env.exec("b", "switch_tab('T1')").await.unwrap();
    assert_eq!(env.service.owner_of_target("T1").as_deref(), Some("b"));
    assert!(env.host.notices.lock().unwrap()[0].1.contains("browser tab taken over"));
}

#[tokio::test]
async fn idle_quits_and_the_next_call_says_it_restarted() {
    let env = env();
    let (_, notice) = env.exec("a", "new_tab('https://a')").await.unwrap();
    assert_eq!(notice, None);
    *env.clock.lock().unwrap() = 601.0;
    env.service.nexus.reap().await;
    assert!(env.urls().is_empty());
    let (_, notice) = env.exec("a", "print(1)").await.unwrap();
    assert_eq!(notice.as_deref(), Some(RESTART_NOTICE));
}

#[tokio::test]
async fn browsers_are_separate_and_screenshots_are_bounded() {
    let env = env();
    env.exec("a", "new_tab('https://a')").await.unwrap();
    env.service
        .call("a", EXEC, json!({"code": "new_tab('https://c')", "browser": "user", "reason": "r"}), |_| false)
        .await
        .unwrap();
    assert_eq!(env.service.uses("a"), ["nexus", "user"]);
    assert_eq!(env.chrome.lock().unwrap().tabs.len(), 1);
    let flags: Vec<String> =
        [&env.nexus, &env.chrome].map(|w| w.lock().unwrap().configs[0].args.last().unwrap().clone()).to_vec();
    assert_eq!(flags, [OWN_FLAG, CHROME_FLAG]);
    for (given, sent) in [(json!(5000), 1800), (json!(true), 1800), (json!(900), 900), (json!(0), 1800)] {
        env.service.call("a", SCREENSHOT, json!({"max_dim": given}), |_| false).await.unwrap();
        let last = env.nexus.lock().unwrap().calls.last().unwrap().clone();
        assert_eq!(serde_json::from_str::<Value>(&last).unwrap()["max_dim"], sent);
    }
    let bad = env.service.call("a", EXEC, json!({"browser": "x"}), |_| false).await.unwrap_err();
    assert_eq!(bad.to_string(), "browser must be one of nexus, user");
    let (data, kind) = env.service.screenshot("T1").await.unwrap();
    assert_eq!((data.as_slice(), kind), (&b"JPEG"[..], "image/jpeg"));
    assert!(matches!(env.service.front("T1").await, Err(BrowserError::TabHidden(_))));
    assert!(matches!(env.service.show(None).await, Err(BrowserError::NotRunning(_))));
    assert!(matches!(env.service.close_tab("nope").await, Err(BrowserError::TabNotFound(_))));
}

#[tokio::test]
async fn a_user_browser_that_fell_back_runs_nothing() {
    let env = env();
    env.chrome.lock().unwrap().note = Some("using its own Chromium".into());
    let error =
        env.service.call("a", EXEC, json!({"code": "new_tab('x')", "browser": "user"}), |_| false).await.unwrap_err();
    assert!(matches!(error, BrowserError::ChromeUnreachable(_)), "{error}");
    assert!(env.chrome.lock().unwrap().tabs.is_empty());
}

#[tokio::test]
async fn the_phone_browser_starts_lazily_and_ends_with_the_turn() {
    let env = env();
    env.exec("a", "new_phone_tab('https://a')").await.unwrap();
    let profile = env._home.path().join("phone-profile");
    assert!(profile.is_dir());
    env.service.turn_ended("a").await;
    assert!(!profile.exists());
}

#[tokio::test]
async fn the_extension_needs_loopback_and_its_token() {
    let hub = ExtensionHub::new(Box::new(|| json!({"targets": {}})), Duration::from_secs(60));
    hub.set_core_url("http://0.0.0.0:4123");
    let launch = hub.new_launch();
    assert_eq!(launch["core"], "http://127.0.0.1:4123");
    let serve = |peer: &'static str, token: String| {
        let hub = hub.clone();
        let (tx, rx) = mpsc::channel(4);
        let (out, frames) = mpsc::unbounded_channel();
        tx.try_send(json!({"type": "hello", "token": token}).to_string()).unwrap();
        tx.try_send(json!({"type": "ping"}).to_string()).unwrap();
        drop(tx);
        async move {
            hub.serve(Some(peer), rx, out).await;
            let mut frames = frames;
            let mut all = Vec::new();
            while let Ok(frame) = frames.try_recv() {
                all.push(frame);
            }
            all
        }
    };
    let token = launch["token"].as_str().unwrap().to_owned();
    assert_eq!(serve("10.0.0.1", token.clone()).await, [Frame::Close(4403)]);
    assert_eq!(serve("127.0.0.1", "no".into()).await, [Frame::Accept, Frame::Close(4401)]);
    let frames = serve("::1", token).await;
    assert_eq!(frames[1], Frame::Text(r#"{"type":"state","targets":{}}"#.into()));
    assert_eq!(frames[2], Frame::Text(r#"{"type":"pong"}"#.into()));
    assert!(!hub.connected());
}

#[tokio::test]
async fn the_cdp_client_matches_replies_and_focuses_new_pages() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let mut seen = Vec::new();
        while let Some(Ok(message)) = ws.next().await {
            let Ok(text) = message.to_text() else { break };
            let Ok(request) = serde_json::from_str::<Value>(text) else { break };
            seen.push(request["method"].as_str().unwrap().to_owned());
            let reply = match request["method"].as_str().unwrap() {
                "Bad" => json!({"id": request["id"], "error": {"code": 1, "message": "no"}}),
                "Emulation.setFocusEmulationEnabled" => break,
                _ => json!({"id": request["id"], "result": {"ok": true}}),
            };
            ws.send(reply.to_string().into()).await.unwrap();
            if request["method"] == "Good" {
                let event = json!({"method": "Target.attachedToTarget",
                                   "params": {"sessionId": "S", "targetInfo": {"type": "page"}}});
                ws.send(event.to_string().into()).await.unwrap();
            }
        }
        seen
    });
    let cdp = CdpClient::connect(&url, Duration::from_secs(5)).await.unwrap();
    let five = Duration::from_secs(5);
    let bad = cdp.send_to("Bad", json!({}), None, five).await.unwrap_err();
    assert_eq!(bad.to_string(), "CDP: {'code': 1, 'message': 'no'}");
    assert_eq!(cdp.send_to("Good", json!({}), None, five).await.unwrap()["ok"], true);
    assert_eq!(server.await.unwrap(), ["Bad", "Good", "Emulation.setFocusEmulationEnabled"]);
    assert!(matches!(cdp.send_to("Later", json!({}), None, five).await, Err(CdpError::Failed(_))));
}

/// A page for hit testing and pausing: the first evaluate of a command can be made stale.
#[derive(Default)]
struct PageCdp {
    listeners: Listeners,
    calls: Mutex<Vec<(String, Value)>>,
    stale: AtomicBool,
    refuse_rate: AtomicBool,
}

#[async_trait]
impl Cdp for PageCdp {
    async fn send_to(&self, method: &str, params: Value, _: Option<&str>, _: Duration) -> Result<Value, CdpError> {
        self.calls.lock().unwrap().push((method.into(), params.clone()));
        let expression = params["expression"].as_str().unwrap_or_default();
        Ok(match method {
            "Target.attachToTarget" => json!({"sessionId": "S1"}),
            "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "F"}}}),
            "Page.createIsolatedWorld" => json!({"executionContextId": 7}),
            "Animation.setPlaybackRate" if self.refuse_rate.load(Ordering::Relaxed) => {
                return Err(CdpError::Failed("unavailable".into()));
            }
            "Runtime.evaluate" if expression.starts_with("globalThis.__nexusHitTest") => {
                if self.stale.swap(false, Ordering::Relaxed) {
                    return Err(CdpError::Failed("stale context".into()));
                }
                json!({"result": {"value": {"hit": true}}})
            }
            "Runtime.evaluate" if expression.contains("getAnimations") => json!({"result": {"value": 3}}),
            "Runtime.evaluate" => {
                let resume = expression.ends_with("(\"resume\")");
                json!({"result": {"value": {"paused": !resume, "media": 2, "svg": 1, "images": 1,
                                            "timers": if resume { 4 } else { 0 }, "frames": 0}}})
            }
            _ => json!({}),
        })
    }
    fn listeners(&self) -> &Listeners {
        &self.listeners
    }
}

#[tokio::test]
async fn hit_testing_retries_a_stale_world_and_pausing_follows_the_page() {
    use nx_browser::page::{AnimationPause, HitTest};
    let cdp = Arc::new(PageCdp::default());
    let hit = Arc::new(HitTest::new(cdp.clone()));
    cdp.stale.store(true, Ordering::Relaxed);
    let result = hit.command("T1", &json!({"action": "point", "x": 1})).await.unwrap();
    assert_eq!(result["hit"], true);
    assert!(result["roundtrip_ms"].is_number());

    let pause = AnimationPause::new(cdp.clone(), hit);
    assert_eq!(pause.command("T1", "state").await.unwrap()["paused"], false);
    let paused = pause.command("T1", "pause").await.unwrap();
    assert_eq!(
        paused.to_string(),
        r#"{"paused":true,"animations":3,"media":2,"svg":1,"images":1,"timers":0,"frames":0}"#
    );
    let resumed = pause.command("T1", "resume").await.unwrap();
    assert_eq!((resumed["timers"].as_i64(), resumed["media"].as_i64()), (Some(4), Some(2)));
    pause.command("T1", "pause").await.unwrap();
    let navigated =
        |frame: Value| json!({"method": "Page.frameNavigated", "sessionId": "S1", "params": {"frame": frame}});
    cdp.listeners.emit(&navigated(json!({"id": "sub", "parentId": "F"})));
    assert_eq!(pause.command("T1", "state").await.unwrap()["paused"], true);
    cdp.listeners.emit(&navigated(json!({"id": "F"})));
    assert_eq!(pause.command("T1", "state").await.unwrap()["paused"], false);
    cdp.refuse_rate.store(true, Ordering::Relaxed);
    assert!(pause.command("T1", "pause").await.is_err());
    assert_eq!(pause.command("T1", "state").await.unwrap()["paused"], false);
    assert!(pause.command("T1", "freeze").await.is_err());
}

#[test]
fn an_explicit_missing_engine_never_falls_back() {
    let home = tempfile::tempdir().unwrap();
    let dirs = Dirs { home: home.path().into(), engine_root: home.path().join("engine") };
    if std::env::var_os(launcher::ENGINE_ENV).is_none() {
        let error = launcher::resolve_engine(&dirs, "cef").unwrap_err();
        assert!(error.0.starts_with("browser.engine is 'cef'"), "{error}");
    }
    assert!(launcher::engine_binary(&dirs, Some("/no/such")).is_err());
    let status = launcher::engine_status(&dirs, "chrome-for-testing");
    assert_eq!((status["selected"].as_str(), status["resolved"].is_null()), (Some("chrome-for-testing"), true));
}

/// Serves each body once, in order.
async fn http(bodies: Vec<Vec<u8>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for body in bodies {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            tokio::io::AsyncReadExt::read(&mut stream, &mut request).await.unwrap();
            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes()).await.unwrap();
            tokio::io::AsyncWriteExt::write_all(&mut stream, &body).await.unwrap();
        }
    });
    url
}

fn zip_of(name: &str) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(&mut out);
    writer.start_file(name, zip::write::SimpleFileOptions::default().unix_permissions(0o755)).unwrap();
    writer.write_all(b"chrome").unwrap();
    writer.finish().unwrap();
    out.into_inner()
}

async fn install(home: &std::path::Path, archive: Vec<u8>, md5: Option<&str>) -> (Installer, Result<(), String>) {
    use base64::Engine;
    let digest = base64::engine::general_purpose::STANDARD.encode(<md5::Md5 as md5::Digest>::digest(&archive));
    let meta = json!({"size": archive.len().to_string(), "md5Hash": md5.unwrap_or(&digest)});
    let url = http(vec![meta.to_string().into_bytes(), archive]).await;
    let mut installer = Installer::new(Dirs { home: home.into(), engine_root: home.join("engine") });
    installer.build = Some(Build { platform: "linux64", archive: "c.zip", binary: &["c", "chrome"] });
    (installer.base_url, installer.api_url) = (url.clone(), url);
    let result = installer.run(None).await.map_err(|e| e.to_string());
    (installer, result)
}

#[tokio::test]
async fn installing_verifies_the_checksum_and_refuses_traversal() {
    let home = tempfile::tempdir().unwrap();
    let (installer, result) = install(home.path(), zip_of("c/chrome"), Some("wrong")).await;
    assert_eq!(result.unwrap_err(), "download checksum did not match the published md5");
    assert_eq!(installer.status()["state"], "broken");
    let (_, result) = install(home.path(), zip_of("../../escape"), None).await;
    assert!(result.unwrap_err().contains("outside the destination"));
    assert!(!home.path().join("browser/chromium/escape").exists());
    let (installer, result) = install(home.path(), zip_of("c/chrome"), None).await;
    result.unwrap();
    assert!(installer.dirs.install_dir(&installer.version).join("c/chrome").is_file());
    assert_eq!(std::fs::read_dir(installer.dirs.chromium_root()).unwrap().count(), 1);
}

#[tokio::test]
async fn the_engine_is_checked_against_its_sha256sums() {
    let release = tempfile::tempdir().unwrap();
    let folder = release.path().join("v1");
    std::fs::create_dir_all(&folder).unwrap();
    let os = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
    let asset = format!("nexus-browser-engine-1-{os}-{arch}.tar.gz");
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), Default::default()));
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, "nexus-browser-engine", &b"ok"[..]).unwrap();
    let bytes = tar.into_inner().unwrap().finish().unwrap();
    std::fs::write(folder.join(&asset), &bytes).unwrap();
    let home = tempfile::tempdir().unwrap();
    let dirs = Dirs { home: home.path().into(), engine_root: home.path().join("engine") };
    let base = format!("file://{}", release.path().display());
    std::fs::write(folder.join("SHA256SUMS"), format!("{}  {asset}\n", "0".repeat(64))).unwrap();
    assert!(install_engine(&dirs, &base, "1", None).await.unwrap_err().to_string().contains("SHA256SUMS"));
    let sum: String = <sha2::Sha256 as sha2::Digest>::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(folder.join("SHA256SUMS"), format!("{sum} *{asset}\n")).unwrap();
    assert!(install_engine(&dirs, &base, "1", None).await.unwrap().unwrap().is_file());
}

#[tokio::test]
async fn launch_files_processes_and_the_user_browser() {
    let home = tempfile::tempdir().unwrap();
    let dirs = Dirs { home: home.path().into(), engine_root: home.path().join("engine") };
    let extension = dirs.ensure_extension().unwrap();
    assert!(extension.join(".nexus-digest").is_file());
    let id = launcher::extension_id(&extension).unwrap();
    let profile = dirs.profile_dir();
    launcher::allow_extension_microphone(&profile, &extension).unwrap();
    let preferences = std::fs::read_to_string(profile.join("Default/Preferences")).unwrap();
    assert!(preferences.contains(&format!("chrome-extension://{id},*")));
    std::os::unix::fs::symlink("elsewhere-1", profile.join("SingletonLock")).unwrap();
    assert!(launcher::allow_extension_microphone(&profile, &extension).is_err());

    // Only a process Core started is signalled, and it is gone afterwards.
    let mut command = tokio::process::Command::new("sleep");
    command.arg("60");
    let process = launcher::Proc::spawn(command).unwrap();
    process.stop().await;
    assert_eq!(process.returncode(), Some(-15));

    let settings = BrowserSettings {
        user_browser: "Custom".into(),
        user_browser_path: "/bin/sh".into(),
        user_browser_profile: home.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut host = Host {
        platform: "linux",
        installed: Vec::new(),
        processes: Ok(vec!["/bin/sh -x".into()]),
        config_root: home.path().into(),
    };
    assert!(user_browser_endpoint(&settings, &host).unwrap_err().contains("remote debugging is not enabled"));
    std::fs::write(home.path().join("DevToolsActivePort"), "9222\n/devtools/browser/ab-1\n").unwrap();
    assert_eq!(user_browser_endpoint(&settings, &host).unwrap().1, "ws://127.0.0.1:9222/devtools/browser/ab-1");
    host.processes = Ok(Vec::new());
    assert!(user_browser_endpoint(&settings, &host).unwrap_err().contains("is not running"));
}
