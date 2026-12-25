//! OpenDesign: pasted Cloud Key or "Sign in with Open Design" device sign-in (`auth/opendesign.py`).
//!
//! On approval it stores the runtime key (used for chat like a pasted key) and the control key (used by
//! `/api/usage`), plus account metadata. The device secret is never stored or logged.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::*;
use crate::util::{blocking, now};

const API_BASE: &str = "https://amr-api.open-design.ai";
const USER_AGENT: &str = "open-design-cli/1.0.0";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const RETRYABLE: [u16; 8] = [502, 503, 504, 520, 521, 522, 523, 524];

fn terminal(state: &str) -> Option<&'static str> {
    Some(match state {
        "expired" => "the sign-in code expired; start again",
        "consumed" => "this sign-in was already used; start again",
        "cancelled" | "canceled" => "sign-in was cancelled",
        "denied" => "sign-in was denied",
        "rejected" => "sign-in was rejected",
        _ => return None,
    })
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::String(s) => s.trim().parse().ok(),
        other => other.as_f64(),
    }
    .filter(|v: &f64| v.is_finite())
}

fn poll_interval(value: &Value) -> f64 {
    number(value).filter(|n| *n > 0.0).map_or(5.0, |n| n.clamp(0.1, 60.0))
}

fn expires_at(value: &Value) -> f64 {
    let parsed = value.as_str().and_then(|text| {
        // A time without an offset is UTC here.
        let zoned = text.ends_with('Z') || text.get(10..).is_some_and(|t| t.contains(['+', '-']));
        nx_base::time::parse_iso(&if zoned { text.to_string() } else { format!("{text}Z") })
    });
    parsed.unwrap_or_else(|| now() + 900.0)
}

fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the length passed is the buffer's, less the final NUL.
    let ok = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) } == 0;
    let name = String::from_utf8_lossy(buffer.split(|&b| b == 0).next().unwrap_or_default()).into_owned();
    if ok && !name.is_empty() { name } else { "nexus".into() }
}

#[derive(Clone)]
pub struct OpenDesignAuth {
    pub key: ApiKeyAuth,
    pub api_base: String,
}

impl OpenDesignAuth {
    pub fn new(instance: Option<&str>) -> Self {
        Self {
            key: ApiKeyAuth::new(
                "opendesign",
                "OPENDESIGN_API_KEY",
                "Cloud Key from https://open-design.ai/cloud/dashboard → API keys",
                instance,
            ),
            api_base: API_BASE.into(),
        }
    }

    async fn post(&self, url: &str, body: Value) -> Result<(u16, Value), AuthError> {
        let failed = |_| AuthError::new("opendesign: sign-in request failed; check connectivity");
        let response = auth_client()?
            .post(url)
            .header("user-agent", USER_AGENT)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(nx_base::json::py_dumps(&body, &nx_base::json::PyOptions::compact().unicode()))
            .send()
            .await
            .map_err(failed)?;
        let status = response.status().as_u16();
        let raw = response.bytes().await.map_err(failed)?;
        if raw.len() > MAX_RESPONSE_BYTES {
            return Err(AuthError::new("opendesign: sign-in service returned an oversized response"));
        }
        let payload = serde_json::from_slice::<Value>(&raw).ok().filter(Value::is_object);
        Ok((status, payload.unwrap_or_else(|| json!({}))))
    }

    pub fn store_approved(&self, result: &Value) -> Result<(), AuthError> {
        let (Some(runtime), Some(control)) = (field(result, "runtimeKey"), field(result, "controlKey")) else {
            return Err(AuthError::new("opendesign: sign-in response was incomplete"));
        };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let ApiKeyAuth { store, provider, base, .. } = &self.key;
        let _lock = store.locked()?;
        crate::accounts::check_storable(base, provider)?;
        let mut entry = store.read(provider)?.unwrap_or_else(|| json!({}));
        entry["api_key"] = runtime.into();
        entry["control_key"] = control.into();
        entry["control_key_id"] = text(&result["controlKeyId"]).into();
        entry["user_email"] = text(&result["user"]["email"]).into();
        if let Some(url) = field(result, "apiUrl") {
            entry["api_url"] = url.into();
        }
        store.write(provider, Some(entry))
    }

