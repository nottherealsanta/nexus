//! `test_browser.py`: the two browser-use processes, tab ownership, cleanup, and the tabs view.

use std::path::Path;
use std::time::Duration;

use nx_browser::assets;
use nx_browser::cdp::CdpError;
use nx_browser::discovery::{install_hint_for, requirements_from};
use nx_browser::process::{MINIMIZED_HINT, RESTART_NOTICE, default_command};
use nx_browser::tools::*;
use serde_json::{Value, json};

use crate::support::*;

const BLANKS: &str = "print([t for t in TABS if INFO[t][1] in ('', 'about:blank')])";

fn engine(resolved: Option<&str>, selected: &str) -> Value {
    json!({"selected": selected, "resolved": resolved, "name": resolved.map(|_| "Nexus Browser"),
           "binary": resolved.map(|_| "/c"), "error": "browser.engine is 'cef', but none"})
}

#[test]
fn definitions_and_fixed_texts_name_only_the_two_tools() {
    let names: Vec<&str> = specs().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["browser_exec", "browser_screenshot"]);
    for spec in specs() {
        let browser = &spec.parameters["properties"]["browser"];
        assert_eq!((&browser["enum"], &browser["default"]), (&json!(["nexus", "user"]), &json!("nexus")));
        assert!(!spec.parameters["properties"]["reason"].is_null());
        assert!(!spec.parameters["required"].as_array().is_some_and(|r| r.contains(&json!("reason"))));
        let text = format!("{}{}", spec.description, spec.parameters);
        assert!(!text.contains("start_remote_daemon") && !text.contains("browser_login"));
    }
    assert!(definition(EXEC).unwrap().description.contains("needs a `reason`"));
    assert_eq!(definition(SCREENSHOT).unwrap().parameters["properties"]["max_dim"]["maximum"], 1800);
    assert!(definition("browser_login").is_none());
    assert!(error_summary(EXEC, "SyntaxError: line 3").starts_with("SyntaxError (line 3):"));
    assert_eq!(
        error_summary(SCREENSHOT, "Timed Out"),
        "Screenshot timed out; the page may be busy. Retry once with full=false."
    );
    let upstream = "No Chrome, Chromium or Edge found (tried a). Install one or run `browser-use install` \
                    (Playwright's Chromium), or pass executable_path=... Install Google Chrome or Chromium on this \
                    machine (or run `sudo apt-get install -y libatomic1 && browser-use install`).";
    let cleaned = scrub(upstream);
    assert!(!cleaned.contains("browser-use install") && !cleaned.contains("Playwright"), "{cleaned}");
    assert!(cleaned.contains("Chrome or Chromium"));
}

#[test]
fn requirements_name_each_gap_and_its_fix() {
    let needed = requirements_from(None, engine(None, "auto"), None, Vec::new(), false);
    assert_eq!((needed["ok"].as_bool(), needed["mode"].as_str()), (Some(false), Some("own")));
    let problems = needed["problems"].to_string();
    assert!(problems.contains("uvx was not found") && problems.contains("nexus browser init"), "{problems}");

    let chrome = json!({"name": "Google Chrome", "path": "/c"});
    let found = requirements_from(Some("/bin/uvx".into()), engine(Some("cef"), "auto"), Some(chrome), Vec::new(), true);
    assert_eq!((found["ok"].as_bool(), found["mode"].as_str()), (Some(true), Some("chrome")));
    assert_eq!(found["problems"], json!([]));
    assert_eq!(found["browser"], json!({"name": "Nexus Browser", "path": "/c"}));
    assert!(found["note"].as_str().unwrap().contains("remote debugging"));
    let without = requirements_from(Some("/bin/uvx".into()), engine(Some("cef"), "auto"), None, Vec::new(), false);
    assert!(without["chrome"].is_null() && without["ok"] == true, "Google Chrome is optional");
    let explicit = requirements_from(Some("/bin/uvx".into()), engine(None, "cef"), None, Vec::new(), false);
    assert!(explicit["problems"][0].as_str().unwrap().starts_with("browser.engine is 'cef'"));

    for platform in ["darwin", "linux", "win32"] {
        let hint = install_hint_for(platform).to_lowercase();
        assert!(hint.contains("chrome") && !hint.contains("playwright") && !hint.contains("browser-use"), "{hint}");
        assert!(!hint.contains("uvx --from"));
    }
    assert!(install_hint_for("darwin").contains("brew install --cask google-chrome"));
}

#[tokio::test]
async fn the_real_command_runs_the_written_out_launcher_under_uvx_and_blocks_the_playwright_download() {
    let env = env();
    env.launching();
    // Never the machine's real uvx: starting fails, after the command is made.
    *locked(&env.machine.uvx) = Some("/no/such/uvx".into());
    env.service.nexus.options().command = Vec::new();
    assert!(env.call("s", EXEC, json!({"code": "print(1)"})).await.is_err());
    let script = env.home.path().join("browser/assets/browser_launch.py");
    let config = env.connection(0).config.clone();
    assert_eq!(config.command, "/no/such/uvx");
    assert_eq!(config.args, [&default_command(&script)[1..], &["--cli-mcp".to_owned()]].concat());
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.contains("NEXUS_BROWSER_HEADLESS") && text.contains("_install_chromium"));
}

