//! The client against the Python SDK's own servers (`nexus-core/.venv`), stdio and remote with OAuth.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;

use nx_mcp::config::ServerConfig;
use nx_mcp::manager::McpManager;
use nx_mcp::oauth::Logins;
use nx_mcp::oauth_store;
use serde_json::{Value, json};

use crate::{HOME, kinds, manager};

const CORE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn python() -> String {
    format!("{CORE}/.venv/bin/python")
}

fn fixture() -> Value {
    json!({"command": python(), "args": [format!("{CORE}/tests/fixtures/mcp_fixture.py")]})
}

#[tokio::test]
async fn an_sdk_stdio_server_is_called_fenced_and_restarted_after_it_crashes() {
    let (manager, events) = manager(json!({"sdk": fixture()}));
    assert_eq!(manager.status()[0]["state"], "idle");
    let found = manager.search("echo", &["sdk".into()], None, 5).await;
    assert_eq!(found.matches[0].name(), "sdk/echo");
    assert!(events.lock().unwrap().contains(&("mcp.connected".into(), json!({"server": "sdk", "tools": 5}))));
    let (text, is_error) = manager.call_tool("sdk/echo", json!({"text": "hi"}), None).await.unwrap();
    assert!(!is_error && text.contains("HI") && text.contains("<untrusted-mcp-data>"), "{text}");
    assert_eq!(manager.approval_of("sdk/echo"), ("mcp__sdk__echo".into(), true));
    assert!(!manager.approval_of("sdk/write_note").1);
    assert!(manager.targets(Some(&["sdk".into()])).contains(&("sdk".into(), "echo".into())));
    assert!(manager.targets(Some(&[])).is_empty());
    let (evil, _) = manager.call_tool("sdk/evil", json!({}), None).await.unwrap();
    assert!(evil.matches("</untrusted-mcp-data>").count() == 1 && !evil.contains(['\u{1b}', '\u{202e}']), "{evil}");
    let save = |_: &str, _: &str, _: &str| Ok::<_, String>("art".into());
    let (shot, _) = manager.call_tool("sdk/screenshot", json!({}), Some(&save)).await.unwrap();
    assert!(shot.contains("caption") && shot.contains("saved as artifact art"), "{shot}");

    assert_eq!(manager.resources("sdk").await.unwrap()[0]["uri"], "note://hello");
    let read = manager.read_resource("sdk", "note://hello").await.unwrap();
    assert!(read.matches("</untrusted-mcp-data>").count() == 1 && read.contains("hello from a resource"), "{read}");
    assert!(manager.read_resource("sdk", "note://missing").await.is_err());
    assert_eq!(manager.prompts("sdk").await.unwrap()[0]["name"], "summarize");
    let prompt = manager.get_prompt("sdk", "summarize", Some(json!({"topic": "cats"}))).await.unwrap();
    assert!(prompt.contains("Summarize cats briefly.") && prompt.contains("kind: prompt"), "{prompt}");

    assert!(manager.call_tool("sdk/crash", json!({}), None).await.is_err());
    assert_eq!(manager.status()[0]["state"], "failed");
    assert!(kinds(&events).contains(&"mcp.failed".into()));
    let backing_off = manager.call_tool("sdk/echo", json!({"text": "x"}), None).await.unwrap_err();
    assert!(backing_off.0.contains("unavailable"), "{backing_off}");
    assert_eq!(manager.restart("sdk").await.unwrap()["state"], "connected");
    assert!(manager.call_tool("sdk/echo", json!({"text": "hi"}), None).await.unwrap().0.contains("HI"));
    let log = std::fs::read_to_string(manager.log_path("sdk")).unwrap();
    assert!(log.contains("fixture started"));
    manager.close().await;
}

struct Remote {
    child: Child,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
    url: String,
}

