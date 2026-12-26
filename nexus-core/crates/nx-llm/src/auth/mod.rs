//! Provider authentication (`llmhub/auth/`). Each provider's sign-in lives here and hands the LLM hub a
//! header source; adapters never see stored credentials.

mod api_key;
pub mod claude;
mod claude_direct;
mod codex;
mod copilot;
mod device;
mod grok;
mod opendesign;
pub mod store;

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use nx_types::ProviderError;
use serde_json::Value;

pub use api_key::ApiKeyAuth;
pub use claude::ClaudeAuth;
pub use claude_direct::ClaudeDirectAuth;
pub use codex::{CodexAuth, routing_metadata, user_id};
pub use copilot::CopilotAuth;
pub use grok::{GrokAuth, grok_cli_version};
pub use opendesign::OpenDesignAuth;
pub use store::CredentialStore;

use crate::http::Headers;

/// What kind of failure an `AuthError` is (Python's `AuthError`, `CredentialError`, `AccountsError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthErrorKind {
    Auth,
    Credential,
    Accounts,
}

/// A sign-in or credential failure. Messages are short and never contain token material.
#[derive(Clone, Debug)]
pub struct AuthError {
    pub message: String,
    pub kind: AuthErrorKind,
}

impl AuthError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: AuthErrorKind::Auth }
    }
    pub fn credential(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: AuthErrorKind::Credential }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AuthError {}

impl From<std::io::Error> for AuthError {
    fn from(error: std::io::Error) -> Self {
        Self::credential(error.to_string())
    }
}

/// The class a sign-in failure carries through a provider stream.
const SIGN_IN_KIND: &str = "AuthError";

/// Whether a stream failed for the sign-in: Python's `AuthError`/`CredentialError`, which a turn records
/// with kind `auth` instead of `provider`.
pub fn is_sign_in_failure(error: &ProviderError) -> bool {
    error.network_kind.as_deref() == Some(SIGN_IN_KIND)
}

/// Inside a provider stream a sign-in failure is terminal: its phase is never retryable.
impl From<AuthError> for ProviderError {
    fn from(error: AuthError) -> Self {
        let mut failure = ProviderError::new(error.message);
        failure.network_kind = Some(SIGN_IN_KIND.into());
        failure
    }
}

/// What an adapter needs from a sign-in.
#[async_trait]
pub trait HeaderSource: Send + Sync {
    async fn headers(&self) -> Result<Headers, AuthError>;

    /// The endpoint the stored sign-in names, if any.
    fn base_url(&self) -> Option<String> {
        None
    }
}

pub type Notify = Arc<dyn Fn(String) + Send + Sync>;
/// Opens a URL; false when it could not, so the URL is shown instead.
pub type BrowserOpen = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The common shape of every sign-in. `logged_in`, `logout`, `set_key` and `key_source` block: call them
/// from a blocking thread when a runtime is running.
#[async_trait]
pub trait SignIn: HeaderSource {
    fn methods(&self) -> &'static [&'static str];
    fn method_label(&self, _method: &str) -> Option<&'static str> {
        None
    }
    fn logged_in(&self) -> Result<bool, AuthError>;
    fn logout(&self) -> Result<(), AuthError>;
    /// `browser_open` `None` opens the system browser.
    async fn login(&self, method: &str, notify: Notify, browser_open: Option<BrowserOpen>) -> Result<(), AuthError>;
    /// Whether this sign-in takes a pasted API key.
    fn accepts_key(&self) -> bool {
        false
    }
    fn set_key(&self, _key: &str) -> Result<(), AuthError> {
        Err(AuthError::new("this provider does not take an API key"))
    }
    /// `stored`, `env` or none.
    fn key_source(&self) -> Result<Option<&'static str>, AuthError> {
        Ok(None)
    }
    fn control_key(&self) -> Option<String> {
        None
    }
    /// The Claude OAuth token when this is Claude's sign-in; `Err` when the CLI's credentials expired.
    fn claude_token(&self) -> Result<Option<String>, crate::claude_usage::ExpiredCredentials> {
        Ok(None)
    }
    /// The stored entry this sign-in reads still exists (Claude only; true elsewhere).
    fn has_entry(&self) -> Result<bool, AuthError> {
        Ok(true)
    }
}

/// Providers that have a sign-in, in the order Python lists them.
pub const SIGN_IN_IDS: [&str; 9] =
    ["codex", "claude", "copilot", "grok", "opencode", "openai", "groq", "nvidia", "opendesign"];