#[test]
fn the_written_out_assets_replace_edits_and_drop_stale_extension_files() {
    let home = tempfile::tempdir().unwrap();
    let root = assets::unpack(home.path()).unwrap();
    for (name, text) in assets::FILES {
        assert_eq!(std::fs::read_to_string(root.join(name)).unwrap(), *text, "{name}");
    }
    std::fs::write(root.join("browser_extension/content.js"), "edited").unwrap();
    std::fs::write(root.join("browser_extension/old.js"), "stale").unwrap();
    assets::unpack(home.path()).unwrap();
    assert!(!root.join("browser_extension/old.js").exists());
    assert_ne!(std::fs::read_to_string(root.join("browser_extension/content.js")).unwrap(), "edited");
}

#[test]
fn the_compiled_in_assets_equal_the_python_tree_while_it_exists() {
    let python = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nexus");
    if !python.join("browser_launch.py").is_file() {
        return;
    }
    let ours = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut names: Vec<String> = ["browser_launch.py", "browser_hittest.js", "browser_pause.js"].map(Into::into).into();
    for folder in ["browser_extension", "browser_theme"] {
        for entry in std::fs::read_dir(python.join(folder)).unwrap() {
            names.push(format!("{folder}/{}", entry.unwrap().file_name().to_string_lossy()));
        }
    }
    for name in &names {
        assert_eq!(std::fs::read(python.join(name)).unwrap(), std::fs::read(ours.join(name)).unwrap(), "{name}");
        // The two in-page scripts are compiled in by `page`, everything else is written out.
        let in_page = ["browser_hittest.js", "browser_pause.js"].contains(&name.as_str());
        assert!(in_page || assets::FILES.iter().any(|(known, _)| known == name), "{name} is not written out");
    }
}