impl Remote {
    fn serve(options: Value) -> Self {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sdk_remote.py");
        let mut child = Command::new(python())
            .args([script, &options.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        Self { child, lines, url: first["url"].as_str().unwrap().into() }
    }

    fn ask(&mut self, command: &str) -> Value {
        writeln!(self.child.stdin.as_mut().unwrap(), "{command}").unwrap();
        serde_json::from_str(&self.lines.next().unwrap().unwrap()).unwrap()
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

/// Start a sign-in and be the browser: follow the link so the listener receives the redirect.
async fn sign_in(manager: &McpManager, name: &str) -> Value {
    let (states, mut state) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let logins = Logins::new(move |_, data| {
        let _ = states.send(data);
    });
    let config: ServerConfig = manager.config_for(name).unwrap();
    logins.start("global", config, Default::default(), Box::new(|| Box::pin(async {})));
    let first = state.recv().await.unwrap();
    let Some(link) = first["verification_uri"].as_str() else { return first };
    let page = reqwest::get(link).await.unwrap().text().await.unwrap();
    assert!(page.contains("Signed in"), "{page}");
    state.recv().await.unwrap()
}

/// One sign-in at a time: a pre-registered client has a fixed redirect port, and the tests share a home.
static SIGN_INS: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

#[tokio::test]
async fn a_bearer_header_connects_to_an_sdk_server_with_the_new_protocol() {
    let mut remote = Remote::serve(json!({"oauth": false}));
    let (manager, _) = manager(json!({
        "good": {"url": remote.url, "headers": {"Authorization": "Bearer s3cret"}},
        "wrong": {"url": remote.url, "headers": {"Authorization": "Bearer nope"}},
    }));
    assert_eq!(manager.restart("good").await.unwrap()["tools"], 1);
    assert!(manager.call_tool("good/echo", json!({"text": "hi"}), None).await.unwrap().0.contains("HI"));
    let seen = remote.ask("stats")["versions"].clone();
    assert!(seen.as_array().unwrap().iter().all(|v| v == "2026-07-28"), "{seen}");
    let wrong = manager.restart("wrong").await.unwrap();
    assert!(wrong["state"] == "failed" && wrong["error"].is_string() && wrong.get("auth").is_none(), "{wrong}");
    manager.close().await;
}

#[tokio::test]
async fn oauth_against_the_sdk_signs_in_refreshes_and_asks_again_after_revocation() {
    LazyLock::force(&HOME);
    let _one = SIGN_INS.lock().await;
    let mut remote = Remote::serve(json!({}));
    let (manager, _) = manager(json!({"sdkauth": {"url": remote.url}}));
    let row = manager.restart("sdkauth").await.unwrap();
    assert!(row["state"] == "failed" && row["auth"] == "required", "{row}");
    assert!(row["error"].as_str().unwrap().contains("sign in"));
    let done = sign_in(&manager, "sdkauth").await;
    assert_eq!(done["status"], "signed_in", "{done}");
    let row = manager.restart("sdkauth").await.unwrap();
    assert!(row["state"] == "connected" && row["auth"] == "signed_in" && row["tools"] == 1, "{row}");
    assert_eq!(remote.ask("expire")["registrations"], 1);
    // Sign-in records whose client and tokens these are.
    let stored = oauth_store::read(&oauth_store::key("global", &manager.config_for("sdkauth").unwrap())).unwrap();
    assert!(stored["issuer"].is_string() && stored["client"]["issuer"] == stored["issuer"], "{stored:?}");

    // The access token is gone and, by the stored time, expired: it is refreshed without the user.
    let key = oauth_store::key("global", &manager.config_for("sdkauth").unwrap());
    oauth_store::update(&key, serde_json::Map::from_iter([("expires_at".to_string(), json!(1.0))])).unwrap();
    assert_eq!(manager.restart("sdkauth").await.unwrap()["state"], "connected");
    assert_eq!(remote.ask("revoke")["refreshes"], 1);

    let failed = manager.call_tool("sdkauth/echo", json!({"text": "x"}), None).await.unwrap_err();
    assert!(failed.0.contains("sign-in required"), "{failed}");
    let row = manager.restart("sdkauth").await.unwrap();
    assert!(row["state"] == "failed" && row["auth"] == "required", "{row}");
    assert_eq!(sign_in(&manager, "sdkauth").await["status"], "signed_in");
    oauth_store::forget_server("global", "sdkauth").unwrap();
    assert_eq!(manager.restart("sdkauth").await.unwrap()["auth"], "required");
    manager.close().await;
}

#[tokio::test]
async fn a_sign_in_the_server_cannot_complete_says_so_and_a_known_client_needs_no_registration() {
    LazyLock::force(&HOME);
    let _one = SIGN_INS.lock().await;
    let mut closed = Remote::serve(json!({"registration": false}));
    let mut refusing = Remote::serve(json!({"accept_tokens": false}));
    let (manager, _) = manager(json!({
        "unregistered": {"url": closed.url},
        "refused": {"url": refusing.url},
        "known": {"url": closed.url, "oauth": {"client_id": "known"}},
    }));
    let failed = sign_in(&manager, "unregistered").await;
    assert!(failed["status"] == "failed" && failed["verification_uri"].is_null(), "{failed}");
    assert!(failed["message"].as_str().unwrap().contains("did not register"), "{failed}");
    // A failed sign-in can be started again.
    assert_eq!(sign_in(&manager, "unregistered").await["status"], "failed");
    let refused = sign_in(&manager, "refused").await;
    assert!(refused["message"].as_str().unwrap().contains("did not accept the token"), "{refused}");
    closed.ask("known");
    let done = sign_in(&manager, "known").await;
    assert_eq!(done["status"], "signed_in", "{done}");
    assert_eq!(closed.ask("stats")["registrations"], 0);
    assert_eq!(refusing.ask("stats")["registrations"], 1);
    assert_eq!(manager.restart("known").await.unwrap()["state"], "connected");
    manager.close().await;
}
