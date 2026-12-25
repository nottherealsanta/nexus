//! Session lifecycle and tree operations, ported from `runtime.py`.
//!
//! Session snapshots are frozen at creation: updates to the current agent or tool catalog must
//! not silently rewrite the context a session began with.

use serde_json::Value;

use nx_types::{CoreError, Session};

use crate::Runtime;

impl Runtime {
    /// Load a session or preserve the Python-facing not-found error.
    pub fn session(&self, session_id: &str) -> Result<Session, CoreError> {
        let id = session_id.to_owned();
        let found = self.store.peek(|db| db.session(&id))?;
        found.ok_or_else(|| CoreError::NotFound(format!("no session {session_id}")))
    }

    /// Return the stored, immutable starting snapshot as visible to clients.
    pub async fn snapshot_json(&self, session_id: &str) -> Result<Value, CoreError> {
        let session = self.session(session_id)?;
        self.snapshot_for(&session).await
    }
}
