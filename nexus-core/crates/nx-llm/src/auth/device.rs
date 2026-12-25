//! Standard OAuth 2.0 device authorization (RFC 8628), shared by Copilot and grok (`auth/device.py`).
//! Responses are bounded and errors carry no token material.

use std::time::Duration;

use serde_json::{Value, json};

use super::{AuthError, Notify, auth_client};
use crate::util::{now, py_str, some};

pub(crate) const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

pub(crate) async fn post_form(url: &str, form: &[(&str, &str)], label: &str) -> Result<(u16, Value), AuthError> {
    let failed = |_| AuthError::new(format!("{label}: sign-in request failed; check connectivity"));
    let response = auth_client()?
        .post(url)
        .header("accept", "application/json")
        .form(form)
        .send()
        .await
        .map_err(failed)?;
    let status = response.status().as_u16();
    let raw = response.bytes().await.map_err(failed)?;
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err(AuthError::new(format!("{label}: sign-in service returned an oversized response")));
    }
    let payload = serde_json::from_slice::<Value>(&raw).ok().filter(Value::is_object);
    Ok((status, payload.unwrap_or_else(|| json!({}))))
}

fn number(value: &Value, default: f64) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.parse().ok()).filter(|v| *v != 0.0).unwrap_or(default)
}

/// Run the whole flow; returns the token response.
pub(crate) async fn device_flow(
    label: &str,
    code_url: &str,
    token_url: &str,
    start_form: &[(&str, &str)],
    poll_form: &[(&str, &str)],
    notify: &Notify,
    extra_wait: f64,
) -> Result<Value, AuthError> {
    let (status, start) = post_form(code_url, start_form, label).await?;
    let (Some(device), Some(user)) = (start["device_code"].as_str(), start["user_code"].as_str()) else {
        return Err(AuthError::new(format!("{label}: could not start device sign-in (HTTP {status})")));
    };
    if status >= 400 {
        return Err(AuthError::new(format!("{label}: could not start device sign-in (HTTP {status})")));
    }
    let url = some(&start, "verification_uri_complete").unwrap_or(&start["verification_uri"]);
    notify(format!("Open {} and enter code {user}", py_str(url)));
    let mut interval = number(&start["interval"], 5.0).clamp(1.0, 60.0);
    let deadline = now() + number(&start["expires_in"], 900.0).clamp(60.0, 1800.0);
    let mut form = poll_form.to_vec();
    form.push(("device_code", device));
    while now() < deadline {
        tokio::time::sleep(Duration::from_secs_f64(interval + extra_wait)).await;
        let (status, result) = post_form(token_url, &form, label).await?;
        let error = some(&result, "error").map(py_str);
        match error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = (interval + 5.0).min(60.0);
                continue;
            }
            Some("access_denied" | "authorization_declined" | "authorization_denied") => {
                return Err(AuthError::new(format!("{label}: sign-in was denied")));
            }
            Some("expired_token") => {
                return Err(AuthError::new(format!("{label}: the sign-in code expired; start again")));
            }
            _ => {}
        }
        if error.is_some() || status >= 400 || some(&result, "access_token").is_none() {
            let detail = error.map(|e| format!(", {e}")).unwrap_or_default();
            return Err(AuthError::new(format!("{label}: sign-in failed (HTTP {status}{detail})")));
        }
        return Ok(result);
    }
    Err(AuthError::new(format!("{label}: sign-in timed out")))
}
