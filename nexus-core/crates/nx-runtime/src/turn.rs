//! Turn cancellation and lifecycle operations.

use nx_types::CoreError;

use crate::Runtime;

impl Runtime {
    /// Cancel a running turn and wait until its owner has completed durable cleanup.
    ///
    /// The turn task owns its bookkeeping; callers only request cancellation and wait for its done signal.
    pub async fn interrupt(&self, session_id: &str) -> Result<bool, CoreError> {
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
