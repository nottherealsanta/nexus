//! Sign-ins, accounts and plan usage against local fake services.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use nx_llm::auth::store::CredentialStore;
use nx_llm::auth::{ClaudeDirectAuth, HeaderSource, OpenDesignAuth, SignIn};
use nx_llm::{accounts, hub, provider_usage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::scratch_home;

type Requests = Arc<Mutex<Vec<(String, String)>>>;

/// Answer each request with the next of `answers` (the last one repeats); records `(path, body)`.
async fn service(answers: Vec<(u16, Value)>) -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Requests::default();
    let record = seen.clone();
    let mut answers = VecDeque::from(answers);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let (path, body) = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                data.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&data).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break (head.split(' ').nth(1).unwrap().to_string(), body.to_string());
                    }
                }
            };
            record.lock().unwrap().push((path, body));
            let answer = if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() };
            let (status, value) = answer.unwrap();
            let body = value.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (url, seen)
}

fn claude(dir: &tempfile::TempDir, url: &str) -> ClaudeDirectAuth {
    let mut auth = ClaudeDirectAuth::new(None);
    auth.store = CredentialStore::direct_at(dir.path().join("direct").join("auth.json"));
    auth.token_url = url.into();
    auth.refresh_url = url.into();
    auth.callback_port = 0;
    auth
}

fn bearer(headers: Vec<(String, String)>) -> String {
    headers.into_iter().find(|(k, _)| k == "authorization").unwrap().1
}

