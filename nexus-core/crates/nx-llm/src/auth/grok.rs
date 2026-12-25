//! grok: SuperGrok subscription device sign-in (auth.x.ai) and proxy headers (`auth/grok.py`).
//!
//! The Grok CLI proxy also requires the Grok CLI's client headers, including a current version: read from
//! `~/.grok/version.json` or `$NEXUS_GROK_CLIENT_VERSION`. Only the refresh token is stored. Refresh tokens
//! rotate, so refreshes happen under the store lock.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};

use super::device::{DEVICE_GRANT, device_flow, post_form};
use super::*;
use crate::util::{blocking, now, py_str, some};

const ENTRY: &str = "grok";
const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const ISSUER: &str = "https://auth.x.ai/oauth2";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const REFRESH_MARGIN_S: f64 = 300.0;
const VERSION_ENV: &str = "NEXUS_GROK_CLIENT_VERSION";

pub fn grok_cli_version(home: Option<PathBuf>) -> Option<String> {
    let pattern = Regex::new(r"^[0-9]{1,4}\.[0-9]{1,4}\.[0-9]{1,4}(?:-[0-9A-Za-z.]{1,24})?$").ok()?;
    if let Some(value) = std::env::var(VERSION_ENV).ok().filter(|v| pattern.is_match(v)) {
        return Some(value);
    }
    let home = home.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".grok")))?;
    let mut raw = Vec::new();
    std::fs::File::open(home.join("version.json")).ok()?.take(4096).read_to_end(&mut raw).ok()?;
    let data: Value = serde_json::from_slice(&raw).ok()?;
    ["version", "stable_version"]
        .iter()
        .find_map(|k| data.get(k)?.as_str().filter(|v| pattern.is_match(v)).map(str::to_owned))
}

#[derive(Clone)]
pub struct GrokAuth {
    pub store: CredentialStore,
    pub entry: String,
    pub issuer: String,
    access: Arc<Mutex<(Option<String>, f64)>>,
}

impl GrokAuth {
    pub fn new(instance: Option<&str>) -> Self {
        Self {
            store: CredentialStore::new(),
            entry: instance.unwrap_or(ENTRY).into(),
            issuer: ISSUER.into(),
            access: Arc::default(),
        }
    }

    fn access(&self) -> std::sync::MutexGuard<'_, (Option<String>, f64)> {
        self.access.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn remember(&self, token: &Value) {
        let expires = token["expires_in"]
            .as_f64()
            .or_else(|| token["expires_in"].as_str()?.parse().ok())
            .filter(|v| *v != 0.0)
            .unwrap_or(3600.0);
        *self.access() = (Some(py_str(&token["access_token"])), now() + expires.min(86_400.0));
    }

    async fn refresh(&self) -> Result<(), AuthError> {
        let _lock = self.store.alocked().await?;
        let entry = self.store.aread(&self.entry).await?;
        let Some(refresh) = entry.and_then(|e| field(&e, "refresh_token")) else {
            return Err(AuthError::new(format!("grok: not logged in; run `nexus login {}`", self.entry)));
        };
        let (status, token) = post_form(
            &format!("{}/token", self.issuer),
            &[("grant_type", "refresh_token"), ("refresh_token", &refresh), ("client_id", CLIENT_ID)],
            "grok",
        )
        .await?;
        if status >= 400 || some(&token, "access_token").is_none() {
            return Err(AuthError::new(format!(
                "grok: session refresh failed (HTTP {status}); run `nexus login {}`",
                self.entry
            )));
        }
        if let Some(next) = some(&token, "refresh_token").filter(|t| t.as_str() != Some(refresh.as_str())) {
            self.store.awrite(&self.entry, Some(json!({"refresh_token": next}))).await?;
        }
        self.remember(&token);
        Ok(())
    }
}

#[async_trait]
impl HeaderSource for GrokAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        let stale = {
            let access = self.access();
            access.0.is_none() || access.1 < now() + REFRESH_MARGIN_S
        };
        if stale {
            self.refresh().await?;
        }
        let version = blocking(|| grok_cli_version(None)).await.ok_or_else(|| {
            AuthError::new(format!(
                "grok: the Grok proxy needs the Grok CLI version; install the Grok CLI (`grok update`) or set \
                 {VERSION_ENV}"
            ))
        })?;
        let token = self.access().0.clone().unwrap_or_default();
        // The proxy requires the Grok CLI's own client identity; this is a protocol requirement.
        Ok(vec![
            ("authorization".into(), format!("Bearer {token}")),
            ("x-xai-token-auth".into(), "xai-grok-cli".into()),
            ("x-grok-client-version".into(), version),
            ("x-grok-client-identifier".into(), "grok-shell".into()),
            ("user-agent".into(), "xai-grok-cli".into()),
        ])
    }
}

#[async_trait]
impl SignIn for GrokAuth {
    fn methods(&self) -> &'static [&'static str] {
        &["device"]
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        Ok(self.store.read(&self.entry)?.is_some())
    }

    fn logout(&self) -> Result<(), AuthError> {
        {
            let _lock = self.store.locked()?;
            self.store.write(&self.entry, None)?;
        }
        self.access().0 = None;
        Ok(())
    }

    async fn login(&self, _method: &str, notify: Notify, _open: Option<BrowserOpen>) -> Result<(), AuthError> {
        let token = device_flow(
            "grok",
            &format!("{}/device/code", self.issuer),
            &format!("{}/token", self.issuer),
            &[("client_id", CLIENT_ID), ("scope", SCOPE), ("referrer", "nexus")],
            &[("grant_type", DEVICE_GRANT), ("client_id", CLIENT_ID)],
            &notify,
            3.0, // OpenCode adds 3 s per poll to stay clear of slow_down
        )
        .await?;
        let Some(refresh) = some(&token, "refresh_token").cloned() else {
            return Err(AuthError::new("grok: sign-in returned no refresh token"));
        };
        let auth = self.clone();
        blocking(move || {
            let _lock = auth.store.locked()?;
            crate::accounts::check_storable(ENTRY, &auth.entry)?;
            auth.store.write(&auth.entry, Some(json!({"refresh_token": refresh})))
        })
        .await?;
        self.remember(&token);
        Ok(())
    }
}