#[tokio::test]
async fn processes_start_on_the_first_call_and_their_names_are_isolated() {
    let (first, second) = (env(), env());
    assert_eq!(first.connections(), 0);
    assert!(first.service.tabs().await.is_empty());
    assert_eq!(first.connections(), 0, "listing is not a reason to launch");
    first.go("s", "print(1)").await;
    second.go("s", "print(1)").await;
    first.user("s", "print(1)").await.unwrap();
    let connections = [first.connection(0), second.connection(0), first.connection(1)];
    let names: Vec<String> = connections.iter().map(|c| c.env("BU_NAME").unwrap().to_owned()).collect();
    assert!(names[0] != names[1] && names[0] != names[2] && names[1] != names[2], "{names:?}");
    for connection in &connections {
        assert_eq!((connection.env("BH_RUNTIME_DIR_SHARED"), connection.env("BH_TAB_MARKER")), (Some("1"), Some("0")));
    }
    first.service.stop().await;
    assert!(connections[0].retired.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(connections[0].pid().await, None, "the process was closed");
    first.go("s", "print(1)").await;
    assert_ne!(first.connection(2).env("BU_NAME").unwrap(), names[0]);
}

#[tokio::test]
async fn every_session_shares_one_process_whose_namespace_persists() {
    let env = env();
    let first = env.go("a", "shared = 41\nprint(shared + 1, FLAG)").await;
    assert!(first.contains("42 --mcp") && !first.contains("browser restarted"), "{first}");
    let second = env.go("b", "print(shared)").await;
    assert!(second.contains("41") && !second.contains("browser restarted"), "{second}");
    assert_eq!(env.connections(), 1);
    let (shot, _) = env.call("a", SCREENSHOT, json!({})).await.unwrap();
    assert_eq!(shot.content[0]["type"], "image");
    env.service.close().await;
    assert_eq!(env.connection(0).pid().await, None);
}

#[tokio::test]
async fn screenshots_never_exceed_the_image_size_limit() {
    let env = env();
    env.go("s", "print(1)").await;
    for (given, sent) in [
        (json!({}), 1200),
        (json!({"max_dim": 5000}), 1800),
        (json!({"max_dim": 0}), 1800),
        (json!({"max_dim": true}), 1800),
        (json!({"max_dim": 900}), 900),
        (json!({"full": true}), 1200),
    ] {
        env.call("s", SCREENSHOT, given.clone()).await.unwrap();
        let mut arguments = lock_last(&env);
        assert_eq!(arguments["max_dim"], sent, "{given}");
        arguments.as_object_mut().unwrap().remove("max_dim");
        let mut expected = given.clone();
        expected.as_object_mut().unwrap().remove("max_dim");
        assert_eq!(arguments, expected);
    }
}

fn lock_last(env: &Env) -> Value {
    locked(&env.connection(0).calls).last().unwrap().1.clone()
}

#[tokio::test]
async fn showing_the_window_restarts_headed_and_says_so() {
    let env = env();
    assert!(env.go("s", "print(FLAG, 'headless=' + HEADLESS)").await.contains("--mcp headless=1"));
    env.host.show_window.store(true, std::sync::atomic::Ordering::Relaxed);
    let headed = env.go("s", "print('headless=' + HEADLESS)").await;
    assert!(headed.contains("headless=0") && headed.contains("browser restarted"), "{headed}");
    env.host.show_window.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(env.go("s", "print('headless=' + HEADLESS)").await.contains("headless=1"));
}

#[tokio::test]
async fn a_dead_process_restarts_on_the_next_call_and_says_the_state_is_gone() {
    let env = env();
    assert!(!env.go("s", "x = 1\nprint('first')").await.contains("browser restarted"));
    let dead = env.call("s", EXEC, json!({"code": "import os\nos._exit(1)"})).await.unwrap_err();
    assert!(matches!(dead, BrowserError::Call(_)) && dead.to_string().contains("unavailable"), "{dead}");
    let next = env.go("s", "print('x' in globals())").await;
    assert!(next.starts_with(RESTART_NOTICE) && next.contains("False"), "{next}");
    let steady = env.go("s", "print('steady')").await;
    assert!(steady.contains("steady") && !steady.contains("browser restarted"), "{steady}");
}

#[tokio::test]
async fn after_a_daemon_restart_the_first_call_says_the_browser_restarted() {
    let env = env();
    let (_, notice) = env.service.call("s", EXEC, json!({"code": "print(2)"}), |b| b == NEXUS).await.unwrap();
    assert_eq!(notice.as_deref(), Some(RESTART_NOTICE));
}

#[tokio::test]
async fn a_call_says_what_is_missing_instead_of_failing_to_start() {
    let env = env();
    env.launching();
    *locked(&env.machine.requirements) =
        json!({"ok": false, "uvx": null, "problems": ["no Chrome was found: install Google Chrome"]});
    for browser in [NEXUS, CHROME] {
        let arguments = json!({"code": "print(1)", "browser": browser});
        let error = env.call("s", EXEC, arguments).await.map(|_| ()).unwrap_err();
        assert!(matches!(error, BrowserError::Unavailable(_)), "{error}");
        assert!(error.to_string().contains("cannot start") && error.to_string().contains("install Google Chrome"));
    }
    assert_eq!(env.connections(), 0);
    let bad = env.call("s", EXEC, json!({"browser": "firefox"})).await.map(|_| ()).unwrap_err();
    assert_eq!(bad.to_string(), "browser must be one of nexus, user");
}

#[tokio::test]
async fn show_and_hide_helpers_work_on_the_current_page_and_are_clear_no_ops_when_headless() {
    let env = env();
    let headless = env.go("s", "print(show_browser())\nprint(hide_browser())").await;
    assert!(headless.contains("headless on this host, so there is no window to show"), "{headless}");
    assert!(headless.contains("headless on this host, so there is no window to hide"));
    env.host.show_window.store(true, std::sync::atomic::Ordering::Relaxed);
    let out = env
        .go(
            "s",
            "new_tab('https://shop.example/cart')\nswitch_tab(TABS[-1])\nprint(show_browser())\nprint(WINDOW_STATE)\n\
             print(ACTIVATED)\nprint(hide_browser())\nprint(WINDOW_STATE)",
        )
        .await;
    assert!(out.contains("The Nexus browser window is now visible on this page."), "{out}");
    assert!(out.contains("['normal']") && out.contains("['minimized']") && out.contains("tab-1"));
    assert!(out.contains("The Nexus browser window is now minimised."));
}

#[tokio::test]
async fn a_new_page_on_a_minimized_window_hints_once_and_the_helper_publishes_the_window_state() {
    let env = env();
    env.launching();
    let opened = env.go("s", "tid = new_tab('https://shop.example/cart')\nswitch_tab(TABS[-1])").await;
    assert!(opened.contains(MINIMIZED_HINT), "{opened}");
    let again = env.go("s", "goto_url('https://shop.example/other')").await;
    assert!(!again.contains(MINIMIZED_HINT), "{again}");
    env.host.clear();
    // The helper restored the window behind Core; CDP now says "normal".
    env.go("s", "print('show_browser(')").await;
    assert_eq!(env.service.window(), "normal");
    assert_eq!(env.host.of("browser.window"), [json!({"browser": "nexus", "window": "normal", "extension": false})]);
    let visible = env.go("s", "new_tab('https://shop.example/third')").await;
    assert!(!visible.contains(MINIMIZED_HINT), "{visible}");
}

#[tokio::test]
async fn the_unowned_blank_startup_tab_closes_once_a_session_page_exists() {
    let env = env();
    env.go("s", "print(1)").await;
    let conn = env.connection(0);
    let code = "cdp('Target.createTarget', url='about:blank')";
    nx_browser::mcp::Connection::call(&*conn, EXEC, json!({"code": code})).await.unwrap();
    assert!(env.go("s", BLANKS).await.contains("tab-1"));
    env.open("s", "https://shop.example/cart").await;
    assert!(env.go("s", BLANKS).await.contains("[]"));
}

#[tokio::test]
async fn closing_a_tab_drops_it_and_closing_the_last_leaves_a_usable_blank_browser() {
    let env = env();
    let tab = env.open("s", "https://a.example/").await;
    let missing = env.service.close_tab("user-tab").await.unwrap_err();
    assert!(matches!(missing, BrowserError::TabNotFound(_)), "the user's tab: {missing}");
    env.go("s", "cdp('Target.closeTarget', targetId='user-tab')").await;
    env.service.close_tab(&tab).await.unwrap();
    assert!(matches!(env.service.close_tab(&tab).await, Err(BrowserError::TabNotFound(_))));
    assert!(env.service.tabs().await.is_empty());
    let out = env.go("s", &format!("print(TABS)\n{BLANKS}")).await;
    assert!(!out.contains(&tab) || out.contains("tab-"), "{out}");
    assert!(!out.trim_end().ends_with("[]"), "a blank tab was recreated: {out}");
    assert!(env.go("s", "print('alive')").await.contains("alive"));
}

#[tokio::test]
async fn the_tab_list_has_title_url_and_mode_and_events_follow_the_tabs() {
    let env = env();
    let changes = || env.host.of("browser.tabs");
    env.go("s", "new_tab('https://a.example/')").await;
    assert_eq!(changes(), [json!({"session": "s", "browser": "nexus"})]);
    let tabs = env.service.tabs().await;
    assert_eq!(tabs.len(), 1, "only tabs a session owns: {tabs:?}");
    assert_eq!(
        (&tabs[0]["session"], &tabs[0]["mode"], &tabs[0]["url"], &tabs[0]["title"]),
        (&json!("s"), &json!("own"), &json!("https://a.example/"), &json!("Title of https://a.example/"))
    );
    env.host.clear();
    env.go("s", "print('nothing changes')").await;
    assert!(changes().is_empty());
    env.go("s", "navigate(TABS[-1], 'https://b.example/')").await;
    assert!(!changes().is_empty());
    assert_eq!(env.service.tabs().await[0]["url"], "https://b.example/");
    env.host.clear();
    env.service.close_tab(tabs[0]["id"].as_str().unwrap()).await.unwrap();
    assert!(!changes().is_empty());
    env.go("s", "new_tab('https://c.example/')").await;
    env.host.clear();
    env.service.stop().await;
    assert_eq!(changes(), [json!({"session": "s", "browser": "nexus"})]);
    assert!(env.service.tabs().await.is_empty());
}

#[tokio::test]
async fn a_session_owns_only_what_it_opened_and_only_that_closes_with_it() {
    let env = env();
    env.go("a", "new_tab('tabA1'); new_tab('tabA2')").await;
    env.go("b", "new_tab('tabB1')").await;
    assert_eq!((env.owned("a").await.len(), env.owned("b").await.len()), (2, 1));
    env.service.release(&["a".into()]).await;
    let out = env.go("b", "print(TABS)").await;
    assert!(out.contains("user-tab") && out.contains(&env.owned("b").await[0]), "{out}");
    assert_eq!(out.matches("tab-").count(), 1);
    assert!(env.owned("a").await.is_empty());
}

#[tokio::test]
async fn closing_the_service_closes_the_agents_tabs_but_not_the_users() {
    let env = env();
    env.go("s", "new_tab('x')").await;
    let conn = env.connection(0);
    env.service.stop().await;
    let closes: Vec<String> = conn.codes().into_iter().filter(|c| c.contains("closeTarget")).collect();
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(closes[0].contains("tab-1") && !closes[0].contains("user-tab"));
}

#[tokio::test]
async fn concurrent_sessions_get_their_own_tabs() {
    let env = env();
    let one = |i: usize| {
        let code = format!("new_tab('t{i}'); import time; time.sleep(0.05); new_tab('u{i}')");
        let env = &env;
        async move { env.go(&format!("s{i}"), &code).await }
    };
    tokio::join!(one(0), one(1), one(2));
    let mut all = Vec::new();
    for i in 0..3 {
        let owned = env.owned(&format!("s{i}")).await;
        assert_eq!(owned.len(), 2);
        all.extend(owned);
    }
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 6);
}

