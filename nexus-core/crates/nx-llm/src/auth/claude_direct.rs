//! Nexus-owned OAuth, with read-only access to an explicitly selected CLI profile
//! (`auth/claude_direct.py`).

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use super::claude::child_env;
use super::*;
use crate::claude_usage::{ExpiredCredentials, oauth_credentials};
use crate::util::{blocking, now};

const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";
const REFRESH_URL: &str = "https://platform.claude.com/v1/oauth/token";
const SCOPES: &str = "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
const ENTRY: &str = "claude-direct";
const PROFILE_KEYS: [&str; 2] = ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"];

fn identity(entry: &Value) -> Option<(String, String)> {
    let uuid = |key: &str| field(entry.get(key)?, "uuid");
    Some((uuid("account")?, uuid("organization")?))
}

pub fn valid_token(token: &str) -> bool {
    token.starts_with("sk-ant-oat") && token.len() <= 16384 && !token.chars().any(nx_base::compat::is_py_space)
}

fn profile(env: &[(String, String)]) -> Value {
    let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let map: Map<String, Value> = PROFILE_KEYS.iter().map(|k| ((*k).to_string(), json!(get(k)))).collect();
    map.into()
}

fn expires_at(entry: &Value) -> Option<f64> {
    entry.get("expires_at").map_or(Some(0.0), Value::as_f64)
}

#[derive(Clone)]
pub struct ClaudeDirectAuth {
    pub store: CredentialStore,
    pub id: String,
    pub entry: String,
    pub callback_port: u16,
    pub token_url: String,
    pub refresh_url: String,
}

impl ClaudeDirectAuth {
    pub fn new(instance: Option<&str>) -> Self {
        let id = instance.unwrap_or("claude").to_string();
        let entry = if id == "claude" { ENTRY.into() } else { id.clone() };
        Self {
            store: CredentialStore::direct(),
            id,
            entry,
            callback_port: 54545,
            token_url: TOKEN_URL.into(),
            refresh_url: REFRESH_URL.into(),
        }
    }

    fn extra(&self) -> bool {
        self.id != "claude"
    }

    fn env_token(&self) -> Option<String> {
        if self.extra() { None } else { std::env::var("CLAUDE_CODE_OAUTH_TOKEN").ok() }
    }

    /// The access token usable right now. Blocks.
    pub fn token(&self) -> Result<Result<Option<String>, ExpiredCredentials>, AuthError> {
        if let Some(token) = self.env_token() {
            return Ok(Ok(Some(token).filter(|t| valid_token(t))));
        }
        let Some(entry) = self.store.read(&self.entry)? else { return Ok(Ok(None)) };
        if entry["source"] == "cli-profile" {
            let env = child_env();
            if self.extra() || entry.get("profile") != Some(&profile(&env)) {
                return Ok(Ok(None));
            }
            return Ok(oauth_credentials(&env).map(|c| c.map(|c| c.0).filter(|t| valid_token(t))));
        }
        let fresh = expires_at(&entry).is_some_and(|at| at > now() + 60.0);
        Ok(Ok(field(&entry, "access_token").filter(|t| valid_token(t) && fresh)))
    }

