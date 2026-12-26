//! ChatGPT OAuth for the Codex backend: browser (PKCE) and device-code login (`auth/codex.py`).
//!
//! Only the refresh token and routing metadata are stored (`auth.json`, entry `codex`). Access tokens live
//! in memory and are refreshed under the store lock, because OpenAI rotates refresh tokens. JWTs are
//! decoded only to read routing claims, never trusted for authorization.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use serde_json::{Map, Value, json};

use super::*;
use crate::util::{blocking, now, some};

const ISSUER: &str = "https://auth.openai.com";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// The registered loopback callback; unit tests take any free port.
const CALLBACK_PORT: u16 = if cfg!(test) { 0 } else { 1455 };
const SCOPES: &str = "openid profile email offline_access";
const ENTRY: &str = "codex";
const AUTH_CLAIM: &str = "https://api.openai.com/auth";

fn claims(token: Option<&str>) -> Value {
    let read = || {
        let token = token.filter(|t| t.len() <= 16_384)?;
        let raw = token.split('.').nth(1)?.trim_end_matches('=').replace('+', "-").replace('/', "_");
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw).ok()?;
        serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object)
    };
    read().unwrap_or_else(|| json!({}))
}

/// `(ChatGPT account id, compute residency)` from token claims.
pub fn routing_metadata(id_token: Option<&str>, access_token: Option<&str>) -> (Option<String>, Option<String>) {
    let mut account = None;
    for token in [id_token, access_token] {
        let data = claims(token);
        let auth = data.get(AUTH_CLAIM).unwrap_or(&Value::Null);
        let found = some(&data, "chatgpt_account_id").or_else(|| some(auth, "chatgpt_account_id")).or_else(|| {
            data.get("organizations")?.as_array()?.first()?.get("id").filter(|v| crate::util::truthy(v))
        });
        if let Some(found) = found {
            account = found.as_str().map(str::to_owned);
            break;
        }
    }
    let access = claims(access_token);
    let residency = some(access.get(AUTH_CLAIM).unwrap_or(&Value::Null), "chatgpt_compute_residency")
        .or_else(|| access.get("chatgpt_compute_residency"))
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty() && *r != "no_constraint")
        .map(str::to_owned);
    (account, residency)
}

