//! The lifetime of turn tasks. What a turn does (`_begin_turn`, `_run`, `handle`) is not ported.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{Runtime, TurnHandle};

/// Removes the active-turn entry and wakes waiters on every task exit, including panic.
struct TurnTaskGuard {
    runtime: Arc<Runtime>,
    session_id: String,
    done: tokio::sync::watch::Sender<bool>,
}

impl Drop for TurnTaskGuard {
    fn drop(&mut self) {
        self.runtime.state().turns.remove(&self.session_id);
        self.done.send_replace(true);
    }
}

impl Runtime {
    /// Start a turn body after the caller has committed its durable turn row. `false` if the session
    /// already runs a turn (nothing is started).
    ///
    /// The task always runs to its end: cancelling only sets the token, which the body hands to the
    /// provider stream and the tools, so its bookkeeping cannot be interrupted however often it is asked.
    pub fn spawn_turn<F, Fut>(self: &Arc<Self>, session_id: &str, run: F) -> bool
    where
        F: FnOnce(Arc<Self>, CancellationToken) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let (done, done_rx) = tokio::sync::watch::channel(false);
        match self.state().turns.entry(session_id.to_owned()) {
            std::collections::hash_map::Entry::Occupied(_) => return false,
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(TurnHandle { cancel: cancel.clone(), done: done_rx });
            }
        }
        let guard = TurnTaskGuard { runtime: self.clone(), session_id: session_id.to_owned(), done };
        let body = run(self.clone(), cancel);
        tokio::spawn(async move {
            let _guard = guard;
            body.await;
        });
        true
    }

    /// Cancel a running turn and wait until its task has ended; `false` if none runs. This is only the
    /// task part of `interrupt`: approvals, questions and descendants are not ported.
    pub(crate) async fn stop_turn(&self, session_id: &str) -> bool {
        let Some(turn) = self.state().turns.get(session_id).cloned() else {
            return false;
        };
        let mut done = turn.done;
        turn.cancel.cancel();
        // An error means the sender is gone, which only happens once the task has ended.
        let _ = done.wait_for(|done| *done).await;
        true
    }
}
