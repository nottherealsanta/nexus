//! Bounded, visible provider-request retries (`retry.py`).
//!
//! A retry here is one more attempt at the *same* provider request inside one agent step. Only a failure
//! before any response stream event has been received is retried, and only a transport failure or an
//! explicitly transient HTTP status. Once a stream event has arrived, failure is terminal for the step.

use nx_types::{Phase, ProviderError, RetryPolicy};

pub const TRANSIENT_STATUS: [u16; 4] = [429, 502, 503, 504];
pub const MAX_ATTEMPTS_CEILING: u32 = 10;
pub const MAX_WAIT_CEILING: f64 = 300.0;
pub const MAX_ELAPSED_CEILING: f64 = 900.0;

/// The connection itself failed (DNS, connect, read, timeout, dropped stream): no HTTP response was
/// received. Never true for any HTTP status, auth errors or malformed streams.
pub fn is_network(error: &ProviderError) -> bool {
    error.phase == Phase::Transport && error.status.is_none() && error.network_kind.is_some()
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
