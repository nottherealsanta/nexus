//! What the runtime needs from modules that are built on top of it (`nx-manager`, `nx-services`). The binary
//! implements this; a section that needs another method adds it here.

use async_trait::async_trait;

#[async_trait]
pub trait Service: Send + Sync {
    fn start(&self);
    async fn stop(&self);
}

#[async_trait]
pub trait Services: Send + Sync {
    /// Autoarchive, attention, automations and scheduled sends.
    fn start(&self);
    async fn stop(&self);
    /// The Manager stops first, before any turn is interrupted.
    async fn shutdown_manager(&self);
    /// `manager.session_json`.
    fn manager_session_json(&self, session: &nx_types::Session) -> Result<serde_json::Value, nx_types::CoreError>;
    /// `manager.session_jsons`: many Manager session summaries with batched lookups.
    fn manager_session_jsons(
        &self,
        sessions: &[nx_types::Session],
    ) -> Result<Vec<serde_json::Value>, nx_types::CoreError> {
        sessions.iter().map(|session| self.manager_session_json(session)).collect()
    }
    /// `manager.build_agent`: the frozen snapshot's provider, prompt and tools, the episode's messages and
    /// `max_steps 10` as an [`nx_types::AgentSpec`]. `None` when no Manager is wired.
    fn manager_agent(&self, _session: &nx_types::Session) -> Result<Option<nx_types::AgentSpec>, nx_types::CoreError> {
        Ok(None)
    }
    /// A channel chat's frozen snapshot tools and prompt (`kind == "chat"`).
    fn channel_agent(&self, _session: &nx_types::Session) -> Result<Option<nx_types::AgentSpec>, nx_types::CoreError> {
        Ok(None)
    }
    /// `automations.session_tag`.
    fn automation_tag(&self, session_id: &str) -> Result<Option<serde_json::Value>, nx_types::CoreError>;
    /// `attention.peek`.
    fn attention_peek(&self, session_id: &str) -> Option<serde_json::Value>;
    /// `attention.held`: root sessions with an unseen result.
    fn attention_held(&self) -> std::collections::HashSet<String>;
    /// `attention.finished`: root sessions whose result is finished and unseen. `None` when attention has not
    /// loaded, never "nothing unread".
    fn attention_finished(&self) -> Option<Vec<String>> {
        None
    }
    /// `attention.load`: rebuild derived attention from the durable rows at startup.
    fn attention_load(&self) -> Result<(), nx_types::CoreError> {
        Ok(())
    }
    /// `attention.seen`: the user has seen this root's results.
    fn attention_seen(&self, _root_id: &str) {}
    /// `automations.run_failed`: a turn of this session failed.
    fn run_failed(&self, _session_id: &str, _error: &serde_json::Value) {}
    /// `manager.after_turn`: a turn of this session completed.
    fn after_turn(&self, _session_id: &str) {}
    /// The turn of this session ended (completed, failed or interrupted) and no turn of it is running.
    fn turn_settled(&self, _session_id: &str) {}
    /// The provider plan usage snapshot, refreshed once when its `fetched` is older than `max_age` seconds.
    /// `None` when no usage cache is wired; the rate hold then falls back to its own backoff.
    async fn usage_snapshot(&self, _max_age: f64) -> Option<serde_json::Value> {
        None
    }
    /// Wait until the Manager's speech pump has handled the events published so far: its `manager.state`,
    /// `manager.speech` and `manager.preview` keep their place around a `message.added`.
    async fn manager_catch_up(&self) {}
    /// `automations.validate`: why a definition cannot work.
    fn validate_automation(
        &self,
        scope: &str,
        name: &serde_json::Value,
        content: &serde_json::Value,
        project_id: Option<&str>,
    ) -> Result<(), String>;
    /// Start one General agent routine run session (`kind: manager`, `launched_by: automation`).
    async fn create_general_run_session(
        &self,
        _request: nx_types::RoutineRunRequest,
    ) -> Result<nx_types::Session, nx_types::CoreError> {
        Err(nx_types::CoreError::Internal("General agent routine runs are not available".into()))
    }
    /// The General agent's memory as a `<manager_memory>` block, or empty.
    fn general_agent_memory(&self, _agent_id: &str) -> Result<String, nx_types::CoreError> {
        Ok(String::new())
    }
    /// `tell_user` in a General agent routine run.
    async fn routine_tell(&self, _session_id: &str, _args: &serde_json::Value) -> Result<String, nx_types::ToolError> {
        Err(nx_types::ToolError::new("tell_user is only for a General agent routine run"))
    }
    /// `nothing_to_tell` in a General agent routine run.
    fn routine_nothing(&self, _session_id: &str) -> Result<String, nx_types::ToolError> {
        Err(nx_types::ToolError::new("nothing_to_tell is only for a General agent routine run"))
    }
    /// The ticket whose current session is this one: `{id, title}`.
    fn ticket_for_session(&self, _session_id: &str) -> Option<serde_json::Value> {
        None
    }
    /// Facts for the forgotten-update notice of a ticket session:
    /// `{id, status, needs_you, updated}`, or `None` when there is no ticket.
    fn ticket_notice(&self, _session_id: &str) -> Option<serde_json::Value> {
        None
    }
    /// Run the `ticket` tool for one session.
    async fn ticket_tool(
        &self,
        _session: &nx_types::Session,
        _args: &serde_json::Value,
    ) -> Result<String, nx_types::ToolError> {
        Err(nx_types::ToolError::new("tickets are not available"))
    }
    /// A handoff moved from one session to another: move the ticket link and log Handed off.
    fn ticket_handoff(&self, _old_session_id: &str, _new_session_id: &str) -> Result<(), nx_types::CoreError> {
        Ok(())
    }
    /// These sessions were archived: log Session archived on tickets they currently own.
    fn ticket_archived(&self, _session_ids: &[String]) -> Result<(), nx_types::CoreError> {
        Ok(())
    }
    /// Keep the ticket's worktree and branch in step with its current session's directory.
    fn ticket_directory(
        &self,
        _session_id: &str,
        _worktree: Option<&str>,
        _branch: Option<&str>,
    ) -> Result<(), nx_types::CoreError> {
        Ok(())
    }
}