#[tokio::test]
async fn idle_tabs_close_after_ten_minutes_then_the_process_quits_and_starts_again() {
    let env = env();
    env.go("a", "new_tab('tabA1')").await;
    env.advance(300.0);
    env.go("b", "new_tab('tabB1')").await;
    env.advance(301.0);
    env.service.nexus.reap().await;
    assert!(env.owned("a").await.is_empty() && !env.owned("b").await.is_empty());
    assert!(!env.go("b", "print(TABS)").await.contains("tab-1"));
    env.advance(601.0);
    env.service.nexus.reap().await;
    assert_eq!(env.connection(0).pid().await, None, "no use anywhere: the process quit");
    assert!(env.service.tabs().await.is_empty());
    let out = env.go("a", "print('again')").await;
    assert!(out.contains("again") && out.contains("browser restarted"), "{out}");
    assert_eq!(env.connections(), 2);
}

#[tokio::test]
async fn a_call_that_is_given_up_still_records_its_tabs_and_frees_the_turn() {
    let env = env();
    env.go("s", "print(1)").await;
    let marker = env.home.path().join("running");
    let release = env.home.path().join("release");
    let code = format!(
        "new_tab('https://a.example/')\nimport os, time\nopen({marker:?}, 'w').close()\n\
         while not os.path.exists({release:?}): time.sleep(0.01)"
    );
    let service = env.service.clone();
    let call = tokio::spawn(async move { service.call("s", EXEC, json!({"code": code}), |_| false).await.map(|_| ()) });
    while !marker.exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let busy = env.service.clear_profile().await.unwrap_err();
    assert!(matches!(busy, BrowserError::Busy(_)), "{busy}");
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    std::fs::write(&release, "").unwrap();
    env.go("s", "print(2)").await;
    assert_eq!(env.owned("s").await.len(), 1, "the abandoned call's tab is still the session's");
}

