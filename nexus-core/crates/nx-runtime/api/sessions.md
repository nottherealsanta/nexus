# Runtime session API shared between sections

These methods are the runtime contract for sections that assemble turns, child sessions and public session JSON. They
are intentionally synchronous/read-only unless noted; callers must not hold `state` across store I/O or awaits.

```rust
impl Runtime {
    /// Load one persisted session; maps a missing row to `CoreError::NotFound`.
    pub fn session(&self, session_id: &str) -> Result<nx_types::Session, nx_types::CoreError>;

    /// Serialize a session with its stored per-session status and optional batched context.
    pub fn session_json(
        &self,
        session: &nx_types::Session,
        batch: Option<&serde_json::Value>,
    ) -> serde_json::Value;

    /// Resolve a model reference to provider/model metadata used by requests and snapshots.
    pub async fn resolve_model(
        &self,
        reference: &str,
    ) -> Result<nx_llm::ResolvedModel, nx_types::CoreError>;

    /// Build or load the frozen prompt/tool/child-catalog snapshot for a session.
    pub async fn snapshot_for(
        &self,
        session: &nx_types::Session,
    ) -> Result<serde_json::Value, nx_types::CoreError>;

    /// Build the session's tool registry from its frozen snapshot and current execution services.
    pub async fn tool_registry(
        &self,
        session: &nx_types::Session,
    ) -> Result<Vec<nx_tools::Tool>, nx_types::CoreError>;
}
```

A session's frozen tool definitions and system prompt are not regenerated during normal progress. Explicit model, effort,
agent or tool-switch changes may affect subsequent provider calls only as specified by the Python runtime.
