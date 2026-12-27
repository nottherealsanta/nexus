//! Launching a real process (a script standing in for the engine) with a fake CDP behind it, the standalone Rune
//! window, `test_browser_mic_preferences.py` and `test_browser_engines.py`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use nx_browser::discovery::find_browser_on;
use nx_browser::engines::{self, Located};
use nx_browser::install::{Dirs, ENGINE_VERSION};
use nx_browser::launcher::{self, BrowserWindow, Launched};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::*;

fn script(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A gateway: answers Core's CDP client and creates `closed` on `Browser.close`, which the engine script waits for.
async fn gateway(closed: PathBuf) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (log, closed) = (log.clone(), closed.clone());
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(message)) = ws.next().await {
                    let Ok(request) = serde_json::from_str::<Value>(message.to_text().unwrap_or_default()) else {
                        break;
                    };
                    let method = request["method"].as_str().unwrap_or_default().to_owned();
                    locked(&log).push(method.clone());
                    let result = match method.as_str() {
                        "Target.createTarget" => json!({"targetId": "T-1"}),
                        "Target.attachToTarget" => json!({"sessionId": "S-1"}),
                        "NexusEngine.getInfo" => json!({"version": "0.2.0"}),
                        "NexusEngine.getViewers" => json!({"count": 1}),
                        _ => json!({}),
                    };
                    let reply = json!({"id": request["id"], "result": result}).to_string();
                    ws.send(reply.into()).await.unwrap();
                    if method == "NexusEngine.getViewers" {
                        let event = json!({"method": "NexusEngine.viewersChanged", "params": {"count": 2}});
                        ws.send(event.to_string().into()).await.unwrap();
                    }
                    if method == "Browser.close" {
                        std::fs::write(&closed, "").unwrap();
                        break;
                    }
                }
            });
        }
    });
    (port, seen)
}

/// An installed engine that records its arguments and environment, then reports `port` under `$2` (the profile) or,
/// with `throwaway`, under the folder the engine uses when it cannot decrypt the profile.
fn engine(dirs: &Dirs, record: &Path, port: u16, throwaway: bool) {
    let record = record.display();
    let folder = if throwaway { "$(dirname \"$2\")/profile-throwaway/pid-$$" } else { "$2" };
    let text = format!(
        "#!/bin/sh\nrm -f {record}/closed\necho \"$@\" > {record}/args\nenv > {record}/env\nd=\"{folder}\"\n\
         mkdir -p \"$d\"\nprintf '{port}\\n/devtools/%s/browser\\n' \"$NEXUS_BROWSER_CDP_TOKEN\" > \"$d/NexusGatewayPort\"\n\
         while [ ! -e {record}/closed ]; do sleep 0.02; done\n"
    );
    script(&dirs.engine_dir(ENGINE_VERSION).join("nexus-browser-engine"), &text);
}

fn variable(record: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(record.join("env")).unwrap();
    text.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).map(str::to_owned)
}