#[tokio::test]
async fn clearing_the_profile_stops_the_browser_and_deletes_it() {
    let env = env();
    env.launching();
    env.go("s", "new_tab('x')").await;
    let profile = env.machine.dirs.profile_dir();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("Cookies"), "secret").unwrap();
    env.service.clear_profile().await.unwrap();
    assert!(!profile.exists() && env.service.window() == "stopped");
    assert!(!locked(&env.machine.launched)[0].0.alive());
}

#[tokio::test]
async fn front_needs_a_visible_browser_and_an_owned_tab() {
    let env = env();
    let tab = env.open("s", "https://a.example/").await;
    let hidden = env.service.front(&tab).await.unwrap_err();
    assert_eq!(hidden.to_string(), "the browser is hidden; turn on Show browser window");
    assert!(matches!(hidden, BrowserError::TabHidden(_)));
    assert!(matches!(env.service.front("user-tab").await, Err(BrowserError::TabNotFound(_))));
    env.host.show_window.store(true, std::sync::atomic::Ordering::Relaxed);
    env.go("s", "new_tab('https://b.example/')").await; // restarts headed: the ids start again
    let tab = env.owned("s").await.remove(0);
    env.service.front(&tab).await.unwrap();
    assert!(env.go("s", "print(ACTIVATED)").await.contains(&tab));
    let event = env.host.of("browser.front").pop().unwrap();
    assert_eq!(event, json!({"tab": tab, "browser": "nexus", "activate": true}));
}

#[tokio::test]
async fn the_users_browser_is_listed_as_chrome_and_can_be_fronted() {
    let env = env();
    env.user("s", "new_tab('https://a.example/')").await.unwrap();
    let tabs = env.service.tabs().await;
    assert_eq!((&tabs[0]["mode"], &tabs[0]["browser"]), (&json!("chrome"), &json!("user")));
    env.service.front(tabs[0]["id"].as_str().unwrap()).await.unwrap();
}

/// Two owned tabs, one of them closed behind Core's back; returns `(dead, live)`.
async fn lost_tab(env: &Env, code: &str) -> (String, String) {
    let live = env.open("s", "https://a.example/").await;
    let dead = env.open("s", "https://b.example/").await;
    let conn = env.connection(0);
    let code = code.replace("DEAD", &dead);
    nx_browser::mcp::Connection::call(&*conn, EXEC, json!({"code": code})).await.unwrap();
    (dead, live)
}

const CLOSE: &str = "cdp('Target.closeTarget', targetId='DEAD')";
const RESTARTED: &str = "TABS[:] = ['user-tab', 'tab-9']\nINFO['tab-9'] = ('New page', 'https://new.example/')";

fn restored(env: &Env) -> Vec<Value> {
    env.window().sent("Browser.getWindowForTarget").iter().map(|p| p["targetId"].clone()).collect()
}

#[tokio::test]
async fn show_drops_a_tab_closed_outside_nexus_and_falls_back_to_a_live_one() {
    let env = env();
    env.launching();
    let (dead, live) = lost_tab(&env, CLOSE).await;
    env.host.clear();
    env.service.show(Some(&dead)).await.unwrap();
    assert_eq!(restored(&env).last().unwrap(), &json!(live));
    assert_eq!(env.owned("s").await, [live]);
    assert!(env.host.of("browser.tabs").contains(&json!({"session": "s", "browser": "nexus"})));
}

#[tokio::test]
async fn show_after_a_browser_restart_drops_stale_ownership_and_just_shows_the_window() {
    let env = env();
    env.launching();
    let (dead, _) = lost_tab(&env, RESTARTED).await;
    env.service.show(Some(&dead)).await.unwrap();
    assert!(env.owned("s").await.is_empty());
    let shown = restored(&env).pop().unwrap();
    assert!(shown == "user-tab" || shown == "tab-9", "{shown}");
}