    async fn exchange(&self, mut body: Map<String, Value>, refresh: bool) -> Result<Value, AuthError> {
        let failed = || AuthError::new("claude: OAuth request failed");
        let client = auth_client()?;
        body.insert("client_id".into(), CLIENT_ID.into());
        let url = if refresh { &self.refresh_url } else { &self.token_url };
        let mut response = client
            .post(url)
            .header("user-agent", "nexus/0.10")
            .header("content-type", "application/json")
            .body(nx_base::json::py_dumps(&body.into(), &nx_base::json::PyOptions::compact().unicode()))
            .send()
            .await
            .map_err(|_| failed())?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(AuthError::new(format!("claude: OAuth HTTP {status}; sign in again")));
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
            raw.extend_from_slice(&chunk);
            if raw.len() > 65536 {
                return Err(AuthError::new("claude: OAuth response too large"));
            }
        }
        let data: Value = serde_json::from_slice(&raw).map_err(|_| failed())?;
        if !data.get("access_token").and_then(Value::as_str).is_some_and(valid_token) {
            return Err(AuthError::new("claude: OAuth response missing a usable access token"));
        }
        Ok(data)
    }

    /// The entry to store for a token response.
    pub fn make_entry(data: &Value, previous: Option<&Value>, long_lived: bool) -> Result<Value, AuthError> {
        let previous = previous.and_then(Value::as_object).filter(|p| !p.is_empty());
        let old = |key: &str| previous.and_then(|p| p.get(key));
        let refresh = data
            .get("refresh_token")
            .filter(|v| crate::util::truthy(v))
            .or_else(|| old("refresh_token"))
            .cloned()
            .unwrap_or(Value::Null);
        let usable = refresh
            .as_str()
            .is_some_and(|r| !r.is_empty() && r.len() <= 16384 && !r.chars().any(nx_base::compat::is_py_space));
        if !long_lived && !usable {
            return Err(AuthError::new("claude: OAuth response missing a usable refresh token"));
        }
        let limit = if long_lived { 31_536_000.0 } else { 86_400.0 };
        let expiry = data
            .get("expires_in")
            .and_then(Value::as_f64)
            .filter(|e| *e > 0.0 && *e <= limit)
            .ok_or_else(|| AuthError::new("claude: OAuth response has invalid expiry"))?;
        let mut entry = Map::new();
        entry.insert("access_token".into(), data["access_token"].clone());
        entry.insert("refresh_token".into(), refresh);
        entry.insert("expires_at".into(), json!(now() + expiry));
        entry.insert("authorized_at".into(), old("authorized_at").cloned().unwrap_or_else(|| json!(now())));
        if long_lived {
            entry.insert("refresh_token".into(), "".into());
            entry.insert("grant".into(), "long-lived".into());
        }
        for key in ["account", "organization"] {
            let uuid = |v: Option<&Value>| v.and_then(|v| field(v, "uuid"));
            if let (Some(a), Some(b)) = (uuid(old(key)), uuid(data.get(key)))
                && a != b
            {
                return Err(AuthError::new("claude: OAuth refresh identity changed; sign in again"));
            }
            let value = if previous.is_some() { old(key) } else { data.get(key) };
            let fields: [&str; 2] = if key == "account" { ["uuid", "email_address"] } else { ["uuid", "name"] };
            if let Some(value) = value.and_then(Value::as_object) {
                let kept: Map<String, Value> = value
                    .iter()
                    .filter(|(k, v)| {
                        fields.contains(&k.as_str())
                            && v.as_str().is_some_and(|s| (1..=1024).contains(&s.chars().count()))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if !kept.is_empty() {
                    entry.insert(key.into(), kept.into());
                }
            }
        }
        let scope = data.get("scope").or_else(|| old("scope"));
        if let Some(scope) = scope.and_then(Value::as_str).filter(|s| s.chars().count() <= 4096) {
            entry.insert("scope".into(), scope.into());
        }
        Ok(entry.into())
    }

    async fn login_cli_profile(&self) -> Result<(), AuthError> {
        if self.store.aread(&self.entry).await?.is_some_and(|e| crate::util::truthy(&e)) {
            return Err(AuthError::new(
                "claude: Nexus browser credentials still take precedence; disconnect them before using CLI sign-in",
            ));
        }
        let env = child_env();
        let read = {
            let env = env.clone();
            blocking(move || oauth_credentials(&env)).await
        };
        if !read.ok().flatten().is_some_and(|c| valid_token(&c.0)) {
            return Err(AuthError::new(
                "claude: no readable CLI OAuth file; sign in with Claude Code separately or use Nexus browser sign-in",
            ));
        }
        let _lock = self.store.alocked().await?;
        self.store.awrite(&self.entry, Some(json!({"source": "cli-profile", "profile": profile(&env)}))).await
    }
}

#[async_trait]
impl HeaderSource for ClaudeDirectAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        if self.extra() || std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_none() {
            let _lock = self.store.alocked().await?;
            if let Some(entry) = self.store.aread(&self.entry).await?
                && entry["source"] != "cli-profile"
                && expires_at(&entry).is_some_and(|at| at <= now() + 300.0)
                && entry["grant"] != "long-lived"
            {
                let Some(refresh) = field(&entry, "refresh_token") else {
                    return Err(AuthError::new("claude: stored login expired; sign in again"));
                };
                let mut body = Map::new();
                body.insert("grant_type".into(), "refresh_token".into());
                body.insert("refresh_token".into(), refresh.into());
                body.insert("scope".into(), SCOPES.into());
                let data = self.exchange(body, true).await?;
                let next = Self::make_entry(&data, Some(&entry), false)?;
                self.store.awrite(&self.entry, Some(next)).await?;
            }
        }
        let auth = self.clone();
        let token = blocking(move || auth.token())
            .await?
            .map_err(|_| AuthError::new("Claude OAuth credentials expired; sign in again with Claude Code"))?;
        let Some(token) = token else {
            return Err(AuthError::new(if self.extra() {
                format!("claude: no usable OAuth access token; run `nexus login {}`", self.id)
            } else {
                "claude: no usable OAuth access token; use Nexus browser sign-in or set CLAUDE_CODE_OAUTH_TOKEN. \
                 Nexus does not refresh CLI credentials."
                    .into()
            }));
        };
        Ok(vec![
            ("authorization".into(), format!("Bearer {token}")),
            ("anthropic-beta".into(), "oauth-2025-04-20".into()),
            ("user-agent".into(), "nexus/0.10".into()),
        ])
    }
}

