//! Turn cancellation and lifecycle operations.

use nx_types::CoreResult;

use crate::Runtime;

impl Runtime {
    /// Cancel a running turn and wait until its owner has completed durable cleanup.
    ///
    /// The turn task owns its bookkeeping; callers only request cancellation and wait for its done signal.
    pub async fn interrupt(&self, session_id: &str, _reason: &str) -> CoreResult<bool> {
        let Some(turn) = self.state().turns.get(session_id).cloned() else {
            return Ok(false);
        };
        let mut done = turn.done;
        turn.cancel.cancel();
        while !*done.borrow() {
            if done.changed().await.is_err() {
                break;
            }
        }
        Ok(true)
    }
}

/// Removes the active-turn entry and wakes interrupt waiters on every task exit, including panic.
struct TurnTaskGuard {
    runtime: std::sync::Arc<Runtime>,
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
    /// Start a turn body after its durable turn row has been committed by the caller.
    ///
    /// The future owns all event bookkeeping. Cancellation drops it, while this guard always clears
    /// in-memory state and signals interrupt waiters, including if unwinding follows a panic.
    pub fn spawn_turn<F, Fut>(
        self: &std::sync::Arc<Self>,
        session_id: String,
        run: F,
    ) -> tokio::task::JoinHandle<CoreResult<()>>
    where
        F: FnOnce(std::sync::Arc<Self>, tokio_util::sync::CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = CoreResult<()>> + Send + 'static,
    {
        let cancel = tokio_util::sync::CancellationToken::new();
        let (done, done_rx) = tokio::sync::watch::channel(false);
        self.state().turns.insert(session_id.clone(), crate::TurnHandle {
            cancel: cancel.clone(),
            done: done_rx,
        });
        let runtime = self.clone();
        let run_cancel = cancel.clone();
        tokio::spawn(async move {
            let _guard = TurnTaskGuard { runtime: runtime.clone(), session_id, done };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Ok(()),
                result = run(runtime, run_cancel) => result,
            }
        })
    }
}