#[tokio::test]
async fn front_on_a_lost_tab_says_it_is_closed_and_drops_it() {
    for (code, survivors) in [(CLOSE, 1), (RESTARTED, 0)] {
        let env = env();
        env.launching();
        let (dead, _) = lost_tab(&env, code).await;
        let error = env.service.front(&dead).await.unwrap_err();
        assert!(matches!(error, BrowserError::TabClosed(_)), "{error}");
        assert!(error.to_string().contains("closed") && !error.to_string().contains("CDP"));
        assert_eq!(env.owned("s").await.len(), survivors);
    }
}

#[tokio::test]
async fn a_stale_window_target_is_unavailable_not_an_internal_error() {
    let env = env();
    env.launching();
    let tab = env.open("s", "https://a.example/").await;
    env.window().answers(|method, _| match method {
        "Browser.getWindowForTarget" => {
            Err(CdpError::Failed("CDP: {'code': -32000, 'message': 'No target with given id'}".into()))
        }
        _ => Ok(json!({})),
    });
    for error in [env.service.front(&tab).await.unwrap_err(), env.service.show(Some(&tab)).await.unwrap_err()] {
        assert!(matches!(error, BrowserError::TabUnavailable(_)), "{error}");
        assert!(!error.to_string().contains("CDP"), "{error}");
    }
}

#[tokio::test]
async fn show_restores_on_a_live_page_when_the_startup_page_is_gone() {
    let env = env();
    env.launching();
    env.window().answers(|method, params| match method {
        "Browser.getWindowForTarget" if params["targetId"] == "startup" => Err(CdpError::Failed("No target".into())),
        "Target.getTargets" => Ok(json!({"targetInfos": [{"targetId": "live", "type": "page"}]})),
        _ => Ok(json!({"windowId": 1})),
    });
    env.go("s", "print(1)").await;
    let launched = locked(&env.machine.launched)[0].0.clone();
    launched.show(None).await.unwrap();
    assert_eq!(launched.window(), "normal");
    assert_eq!(env.window().sent("Target.activateTarget").last().unwrap()["targetId"], "live");
}

#[tokio::test]
async fn a_tab_preview_activates_nothing_and_does_not_count_as_activity() {
    let env = env();
    let tab = env.open("s", "https://a.example/").await;
    env.advance(599.0);
    let (data, kind) = env.service.screenshot(&tab).await.unwrap();
    assert!(kind == "image/png" || kind == "image/jpeg");
    assert!(data.starts_with(b"\x89PNG") && String::from_utf8_lossy(&data).contains(&tab), "that target's own session");
    let out = env.go("t", "print(ACTIVATED, ATTACHED)").await;
    assert!(out.contains("[] [") && out.contains(&tab), "{out}");
    assert!(matches!(env.service.screenshot("user-tab").await, Err(BrowserError::TabNotFound(_))));
    env.advance(2.0);
    env.service.nexus.reap().await;
    assert!(env.owned("s").await.is_empty(), "the preview did not keep the session alive");
}

#[tokio::test]
async fn a_slow_tab_preview_is_unavailable_not_a_wait() {
    let env = env();
    let tab = env.open("s", "https://a.example/").await;
    env.go("s", "slow(1.0)").await;
    env.service.nexus.options().shot_timeout = Duration::from_millis(100);
    let error = env.service.screenshot(&tab).await.unwrap_err();
    assert!(matches!(error, BrowserError::TabUnavailable(_)), "{error}");
}

#[tokio::test]
async fn the_agents_namespace_is_unchanged_by_nexus_snippets() {
    let env = env();
    let out = env
        .go("s", "new_tab('https://a.example/')\nprint(sorted(k for k in globals() if k.startswith('_nexus')))")
        .await;
    assert!(out.contains("[]"), "{out}");
}

#[tokio::test]
async fn calls_route_to_their_own_browser_and_keep_separate_namespaces() {
    let env = env();
    assert!(env.service.uses("s").is_empty());
    let own = env.go("s", "x = 'N'\nprint(FLAG)").await;
    assert!(own.contains("--mcp") && !own.contains("--cli-mcp"), "{own}");
    assert_eq!(env.service.uses("s"), ["nexus"]);
    let (chrome, notice) = env.user("s", "x = 'C'\nprint(FLAG)").await.unwrap();
    assert!(text(&chrome).contains("--cli-mcp"));
    assert_eq!(notice, None, "the second browser's first start is not a restart");
    assert!(env.go("s", "print(x, FLAG)").await.contains("N --mcp"));
    assert!(text(&env.user("s", "print(x, FLAG)").await.unwrap().0).contains("C --cli-mcp"));
    let (shot, _) = env.call("s", SCREENSHOT, json!({"browser": "user", "reason": "r"})).await.unwrap();
    assert_eq!(shot.content[0]["type"], "image");
    assert_eq!(env.service.uses("s"), ["nexus", "user"]);
    assert!(!lock_last(&env).as_object().unwrap().contains_key("reason"));
}