#[async_trait]
impl SignIn for ClaudeDirectAuth {
    fn methods(&self) -> &'static [&'static str] {
        // The CLI profile and environment token belong to the first account.
        if self.extra() { &["browser", "browser-long"] } else { &["browser", "browser-long", "cli-profile"] }
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        let check = || -> Result<bool, AuthError> {
            let Some(entry) = self.store.read(&self.entry)?.filter(crate::util::truthy) else { return Ok(false) };
            let token = || Ok::<_, AuthError>(self.token()?.ok().flatten().is_some());
            if entry["source"] == "cli-profile" || entry["grant"] == "long-lived" {
                return token();
            }
            if !entry["expires_at"].is_number() {
                return Ok(false);
            }
            Ok(field(&entry, "refresh_token").is_some() || token()?)
        };
        Ok(check().unwrap_or(false))
    }

    fn logout(&self) -> Result<(), AuthError> {
        if !self.extra() && std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_some() {
            return Err(AuthError::new(
                "claude: unset CLAUDE_CODE_OAUTH_TOKEN to disconnect this environment credential",
            ));
        }
        {
            let _lock = self.store.locked()?;
            if self.store.read(&self.entry)?.is_some_and(|e| crate::util::truthy(&e)) {
                return self.store.write(&self.entry, None);
            }
        }
        if self.token()?.ok().flatten().is_some() {
            return Err(AuthError::new(
                "claude: CLI credentials are read-only; disconnect the selected profile in Claude Code",
            ));
        }
        Ok(())
    }

    async fn login(&self, method: &str, notify: Notify, open: Option<BrowserOpen>) -> Result<(), AuthError> {
        if matches!(method, "cli" | "cli-profile") && !self.extra() {
            return self.login_cli_profile().await;
        }
        if !matches!(method, "browser" | "browser-long") {
            return Err(AuthError::new("claude: unsupported sign-in method"));
        }
        let long_lived = method == "browser-long";
        let scopes = if long_lived { "user:inference user:profile" } else { SCOPES };
        let (verifier, challenge) = pkce();
        let state = random_urlsafe(32);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", self.callback_port)).await?;
        let redirect = format!("http://localhost:{}/callback", listener.local_addr()?.port());
        let url = format!(
            "https://claude.ai/oauth/authorize?{}",
            urlencode(&[
                ("response_type", "code"),
                ("client_id", CLIENT_ID),
                ("redirect_uri", &redirect),
                ("scope", scopes),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("state", &state),
                ("code", "true"),
            ])
        );
        let opened = match &open {
            Some(open) => open(&url),
            None => {
                let url = url.clone();
                blocking(move || open_browser(&url)).await
            }
        };
        if !opened {
            notify(format!("Open {url} to sign in to Claude."));
        }
        let callback = serve_callback(listener, "text/plain", |path, query| {
            let code = query_value(query, "code");
            let ok = path == "/callback"
                && !code.is_empty()
                && query_value(query, "error").is_empty()
                && query_value(query, "state") == state;
            let page = if ok { "Login complete. Return to Nexus." } else { "Invalid callback. Return to Nexus." };
            (page.into(), ok.then(|| Ok(code.to_string())))
        });
        let code = tokio::time::timeout(Duration::from_secs(300), callback)
            .await
            .map_err(|_| AuthError::new("claude: browser sign-in timed out"))??;
        let mut body = Map::new();
        for (key, value) in [
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("state", &state),
        ] {
            body.insert(key.into(), value.into());
        }
        if long_lived {
            body.insert("expires_in".into(), 31_536_000.into());
        }
        let data = self.exchange(body, false).await?;
        let entry = Self::make_entry(&data, None, long_lived)?;
        let _lock = self.store.alocked().await?;
        let auth = self.clone();
        blocking(move || {
            crate::accounts::check_storable("claude", &auth.id)?;
            crate::accounts::refuse_duplicate("claude", &auth.id, &entry, &auth.store, ENTRY, identity)?;
            auth.store.write(&auth.entry, Some(entry))
        })
        .await
    }

    fn claude_token(&self) -> Result<Option<String>, ExpiredCredentials> {
        match self.token() {
            Ok(token) => token,
            Err(_) => Ok(None),
        }
    }

    fn has_entry(&self) -> Result<bool, AuthError> {
        Ok(self.store.read(&self.entry)?.is_some())
    }
}
