//! Bounded, visible provider-request retries (`retry.py`).
//!
//! A retry here is one more attempt at the *same* provider request inside one agent step. Only a failure
//! before any response stream event has been received is retried, and only a transport failure or an
//! explicitly transient HTTP status. Once a stream event has arrived, failure is terminal for the step,
//! except that a sub agent's loop may discard a broken response and send the step again
//! (`broken_after_output`).

use nx_types::{Phase, ProviderError, RetryPolicy};
use serde_json::Value;

pub const TRANSIENT_STATUS: [u16; 6] = [429, 502, 503, 504, 520, 524];
pub const MAX_ATTEMPTS_CEILING: u32 = 10;
pub const MAX_WAIT_CEILING: f64 = 300.0;
pub const MAX_ELAPSED_CEILING: f64 = 900.0;
/// How long a broken sub agent response waits before the step is sent again.
pub const DISCARD_WAITS: [f64; 2] = [2.0, 10.0];
/// Class token: the provider reported a stream error event.
const STREAM_ERROR_KIND: &str = "StreamError";
/// Class token: the stream ended before its finish marker.
const INCOMPLETE_STREAM_KIND: &str = "IncompleteStream";
/// Class token: a provider stream error event that names a 4xx code and no HTTP status.
const CLIENT_STREAM_ERROR_KIND: &str = "ClientStreamError";

/// The connection itself failed (DNS, connect, read, timeout, dropped stream): no HTTP response was
/// received. Never true for any HTTP status, auth errors or malformed streams.
pub fn is_network(error: &ProviderError) -> bool {
    error.phase == Phase::Transport && error.status.is_none() && error.network_kind.is_some()
}

/// A provider stream error event. `status` is the HTTP status it names, when it names one.
pub fn stream_error(message: impl Into<String>, status: Option<u16>) -> ProviderError {
    ProviderError {
        message: message.into(),
        status,
        phase: Phase::Stream,
        network_kind: Some(STREAM_ERROR_KIND.into()),
        ..ProviderError::default()
    }
}

/// A provider stream error event that names a 4xx error code: never discarded and retried.
pub fn client_stream_error(message: impl Into<String>) -> ProviderError {
    ProviderError {
        message: message.into(),
        phase: Phase::Stream,
        network_kind: Some(CLIENT_STREAM_ERROR_KIND.into()),
        ..ProviderError::default()
    }
}

/// A stream that ended without its finish marker.
pub fn incomplete_stream(message: impl Into<String>) -> ProviderError {
    ProviderError {
        message: message.into(),
        phase: Phase::Stream,
        network_kind: Some(INCOMPLETE_STREAM_KIND.into()),
        ..ProviderError::default()
    }
}

/// Whether a mid-stream error event is a client error that must never be discarded and redone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamErrorClass {
    Client,
    Redoable,
}

fn is_client_token(raw: &str) -> bool {
    let token = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    if token.is_empty() {
        return false;
    }
    if let Ok(status) = token.parse::<u16>() {
        return (400..500).contains(&status);
    }
    [
        "rate_limit",
        "usage_limit",
        "quota",
        "billing",
        "balance",
        "invalid_request",
        "invalid_prompt",
        "authentication",
        "unauthorized",
        "invalid_api_key",
        "invalid_key",
        "permission",
        "not_found",
        "too_large",
        "context_length",
        "content_filter",
        "policy",
        "safety",
        "moderation",
    ]
    .iter()
    .any(|pattern| token.contains(pattern))
}

/// Classify a provider stream error event from its `type` and `code` (numeric 4xx codes count, as
/// numbers or strings). This is the one place the adapters decide whether a mid-stream error event is
/// a client error that must never be redone.
pub fn classify_stream_error(error: &Value) -> StreamErrorClass {
    for field in [error.get("type"), error.get("code")].into_iter().flatten() {
        let token = match field {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            _ => continue,
        };
        if is_client_token(&token) {
            return StreamErrorClass::Client;
        }
    }
    StreamErrorClass::Redoable
}

/// The error's `type`, when it is one of the known safe type names (never a service message or body).
pub fn safe_stream_error_type(error: &Value) -> Option<&str> {
    const SAFE: [&str; 26] = [
        "invalid_request_error",
        "authentication_error",
        "permission_error",
        "not_found_error",
        "request_too_large",
        "rate_limit_error",
        "billing_error",
        "overloaded_error",
        "api_error",
        "server_error",
        "internal_error",
        "service_unavailable",
        "rate_limit_exceeded",
        "usage_limit_reached",
        "insufficient_quota",
        "insufficient_balance",
        "invalid_prompt",
        "context_length_exceeded",
        "content_filter",
        "cyber_policy",
        "cyber_policy_violation",
        "content_policy_violation",
        "moderation_blocked",
        "quota_exceeded",
        "billing_hard_limit_reached",
        "safety_violation",
    ];
    error.get("type").and_then(Value::as_str).filter(|kind| SAFE.contains(kind))
}

