# Runtime approvals and questions API

These signatures expose permission decisions, pending approvals and user questions to the server and agent loop. Approval and
question waiters are registered while holding the in-memory state lock, but that lock is always released before awaiting a
reply. Replying or cancelling removes the waiter before completing its oneshot.

```rust
impl Runtime {
    pub fn permission_verdict(
        &self,
        session: &nx_types::Session,
        tool: &str,
        args: &serde_json::Value,
    ) -> Option<nx_types::permissions::Verdict>;

    pub async fn approve(
        &self,
        session_id: &str,
        call: &nx_types::ToolCall,
        args: &serde_json::Value,
    ) -> Result<bool, nx_types::ToolError>;

    pub fn pending_approvals(&self, session_id: &str) -> Vec<serde_json::Value>;
    pub fn session_grants(&self, session_id: &str) -> Vec<String>;
    pub fn clear_grants(&self, session_id: &str);
    pub fn reply(
        &self,
        session_id: &str,
        approval_id: &str,
        allow: bool,
        scope: &str,
        note: &str,
    ) -> Result<(), nx_types::CoreError>;

    pub async fn ask_user(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        questions: &serde_json::Value,
    ) -> Result<String, nx_types::ToolError>;
    pub fn pending_questions(&self, session_id: Option<&str>) -> Vec<serde_json::Value>;
    pub fn reply_question(
        &self,
        session_id: &str,
        question_id: &str,
        answers: &serde_json::Value,
        via: Option<&str>,
        heard: Option<&str>,
    ) -> Result<(), nx_types::CoreError>;
}
```
