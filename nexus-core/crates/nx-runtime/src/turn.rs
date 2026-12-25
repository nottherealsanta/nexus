//! runtime.py 5630-6377: turn execution, failure, interrupt.

use nx_types::CoreResult;

use crate::Runtime;

impl Runtime {
    /// Cancel the session's turn and wait until its bookkeeping has finished.
    pub async fn interrupt(&self, session_id: &str, _reason: &str) -> CoreResult<bool> {
        let Some(turn) = self.state().turns.get(session_id).cloned() else {
            return Ok(false);
        };
        turn.cancel.cancel();
        let mut done = turn.done;
        // An error means the task is gone, which is also finished.
        let _ = done.wait_for(|done| *done).await;
        Ok(true)
    }
}