async fn until(what: impl Fn() -> bool) {
    // Generous: these start processes while other test binaries run.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !what() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_engine_launch_connects_with_a_token_socket_and_viewer_secret_and_closes() {
    if std::env::var_os(launcher::ENGINE_ENV).is_some() {
        return; // the developer's own engine would be picked instead of the script
    }
    let env = env();
    let dirs = &env.machine.dirs;
    let record = env.home.path();
    let (port, seen) = gateway(record.join("closed")).await;
    engine(dirs, record, port, false);
    let launched: Arc<Launched> = launcher::launch(dirs, engines::CEF, false, None).await.unwrap();
    assert_eq!((launched.target().as_str(), launched.headless, launched.extension), ("T-1", true, false));
    assert!(launched.is_engine && launched.alive() && launched.picker.get().is_some());
    let token = variable(record, "NEXUS_BROWSER_CDP_TOKEN").unwrap();
    assert_eq!(launched.cdp_url(), format!("http://127.0.0.1:{port}/devtools/{token}"));
    let socket = launched.control_socket.clone().unwrap();
    assert_eq!(socket.parent(), Some(dirs.home.join("run").as_path()));
    assert_eq!(std::fs::metadata(socket.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    let args = std::fs::read_to_string(record.join("args")).unwrap();
    assert!(args.contains("--socket") && args.contains(socket.to_str().unwrap()), "{args}");
    assert_eq!(variable(record, "NEXUS_BROWSER_VIEWER_TOKEN"), launched.viewer_token);
    assert_eq!(variable(record, "NEXUS_BROWSER_MOCK_KEYCHAIN").as_deref(), Some("1"));
    assert_eq!(launched.engine_version.as_deref(), Some("0.2.0"));
    until(|| launched.viewers() == 2).await;
    for method in ["Target.setAutoAttach", "Target.createTarget", "Emulation.setFocusEmulationEnabled"] {
        assert!(locked(&seen).iter().any(|m| m == method), "{method}");
    }
    launched.close().await;
    assert!(!launched.alive() && !socket.exists());

    let (phone, profile) = launcher::launch_phone(dirs, engines::CEF).await.unwrap();
    assert!(profile.is_dir() && phone.control_socket.is_none() && phone.viewer_token.is_none());
    assert!(!std::fs::read_to_string(record.join("args")).unwrap().contains("--socket"));
    assert_eq!(variable(record, "NEXUS_BROWSER_VIEWER_TOKEN"), None);
    assert!(phone.cdp_url().ends_with(&variable(record, "NEXUS_BROWSER_CDP_TOKEN").unwrap()));
    phone.close().await;
    std::fs::remove_dir_all(profile).unwrap();

    // With a profile it cannot decrypt, the engine reports from its throwaway folder.
    engine(dirs, record, port, true);
    let launched = launcher::launch(dirs, engines::CEF, false, None).await.unwrap();
    assert_eq!(launched.port, port);
    launched.close().await;
}

#[tokio::test]
async fn an_engine_that_exits_is_reported_and_exit_101_means_the_profile_is_in_use() {
    if std::env::var_os(launcher::ENGINE_ENV).is_some() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let dirs = dirs(home.path());
    let binary = dirs.engine_dir(ENGINE_VERSION).join("nexus-browser-engine");
    for (code, needle) in [(101, "already in use"), (3, "exited with code 3")] {
        script(&binary, &format!("#!/bin/sh\nexit {code}\n"));
        let error = launcher::launch(&dirs, engines::CEF, false, None).await.map(|_| ()).unwrap_err();
        assert!(error.0.contains(needle), "{error}");
        let error = launcher::launch_phone(&dirs, engines::CEF).await.map(|_| ()).unwrap_err();
        assert!(error.0.contains(needle), "{error}");
    }
}

#[tokio::test]
async fn giving_up_a_launch_kills_the_engine() {
    if std::env::var_os(launcher::ENGINE_ENV).is_some() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let dirs = dirs(home.path());
    let pid_file = home.path().join("pid");
    let text = format!("#!/bin/sh\necho $$ > {}\nexec sleep 30\n", pid_file.display());
    script(&dirs.engine_dir(ENGINE_VERSION).join("nexus-browser-engine"), &text);
    let started = tokio::spawn({
        let dirs = dirs.clone();
        async move { launcher::launch(&dirs, engines::CEF, false, None).await.map(|_| ()) }
    });
    let pid = || std::fs::read_to_string(&pid_file).ok().and_then(|p| p.trim().parse::<i32>().ok());
    until(|| pid().is_some()).await;
    started.abort();
    assert!(started.await.unwrap_err().is_cancelled());
    // SAFETY: signal 0 only checks that the process exists.
    until(|| unsafe { libc::kill(pid().unwrap(), 0) } != 0).await;
}

fn rune(path: &Path, output: &str, code: i32) -> PathBuf {
    let text = format!(
        "#!/bin/sh\nif [ \"$*\" = '--browser-window --probe' ]; then printf '%s\\n' '{output}'; exit {code}; fi\n\
         env > {path}.env\necho \"$@\" >> {path}.runs\nexec sleep 30\n",
        path = path.display()
    );
    script(path, &text);
    path.to_owned()
}

#[tokio::test]
async fn the_rune_window_is_probed_searched_in_order_and_told_the_tab() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let good = rune(&root.join("good-rune"), "nexus-rune browser-window 1", 0);
    let silent = rune(&root.join("silent-rune"), "", 0);
    let failing = rune(&root.join("failing-rune"), "nexus-rune browser-window 1", 3);
    assert!(launcher::supports_browser_window(&good).await);
    assert!(!launcher::supports_browser_window(&silent).await);
    assert!(!launcher::supports_browser_window(&failing).await);

    let prefix = root.join("prefix");
    let installed = rune(&prefix.join("bin/nexus-rune"), "nexus-rune browser-window 1", 0);
    let checkout = rune(&root.join("checkout/nexus-rune/target/release/nexus-rune"), "nexus-rune browser-window 1", 0);
    let find = |explicit: Option<&Path>, prefix: &Path| {
        let found =
            launcher::rune_candidates_in(explicit.and_then(Path::to_str), prefix.to_str(), &root.join("checkout"));
        async move { launcher::find_rune_binary(&found).await }
    };
    // An override without the mode is refused: never fall back to a full-app Rune.
    assert_eq!(find(Some(&silent), &prefix).await, None);
    assert_eq!(find(None, &prefix).await, Some(installed));
    assert_eq!(find(None, &root.join("empty")).await, Some(checkout));

    let window = BrowserWindow::default();
    window.candidates.set(vec![good.clone()]).unwrap();
    window.display.set(true).unwrap();
    assert!(window.open(Some("http://test"), Some("tok"), Some("tab-7")).await.unwrap());
    let runs = PathBuf::from(format!("{}.runs", good.display()));
    until(|| std::fs::read_to_string(&runs).is_ok_and(|r| r == "--browser-window\n")).await;
    let env = std::fs::read_to_string(format!("{}.env", good.display())).unwrap();
    for line in ["NEXUS_BROWSER_TAB=tab-7", "NEXUS_URL=http://test", "NEXUS_TOKEN=tok"] {
        assert!(env.lines().any(|l| l == line), "{line}");
    }
    assert!(window.alive() && window.open(None, None, None).await.unwrap());
    window.close(false).await;
    assert!(!window.alive() && !window.closed_by_user());
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "--browser-window\n");
}

