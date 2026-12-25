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

impl Runtime {
    /// Resolve a session's parent from the store. Parent links are authoritative even if callers
    /// retain a stale Session value while a tree is being archived or updated.
    pub fn parent_of(&self, session_id: &str) -> Result<Option<String>, CoreError> {
        let id = session_id.to_owned();
        let session = self.store.peek(|db| db.session(&id))?;
        Ok(session.and_then(|session| session.parent_id))
    }

    /// Whether `session_id` is `root_id` or one of its descendants.
    pub fn in_tree(&self, session_id: Option<&str>, root_id: &str) -> Result<bool, CoreError> {
        let mut current = session_id.map(str::to_owned);
        while let Some(id) = current {
            if id == root_id {
                return Ok(true);
            }
            current = self.parent_of(&id)?;
        }
        Ok(false)
    }

    /// A session's public JSON representation. The row supplies identity and lifecycle fields;
    /// ephemeral activity is deliberately not copied into the frozen starting snapshot.
    pub fn session_json(&self, session: &Session, batch: Option<&Value>) -> Value {
        let mut value = serde_json::json!({
            "id": session.id,
            "project_id": session.project_id,
            "directory": session.directory,
            "title": session.title,
            "model": session.model,
            "permission": session.permission,
            "effort": session.effort,
            "agent": session.agent,
            "parent_id": session.parent_id,
            "parent_call_id": session.parent_call_id,
            "launched_by": session.launched_by,
            "disabled_tools": session.disabled(),
            "archived": session.archived != 0,
            "revision": session.revision,
            "continued_from": session.continued_from,
            "kind": session.kind,
            "topic": session.topic,
            "topic_seq": session.topic_seq,
            "fork": session.fork_info(),
            "report_to": session.report_to,
            "report_pending": session.report_pending != 0,
            "carried_to": session.carried_to,
            "resume_marker": session.resume_marker,
            "created": session.created,
            "updated": session.updated,
            "last_user_message_at": session.last_user_message_at,
            "run_started_at": session.run_started_at,
        });
        if let Some(batch) = batch {
            if let (Some(target), Some(source)) = (value.as_object_mut(), batch.as_object()) {
                for (key, item) in source {
                    target.insert(key.clone(), item.clone());
                }
            }
        }
        value
    }

    /// Return the complete session tree rooted at the oldest ancestor.
    pub fn tree(&self, session_id: &str) -> Result<Value, CoreError> {
        fn node(runtime: &Runtime, session: &Session) -> Result<Value, CoreError> {
            let id = session.id.clone();
            let children = runtime.store.peek(|db| db.children(&id))?;
            let mut value = runtime.session_json(session, None);
            let mut nested = Vec::with_capacity(children.len());
            for child in &children {
                nested.push(node(runtime, child)?);
            }
            if let Some(object) = value.as_object_mut() {
                object.insert("children".into(), Value::Array(nested));
            }
            Ok(value)
        }
        let mut root = self.session(session_id)?;
        while let Some(parent_id) = root.parent_id.clone() {
            root = self.session(&parent_id)?;
        }
        node(self, &root)
    }
}
