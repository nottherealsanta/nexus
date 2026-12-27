//! Sign-ins, token refresh and plan usage against a local fake of every service (`util::seam`).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::StreamExt;
use nx_types::{Provider, Request, RetryPolicy};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::auth::{
    ClaudeDirectAuth, CodexAuth, CopilotAuth, CredentialStore, GrokAuth, HeaderSource, Notify, SignIn,
    is_sign_in_failure,
};
use crate::provider_usage::{UsageCache, UsageError, UsageStore, providers_usage};
use crate::responses::ResponsesProvider;
use crate::retry::{Retry, is_network};
use crate::util::seam::{BASE, SKEW, WAITS};

/// One test at a time, each with an empty Nexus home and `HOME` and no credential in the environment.
struct Scratch {
    home: PathBuf,
    _turn: tokio::sync::MutexGuard<'static, ()>,
}

async fn scratch() -> Scratch {
    static TURN: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);
    static ROOT: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        // The real `security` would read this machine's Keychain.
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let fake = bin.join("security");
        std::fs::write(&fake, "#!/bin/sh\ncat \"$HOME/keychain.json\" 2>/dev/null || exit 44\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        root
    });
    let turn = TURN.lock().await;
    let path = format!("{}:/usr/bin:/bin", ROOT.path().join("bin").display());
    let home = ROOT.path().join(nx_base::ids::token_hex(6));
    std::fs::create_dir(&home).unwrap();
    // SAFETY: the tests that read the environment hold `TURN`, and the others read none of it.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("HOME", &home);
        std::env::set_var("NEXUS10_HOME", home.join("nexus"));
        std::env::set_var("NEXUS10_CLAUDE_CLI", home.join("no-claude"));
        std::env::set_var("NEXUS_GROK_CLIENT_VERSION", "1.2.3");
        for name in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_SECURESTORAGE_CONFIG_DIR",
            "OPENCODE_API_KEY",
            "OPENAI_API_KEY",
            "GROQ_API_KEY",
            "NVIDIA_API_KEY",
            "OPENDESIGN_API_KEY",
        ] {
            std::env::remove_var(name);
        }
    }
    SKEW.set(0.0);
    WAITS.take();
    Scratch { home, _turn: turn }
}

/// `(path, head, body)` of each request.
type Seen = Vec<(String, String, String)>;
/// The statuses and bodies still to answer, by path.
type Answers = HashMap<String, VecDeque<(u16, Value)>>;

#[derive(Clone, Default)]
struct Fake {
    answers: Arc<Mutex<Answers>>,
    seen: Arc<Mutex<Seen>>,
}

impl Fake {
    /// Answer `path` with these in order; the last one repeats.
    fn on(&self, path: &str, answers: &[(u16, Value)]) {
        self.answers.lock().unwrap().insert(path.into(), answers.iter().cloned().collect());
    }

    fn requests(&self, path: &str) -> Vec<(String, String)> {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|r| r.0 == path).map(|r| (r.1.to_lowercase(), r.2.clone())).collect()
    }

    /// A fake in place of every service, for this test.
    async fn start() -> Self {
        let fake = Self::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        BASE.set(format!("http://{}", listener.local_addr().unwrap()));
        let server = fake.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let server = server.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&data);
                        if let Some((head, body)) = text.split_once("\r\n\r\n") {
                            let length = head
                                .lines()
                                .find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse().ok())
                                .unwrap_or(0);
                            if body.len() >= length {
                                break (head.to_string(), body.to_string());
                            }
                        }
                    };
                    let path = head.split(' ').nth(1).unwrap().split('?').next().unwrap().to_string();
                    server.seen.lock().unwrap().push((path.clone(), head, body));
                    let (status, value) = server
                        .answers
                        .lock()
                        .unwrap()
                        .get_mut(&path)
                        .and_then(|q| if q.len() > 1 { q.pop_front() } else { q.front().cloned() })
                        .unwrap_or((404, json!({})));
                    let body = value.to_string();
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        fake
    }
}