/// A new sign-in of base provider `base`; `instance` names an extra account.
pub fn new_sign_in(base: &str, instance: Option<&str>) -> Option<Arc<dyn SignIn>> {
    let key = |provider, env, hint| -> Arc<dyn SignIn> { Arc::new(ApiKeyAuth::new(provider, env, hint, instance)) };
    Some(match base {
        "codex" => Arc::new(CodexAuth::new(instance)),
        "claude" => Arc::new(ClaudeDirectAuth::new(instance)),
        "copilot" => Arc::new(CopilotAuth::new(instance)),
        "grok" => Arc::new(GrokAuth::new(instance)),
        "opencode" => key("opencode", "OPENCODE_API_KEY", "from opencode.ai/auth"),
        "openai" => key("openai", "OPENAI_API_KEY", "from platform.openai.com/api-keys"),
        "groq" => key("groq", "GROQ_API_KEY", "from console.groq.com/keys"),
        "nvidia" => key("nvidia", "NVIDIA_API_KEY", "from build.nvidia.com"),
        "opendesign" => Arc::new(OpenDesignAuth::new(instance)),
        _ => return None,
    })
}

/// A new sign-in for a provider or one of its extra accounts.
pub fn sign_in_for(account_id: &str) -> Result<Arc<dyn SignIn>, AuthError> {
    let base = crate::accounts::base_of(account_id)?;
    let instance = (base != account_id).then_some(account_id);
    new_sign_in(&base, instance).ok_or_else(|| AuthError::new(format!("{account_id} has no sign-in")))
}

pub(crate) fn random_urlsafe(bytes: usize) -> String {
    let mut raw = vec![0u8; bytes];
    // The system generator only fails when the OS has none; a predictable value must never be used.
    if getrandom::fill(&mut raw).is_err() {
        return nx_base::ids::token_hex(bytes);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

/// `(verifier, challenge)` for PKCE.
pub(crate) fn pkce() -> (String, String) {
    use sha2::{Digest, Sha256};
    let verifier = random_urlsafe(48);
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// `urlencode` (`quote_plus`).
pub(crate) fn urlencode(pairs: &[(&str, &str)]) -> String {
    let quote = |text: &str| {
        text.bytes()
            .map(|b| match b {
                b' ' => "+".to_string(),
                b if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) => char::from(b).to_string(),
                b => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    pairs.iter().map(|(k, v)| format!("{}={}", quote(k), quote(v))).collect::<Vec<_>>().join("&")
}

pub(crate) fn auth_client() -> Result<reqwest::Client, AuthError> {
    let twenty = std::time::Duration::from_secs(20);
    crate::http::client(twenty, twenty).map_err(|_| AuthError::new("could not create an HTTP client"))
}

pub(crate) fn open_browser(url: &str) -> bool {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Answer one loopback callback connection: the request target of a `GET`, and a page back.
pub(crate) async fn serve_callback(
    listener: tokio::net::TcpListener,
    content_type: &str,
    handle: impl Fn(&str, &[(String, String)]) -> (String, Option<Result<String, AuthError>>),
) -> Result<String, AuthError> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut line = Vec::new();
        let read = async {
            BufReader::new((&mut stream).take(65536)).read_until(b'\n', &mut line).await
        };
        if tokio::time::timeout(std::time::Duration::from_secs(5), read).await.is_err() {
            continue;
        }
        let line = String::from_utf8_lossy(&line);
        let mut parts = line.split_whitespace();
        let target = match (parts.next(), parts.next()) {
            (Some("GET"), Some(target)) => target,
            _ => "",
        };
        let url = reqwest::Url::parse("http://localhost").and_then(|base| base.join(target));
        let (path, query) = match &url {
            Ok(url) => (
                url.path().to_string(),
                url.query_pairs()
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect(),
            ),
            Err(_) => (String::new(), Vec::new()),
        };
        let (page, result) = handle(&path, &query);
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
            page.len()
        );
        // The browser going away does not undo a sign-in that already arrived.
        let _ = stream.write_all(reply.as_bytes()).await;
        let _ = stream.shutdown().await;
        if let Some(result) = result {
            return result;
        }
    }
}

pub(crate) fn query_value<'a>(query: &'a [(String, String)], key: &str) -> &'a str {
    query.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v)
}

/// A string field of a stored entry.
pub(crate) fn field(entry: &Value, key: &str) -> Option<String> {
    entry.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_owned)
}