#[tokio::test]
async fn a_shown_engine_tab_opens_the_rune_app_or_one_window_and_the_viewer_route_data_follows_the_engine() {
    let env = env();
    env.launching();
    assert_eq!(env.service.viewer(), None, "not running");
    let window = rune(&env.home.path().join("rune"), "nexus-rune browser-window 1", 0);
    env.service.browser_window.candidates.set(vec![window.clone()]).unwrap();
    env.service.browser_window.display.set(true).unwrap();
    let viewers = Arc::new(Mutex::new(1));
    let count = viewers.clone();
    locked(&env.machine.window).engine = true;
    env.window().answers(move |method, _| {
        Ok(match method {
            "NexusEngine.getViewers" => json!({"count": *locked(&count)}),
            _ => json!({}),
        })
    });
    let tab = env.open("s", "https://a.example/").await;
    let socket = env.home.path().join("run/b.sock");
    let data = json!({"socket": socket.to_str().unwrap(), "token": "vt", "engine_version": "0.2.0"});
    assert_eq!(env.service.viewer(), Some(data));

    let runs = PathBuf::from(format!("{}.runs", window.display()));
    let opened = || std::fs::read_to_string(&runs).map_or(0, |r| r.lines().count());
    let show = "print('show_browser(')";
    env.go("s", show).await; // no display
    assert!(!env.service.browser_window.alive());
    env.machine.display.store(true, std::sync::atomic::Ordering::Relaxed);
    env.go("s", show).await; // a viewer is already attached
    assert!(!env.service.browser_window.alive());
    *locked(&viewers) = 0;
    env.host.clear();
    env.go("s", show).await;
    until(|| opened() == 1).await;
    let child = std::fs::read_to_string(format!("{}.env", window.display())).unwrap();
    assert!(child.lines().any(|l| l == format!("NEXUS_BROWSER_TAB={tab}")) && child.contains("NEXUS_TOKEN=t\n"));
    env.go("s", show).await; // already open
    env.service.hide().await.unwrap(); // the user's window is closed and stays closed until shown again
    assert!(!env.service.browser_window.alive() && env.service.browser_window.closed_by_user());
    env.service.show(None).await.unwrap();
    until(|| opened() == 2).await;

    env.service.register_viewer_client("stream-1").await;
    assert!(env.service.has_viewer_client() && !env.service.browser_window.alive());
    env.host.clear();
    env.service.show(Some(&tab)).await.unwrap();
    assert!(!env.service.browser_window.alive(), "the app shows the tab in a pane");
    assert_eq!(env.host.of("browser.open")[0], json!({"tab": tab, "browser": "nexus", "session": "s"}));
    env.service.detach_viewer_client("stream-1");
    env.service.show(Some(&tab)).await.unwrap();
    until(|| opened() == 3).await;

    // The engine died: the next call starts it again and says so; the new one has its own viewer data.
    let first = locked(&env.machine.launched)[0].0.clone();
    first.close().await;
    assert_eq!(env.service.viewer(), None);
    assert!(env.go("s", "print('two')").await.contains("browser restarted"));
    assert!(env.service.viewer().is_some());
    locked(&env.machine.window).engine = false;
    env.service.stop().await;
    env.go("s", "print(1)").await;
    assert_eq!(env.service.viewer(), None, "only the engine has a live viewer");
}