fn store(scratch: &Scratch) -> CredentialStore {
    CredentialStore::at(scratch.home.join("signin").join("auth.json"))
}

fn told() -> (Notify, Arc<Mutex<String>>) {
    let text = Arc::new(Mutex::new(String::new()));
    let record = text.clone();
    (Arc::new(move |line| record.lock().unwrap().push_str(&line)), text)
}

fn header(headers: &[(String, String)], name: &str) -> String {
    headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default()
}

const DEVICE: &str = "/github.com/login/device/code";
const GITHUB_TOKEN: &str = "/github.com/login/oauth/access_token";
const MODELS: &str = "/api.githubcopilot.com/models";

fn device(expires_in: u32, interval: u32) -> (u16, Value) {
    (
        200,
        json!({"device_code": "dev", "user_code": "AB-12", "verification_uri": "https://github.com/login/device",
                 "interval": interval, "expires_in": expires_in}),
    )
}

fn error(name: &str) -> (u16, Value) {
    (200, json!({"error": name}))
}

#[tokio::test]
async fn copilot_device_sign_in() {
    let scratch = scratch().await;
    let fake = Fake::start().await;
    let mut auth = CopilotAuth::new(None);
    auth.store = store(&scratch);
    let granted = (200, json!({"access_token": "gho_1"}));
    fake.on(DEVICE, &[device(900, 5)]);
    fake.on(GITHUB_TOKEN, &[error("authorization_pending"), error("slow_down"), granted.clone()]);
    fake.on(MODELS, &[(200, json!({}))]);
    let (notify, text) = told();
    auth.login("device", notify.clone(), None).await.unwrap();
    assert_eq!(*text.lock().unwrap(), "Open https://github.com/login/device and enter code AB-12");
    assert_eq!(WAITS.take(), [5.0, 5.0, 10.0]);
    assert_eq!(header(&auth.headers().await.unwrap(), "authorization"), "Bearer gho_1");
    assert!(fake.requests(DEVICE)[0].0.contains("user-agent: python-httpx/0.28.1"));
    assert!(fake.requests(MODELS)[0].0.contains("user-agent: nexus/0.10"));
    auth.logout().unwrap();

    let pending = error("authorization_pending");
    for (start, poll, check, message) in [
        (device(900, 5), error("access_denied"), 200, "copilot: sign-in was denied"),
        (device(900, 5), error("expired_token"), 200, "copilot: the sign-in code expired; start again"),
        (device(60, 30), pending.clone(), 200, "copilot: sign-in timed out"),
        (device(900, 5), (500, json!({})), 200, "copilot: sign-in failed (HTTP 500)"),
        (
            device(900, 5),
            granted.clone(),
            403,
            "copilot: the account has no active Copilot plan, or its organization blocks this app",
        ),
        (device(900, 5), granted.clone(), 401, "copilot: the Copilot API rejected the sign-in (HTTP 401)"),
    ] {
        fake.on(DEVICE, &[start]);
        fake.on(GITHUB_TOKEN, &[poll]);
        fake.on(MODELS, &[(check, json!({}))]);
        let failed = auth.login("device", notify.clone(), None).await.unwrap_err();
        assert_eq!(failed.message, message);
        assert!(auth.store.read("copilot").unwrap().is_none());
    }

    // Cancelled between two polls: nothing is stored and nothing stays locked.
    fake.on(DEVICE, &[device(1800, 5)]);
    fake.on(GITHUB_TOKEN, &[pending]);
    let polled = fake.requests(GITHUB_TOKEN).len();
    let cancel = async {
        while fake.requests(GITHUB_TOKEN).len() < polled + 2 {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        result = auth.login("device", notify, None) => panic!("finished: {result:?}"),
        () = cancel => {}
    }
    assert!(auth.store.read("copilot").unwrap().is_none());
    drop(auth.store.alocked().await.unwrap());
}

const GROK_DEVICE: &str = "/auth.x.ai/oauth2/device/code";
const GROK_TOKEN: &str = "/auth.x.ai/oauth2/token";

#[tokio::test]
async fn grok_sign_in_and_rotating_refresh() {
    let scratch = scratch().await;
    let fake = Fake::start().await;
    let mut auth = GrokAuth::new(None);
    auth.store = store(&scratch);
    let (notify, _) = told();
    fake.on(GROK_DEVICE, &[device(900, 5)]);
    fake.on(GROK_TOKEN, &[(200, json!({"access_token": "no-refresh"}))]);
    let failed = auth.login("device", notify.clone(), None).await.unwrap_err();
    assert_eq!(failed.message, "grok: sign-in returned no refresh token");
    WAITS.take();
    fake.on(
        GROK_TOKEN,
        &[
            error("authorization_pending"),
            error("slow_down"),
            (200, json!({"access_token": "a1", "refresh_token": "r1", "expires_in": 3600})),
        ],
    );
    auth.login("device", notify, None).await.unwrap();
    assert_eq!(WAITS.take(), [8.0, 8.0, 13.0]);

    let refresh_token = || auth.store.read("grok").unwrap().unwrap()["refresh_token"].clone();
    let polls = fake.requests(GROK_TOKEN).len();
    assert_eq!(header(&auth.headers().await.unwrap(), "authorization"), "Bearer a1");
    assert_eq!(fake.requests(GROK_TOKEN).len(), polls);
    for (answer, access, sent, stored) in [
        (json!({"access_token": "a2", "refresh_token": "r2", "expires_in": 3600}), "a2", "r1", "r2"),
        (json!({"access_token": "a3", "expires_in": 3600}), "a3", "r2", "r2"),
    ] {
        SKEW.set(SKEW.get() + 3600.0);
        fake.on(GROK_TOKEN, &[(200, answer)]);
        assert_eq!(header(&auth.headers().await.unwrap(), "authorization"), format!("Bearer {access}"));
        assert!(
            fake.requests(GROK_TOKEN)
                .last()
                .unwrap()
                .1
                .ends_with(&format!("refresh_token={sent}&client_id=b1a00492-073a-47ea-816f-4c329264a828"))
        );
        assert_eq!(refresh_token(), stored);
    }
    SKEW.set(SKEW.get() + 3600.0);
    fake.on(GROK_TOKEN, &[(401, json!({"error": "invalid_grant"}))]);
    let failed = auth.headers().await.unwrap_err();
    assert_eq!(failed.message, "grok: session refresh failed (HTTP 401); run `nexus login grok`");
    assert_eq!(refresh_token(), "r2");
}

const USERCODE: &str = "/auth.openai.com/api/accounts/deviceauth/usercode";
const DEVICE_TOKEN: &str = "/auth.openai.com/api/accounts/deviceauth/token";
const OAUTH: &str = "/auth.openai.com/oauth/token";

fn jwt(claims: Value) -> String {
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn codex(scratch: &Scratch) -> CodexAuth {
    let mut auth = CodexAuth::new(None);
    auth.store = store(scratch);
    auth
}

fn tokens(access: &str, refresh: Option<&str>) -> (u16, Value) {
    let mut answer = json!({"access_token": access, "expires_in": 3600,
                            "id_token": jwt(json!({"chatgpt_account_id": "acc-1"}))});
    if let Some(refresh) = refresh {
        answer["refresh_token"] = refresh.into();
    }
    (200, answer)
}

#[tokio::test]
async fn codex_device_and_browser_sign_in() {
    let scratch = scratch().await;
    let fake = Fake::start().await;
    let auth = codex(&scratch);
    let started = (200, json!({"user_code": "XY-9", "device_auth_id": "d1", "interval": "5"}));
    let approved = (200, json!({"authorization_code": "code-1", "code_verifier": "v"}));
    fake.on(USERCODE, std::slice::from_ref(&started));
    fake.on(DEVICE_TOKEN, &[(403, json!({})), (404, json!({})), approved]);
    fake.on(OAUTH, &[tokens("a1", Some("r1"))]);
    let (notify, text) = told();
    auth.login("device", notify.clone(), None).await.unwrap();
    assert_eq!(*text.lock().unwrap(), "Open https://auth.openai.com/codex/device and enter code XY-9");
    assert_eq!(WAITS.take(), [8.0, 8.0, 8.0]);
    assert_eq!(auth.store.read("codex").unwrap().unwrap()["account_id"], "acc-1");
    auth.logout().unwrap();

    let slow = (200, json!({"user_code": "XY-9", "device_auth_id": "d1", "interval": 3600}));
    for (start, poll, message) in [
        ((429, json!({})), (403, json!({})), "codex: could not start device login (HTTP 429)"),
        (started, (400, json!({})), "codex: device login failed (HTTP 400)"),
        (slow, (403, json!({})), "codex: device login timed out"),
    ] {
        fake.on(USERCODE, &[start]);
        fake.on(DEVICE_TOKEN, &[poll]);
        assert_eq!(auth.login("device", notify.clone(), None).await.unwrap_err().message, message);
        assert!(auth.store.read("codex").unwrap().is_none());
    }

    for (answer, failure) in [
        ("error=access_denied", Some("codex: login was denied (access_denied)")),
        ("code=c&state=wrong", Some("codex: login was denied or invalid")),
        ("code=c", None),
    ] {
        let open = Arc::new(move |url: &str| {
            let url = reqwest::Url::parse(url).unwrap();
            let get = |key: &str| url.query_pairs().find(|(k, _)| k == key).unwrap().1.into_owned();
            let state = if answer == "code=c" { format!("&state={}", get("state")) } else { String::new() };
            let back = format!("{}?{answer}{state}", get("redirect_uri"));
            tokio::spawn(async move { reqwest::get(back).await });
            true
        });
        let result = auth.login("browser", notify.clone(), Some(open)).await;
        assert_eq!(result.err().map(|e| e.message).as_deref(), failure);
        assert_eq!(auth.store.read("codex").unwrap().is_some(), failure.is_none());
    }
    assert!(fake.requests(OAUTH).last().unwrap().1.contains("grant_type=authorization_code&code=c&"));
}

#[tokio::test]
async fn codex_refresh_rotates_and_a_401_reaches_the_turn_as_a_sign_in_failure() {
    let scratch = scratch().await;
    let fake = Fake::start().await;
    let auth = codex(&scratch);
    auth.store.write("codex", Some(json!({"refresh_token": "r1", "account_id": "kept"}))).unwrap();
    let entry = || auth.store.read("codex").unwrap().unwrap();
    for (answer, sent, stored) in [(tokens("a2", Some("r2")), "r1", "r2"), (tokens("a3", None), "r2", "r2")] {
        SKEW.set(SKEW.get() + 3600.0);
        fake.on(OAUTH, &[answer]);
        auth.headers().await.unwrap();
        assert!(fake.requests(OAUTH).last().unwrap().1.contains(&format!("refresh_token={sent}&")));
        assert_eq!(entry()["refresh_token"], stored);
    }
    let without_account = (200, json!({"access_token": "a4"}));
    SKEW.set(SKEW.get() + 3600.0);
    fake.on(OAUTH, &[without_account]);
    assert_eq!(header(&auth.headers().await.unwrap(), "chatgpt-account-id"), "acc-1");

    SKEW.set(SKEW.get() + 3600.0);
    fake.on(OAUTH, &[(401, json!({"error": "invalid_grant"}))]);
    let before = entry();
    let provider = ResponsesProvider::new("codex", "http://127.0.0.1:1", Arc::new(auth.clone()), Default::default());
    let request = Request { model: "m".into(), ..Request::default() };
    let events: Vec<_> = provider.stream(request.clone()).collect().await;
    // Nothing was sent: the one item is the failure, as Python raises before its wire request.
    let [Err(failed)] = events.as_slice() else { panic!("{events:?}") };
    assert_eq!(failed.message, "codex: token request failed (HTTP 401); log in again");
    assert!(is_sign_in_failure(failed) && !is_network(failed) && !RetryPolicy::default().retryable(failed));
    assert_eq!(failed.status, None);
    assert_eq!(entry(), before);

    auth.logout().unwrap();
    let events: Vec<_> = provider.stream(request).collect().await;
    let [Err(failed)] = events.as_slice() else { panic!("{events:?}") };
    assert_eq!(failed.message, "codex: not logged in; run `nexus login codex`");
    assert!(is_sign_in_failure(failed));
}

struct Memory(Mutex<Option<String>>);

#[async_trait::async_trait]
impl UsageStore for Memory {
    fn load(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
    async fn save(&self, snapshot: String) -> Result<(), UsageError> {
        *self.0.lock().unwrap() = Some(snapshot);
        Ok(())
    }
}

#[tokio::test]
async fn usage_rows_refresh_together_and_one_failure_stays_in_its_row() {
    let _scratch = scratch().await;
    let fake = Fake::start().await;
    let store = CredentialStore::new();
    store.write("codex", Some(json!({"refresh_token": "r"}))).unwrap();
    store.write("copilot", Some(json!({"github_token": "gho"}))).unwrap();
    store.write("groq", Some(json!({"api_key": "gsk"}))).unwrap();
    const CODEX: &str = "/chatgpt.com/backend-api/wham/usage";
    const COPILOT: &str = "/api.github.com/copilot_internal/user";
    fake.on(OAUTH, &[tokens("codex-token", None)]);
    fake.on(CODEX, &[(200, json!({"plan_type": "plus", "rate_limit": {"primary_window": {"used_percent": 42}}}))]);
    fake.on(COPILOT, &[(500, json!({"error": "down"}))]);

    let memory = Arc::new(Memory(Mutex::new(None)));
    let cache = Arc::new(UsageCache::new(memory.clone(), Box::new(|| 5), Box::new(|| None)));
    let (a, b) = tokio::join!(cache.refresh(), cache.refresh());
    let value = a.unwrap();
    assert_eq!(value, b.unwrap());
    assert_eq!((fake.requests(CODEX).len(), fake.requests(COPILOT).len()), (1, 1));
    let rows = value["providers"].as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["codex", "copilot", "groq"]);
    assert_eq!((&rows[0]["error"], &rows[0]["windows"][0]["used_percent"]), (&Value::Null, &json!(42.0)));
    assert_eq!(rows[1]["error"], "HTTP 500 from the usage endpoint");
    assert_eq!(rows[2]["notes"], json!([crate::provider_usage::NO_LIMITS_NOTE]));
    assert!(fake.requests(CODEX)[0].0.contains("authorization: bearer codex-token"));
    assert!(!value.to_string().contains("codex-token"));
    assert!(memory.0.lock().unwrap().as_ref().unwrap().contains("HTTP 500"));
    assert_eq!(cache.snapshot(), value);
    assert_eq!(fake.requests(CODEX).len(), 1);
    // A later refresh fetches again, and a signed-out account leaves the saved rows at once.
    cache.refresh().await.unwrap();
    assert_eq!(fake.requests(CODEX).len(), 2);
    store.write("groq", None).unwrap();
    assert_eq!(cache.snapshot()["providers"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn requests_over_128_mb_are_refused_and_nothing_is_cut() {
    use crate::anthropic::{AnthropicProvider, MessagesOptions, REQUEST_BYTE_LIMIT};
    let _scratch = scratch().await;
    let auth = Arc::new(ClaudeDirectAuth::new(None));
    let provider = AnthropicProvider::new("claude", auth, MessagesOptions::default()).unwrap();
    let mut request = Request { model: "claude-sonnet-4-6".into(), ..Request::default() };
    request.instructions = "x".repeat(REQUEST_BYTE_LIMIT);
    let refused = provider.body(&request).unwrap_err();
    assert_eq!(refused.message, "claude: request exceeds 128 MB; no context was removed");
    request.instructions.truncate(REQUEST_BYTE_LIMIT - 1000);
    assert!(provider.body(&request).is_ok());
}

#[tokio::test]
async fn claude_environment_token_and_cli_profile() {
    let scratch = scratch().await;
    let fake = Fake::start().await;
    let profile = scratch.home.join(".claude").join(".credentials.json");
    std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
    let credentials = |token: &str, expires: f64| {
        json!({"claudeAiOauth": {"accessToken": token, "expiresAt": expires * 1000.0}}).to_string()
    };
    let live = credentials("sk-ant-oat-test", nx_base::time::now() + 3600.0);
    std::fs::write(&profile, &live).unwrap();
    let set = |name: &str, value: Option<&str>| {
        // SAFETY: under the lock `scratch` holds.
        unsafe {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    };
    let auth = ClaudeDirectAuth::new(None);
    let bearer = async || auth.headers().await.map(|h| header(&h, "authorization"));
    let (notify, _) = told();

    // A CLI profile or a token in the environment connects nothing by itself.
    assert!(!auth.logged_in().unwrap());
    auth.login("cli-profile", notify.clone(), None).await.unwrap();
    assert!(auth.logged_in().unwrap());
    assert_eq!(bearer().await.unwrap(), "Bearer sk-ant-oat-test");
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), live);

    set("CLAUDE_CODE_OAUTH_TOKEN", Some("sk-ant-oat-env"));
    assert_eq!(bearer().await.unwrap(), "Bearer sk-ant-oat-env");
    assert!(auth.logout().unwrap_err().message.contains("unset CLAUDE_CODE_OAUTH_TOKEN"));
    fake.on("/api.anthropic.com/api/oauth/usage", &[(200, json!({"five_hour": {"utilization": 42}}))]);
    let usage = providers_usage(None).await.unwrap();
    assert_eq!(usage["providers"][0]["windows"][0]["used_percent"], 42.0, "{usage}");
    let sent = &fake.requests("/api.anthropic.com/api/oauth/usage")[0].0;
    assert!(sent.contains("authorization: bearer sk-ant-oat-env"));
    set("CLAUDE_CODE_OAUTH_TOKEN", Some("bad\nsecret"));
    assert!(!auth.logged_in().unwrap());
    assert!(!bearer().await.unwrap_err().message.contains("secret"));
    set("CLAUDE_CODE_OAUTH_TOKEN", None);

    // An expired or different profile does not fall back to anything.
    std::fs::write(&profile, credentials("sk-ant-oat-test", 1.0)).unwrap();
    assert!(!auth.logged_in().unwrap());
    assert_eq!(bearer().await.unwrap_err().message, "Claude OAuth credentials expired; sign in again with Claude Code");
    std::fs::write(&profile, &live).unwrap();
    set("CLAUDE_SECURESTORAGE_CONFIG_DIR", scratch.home.join("missing").to_str());
    assert!(bearer().await.unwrap_err().message.starts_with("claude: no usable OAuth access token"));
    set("CLAUDE_SECURESTORAGE_CONFIG_DIR", None);

    // On macOS the Keychain (here a fake `security`) comes before the file.
    if cfg!(target_os = "macos") {
        let item = credentials("sk-ant-oat-keychain", nx_base::time::now() + 3600.0);
        std::fs::write(scratch.home.join("keychain.json"), item).unwrap();
        assert_eq!(bearer().await.unwrap(), "Bearer sk-ant-oat-keychain");
    }

    auth.logout().unwrap();
    assert!(!auth.logged_in().unwrap());
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), live);
    let own = json!({"access_token": "sk-ant-oat-own", "refresh_token": "r", "expires_at": 9e9});
    CredentialStore::direct().write("claude-direct", Some(own)).unwrap();
    let refused = auth.login("cli-profile", notify, None).await.unwrap_err();
    assert!(refused.message.contains("still take precedence"), "{refused:?}");
}