#[tokio::test]
async fn claude_refreshes_once_and_keeps_the_login_when_refresh_fails() {
    scratch_home();
    let fresh = json!({"access_token": "sk-ant-oat-new", "refresh_token": "rotated", "expires_in": 3600});
    let (url, seen) = service(vec![(200, fresh)]).await;
    let dir = tempfile::tempdir().unwrap();
    let old = json!({"access_token": "sk-ant-oat-old", "refresh_token": "rotate-me", "expires_at": 1});
    let (a, b) = (claude(&dir, &url), claude(&dir, &url));
    a.store.write("claude-direct", Some(old.clone())).unwrap();
    let (x, y) = tokio::join!(a.headers(), b.headers());
    assert_eq!(
        (bearer(x.unwrap()), bearer(y.unwrap())),
        ("Bearer sk-ant-oat-new".into(), "Bearer sk-ant-oat-new".into())
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(seen.lock().unwrap()[0].1.contains("rotate-me"));
    assert_eq!(a.store.read("claude-direct").unwrap().unwrap()["refresh_token"], "rotated");
    a.logout().unwrap_or_else(|e| assert!(e.message.contains("read-only"), "{e:?}"));
    assert!(a.store.read("claude-direct").unwrap().is_none());

    let (url, _) = service(vec![(400, json!({"error": "secret-refresh"}))]).await;
    let auth = claude(&dir, &url);
    let entry = json!({"access_token": "sk-ant-oat-old", "refresh_token": "secret-refresh", "expires_at": 1});
    auth.store.write("claude-direct", Some(entry.clone())).unwrap();
    let error = auth.headers().await.unwrap_err();
    assert_eq!(error.message, "claude: OAuth HTTP 400; sign in again");
    assert_eq!(auth.store.read("claude-direct").unwrap().unwrap(), entry);

    let data = |id: &str| {
        json!({"access_token": "sk-ant-oat-a", "refresh_token": "r", "expires_in": 3600,
                                 "account": {"uuid": id, "secret": "omit"}})
    };
    let first = ClaudeDirectAuth::make_entry(&data("one"), None, false).unwrap();
    assert!(!first.to_string().contains("omit"));
    let other = ClaudeDirectAuth::make_entry(&data("two"), Some(&first), false).unwrap_err();
    assert!(other.message.contains("refresh identity changed"), "{other:?}");
}

#[tokio::test]
async fn claude_browser_sign_in_checks_state_and_pkce() {
    scratch_home();
    for (method, grant) in [("browser", Value::Null), ("browser-long", json!("long-lived"))] {
        let token = json!({"access_token": "sk-ant-oat-owned", "refresh_token": "owned", "expires_in": 3600});
        let (url, seen) = service(vec![(200, token)]).await;
        let dir = tempfile::tempdir().unwrap();
        let auth = claude(&dir, &url);
        let opened = Arc::new(Mutex::new(String::new()));
        let record = opened.clone();
        let open = Arc::new(move |url: &str| {
            *record.lock().unwrap() = url.to_string();
            let parsed = reqwest::Url::parse(url).unwrap();
            let get = |key: &str| parsed.query_pairs().find(|(k, _)| k == key).unwrap().1.into_owned();
            let (redirect, state) = (get("redirect_uri"), get("state"));
            tokio::spawn(async move {
                for state in ["wrong", state.as_str()] {
                    let _ = reqwest::get(format!("{redirect}?code=the-code&state={state}")).await;
                }
            });
            true
        });
        auth.login(method, Arc::new(|_| {}), Some(open)).await.unwrap();
        let url = opened.lock().unwrap().clone();
        assert!(!url.contains("create_api_key"));
        let body: Value = serde_json::from_str(&seen.lock().unwrap()[0].1).unwrap();
        assert_eq!(body["code"], "the-code");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(body["code_verifier"].as_str().unwrap()));
        assert!(url.contains(&format!("code_challenge={challenge}")));
        let entry = auth.store.read("claude-direct").unwrap().unwrap();
        assert_eq!(entry["grant"], grant);
        assert_eq!(bearer(auth.headers().await.unwrap()), "Bearer sk-ant-oat-owned");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}

fn started() -> (u16, Value) {
    (
        201,
        json!({"deviceId": "dev-1", "userCode": "ABCD", "deviceSecret": "device-secret-1",
                 "activationUrl": "https://open-design.ai/device", "pollIntervalSeconds": 0.1}),
    )
}

#[tokio::test]
async fn opendesign_device_sign_in() {
    scratch_home();
    let approved = json!({"status": "approved", "runtimeKey": "sk-amr-runtime", "controlKey": "vela_ctrl",
                          "controlKeyId": "id", "user": {"email": "p@example.com"}});
    /// The poll answers, the failure to expect and the requests made.
    type Case = (Vec<(u16, Value)>, Option<&'static str>, usize);
    let cases: [Case; 8] = [
        (vec![(200, json!({"status": "pending"})), (200, approved.clone())], None, 3),
        (vec![(502, json!({})), (524, json!({})), (200, approved.clone())], None, 4),
        (vec![(429, json!({})), (200, approved)], None, 3),
        (vec![(502, json!({}))], Some("unavailable"), 5),
        (vec![(200, json!({"status": "expired"}))], Some("expired"), 2),
        (vec![(200, json!({"status": "consumed"}))], Some("already used"), 2),
        (vec![(410, json!({}))], Some("HTTP 410"), 2),
        (vec![(200, json!({"status": "odd"}))], Some("unexpected status 'odd'"), 2),
    ];
    for (number, (polls, failure, requests)) in cases.into_iter().enumerate() {
        let mut answers = vec![started()];
        answers.extend(polls);
        let (url, seen) = service(answers).await;
        let dir = tempfile::tempdir().unwrap();
        let mut auth = OpenDesignAuth::new(None);
        auth.key.store = CredentialStore::at(dir.path().join("home").join("auth.json"));
        auth.api_base = url;
        let result = auth.login("device", Arc::new(|_| {}), None).await;
        assert_eq!(seen.lock().unwrap().len(), requests, "case {number}");
        match failure {
            Some(text) => {
                let error = result.unwrap_err().message;
                assert!(error.contains(text), "case {number}: {error}");
                assert!(!dir.path().join("home/auth.json").exists());
            }
            None => {
                result.unwrap();
                let raw = std::fs::read_to_string(dir.path().join("home/auth.json")).unwrap();
                assert!(raw.contains("vela_ctrl") && !raw.contains("device-secret-1"));
            }
        }
    }
}

struct Memory(Mutex<Option<String>>);

#[async_trait]
impl provider_usage::UsageStore for Memory {
    fn load(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
    async fn save(&self, snapshot: String) -> Result<(), provider_usage::UsageError> {
        *self.0.lock().unwrap() = Some(snapshot);
        Ok(())
    }
}

/// One test, because the account registry and the default stores live in the one scratch home.
#[tokio::test]
async fn accounts_have_ids_labels_states_and_private_files() {
    scratch_home();
    let first = accounts::create("claude", None).unwrap();
    assert_eq!((first.id.as_str(), first.label.as_str(), first.state.as_str()), ("claude-2", "Claude 2", "pending"));
    assert!(accounts::drop_pending("claude-2").unwrap());
    assert_eq!(accounts::create("claude", None).unwrap().id, "claude-2");
    accounts::activate("claude-2").unwrap();
    accounts::remove("claude-2").unwrap();
    assert_eq!(accounts::create("claude", None).unwrap().id, "claude-3");
    assert_eq!(accounts::purge_pending().unwrap(), ["claude-3"]);
    assert_eq!(hub::split_ref("claude-2/m").unwrap(), ("claude-2".into(), "m".into()));
    let error = hub::provider_for("claude-2/m", &|_| None).err().unwrap();
    assert_eq!(error.message, "Claude 2 was removed; choose another model");

    let second = accounts::create("openai", None).unwrap().id;
    accounts::activate(&second).unwrap();
    assert_eq!(accounts::rename(&second, "  Work  ").unwrap().label, "Work");
    let third = accounts::create("openai", None).unwrap().id;
    let long = "x".repeat(41);
    for bad in ["", "  ", &long, "a\nb", "work", "CLAUDE", "chatgpt (codex)"] {
        assert!(accounts::rename(&third, bad).is_err(), "{bad:?}");
    }
    for base in ["mock", "claude-code", "agy"] {
        assert!(accounts::create(base, None).is_err());
    }
    let auth = hub::sign_in(&second).unwrap();
    assert!(Arc::ptr_eq(&auth, &hub::sign_in(&second).unwrap()));
    auth.set_key("k-second").unwrap();
    assert_eq!(bearer(auth.headers().await.unwrap()), "Bearer k-second");
    hub::sign_out(&second).unwrap();
    assert!(!Arc::ptr_eq(&auth, &hub::sign_in(&second).unwrap()));
    let dropped = hub::sign_in(&third).unwrap();
    accounts::drop_pending(&third).unwrap();
    assert!(dropped.set_key("key").unwrap_err().message.contains("removed"));

    // A usage snapshot is saved once, and reading it does not fetch.
    let store = Arc::new(Memory(Mutex::new(None)));
    let cache = Arc::new(provider_usage::UsageCache::new(store.clone(), Box::new(|| 5), Box::new(|| None)));
    assert_eq!(cache.snapshot(), json!({"fetched": null, "providers": []}));
    store.0.lock().unwrap().replace(r#"{"fetched": 7, "providers": []}"#.into());
    let again = provider_usage::UsageCache::new(store, Box::new(|| 5), Box::new(|| None));
    assert_eq!(again.snapshot()["fetched"], 7);

    use std::os::unix::fs::PermissionsExt;
    let registry = std::path::PathBuf::from(std::env::var_os("NEXUS10_HOME").unwrap()).join("accounts.json");
    let mode = |m| std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(m)).unwrap();
    assert_eq!(std::fs::metadata(&registry).unwrap().permissions().mode() & 0o777, 0o600);
    mode(0o644);
    assert!(accounts::get("claude-2").unwrap_err().message.contains("private"));
    mode(0o600);
    for content in ["{", "[]", r#"{"claude-2": {}}"#] {
        std::fs::write(&registry, content).unwrap();
        assert!(hub::split_ref("claude-2/m").is_err(), "{content}");
        assert!(accounts::create("claude", None).is_err());
        assert_eq!(std::fs::read_to_string(&registry).unwrap(), content);
    }
}
