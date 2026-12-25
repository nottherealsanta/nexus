//! Session lifecycle and tree operations, ported from `runtime.py`.
//!
//! Session snapshots are frozen at creation: updates to the current agent or tool catalog must
//! not silently rewrite the context a session began with.

use serde_json::Value;

use nx_types::{CoreError, Message, Project, Session};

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
        if let Some(parent) = self.state().parents.get(session_id) {
            return Ok(parent.clone());
        }
        let id = session_id.to_owned();
        let session = self.store.peek(|db| db.session(&id))?;
        let parent = session.and_then(|session| session.parent_id);
        self.state().parents.insert(session_id.to_owned(), parent.clone());
        Ok(parent)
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

    /// Serialize a session using the wire-compatible base shape and optional pre-batched context.
    pub fn session_json(&self, session: &Session, batch: Option<&Value>) -> Value {
        let (model, model_source) = crate::models::resolve_model(&session.model, "", None);
        let (effort, effort_source) =
            crate::models::resolve_effort(session.effort.as_deref(), None, None);
        let busy = self.state().turns.contains_key(&session.id);
        let mut value = crate::models::session_json_fields(
            session,
            &model,
            &model_source,
            effort.as_deref(),
            &effort_source,
            busy,
        );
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
            let children = runtime.store.peek(|db| db.children(&id, "include"))?;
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

impl Runtime {
    /// Session creation and mutation porting entry point. The creation pipeline is not yet
    /// available in Rust; fail explicitly rather than creating a session without its snapshot.
    pub fn create_session(&self, _project: &Project, _arguments: &Value) -> Result<Session, CoreError> {
        Err(CoreError::Internal(
            "session creation is not yet ported: snapshot planning and insertion are required".into(),
        ))
    }

    /// Create a branch ending immediately before a user message.
    pub fn fork_message(&self, _session_id: &str, _message_id: &str) -> Result<Value, CoreError> {
        Err(CoreError::Internal(
            "fork_message is not yet ported: settled-message validation and inherited message copying are required".into(),
        ))
    }

    /// Convert a stored message to the composer payload shape.
    pub(crate) fn draft_compose(&self, _message: &Message) -> Result<Value, CoreError> {
        Err(CoreError::Internal(
            "_draft_compose is not yet ported: artifact-backed image data URLs are required".into(),
        ))
    }

    /// Produce the immutable initial snapshot and resolved session settings.
    pub(crate) fn plan_session(&self, _project: &Project, _arguments: &Value) -> Result<Value, CoreError> {
        Err(CoreError::Internal(
            "_plan_session is not yet ported: config, agent, tool and MCP resolution are required".into(),
        ))
    }

    /// Plan all fields for a newly-created session before writing it.
    pub(crate) fn plan_new_session(&self, _project: &Project, _arguments: &Value) -> Result<(Value, Value), CoreError> {
        Err(CoreError::Internal(
            "_plan_new_session is not yet ported: model selection and worker snapshot planning are required".into(),
        ))
    }

    /// Insert a planned session and freeze its starting snapshot.
    pub(crate) fn insert_session(
        &self,
        _project: &Project,
        _fields: &Value,
        _snapshot: &Value,
        _start_in_worktree: Option<&Value>,
    ) -> Result<Session, CoreError> {
        Err(CoreError::Internal(
            "_insert_session is not yet ported: store insertion and worktree snapshot persistence are required".into(),
        ))
    }

    /// Update session settings, preserving revision and frozen-snapshot semantics.
    pub fn update_session(&self, _session_id: &str, _fields: &Value) -> Result<Session, CoreError> {
        Err(CoreError::Internal(
            "update_session is not yet ported: revision checks, snapshot updates and notices are required".into(),
        ))
    }

    /// The skills and MCP sections a derived snapshot keeps unchanged.
    pub(crate) fn extras(snapshot: &Value) -> Value {
        let skills = snapshot.get("skills").filter(|v| !v.is_null() && *v != &Value::Bool(false))
            .cloned().unwrap_or_else(|| serde_json::json!({"items": {}, "off": {}}));
        let mcp = snapshot.get("mcp").filter(|v| !v.is_null() && *v != &Value::Bool(false))
            .cloned().unwrap_or_else(|| serde_json::json!({"servers": [], "unavailable": {}, "off": [], "listing": ""}));
        serde_json::json!({"skills": skills, "mcp": mcp})
    }

    /// Build the forward-looking notice for a changed tool set.
    pub(crate) fn tool_notice(snapshot: &Value, names: &[String], before: &[String]) -> String {
        let gained: Vec<&str> = names.iter().map(String::as_str).filter(|name| !before.iter().any(|old| old == name)).collect();
        let mut lost: Vec<&str> = before.iter().map(String::as_str).filter(|name| !names.iter().any(|new| new == name)).collect();
        lost.sort_unstable();
        let mut lines = vec![
            "[Nexus notice: tool availability changed]".to_owned(),
            "This is forward guidance for subsequent calls. The session's starting system prompt is frozen and is not rewritten; where it describes tools that are now switched off, this notice is authoritative.".to_owned(),
        ];
        if !gained.is_empty() {
            lines.push("Now available:".into());
            for name in gained {
                let description = snapshot.get("tool_definitions").and_then(|v| v.get(name))
                    .and_then(|v| v.get("description")).and_then(Value::as_str).unwrap_or("");
                lines.push(if description.is_empty() { format!("- `{name}`") } else { format!("- `{name}`: {description}") });
            }
        }
        if !lost.is_empty() {
            lines.push(format!("No longer available, including inside `code`: {}.", lost.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")));
        }
        lines.push(format!("Current tools: {}.", if names.is_empty() { "none".into() } else { names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ") }));
        lines.join("\n")
    }

    /// Explain an agent change without rewriting earlier conversation history.
    pub(crate) fn agent_notice(before: &str, after: &str) -> String {
        format!(
            "[Nexus notice: agent changed]\nThe session now runs agent `{after}` instead of `{before}`. Its starting system prompt and tool definitions were replaced with the new agent's snapshot; earlier messages and the loaded instructions file remain in the conversation."
        )
    }
}

// Last Python function ported: _agent_notice. Remaining lifecycle operations fail explicitly above.
