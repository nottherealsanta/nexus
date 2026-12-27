//! GitHub Copilot: GitHub.com device sign-in; the GitHub token is the Copilot bearer (`auth/copilot.py`).
//!
//! There is no `copilot_internal` token exchange. The token is checked against `GET /models` before it is
//! saved. GitHub Enterprise is not supported yet.

use async_trait::async_trait;
use serde_json::json;

use super::device::{DEVICE_GRANT, device_flow};
use super::*;
use crate::util::{blocking, py_str};

const ENTRY: &str = "copilot";
const CLIENT_ID: &str = "Ov23li8tweQw6odWQebz";
const INTEGRATION_ID: &str = "copilot-developer-cli";
const API_BASE: &str = "https://api.githubcopilot.com";

fn copilot_headers(token: &str) -> Headers {
    vec![
        ("authorization".into(), format!("Bearer {token}")),
        ("user-agent".into(), "nexus/0.10".into()),
        ("openai-intent".into(), "conversation-edits".into()),
        ("copilot-integration-id".into(), INTEGRATION_ID.into()),
    ]
}

#[derive(Clone)]
pub struct CopilotAuth {
    pub store: CredentialStore,
    pub entry: String,
}

impl CopilotAuth {
    pub fn new(instance: Option<&str>) -> Self {
        Self { store: CredentialStore::new(), entry: instance.unwrap_or(ENTRY).into() }
    }
}

#[async_trait]
impl HeaderSource for CopilotAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        let entry = self.store.aread(&self.entry).await?;
        let Some(token) = entry.and_then(|e| field(&e, "github_token")) else {
            return Err(AuthError::new(format!("copilot: not logged in; run `nexus login {}`", self.entry)));
        };
        Ok(copilot_headers(&token))
    }
}

#[async_trait]
impl SignIn for CopilotAuth {
    fn methods(&self) -> &'static [&'static str] {
        &["device"]
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        Ok(self.store.read(&self.entry)?.is_some())
    }

    fn logout(&self) -> Result<(), AuthError> {
        let _lock = self.store.locked()?;
        self.store.write(&self.entry, None)
    }

    async fn login(&self, _method: &str, notify: Notify, _open: Option<BrowserOpen>) -> Result<(), AuthError> {
        let result = device_flow(
            "copilot",
            "https://github.com/login/device/code",
            "https://github.com/login/oauth/access_token",
            &[("client_id", CLIENT_ID), ("scope", "read:user")],
            &[("client_id", CLIENT_ID), ("grant_type", DEVICE_GRANT)],
            &notify,
            0.0,
        )
        .await?;
        let token = py_str(&result["access_token"]);
        let mut check = auth_client()?.get(crate::util::endpoint(&format!("{API_BASE}/models")).as_ref());
        for (key, value) in copilot_headers(&token) {
            check = check.header(key, value);
        }
        let status = check
            .send()
            .await
            .map_err(|_| AuthError::new("copilot: could not reach the Copilot API to verify the sign-in"))?
            .status()
            .as_u16();
        if status == 403 {
            return Err(AuthError::new(
                "copilot: the account has no active Copilot plan, or its organization blocks this app",
            ));
        }
        if status >= 400 {
            return Err(AuthError::new(format!("copilot: the Copilot API rejected the sign-in (HTTP {status})")));
        }
        let auth = self.clone();
        blocking(move || {
            let _lock = auth.store.locked()?;
            crate::accounts::check_storable(ENTRY, &auth.entry)?;
            auth.store.write(&auth.entry, Some(json!({"github_token": token})))
        })
        .await
    }
}