fn id_of(identity: &[u8]) -> String {
    Sha256::digest(identity).iter().take(16).flat_map(|b| [b >> 4, b & 15]).map(|n| char::from(b'a' + n)).collect()
}

#[test]
fn the_microphone_grant_merges_only_the_extension_origin_and_respects_a_locked_profile() {
    let home = tempfile::tempdir().unwrap();
    let (extension, profile) = (home.path().join("extension"), home.path().join("profile"));
    std::fs::create_dir_all(&extension).unwrap();
    std::fs::write(extension.join("manifest.json"), "{}").unwrap();
    let preferences = profile.join("Default/Preferences");
    std::fs::create_dir_all(preferences.parent().unwrap()).unwrap();
    let before = json!({"other": 3, "profile": {"content_settings": {"exceptions": {
        "media_stream_mic": {"https://example.com,*": {"setting": 2}}}}}});
    std::fs::write(&preferences, before.to_string()).unwrap();
    launcher::allow_extension_microphone(&profile, &extension).unwrap();
    let data: Value = serde_json::from_str(&std::fs::read_to_string(&preferences).unwrap()).unwrap();
    assert_eq!(data["other"], 3);
    let id = launcher::extension_id(&extension).unwrap();
    assert_eq!(id, id_of(extension.canonicalize().unwrap().to_str().unwrap().as_bytes()));
    let mic = &data["profile"]["content_settings"]["exceptions"]["media_stream_mic"];
    let grant = format!("chrome-extension://{id},*");
    assert_eq!(*mic, json!({"https://example.com,*": {"setting": 2}, grant: {"setting": 1}}));

    let key = base64::engine::general_purpose::STANDARD.encode(b"public key");
    std::fs::write(extension.join("manifest.json"), json!({"key": key}).to_string()).unwrap();
    assert_eq!(launcher::extension_id(&extension).unwrap(), id_of(b"public key"));

    std::fs::remove_dir_all(profile.join("Default")).unwrap();
    let mut host = [0u8; 256];
    // SAFETY: the buffer is writable for the length passed.
    assert_eq!(unsafe { libc::gethostname(host.as_mut_ptr().cast(), host.len()) }, 0);
    let host = String::from_utf8_lossy(&host[..host.iter().position(|&b| b == 0).unwrap()]).into_owned();
    let lock = profile.join("SingletonLock");
    std::os::unix::fs::symlink(format!("{host}-{}", std::process::id()), &lock).unwrap();
    assert!(launcher::allow_extension_microphone(&profile, &extension).is_err());
    assert!(!preferences.exists());
    std::fs::remove_file(&lock).unwrap();
    std::os::unix::fs::symlink(format!("{host}-99999999"), &lock).unwrap();
    launcher::allow_extension_microphone(&profile, &extension).unwrap();
    assert!(preferences.exists());
}

