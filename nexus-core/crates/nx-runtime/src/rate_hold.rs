//! Provider rate-limit holds: a root session whose turn failed with HTTP 429 keeps its sub agents' finished
//! reports and resumes once when the limit resets.

use std::sync::PoisonError;
use std::time::Duration;

use nx_store::rate_holds::{Claim, Hold, RateHolds, Report};
use nx_types::{CoreResult, EventSink, Message, Publish, Role, Session, StoredMessage};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::Runtime;
use crate::turn::text_part;

pub(crate) const NOTICE: &str = "[Nexus notice: rate limit] The provider limit that stopped the last turn should \
                                      be over. Continue the task; reports that arrived meanwhile are above.";

const REASON: &str = "rate_limit";
const TWELVE_HOURS: f64 = 12.0 * 3600.0;
const ONE_DAY: f64 = 24.0 * 3600.0;
/// Retry pause after a failed hold release or resume turn; never spins on a busy or full database.
const RETRY_PAUSE: f64 = 30.0;
/// The timer sleeps in chunks so computer sleep cannot push a due resume hours late.
const CHECK_INTERVAL: f64 = 60.0;
/// Bound on the usage snapshot refresh that can refine a provisional due time.
const USAGE_REFRESH_BOUND: f64 = 10.0;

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
    /// Whether this session is being handed over to a continuation now.
    pub fn handing_off(&self, session_id: &str) -> bool {
        self.state().handoffs.contains(session_id)
    }

    pub fn is_rate_held(&self, session_id: &str) -> bool {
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

    /// The latest reset of a used-up window for the failing provider and account, from the usage snapshot.
    async fn usage_reset(&self, model: &str) -> Option<f64> {
        let (provider, base) = match nx_llm::hub::split_ref(model) {
            Ok((provider, _)) => {
                let base = nx_llm::accounts::base_of(&provider).unwrap_or_else(|_| provider.clone());
                (provider, base)
            }
            Err(_) => {
                let provider = model.split_once('/').map_or(model, |(provider, _)| provider).to_owned();
                (provider.clone(), provider)
            }
        };
        let services = self.services()?.clone();
        let snapshot = services.usage_snapshot(300.0).await?;
        let rows = snapshot["providers"].as_array()?;
        let row = rows
            .iter()
            .find(|row| row["id"].as_str() == Some(provider.as_str()))
            .or_else(|| rows.iter().find(|row| row["base"].as_str() == Some(base.as_str())))?;
        let mut latest: Option<f64> = None;
        for window in row["windows"].as_array()? {
            if window["used_percent"].as_f64().is_some_and(|used| used >= 99.0)
                && let Some(reset) = window["resets_at"].as_f64()
            {
                latest = Some(latest.map_or(reset, |current| current.max(reset)));
            }
        }
        latest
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
        let cap = |due: f64| {
            if due > now + TWELVE_HOURS || now - created > ONE_DAY { None } else { Some(due) }
        };
        let decided = retry_after.filter(|wait| *wait >= retry_after_min());
        let provisional = match decided {
            Some(wait) => now + wait + grace(),
            None => now + unknown_delay(attempts),
        };
        let hold = Hold {
            session_id: session_id.to_owned(),
            due: cap(provisional),
            reason: REASON.to_owned(),
            model: model.clone(),
            attempts,
            created,
        };
        {
            let _gate = self.rate_hold_gate();
            if self.has_turn(session_id) {
                return;
            }
            if let Err(error) = self.rate_holds.set(&hold) {
                tracing::warn!("recording the rate hold of {session_id} failed: {error}");
                return;
            }
            let mut state = self.state();
            state.rate_holds.insert(session_id.to_owned(), hold.clone());
            state.rate_hold_retry_at.remove(session_id);
        }
        self.publish_rate_hold(session_id, true, Some(&hold));
        self.rate_hold_wake.notify_one();
        if decided.is_some() {
            return;
        }
        let Ok(Some(reset)) =
            tokio::time::timeout(Duration::from_secs_f64(USAGE_REFRESH_BOUND), self.usage_reset(&model)).await
        else {
            return;
        };
        let updated = Hold { due: cap(reset + grace()), ..hold.clone() };
        if updated.due == hold.due {
            return;
        }
        {
            let _gate = self.rate_hold_gate();
            let same = self
                .state()
                .rate_holds
                .get(session_id)
                .is_some_and(|current| current.created == hold.created && current.attempts == hold.attempts);
            if !same {
                return;
            }
            if let Err(error) = self.rate_holds.set(&updated) {
                tracing::warn!("updating the rate hold of {session_id} failed: {error}");
                return;
            }
            self.state().rate_holds.insert(session_id.to_owned(), updated.clone());
        }
        self.publish_rate_hold(session_id, true, Some(&updated));
        self.rate_hold_wake.notify_one();
    }

    fn publish_rate_hold(&self, session_id: &str, held: bool, hold: Option<&Hold>) {
        let data = json!({
            "held": held,
            "until": if held { hold.and_then(|hold| hold.due) } else { None },
            "model": hold.map(|hold| hold.model.as_str()).unwrap_or_default(),
            "reason": hold.map(|hold| hold.reason.as_str()).unwrap_or_default(),
        });
        self.publish_session(session_id, "session.rate_hold", data);
    }

    /// Children whose finished reports wait on this session, in arrival order.
    fn held_report_children(&self, session_id: &str) -> Vec<String> {
        let mut children = self.state().deferred_reports.get(session_id).cloned().unwrap_or_default();
        let pending = self.read_db(|db| db.pending_reports()).unwrap_or_default();
        for (child, parent) in pending {
            if parent == session_id
                && !children.contains(&child)
                && self.read_db(|db| db.session(&child)).ok().flatten().is_some()
                && !self.has_turn(&child)
            {
                children.push(child);
            }
        }
        children.retain(|child| self.read_db(|db| db.session(child)).ok().flatten().is_some());
        children
    }

    /// Claim and clear a hold, appending its held reports atomically. `due_by` limits a timer release; `carry`
    /// keeps attempts and first-failure time for a resume turn that may fail on 429 again.
    pub(crate) fn release_rate_hold(
        &self,
        session_id: &str,
        due_by: Option<f64>,
        carry: bool,
    ) -> CoreResult<Option<Released>> {
        let _gate = self.rate_hold_gate();
        self.release_rate_hold_locked(session_id, due_by, carry)
    }

    /// `release_rate_hold` with the rate-hold gate already held.
    pub(crate) fn release_rate_hold_locked(
        &self,
        session_id: &str,
        due_by: Option<f64>,
        carry: bool,
    ) -> CoreResult<Option<Released>> {
        if !self.state().rate_holds.contains_key(session_id) {
            return Ok(None);
        }
        let children = self.held_report_children(session_id);
        let mut reports = Vec::new();
        let mut notifications = Vec::new();
        for child_id in children {
            let Ok(report) = self.child_report(&child_id) else { continue };
            let text = Runtime::notice_text(&report);
            let meta = self.child_notice(&child_id).ok();
            let notices: Vec<Value> = meta.iter().filter(|meta| meta.is_object()).cloned().collect();
            notifications.push(Notification { child_id: child_id.clone(), text: text.clone(), meta });
            reports.push(Report {
                child_id,
                message: Message { role: Role::User, parts: vec![text_part(text)] },
                notices,
            });
        }
        let at = self.rate_hold_now();
        let claimed = self.rate_holds.claim(session_id, &reports, at, due_by)?;
        match claimed {
            Claim::Missing => {
                let mut state = self.state();
                state.rate_holds.remove(session_id);
                state.rate_hold_retry_at.remove(session_id);
                Ok(None)
            }
            Claim::NotDue => Ok(None),
            Claim::Done(done) => {
                {
                    let mut state = self.state();
                    state.rate_holds.remove(session_id);
                    state.rate_hold_retry_at.remove(session_id);
                    state.deferred_reports.remove(session_id);
                    for report in &reports {
                        state.notify.shift_remove(&report.child_id);
                    }
                    if carry {
                        state.rate_hold_carry.insert(session_id.to_owned(), (done.hold.attempts, done.hold.created));
                    } else {
                        state.rate_hold_carry.remove(session_id);
                    }
                }
                Ok(Some(Released { hold: done.hold, stored: done.stored, notifications }))
            }
        }
    }

    /// Announce appended held reports and their finished-child notices.
    fn publish_released(&self, session_id: &str, released: &Released) {
        self.publish_rate_hold(session_id, false, Some(&released.hold));
        for (notification, stored) in released.notifications.iter().zip(&released.stored) {
            let mut data = json!({"from": notification.child_id, "text": notification.text});
            if let Some(meta) = &notification.meta {
                data["notice"] = meta.clone();
            }
            if let Err(error) = self.bus.publish("session.notified", data, Publish::session(session_id)) {
                tracing::warn!("publishing a held report notice for {session_id} failed: {error}");
            }
            if let Err(error) = self.publish_message(session_id, stored) {
                tracing::warn!("publishing a held report message for {session_id} failed: {error}");
            }
        }
    }

    /// End a hold because of an explicit user action (message, Stop, archive, delete, compact): append its held
    /// reports without waking and start nothing. Returns whether a hold was cleared.
    pub(crate) fn end_rate_hold(&self, session_id: &str) -> CoreResult<bool> {
        let _gate = self.rate_hold_gate();
        self.end_rate_hold_locked(session_id)
    }

    /// `end_rate_hold` with the rate-hold gate already held.
    pub(crate) fn end_rate_hold_locked(&self, session_id: &str) -> CoreResult<bool> {
        let Some(released) = self.release_rate_hold_locked(session_id, None, false)? else { return Ok(false) };
        self.publish_released(session_id, &released);
        self.rate_hold_wake.notify_one();
        Ok(true)
    }

    /// Start the one timer task that resumes holds; called with `start_maintenance`, never in recovery.
    pub(crate) fn start_rate_hold_timer(&self) {
        if self.state().rate_hold_timer.as_ref().is_some_and(|(_, task)| !task.is_finished()) {
            return;
        }
        let cancel = CancellationToken::new();
        let runtime = self.shared();
        let token = cancel.clone();
        let task = tokio::spawn(async move { runtime.run_rate_hold_timer(token).await });
        self.state().rate_hold_timer = Some((cancel, task));
    }

    async fn run_rate_hold_timer(self: std::sync::Arc<Self>, cancel: CancellationToken) {
        loop {
            let now = self.rate_hold_now();
            let next = {
                let state = self.state();
                state
                    .rate_holds
                    .values()
                    .filter_map(|hold| {
                        hold.due.map(|due| {
                            let retry = state.rate_hold_retry_at.get(&hold.session_id).copied().unwrap_or(0.0);
                            due.max(retry)
                        })
                    })
                    .fold(None, |current: Option<f64>, due| Some(current.map_or(due, |current| current.min(due))))
            };
            let Some(due) = next else {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = self.rate_hold_wake.notified() => {}
                }
                continue;
            };
            let wait = (due - now).max(0.0);
            if wait <= 0.0 {
                self.resume_due_rate_holds(now).await;
                continue;
            }
            let sleep_for = wait.min(CHECK_INTERVAL);
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs_f64(sleep_for)) => {
                    let now = self.rate_hold_now();
                    self.resume_due_rate_holds(now).await;
                }
                () = self.rate_hold_wake.notified() => {}
            }
        }
    }

    /// Put a hold back when its resume turn could not start; same first failure time and attempts.
    fn restore_rate_hold(&self, hold: &Hold, now: f64) {
        if let Err(error) = self.rate_holds.set(hold) {
            tracing::warn!("restoring the rate hold of {} failed: {error}", hold.session_id);
            return;
        }
        {
            let mut state = self.state();
            state.rate_holds.insert(hold.session_id.clone(), hold.clone());
            state.rate_hold_carry.remove(&hold.session_id);
        }
        self.publish_rate_hold(&hold.session_id, true, Some(hold));
        self.state().rate_hold_retry_at.insert(hold.session_id.clone(), now + RETRY_PAUSE);
    }

    async fn resume_due_rate_holds(&self, now: f64) {
        let due: Vec<String> = {
            let state = self.state();
            state
                .rate_holds
                .values()
                .filter(|hold| {
                    hold.due.is_some_and(|due| due <= now)
                        && state.rate_hold_retry_at.get(&hold.session_id).is_none_or(|retry| *retry <= now)
                })
                .map(|hold| hold.session_id.clone())
                .collect()
        };
        for session_id in due {
            #[cfg(test)]
            {
                *self.state().rate_hold_attempts.entry(session_id.clone()).or_default() += 1;
            }
            let _lock = self.report_lock.lock().await;
            let released = match self.release_rate_hold(&session_id, Some(now), true) {
                Ok(Some(released)) => released,
                Ok(None) => {
                    let still_due = self
                        .state()
                        .rate_holds
                        .get(&session_id)
                        .is_some_and(|hold| hold.due.is_some_and(|due| due <= now));
                    if still_due {
                        self.state().rate_hold_retry_at.insert(session_id.clone(), now + RETRY_PAUSE);
                    }
                    continue;
                }
                Err(error) => {
                    tracing::warn!("releasing the rate hold of {session_id} failed: {error}");
                    self.state().rate_hold_retry_at.insert(session_id.clone(), now + RETRY_PAUSE);
                    continue;
                }
            };
            self.publish_released(&session_id, &released);
            match self.prompt_notice(&session_id, NOTICE, Vec::new()) {
                Ok(_) => {
                    self.state().rate_hold_retry_at.remove(&session_id);
                }
                Err(error) => {
                    tracing::warn!("resuming rate-held session {session_id} failed: {error}");
                    if self
                        .read_db(|db| db.session(&session_id))
                        .ok()
                        .flatten()
                        .is_some_and(|session| session.archived == 0)
                    {
                        self.restore_rate_hold(&released.hold, now);
                    }
                }
            }
        }
    }
}

pub(crate) struct Released {
    pub hold: Hold,
    pub stored: Vec<StoredMessage>,
    notifications: Vec<Notification>,
}

struct Notification {
    child_id: String,
    text: String,
    meta: Option<Value>,
}