    async fn device_login(&self, notify: Notify) -> Result<(), AuthError> {
        let url = format!("{}/api/v1/cli/device-authorizations", self.api_base);
        let (status, start) =
            self.post(&url, json!({"cliVersion": "nexus", "host": hostname(), "profile": "prod"})).await?;
        let values = ["deviceId", "userCode", "deviceSecret", "activationUrl"].map(|k| field(&start, k));
        let [Some(device), Some(code), Some(secret), Some(activation)] = values else {
            return Err(AuthError::new(format!("opendesign: could not start device sign-in (HTTP {status})")));
        };
        if !matches!(status, 200 | 201) {
            return Err(AuthError::new(format!("opendesign: could not start device sign-in (HTTP {status})")));
        }
        notify(format!("Open {activation} and enter code {code}"));
        let mut interval = poll_interval(&start["pollIntervalSeconds"]);
        let deadline = expires_at(&start["expiresAt"]);
        let mut transient = 0;
        let mut poll = reqwest::Url::parse(&url).map_err(|_| AuthError::new("opendesign: bad sign-in URL"))?;
        if let Ok(mut segments) = poll.path_segments_mut() {
            segments.push(&device).push("token");
        }
        while now() < deadline {
            tokio::time::sleep(Duration::from_secs_f64(interval)).await;
            let (status, result) = self.post(poll.as_str(), json!({"deviceSecret": secret})).await?;
            if RETRYABLE.contains(&status) {
                transient += 1;
                if transient <= 3 {
                    continue;
                }
                return Err(AuthError::new(format!("opendesign: sign-in service is unavailable (HTTP {status})")));
            }
            if status == 429 {
                interval = (interval * 2.0).min(60.0);
                continue;
            }
            if matches!(status, 401 | 404 | 410) {
                return Err(AuthError::new(format!(
                    "opendesign: the sign-in request expired or was cancelled (HTTP {status}); start again"
                )));
            }
            if status >= 400 {
                return Err(AuthError::new(format!("opendesign: sign-in failed (HTTP {status})")));
            }
            transient = 0;
            let state = &result["status"];
            if state == "pending" {
                continue;
            }
            if let Some(message) = state.as_str().and_then(terminal) {
                return Err(AuthError::new(format!("opendesign: {message}")));
            }
            if state == "approved" {
                let auth = self.clone();
                return blocking(move || auth.store_approved(&result)).await;
            }
            return Err(AuthError::new(format!(
                "opendesign: sign-in failed (unexpected status {})",
                crate::util::repr(state)
            )));
        }
        Err(AuthError::new("opendesign: sign-in timed out"))
    }
}

#[async_trait]
impl HeaderSource for OpenDesignAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        self.key.headers().await
    }
}

#[async_trait]
impl SignIn for OpenDesignAuth {
    fn methods(&self) -> &'static [&'static str] {
        &["api_key", "device"]
    }

    fn method_label(&self, method: &str) -> Option<&'static str> {
        (method == "device").then_some("Sign in with Open Design")
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        self.key.logged_in()
    }

    fn logout(&self) -> Result<(), AuthError> {
        self.key.logout()
    }

    fn key_source(&self) -> Result<Option<&'static str>, AuthError> {
        self.key.key_source()
    }

    async fn login(&self, method: &str, notify: Notify, open: Option<BrowserOpen>) -> Result<(), AuthError> {
        match method {
            "api_key" => self.key.login(method, notify, open).await,
            "device" => self.device_login(notify).await,
            _ => Err(AuthError::new(format!("{}: sign-in methods are api_key, device", self.key.provider))),
        }
    }

    fn accepts_key(&self) -> bool {
        true
    }

    fn set_key(&self, key: &str) -> Result<(), AuthError> {
        self.key.check_key(key)?;
        let ApiKeyAuth { store, provider, base, .. } = &self.key;
        let _lock = store.locked()?;
        crate::accounts::check_storable(base, provider)?;
        let mut entry = store.read(provider)?.unwrap_or_else(|| json!({}));
        entry["api_key"] = key.into();
        store.write(provider, Some(entry))
    }

    fn control_key(&self) -> Option<String> {
        self.key.store.read(&self.key.provider).ok().flatten().and_then(|e| field(&e, "control_key"))
    }
}