#[tokio::test]
async fn both_browsers_run_at_the_same_time_without_cross_talk() {
    let env = env();
    let home = env.home.path().to_str().unwrap().to_owned();
    let code = format!(
        "import time\nfrom pathlib import Path\nhome = Path({home:?})\nmine = home / FLAG\n\
         other = home / ('--cli-mcp' if FLAG == '--mcp' else '--mcp')\nmine.touch()\n\
         deadline = time.monotonic() + 10\nwhile not other.exists() and time.monotonic() < deadline: time.sleep(0.01)\n\
         print('flag', FLAG, 'overlap', other.exists())"
    );
    let (nexus, chrome) = tokio::join!(env.go("s", &code), env.user("s", &code));
    assert!(nexus.contains("flag --mcp overlap True"), "{nexus}");
    assert!(text(&chrome.unwrap().0).contains("flag --cli-mcp overlap True"));
}

#[tokio::test]
async fn tabs_are_owned_per_session_and_browser_and_listed_together() {
    let env = env();
    env.go("s", "new_tab('n1'); new_tab('n2')").await;
    env.user("s", "new_tab('c1')").await.unwrap();
    env.go("o", "new_tab('n3')").await;
    let tabs = env.service.tabs().await;
    let of = |session: &str, browser: &str, mode: &str| {
        tabs.iter().filter(|t| t["session"] == session && t["browser"] == browser && t["mode"] == mode).count()
    };
    assert_eq!((of("s", "nexus", "own"), of("s", "user", "chrome"), of("o", "nexus", "own")), (2, 1, 1));
    env.service.release(&["s".into()]).await;
    assert_eq!(env.service.tabs().await.iter().map(|t| t["session"].clone()).collect::<Vec<_>>(), [json!("o")]);
}

#[tokio::test]
async fn takeover_moves_an_idle_sessions_tab_and_tells_it() {
    let env = env();
    let tab = env.open("a", "https://a.example/").await;
    env.go("b", &format!("switch_tab('{tab}')\nprint(PINNED)")).await;
    assert_eq!(env.service.owner_of_target(&tab).as_deref(), Some("b"));
    assert!(env.owned("a").await.is_empty());
    let notices = locked(&env.host.notices).clone();
    assert!(notices[0].0 == "a" && notices[0].1.contains("browser tab taken over"), "{notices:?}");
    assert!(notices[0].1.contains("https://a.example/"));
    env.service.release(&["b".into()]).await;
    assert!(env.service.tabs().await.is_empty());
    assert!(!env.go("c", "print(TABS)").await.contains(&tab), "it still closes with its new owner");
}

#[tokio::test]
async fn takeover_is_refused_while_the_owner_is_busy_for_literal_and_run_time_ids() {
    let env = env();
    let tab = env.open("a", "https://a.example/").await;
    locked(&env.host.busy).push("a".into());
    let literal = env.call("b", EXEC, json!({"code": format!("switch_tab('{tab}')\nprint('pinned')")})).await;
    let error = literal.map(|_| ()).unwrap_err();
    assert!(matches!(error, BrowserError::TabBusy(_)) && error.to_string().contains("working right now"), "{error}");
    let pick = "t = [x['targetId'] for x in list_tabs() if x['url'] == 'https://a.example/'][0]\n\
                switch_tab(t)\nprint('pinned', t)";
    let out = env.go("b", pick).await;
    assert!(out.contains("working right now") && !out.contains("pinned"), "{out}");
    assert_eq!(env.service.owner_of_target(&tab).as_deref(), Some("a"));
    assert!(locked(&env.host.notices).is_empty());
    locked(&env.host.busy).clear();
    assert!(env.go("b", pick).await.contains(&format!("pinned {tab}")));
    assert_eq!(env.service.owner_of_target(&tab).as_deref(), Some("b"));
    assert_eq!(locked(&env.host.notices).len(), 1);
    env.go("b", "switch_tab(list_tabs()[0]['targetId'])").await;
    assert_eq!(env.service.owner_of_target("user-tab").as_deref(), Some("b"), "an unowned tab is adopted");
}

#[tokio::test]
async fn an_adopted_tab_stays_open_when_the_session_ends() {
    let env = env();
    env.go("s", "switch_tab('user-tab')").await;
    assert_eq!(env.owned("s").await, ["user-tab"]);
    env.service.release(&["s".into()]).await;
    assert!(env.go("t", "print(TABS)").await.contains("user-tab"));
}

#[tokio::test]
async fn a_blank_page_the_agent_navigates_becomes_its_tab() {
    let env = env();
    env.go("s", "print(1)").await;
    let conn = env.connection(0);
    let code = "cdp('Target.createTarget', url='about:blank')";
    nx_browser::mcp::Connection::call(&*conn, EXEC, json!({"code": code})).await.unwrap();
    env.go("b", "navigate('tab-1', 'https://shop.example/')").await;
    assert_eq!(env.owned("b").await, ["tab-1"]);
    env.service.release(&["b".into()]).await;
    assert!(!env.go("c", "print(TABS)").await.contains("tab-1"), "it was opened for the session, so it closes");
}

const OWN_CHROMIUM: &str = "Browser: this server's own Chromium on a temp profile, not your Chrome";

