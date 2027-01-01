//! Provider rate-limit holds: a root session whose turn failed with HTTP 429 keeps its sub agents' finished
//! reports and resumes once when the limit resets.

use std::sync::PoisonError;

use nx_store::rate_holds::{Hold, RateHolds};
use nx_types::{CoreResult, Session};
use serde_json::{Value, json};

use crate::Runtime;

pub(crate) const NOTICE: &str = "[Nexus notice: rate limit] The provider limit that stopped the last turn should \
                                      be over. Continue the task; reports that arrived meanwhile are above.";

const REASON: &str = "rate_limit";
const TWELVE_HOURS: f64 = 12.0 * 3600.0;
const ONE_DAY: f64 = 24.0 * 3600.0;

fn env_number(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(default)
}

/// The smallest wait for an unknown reset. Injectable so an end-to-end run stays short.
fn backoff_base() -> f64 {
    env_number("NEXUS_RATE_HOLD_MIN_SECONDS", 120.0)
}

fn retry_after_min() -> f64 {
    env_number("NEXUS_RATE_HOLD_RETRY_AFTER_MIN", 60.0)
}

fn grace() -> f64 {
    env_number("NEXUS_RATE_HOLD_GRACE_SECONDS", 30.0)
}

/// Unknown: 2, 5, 10, 20, then 30 minutes by attempts (scaled by the injectable minimum).
fn unknown_delay(attempts: i64) -> f64 {
    const FACTORS: [f64; 5] = [1.0, 2.5, 5.0, 10.0, 15.0];
    let index = attempts.clamp(0, 4) as usize;
    backoff_base() * FACTORS[index]
}

/// Root user sessions only: children, forks, the Manager and automation sessions behave as before.
pub(crate) fn eligible(session: &Session) -> bool {
    session.parent_id.is_none() && session.kind == "user" && session.launched_by == "user"
}

pub(crate) fn hold_json(hold: &Hold) -> Value {
    json!({"until": hold.due, "model": hold.model, "reason": hold.reason})
}

impl Runtime {
    pub(crate) fn is_rate_held(&self, session_id: &str) -> bool {
        self.state().rate_holds.contains_key(session_id)
    }

    pub(crate) fn rate_hold_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.rate_hold_gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn rate_hold_now(&self) -> f64 {
        self.state().hold_clock.unwrap_or_else(nx_base::time::now)
    }

    pub fn rate_holds(&self) -> &RateHolds {
        &self.rate_holds
    }

    /// Load the durable rows into memory. Blocks; call at startup before reports are delivered.
    pub(crate) fn load_rate_holds(&self) -> CoreResult<()> {
        let rows = self.rate_holds.list()?;
        let mut state = self.state();
        state.rate_holds = rows.into_iter().map(|hold| (hold.session_id.clone(), hold)).collect();
        Ok(())
    }

    /// An eligible root session's turn failed with HTTP 429: hold its reports until the limit resets.
    pub(crate) async fn enter_rate_hold(&self, session_id: &str, model: String, retry_after: Option<f64>) {
        let Some(session) = self.read_db(|db| db.session(session_id)).ok().flatten() else { return };
        // Consume any carry-over from a resume turn so a non-429 failure starts fresh next time.
        let carry = self.state().rate_hold_carry.remove(session_id);
        if !eligible(&session) {
            return;
        }
        let now = self.rate_hold_now();
        let prior = carry.or_else(|| self.state().rate_holds.get(session_id).map(|h| (h.attempts, h.created)));
        let (attempts, created) = prior.map_or((0, now), |(attempts, created)| (attempts + 1, created));
        let model =
            if model.is_empty() { self.model_ref(session_id).ok().flatten().unwrap_or_default() } else { model };
        let mut due = match retry_after.filter(|wait| *wait >= retry_after_min()) {
            Some(wait) => Some(now + wait + grace()),
            None => Some(now + unknown_delay(attempts)),
        };
        if due.is_some_and(|due| due > now + TWELVE_HOURS) || now - created > ONE_DAY {
            due = None;
        }
        let hold = Hold { session_id: session_id.to_owned(), due, reason: REASON.to_owned(), model, attempts, created };
        let _gate = self.rate_hold_gate();
        if let Err(error) = self.rate_holds.set(&hold) {
            tracing::warn!("recording the rate hold of {session_id} failed: {error}");
            return;
        }
        self.state().rate_holds.insert(session_id.to_owned(), hold);
        drop(_gate);
        self.rate_hold_wake.notify_one();
    }
}