/// Whether a failure after response output arrived may discard that partial response and send the same
/// step again: a transport failure (including a read timeout or cut in the body), an incomplete stream,
/// a provider stream error event without a status, or a status of 500 or more. Never a 4xx, a sign-in
/// failure, a client stream error or a decoding error.
pub fn broken_after_output(error: &ProviderError) -> bool {
    if let Some(status) = error.status {
        return status >= 500;
    }
    if is_network(error) {
        return true;
    }
    matches!(error.network_kind.as_deref(), Some(STREAM_ERROR_KIND | INCOMPLETE_STREAM_KIND))
}

fn random() -> f64 {
    let mut raw = [0u8; 8];
    // Jitter only: without a system generator the wait is simply not spread.
    let _ = getrandom::fill(&mut raw);
    (u64::from_le_bytes(raw) >> 11) as f64 / (1u64 << 53) as f64
}

/// The behaviour of `RetryPolicy`. `draw` is a number in `[0, 1)`; `None` draws one.
pub trait Retry: Sized {
    fn from_env() -> Self;
    fn retryable(&self, error: &ProviderError) -> bool;
    /// The wait before retrying a network failure: capped, jittered, never giving up.
    fn network_delay(&self, failed_attempt: u32, draw: Option<f64>) -> f64;
    /// The wait before resending a step whose response broke after output: 2 s, then 10 s, jittered.
    fn discard_delay(&self, discard: u32, draw: Option<f64>) -> f64;
    /// The wait before the next attempt, or `None` when the budget cannot fit it.
    fn delay(
        &self,
        failed_attempt: u32,
        retry_after: Option<f64>,
        remaining: Option<f64>,
        draw: Option<f64>,
    ) -> Option<f64>;
}

fn backoff(base: f64, failed_attempt: u32) -> f64 {
    base * f64::from(2u32).powi(failed_attempt.saturating_sub(1).min(20) as i32)
}

