//! runtime.py 3320-3842: one-shot requests, titles, /btw, handoff.
//!
//! The handoff controller is separated from provider/session work so a stop can be
//! observed at the summary-to-session commit boundary without holding a lock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// The in-memory state for one running handoff attempt.
///
/// Durable state remains in `nx_store`; this object coordinates the live request
/// and lets stop callers await the attempt's final result.
pub(crate) struct HandoffRun {
    pub(crate) id: String,
    pub(crate) session_id: String,
    pub(crate) reason: String,
    pub(crate) started_at: f64,
    pub(crate) stop_requested: AtomicBool,
    state: Mutex<HandoffRunState>,
    done: tokio::sync::Notify,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandoffRunState {
    Running,
    Stopping,
    Committing,
    Completed,
    Stopped,
    Failed,
}

impl HandoffRun {
    pub(crate) fn new(id: String, session_id: String, reason: String, started_at: f64) -> Self {
        Self {
            id,
            session_id,
            reason,
            started_at,
            stop_requested: AtomicBool::new(false),
            state: Mutex::new(HandoffRunState::Running),
            done: tokio::sync::Notify::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, HandoffRunState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn status(&self) -> HandoffRunState {
        self.state().clone()
    }

    pub(crate) fn request_stop(&self) -> bool {
        let mut state = self.state();
        match *state {
            HandoffRunState::Running => {
                self.stop_requested.store(true, Ordering::Release);
                *state = HandoffRunState::Stopping;
                true
            }
            HandoffRunState::Stopping => {
                self.stop_requested.store(true, Ordering::Release);
                true
            }
            HandoffRunState::Committing | HandoffRunState::Completed | HandoffRunState::Stopped
            | HandoffRunState::Failed => false,
        }
    }

    /// Atomically move to the commit phase unless a stop already won the race.
    pub(crate) fn begin_commit(&self) -> Result<(), HandoffStop> {
        let mut state = self.state();
        if self.stop_requested.load(Ordering::Acquire) || *state == HandoffRunState::Stopping {
            return Err(HandoffStop);
        }
        if *state != HandoffRunState::Running {
            return Err(HandoffStop);
        }
        *state = HandoffRunState::Committing;
        Ok(())
    }

    pub(crate) fn finish(&self, state: HandoffRunState) {
        debug_assert!(matches!(state, HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed));
        *self.state() = state;
        self.done.notify_waiters();
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.done.notified();
            if matches!(self.status(), HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed) {
                return;
            }
            notified.await;
        }
    }
}

/// Internal control-flow signal: a stop arrived before the new session committed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HandoffStop;

impl std::fmt::Display for HandoffStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("handoff was stopped")
    }
}

impl std::error::Error for HandoffStop {}
