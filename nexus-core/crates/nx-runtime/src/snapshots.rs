//! Stored per-session starting snapshots, ported from `runtime.py`.
//!
//! The snapshot is canonical session state: turns must reuse its system prompt and tool
//! definitions rather than rebuilding them from the current agent or tool catalog.

use serde_json::Value;

use nx_types::{CoreError, Session};

use crate::Runtime;

impl Runtime {
    /// Load a session's frozen starting context. A missing snapshot identifies an old
    /// session whose agent/tool catalog must be reconstructed before it can start a turn.
    ///
    /// The store read runs on its reader threads; it must not block an async runtime worker.
    pub async fn snapshot_for(&self, session: &Session) -> Result<Value, CoreError> {
        let session_id = session.id.clone();
        let stored = self
            .store
            .r(move |db| db.snapshot(&session_id))
            .await?;
        match stored {
            Some(snapshot) => Ok(snapshot),
            None => Err(CoreError::Internal(format!(
                "session {} has no stored snapshot; rebuilding old-session snapshots requires the agent/tool catalog",
                session.id
            ))),
        }
    }

    /// Return the stored starting context as visible to a client.
    pub async fn snapshot_json(&self, session_id: &str) -> Result<Value, CoreError> {
        let session = self.session(session_id)?;
        self.snapshot_for(&session).await
    }
}