impl Retry for RetryPolicy {
    fn from_env() -> Self {
        let number = |name: &str, default: f64, ceiling: f64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .map_or(default, |v| v.min(ceiling).max(0.0))
        };
        let attempts = number("NEXUS_RETRY_MAX_ATTEMPTS", 3.0, f64::from(MAX_ATTEMPTS_CEILING)) as u32;
        Self {
            max_attempts: attempts.clamp(1, MAX_ATTEMPTS_CEILING),
            base_delay: number("NEXUS_RETRY_BASE_DELAY", 1.0, MAX_WAIT_CEILING),
            max_wait: number("NEXUS_RETRY_MAX_WAIT", 30.0, MAX_WAIT_CEILING),
            max_elapsed: number("NEXUS_RETRY_MAX_ELAPSED", 60.0, MAX_ELAPSED_CEILING),
        }
    }

    fn retryable(&self, error: &ProviderError) -> bool {
        matches!(error.phase, Phase::Transport | Phase::Response)
            && error.status.is_none_or(|s| TRANSIENT_STATUS.contains(&s))
    }

    fn network_delay(&self, failed_attempt: u32, draw: Option<f64>) -> f64 {
        let draw = draw.unwrap_or_else(random);
        (backoff(self.base_delay, failed_attempt) * (0.5 + draw / 2.0)).min(self.max_wait).max(0.0)
    }

    fn discard_delay(&self, discard: u32, draw: Option<f64>) -> f64 {
        let draw = draw.unwrap_or_else(random);
        let base = DISCARD_WAITS[discard.saturating_sub(1).min(DISCARD_WAITS.len() as u32 - 1) as usize];
        (base * (0.5 + draw / 2.0)).max(0.0)
    }

    fn delay(
        &self,
        failed_attempt: u32,
        retry_after: Option<f64>,
        remaining: Option<f64>,
        draw: Option<f64>,
    ) -> Option<f64> {
        if failed_attempt >= self.max_attempts {
            return None;
        }
        let wait = match retry_after {
            // The provider asked for longer than one wait may be.
            Some(after) if after.max(0.0) > self.max_wait => return None,
            Some(after) => after.max(0.0),
            None => self.network_delay(failed_attempt, draw),
        };
        remaining.is_none_or(|r| wait <= r).then_some(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::MessagesState;
    use crate::{chat, responses};
    use serde_json::json;

    #[test]
    fn stream_error_type_strings_are_classified_for_every_adapter() {
        let cases = [
            ("rate_limit_error", StreamErrorClass::Client),
            ("invalid_request_error", StreamErrorClass::Client),
            ("authentication_error", StreamErrorClass::Client),
            ("permission_error", StreamErrorClass::Client),
            ("billing_error", StreamErrorClass::Client),
            ("not_found_error", StreamErrorClass::Client),
            ("request_too_large", StreamErrorClass::Client),
            ("rate_limit_exceeded", StreamErrorClass::Client),
            ("usage_limit_reached", StreamErrorClass::Client),
            ("insufficient_quota", StreamErrorClass::Client),
            ("insufficient_balance", StreamErrorClass::Client),
            ("invalid_prompt", StreamErrorClass::Client),
            ("context_length_exceeded", StreamErrorClass::Client),
            ("content_filter", StreamErrorClass::Client),
            ("cyber_policy", StreamErrorClass::Client),
            ("cyber_policy_violation", StreamErrorClass::Client),
            ("content_policy_violation", StreamErrorClass::Client),
            ("moderation_blocked", StreamErrorClass::Client),
            ("429", StreamErrorClass::Client),
            ("400", StreamErrorClass::Client),
            ("overloaded_error", StreamErrorClass::Redoable),
            ("api_error", StreamErrorClass::Redoable),
            ("server_error", StreamErrorClass::Redoable),
            ("internal_error", StreamErrorClass::Redoable),
            ("service_unavailable", StreamErrorClass::Redoable),
            ("unknown_provider_thing", StreamErrorClass::Redoable),
            ("", StreamErrorClass::Redoable),
        ];
        for (token, expected) in cases {
            let redoable = expected == StreamErrorClass::Redoable;
            let anthropic = json!({"type": "error", "error": {"type": token, "message": "x"}});
            let error = MessagesState::new("claude", None).consume(&anthropic).unwrap_err();
            assert_eq!(broken_after_output(&error), redoable, "anthropic {token:?}");
            if token == "rate_limit_error" {
                assert!(error.message.contains("rate_limit_error"), "{}", error.message);
            }

            let chunk = json!({"error": {"type": token, "code": token, "message": "x"}});
            let error = chat::events_for_chunk(&chunk, &mut chat::State::default(), "chat").unwrap_err();
            assert_eq!(broken_after_output(&error), redoable, "chat {token:?}");

            let response = json!({"type": "error", "error": {"type": token, "code": token, "message": "x"}});
            let error =
                responses::events_for("error", &response, &mut responses::State::default(), "codex").unwrap_err();
            assert_eq!(broken_after_output(&error), redoable, "responses {token:?}");
        }
    }

    #[test]
    fn numeric_and_string_codes_for_client_errors_are_never_redone() {
        for code in [json!(429), json!("429"), json!(400), json!("400"), json!(404), json!("404")] {
            let chunk = json!({"error": {"code": code, "message": "x"}});
            let error = chat::events_for_chunk(&chunk, &mut chat::State::default(), "chat").unwrap_err();
            assert!(!broken_after_output(&error), "chat {code}");

            let response = json!({"type": "error", "error": {"code": code, "message": "x"}});
            let error =
                responses::events_for("error", &response, &mut responses::State::default(), "codex").unwrap_err();
            assert!(!broken_after_output(&error), "responses {code}");
        }
    }

    #[test]
    fn client_and_decoding_errors_are_not_redone() {
        assert!(!broken_after_output(&client_stream_error("client")));
        assert!(!broken_after_output(&ProviderError::new("claude: malformed Messages stream")));
        let malformed = json!({"type": "content_block_delta", "index": 0, "delta": {}});
        let error = MessagesState::new("claude", None).consume(&malformed).unwrap_err();
        assert!(!broken_after_output(&error));
        assert!(broken_after_output(&stream_error("server", Some(500))));
        assert!(broken_after_output(&stream_error("server", None)));
        assert!(broken_after_output(&incomplete_stream("cut")));
        assert!(!broken_after_output(&stream_error("rate", Some(429))));
        let network = ProviderError {
            phase: Phase::Transport,
            network_kind: Some("ReadTimeout".into()),
            ..ProviderError::default()
        };
        assert!(broken_after_output(&network));
        let auth = ProviderError { network_kind: Some("AuthError".into()), ..ProviderError::default() };
        assert!(!broken_after_output(&auth));
        let chunk = json!({"error": {"type": "rate_limit_exceeded", "code": "bad", "message": "x"}});
        let error = chat::events_for_chunk(&chunk, &mut chat::State::default(), "chat").unwrap_err();
        assert!(error.message.contains("rate_limit_exceeded"), "{}", error.message);
    }
}