#[test]
fn a_system_chrome_comes_before_the_newest_playwright_chromium_which_is_optional_chrome() {
    let home = tempfile::tempdir().unwrap();
    let (apps, cache) = (home.path().join("Applications"), home.path().join("pw"));
    let chrome = apps.join("Google Chrome.app/Contents/MacOS/Google Chrome");
    let chromium = |n| cache.join(format!("chromium-{n}/chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium"));
    let linux = |n| cache.join(format!("chromium-{n}/chrome-linux64/chrome"));
    let none = |_: &str| None;
    let find = |platform: &str, only| find_browser_on(platform, only, std::slice::from_ref(&apps), &none, &cache);
    assert_eq!(find("darwin", false), None);
    for path in [chrome.clone(), chromium(900), chromium(1200), linux(3)] {
        script(&path, "");
    }
    assert_eq!(find("darwin", false), Some(("Google Chrome".into(), chrome.clone())));
    assert_eq!(find("darwin", true), Some(("Google Chrome".into(), chrome.clone())));
    std::fs::remove_file(&chrome).unwrap();
    assert_eq!(find("darwin", false), Some(("Chromium (Playwright cache)".into(), chromium(1200))));
    assert_eq!(find("darwin", true), None);
    assert_eq!(find("linux", false), Some(("Chromium (Playwright cache)".into(), linux(3))));
    let path = |name: &str| (name == "chromium").then(|| linux(3));
    let found = find_browser_on("linux", false, &[], &path, &home.path().join("empty"));
    assert_eq!(found, Some(("Chromium".into(), linux(3))));
}

#[test]
fn an_explicit_engine_resolves_to_itself_or_fails_without_falling_back() {
    let installed = |have: &'static [&'static str]| {
        move |engine: &'static str| {
            let located = Located { engine, name: engine.into(), binary: engine.into(), is_nexus: true };
            Ok(have.contains(&engine).then_some(located))
        }
    };
    let resolve = |configured, have| launcher::resolve_engine_with(configured, installed(have)).map(|f| f.engine);
    assert_eq!(resolve(engines::AUTO, &[engines::CEF, engines::CHROME_FOR_TESTING, engines::SYSTEM]), Ok(engines::CEF));
    assert_eq!(
        resolve(engines::AUTO, &[engines::CHROME_FOR_TESTING, engines::SYSTEM]),
        Ok(engines::CHROME_FOR_TESTING)
    );
    assert_eq!(resolve(engines::AUTO, &[engines::SYSTEM]), Ok(engines::SYSTEM));
    assert!(resolve(engines::AUTO, &[]).unwrap_err().0.contains("nexus browser init"));
    for engine in [engines::CEF, engines::CHROME_FOR_TESTING, engines::SYSTEM] {
        assert_eq!(resolve(engine, &[engines::CEF, engines::CHROME_FOR_TESTING, engines::SYSTEM]), Ok(engine));
        // Every other engine is available: an explicit choice still fails.
        let others: &'static [&'static str] = match engine {
            engines::CEF => &[engines::CHROME_FOR_TESTING, engines::SYSTEM],
            engines::CHROME_FOR_TESTING => &[engines::CEF, engines::SYSTEM],
            _ => &[engines::CEF, engines::CHROME_FOR_TESTING],
        };
        let error = resolve(engine, others).unwrap_err().0;
        assert!(error.contains(&format!("browser.engine is '{engine}'")), "{error}");
        assert!(error.contains("browser.engine = auto"), "{error}");
    }
    if std::env::var_os(launcher::ENGINE_ENV).is_some() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let dirs = dirs(home.path());
    let error = launcher::resolve_engine(&dirs, engines::CEF).unwrap_err();
    assert!(error.0.starts_with("browser.engine is 'cef'") && error.0.contains("browser.engine = auto"), "{error}");
    let status = launcher::engine_status(&dirs, engines::CEF);
    assert_eq!((status["selected"].as_str(), status["live_viewer"].as_bool()), (Some("cef"), Some(false)));
    assert!(status["resolved"].is_null() && status["error"].as_str().unwrap().contains("browser.engine is 'cef'"));

    let engine = dirs.engine_dir(ENGINE_VERSION).join("nexus-browser-engine");
    script(&engine, "#!/bin/sh\n");
    for configured in [engines::AUTO, engines::CEF, "flamefox"] {
        let found = launcher::resolve_engine(&dirs, configured).unwrap();
        assert_eq!((found.engine, &found.binary), (engines::CEF, &engine), "{configured}");
    }
    let status = launcher::engine_status(&dirs, engines::CEF);
    assert_eq!((status["resolved"].as_str(), status["name"].as_str()), (Some("cef"), Some("Nexus Browser")));
    assert_eq!(status["binary"], engine.to_str().unwrap());
    assert!(status["live_viewer"] == true && status["error"].is_null());
}