/// ChatGPT user id from token claims; a workspace's members share its account id.
pub fn user_id(id_token: Option<&str>, access_token: Option<&str>) -> Option<String> {
    [id_token, access_token].into_iter().find_map(|token| {
        let data = claims(token);
        let auth = data.get(AUTH_CLAIM).unwrap_or(&Value::Null);
        some(auth, "chatgpt_user_id")
            .or_else(|| some(&data, "chatgpt_user_id"))
            .or_else(|| some(auth, "user_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

fn identity(entry: &Value) -> Option<(String, String)> {
    Some((field(entry, "user_id")?, field(entry, "account_id")?))
}

#[derive(Default)]
struct Access {
    token: Option<String>,
    expires_at: f64,
    account: Option<String>,
    residency: Option<String>,
}

/// ChatGPT sign-in and request headers for the Codex backend.
#[derive(Clone)]
pub struct CodexAuth {
    pub store: CredentialStore,
    pub entry: String,
    pub issuer: String,
    access: Arc<Mutex<Access>>,
}

fn entry_of(refresh: Value, account: Value, residency: Value, user: Option<String>) -> Value {
    let mut entry = json!({"refresh_token": refresh, "account_id": account, "residency": residency});
    if let Some(user) = user.filter(|u| !u.is_empty()) {
        entry["user_id"] = user.into();
    }
    entry
}

impl CodexAuth {
    pub fn new(instance: Option<&str>) -> Self {
        Self {
            store: CredentialStore::new(),
            entry: instance.unwrap_or(ENTRY).into(),
            issuer: ISSUER.into(),
            access: Arc::default(),
        }
    }

    fn access(&self) -> std::sync::MutexGuard<'_, Access> {
        self.access.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn token(&self, data: &[(&str, &str)]) -> Result<Value, AuthError> {
        let failed = |_| AuthError::new("codex: token request failed; check connectivity");
        let mut form = data.to_vec();
        form.push(("client_id", CLIENT_ID));
        let url = format!("{}/oauth/token", self.issuer);
        let response =
            auth_client()?.post(crate::util::endpoint(&url).as_ref()).form(&form).send().await.map_err(failed)?;
        let status = response.status().as_u16();
        if status >= 400 {
            return Err(AuthError::new(format!("codex: token request failed (HTTP {status}); log in again")));
        }
        let raw = response.bytes().await.map_err(failed)?;
        serde_json::from_slice::<Value>(&raw)
            .ok()
            .filter(|p| p.is_object() && some(p, "access_token").is_some())
            .ok_or_else(|| AuthError::new("codex: token response had no access token"))
    }

    async fn refresh(&self) -> Result<(), AuthError> {
        let (token, entry) = {
            let _lock = self.store.alocked().await?;
            let entry = self.store.aread(&self.entry).await?;
            let Some((entry, refresh)) = entry.and_then(|e| {
                let refresh = field(&e, "refresh_token")?;
                Some((e, refresh))
            }) else {
                return Err(AuthError::new(format!("codex: not logged in; run `nexus login {}`", self.entry)));
            };
            let token = self.token(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)]).await?;
            let (id, access) = (token["id_token"].as_str(), token["access_token"].as_str());
            let (account, residency) = routing_metadata(id, access);
            let user = user_id(id, access).or_else(|| field(&entry, "user_id"));
            let next = entry_of(
                some(&token, "refresh_token").cloned().unwrap_or_else(|| refresh.into()),
                account.map_or_else(|| entry["account_id"].clone(), Value::from),
                residency.into(),
                user,
            );
            self.store.awrite(&self.entry, Some(next.clone())).await?;
            (token, next)
        };
        let expires = token["expires_in"]
            .as_f64()
            .or_else(|| token["expires_in"].as_str()?.parse().ok())
            .filter(|v| *v != 0.0)
            .unwrap_or(3600.0);
        *self.access() = Access {
            token: token["access_token"].as_str().map(str::to_owned),
            expires_at: now() + expires.min(86_400.0),
            account: field(&entry, "account_id"),
            residency: field(&entry, "residency"),
        };
        Ok(())
    }

    async fn persist(&self, token: &Value) -> Result<(), AuthError> {
        if some(token, "refresh_token").is_none() || some(token, "access_token").is_none() {
            return Err(AuthError::new("codex: login response lacked tokens"));
        }
        let (id, access) = (token["id_token"].as_str(), token["access_token"].as_str());
        let (account, residency) = routing_metadata(id, access);
        let entry =
            entry_of(token["refresh_token"].clone(), account.into(), residency.into(), user_id(id, access));
        let auth = self.clone();
        blocking(move || {
            let _lock = auth.store.locked()?;
            crate::accounts::check_storable(ENTRY, &auth.entry)?;
            crate::accounts::refuse_duplicate(ENTRY, &auth.entry, &entry, &auth.store, ENTRY, identity)?;
            auth.store.write(&auth.entry, Some(entry))
        })
        .await?;
        self.access().token = None;
        Ok(())
    }

    /// PKCE in the browser. A caller that cannot open a browser itself (the daemon) hands the URL to the
    /// client through `notify` and returns true from `open`.
    async fn browser_login(&self, notify: Notify, open: Option<BrowserOpen>) -> Result<(), AuthError> {
        let (verifier, challenge) = pkce();
        let state = random_urlsafe(32);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", CALLBACK_PORT)).await?;
        let redirect = format!("http://localhost:{}/auth/callback", listener.local_addr()?.port());
        let params = urlencode(&[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", &redirect),
            ("scope", SCOPES),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("id_token_add_organizations", "true"),
            ("codex_cli_simplified_flow", "true"),
            ("originator", "nexus"),
        ]);
        let url = format!("{}/oauth/authorize?{params}", self.issuer);
        let opened = match &open {
            Some(open) => open(&url),
            None => {
                let url = url.clone();
                blocking(move || open_browser(&url)).await
            }
        };
        if !opened {
            notify(format!("Open {url} to sign in to ChatGPT."));
        }
        let callback = serve_callback(listener, "text/html; charset=utf-8", |path, query| {
            let (code, error) = (query_value(query, "code"), query_value(query, "error"));
            let ok = path == "/auth/callback"
                && !code.is_empty()
                && error.is_empty()
                && query_value(query, "state") == state;
            let result = (path == "/auth/callback").then(|| {
                if ok {
                    Ok(code.to_string())
                } else if error.is_empty() {
                    Err(AuthError::new("codex: login was denied or invalid"))
                } else {
                    Err(AuthError::new(format!("codex: login was denied ({error})")))
                }
            });
            let message = if ok { "Login complete. Return to Nexus." } else { "Login failed. Return to Nexus." };
            (format!("<html><body><p>{message}</p></body></html>"), result)
        });
        let code = tokio::time::timeout(Duration::from_secs(300), callback)
            .await
            .map_err(|_| AuthError::new("codex: browser login timed out"))??;
        let token = self
            .token(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", &redirect),
            ])
            .await?;
        self.persist(&token).await
    }

    async fn post_json(&self, path: &str, body: Value) -> Result<(u16, Value), AuthError> {
        let failed = |_| AuthError::new("codex: device login request failed");
        let response = auth_client()?
            .post(crate::util::endpoint(&format!("{}{path}", self.issuer)).as_ref())
            .header("content-type", "application/json")
            .body(nx_base::json::py_dumps(&body, &nx_base::json::PyOptions::compact().unicode()))
            .send()
            .await
            .map_err(failed)?;
        let status = response.status().as_u16();
        let raw = response.bytes().await.map_err(failed)?;
        Ok((status, serde_json::from_slice(&raw).unwrap_or_else(|_| Value::Object(Map::new()))))
    }

    async fn device_login(&self, notify: Notify) -> Result<(), AuthError> {
        let (status, data) =
            self.post_json("/api/accounts/deviceauth/usercode", json!({"client_id": CLIENT_ID})).await?;
        if status >= 400 {
            return Err(AuthError::new(format!("codex: could not start device login (HTTP {status})")));
        }
        let (code, device) = (data["user_code"].clone(), data["device_auth_id"].clone());
        // The device page that accepts the code; `/deviceauth` is the API root.
        notify(format!("Open {}/codex/device and enter code {}", self.issuer, crate::util::py_str(&code)));
        let interval = data["interval"]
            .as_f64()
            .or_else(|| data["interval"].as_str()?.parse().ok())
            .filter(|v| *v != 0.0)
            .unwrap_or(5.0)
            .clamp(1.0, 3600.0);
        let deadline = now() + 900.0;
        while now() < deadline {
            // Ask slightly less often than the server allows, so polling never trips `slow_down`.
            crate::util::pause(interval + 3.0).await;
            let (status, result) = self
                .post_json("/api/accounts/deviceauth/token", json!({"device_auth_id": device, "user_code": code}))
                .await?;
            if matches!(status, 403 | 404) {
                continue;
            }
            if status >= 400 {
                return Err(AuthError::new(format!("codex: device login failed (HTTP {status})")));
            }
            let (Some(authorization), Some(verifier)) =
                (field(&result, "authorization_code"), field(&result, "code_verifier"))
            else {
                return Err(AuthError::new("codex: device login response was incomplete"));
            };
            let redirect = format!("{}/deviceauth/callback", self.issuer);
            let token = self
                .token(&[
                    ("grant_type", "authorization_code"),
                    ("code", &authorization),
                    ("code_verifier", &verifier),
                    ("redirect_uri", &redirect),
                ])
                .await?;
            return self.persist(&token).await;
        }
        Err(AuthError::new("codex: device login timed out"))
    }
}

#[async_trait]
impl HeaderSource for CodexAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        let stale = {
            let access = self.access();
            access.token.is_none() || access.expires_at < now() + 60.0
        };
        if stale {
            self.refresh().await?;
        }
        let access = self.access();
        let mut values: Headers = vec![
            ("authorization".into(), format!("Bearer {}", access.token.as_deref().unwrap_or_default())),
            ("originator".into(), "nexus".into()),
            ("user-agent".into(), "nexus/0.10".into()),
        ];
        if let Some(account) = &access.account {
            values.push(("chatgpt-account-id".into(), account.clone()));
        }
        if let Some(residency) = &access.residency {
            values.push(("x-openai-internal-codex-residency".into(), residency.clone()));
        }
        Ok(values)
    }
}

#[async_trait]
impl SignIn for CodexAuth {
    fn methods(&self) -> &'static [&'static str] {
        &["browser", "device"]
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        Ok(self.store.read(&self.entry)?.is_some())
    }

    fn logout(&self) -> Result<(), AuthError> {
        {
            let _lock = self.store.locked()?;
            self.store.write(&self.entry, None)?;
        }
        self.access().token = None;
        Ok(())
    }

    async fn login(&self, method: &str, notify: Notify, open: Option<BrowserOpen>) -> Result<(), AuthError> {
        if method == "device" { self.device_login(notify).await } else { self.browser_login(notify, open).await }
    }
}