#[tokio::test]
async fn the_users_browser_never_falls_back_to_browser_uses_own_chromium() {
    let env = env();
    let note = format!("{OWN_CHROMIUM} (discovery file is inaccessible).");
    env.service.chrome.options().extra_env = vec![("FIXTURE_NOTE".into(), note)];
    for tool in [EXEC, SCREENSHOT] {
        let arguments = json!({"code": "print('RAN')", "browser": "user", "reason": "r"});
        let error = env.call("s", tool, arguments).await.map(|_| ()).unwrap_err();
        assert!(matches!(error, BrowserError::ChromeUnreachable(_)), "{error}");
        let message = error.to_string();
        assert!(message.contains("remote debugging") && message.contains("discovery file is inaccessible"));
        assert!(message.contains("browser: \"nexus\"") && !message.contains("must enable"), "{message}");
    }
    for at in 0..env.connections() {
        assert!(!env.connection(at).codes().iter().any(|c| c.contains("RAN")), "nothing was run");
        assert_eq!(env.connection(at).pid().await, None, "nothing was kept in the fallback");
    }
    assert!(env.go("s", "print('N', FLAG)").await.contains("N --mcp"));
    assert!(env.service.tabs().await.is_empty());
    env.service.chrome.options().extra_env.clear();
    assert!(text(&env.user("s", "print(FLAG)").await.unwrap().0).contains("--cli-mcp"));
}

#[tokio::test]
async fn an_unreachable_user_browser_endpoint_and_a_changed_setting() {
    let env = env();
    env.launching();
    *locked(&env.machine.chrome) = Err("Google Chrome is not running.".into());
    let error = env.user("s", "print(1)").await.map(|_| ()).unwrap_err();
    assert!(matches!(error, BrowserError::ChromeUnreachable(_)), "{error}");
    *locked(&env.machine.chrome) = Ok(("Google Chrome".into(), "ws://127.0.0.1:9/x".into()));
    env.user("s", "print(1)").await.unwrap();
    assert_eq!(env.connection(0).env("BU_CDP_WS"), Some("ws://127.0.0.1:9/x"));
    assert_eq!(env.connection(0).env("BU_CDP_URL"), None);
    locked(&env.machine.settings).user_browser = "Brave".into();
    let (_, notice) = env.user("s", "print(1)").await.unwrap();
    assert_eq!(notice.as_deref(), Some(RESTART_NOTICE));
    assert_eq!(env.connections(), 2);
}

#[tokio::test]
async fn the_hidden_phone_browser_starts_lazily_and_ends_with_the_turn_the_session_or_idleness() {
    let env = env();
    env.go("s", "print(1)").await;
    assert!(locked(&env.machine.phones).is_empty());
    // Naming the helper is enough to start the phone browser before the call.
    let start = "print('new_phone_tab()')";
    env.go("s", start).await;
    let (phone, profile) = locked(&env.machine.phones)[0].clone();
    assert!(phone.alive() && profile.is_dir());
    env.go("s", start).await;
    assert_eq!(locked(&env.machine.phones).len(), 1);
    env.service.turn_ended("s").await;
    assert!(!phone.alive() && !profile.exists());
    env.go("s", start).await;
    env.service.release(&["s".into()]).await;
    let (phone, profile) = locked(&env.machine.phones)[1].clone();
    assert!(!phone.alive() && !profile.exists());
    env.go("s", start).await;
    env.service.nexus.options().phone_idle_seconds = 1.0;
    env.advance(2.0);
    env.service.nexus.reap().await;
    let (phone, profile) = locked(&env.machine.phones)[2].clone();
    assert!(!phone.alive() && !profile.exists());
    env.go("s", start).await;
    env.go("s", "print('close_phone()')").await;
    assert!(!locked(&env.machine.phones)[3].0.alive());
}

#[tokio::test]
async fn device_emulation_on_the_visible_browser_is_cleared_after_the_call() {
    let env = env();
    env.open("s", "https://a.example/").await;
    let out = env
        .go(
            "s",
            "switch_tab(TABS[-1])\n\
             cdp('Emulation.setDeviceMetricsOverride', width=390, height=797, deviceScaleFactor=3, mobile=True)\n\
             cdp('Emulation.setTouchEmulationEnabled', enabled=True, maxTouchPoints=5)\n\
             cdp('Emulation.setSafeAreaInsetsOverride', insets={'top': 47, 'bottom': 34})\nprint('set')",
        )
        .await;
    assert!(out.contains("device emulation reset") && out.contains("new_phone_tab"), "{out}");
    assert!(out.contains("hidden browser"));
    assert!(env.go("s", "print(EMULATION)").await.contains("{}"));
}

#[tokio::test]
async fn a_tab_opened_for_the_user_belongs_to_the_session() {
    let env = env();
    let tab = env.service.open_user_tab("s", "https://example.test/path").await.unwrap();
    assert_eq!(env.service.owner_of_target(&tab).as_deref(), Some("s"));
    assert_eq!(env.host.of("browser.open")[0], json!({"tab": tab, "browser": "nexus", "session": "s"}));
    assert_eq!(env.service.tabs().await[0]["url"], "https://example.test/path");
}
