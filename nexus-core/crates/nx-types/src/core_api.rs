//! The `Runtime` methods other modules call. `nx-runtime` implements it; services hold an
//! `Arc<dyn CoreApi>` (a weak or late-bound handle, so the runtime can own them). Names are Python's
//! without the leading underscore. The store is not here: depend on `nx-store` and take it directly.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{CoreError, EventSink, Message, Project, RetryPolicy, Session, StoredMessage, Text, ToolCall, ToolOutput};

pub type CoreResult<T> = Result<T, CoreError>;

/// Keyword arguments of `Runtime.create_session` (and `_plan_session`).
#[derive(Clone, Debug, Default)]
pub struct NewSession {
    pub title: Option<String>,
    pub model: Option<String>,
    pub permission: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub parent: Option<Session>,
    pub parent_call_id: Option<String>,
    /// `None` is `"user"`.
    pub launched_by: Option<String>,
    pub disabled_tools: Option<Vec<String>>,
    pub directory: Option<String>,
    pub continued_from: Option<String>,
    pub worktree: bool,
}

/// Runs just before the session is written; an error aborts creation.
pub type BeforeCreate = Box<dyn FnOnce() -> CoreResult<()> + Send>;

#[derive(Clone, Debug)]
pub struct PromptOptions {
    pub images: Option<Vec<Value>>,
    pub pastes: Option<Vec<Value>>,
    pub parts: Option<Vec<Text>>,
    pub mutation: Option<Value>,
    /// `send`, `queue` or `steer`.
    pub mode: String,
    pub typed: bool,
    pub via: Option<String>,
    pub notices: Vec<Value>,
    pub notice: bool,
}

/// What Core needs to start one General agent automation run session.
#[derive(Clone, Debug, Default)]
pub struct RoutineRunRequest {
    pub agent_id: String,
    pub automation_id: String,
    pub automation_name: String,
    pub firing_id: String,
    pub title: String,
    pub limits: Value,
    pub notify: String,
}

impl Default for PromptOptions {
    fn default() -> Self {
        Self {
            images: None,
            pastes: None,
            parts: None,
            mutation: None,
            mode: "send".into(),
            typed: false,
            via: None,
            notices: Vec::new(),
            notice: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReplyOptions {
    /// `once` by default.
    pub scope: String,
    pub note: String,
    pub via: Option<String>,
    pub heard: Option<String>,
}

impl Default for ReplyOptions {
    fn default() -> Self {
        Self { scope: "once".into(), note: String::new(), via: None, heard: None }
    }
}

/// A tool approval waiting for an answer.
#[derive(Clone, Debug)]
pub struct Approval {
    pub id: String,
    pub session_id: String,
    pub request: Value,
}

/// The global MCP servers or one project's (`McpManager`, `ProjectMcp`).
#[async_trait]
pub trait McpApi: Send + Sync {
    fn names(&self, enabled_only: bool) -> Vec<String>;
    /// `{name: error or null}`.
    async fn connect_all(&self, names: Vec<String>) -> CoreResult<Value>;
    /// `connection(name)`: fails for an unknown, invalid or changed entry.
    fn check(&self, name: &str) -> CoreResult<()>;
    /// `{"state", "error"}` of a server's connection.
    fn connection_state(&self, name: &str) -> Option<Value>;
    /// The servers among `names` that are connected now, in the given order, as
    /// `{"server", "instructions", "tools": [tool, ...]}` rows; other names are left out.
    fn listing_rows(&self, names: &[String]) -> Vec<Value>;
    /// `Runtime._mcp_at_start`'s frozen listing: the fenced text for `rows`, or `""` when there are none.
    ///
    /// A session lists global and project servers together, so the caller concatenates the global
    /// manager's `listing_rows(global_up)` and then the project's `listing_rows(project_up)` and passes
    /// them all to this method of either one. `full` is `[mcp] full_definitions`; `max_listed` is
    /// `[mcp] max_listed_tools`, counted over all rows together.
    fn listing(&self, rows: &[Value], full: bool, max_listed: usize) -> String;
    /// `(approval, read_only)` for `server/tool`.
    fn approval(&self, target: &str) -> CoreResult<(String, bool)>;
    /// Call `server/tool`; the MCP `CallToolResult` as `{"is_error", "content": [...]}`.
    async fn call(&self, target: &str, args: Value) -> CoreResult<Value>;
}

#[async_trait]
pub trait CoreApi: Send + Sync {
    fn events(&self) -> Arc<dyn EventSink>;

    // Projects, agents and sessions.
    fn project(&self, project_id: &str) -> CoreResult<Project>;
    fn open_project(&self, path: &str, name: Option<&str>, restore: bool) -> CoreResult<Project>;
    fn session(&self, session_id: &str) -> CoreResult<Session>;
    fn root(&self, session: &Session) -> CoreResult<Session>;
    fn session_json(&self, session: &Session, batch: Option<&Value>) -> CoreResult<Value>;
    /// `agents(project_path).get(name, child=child)`.
    fn check_agent(&self, project_path: Option<&str>, name: &str, child: Option<bool>) -> CoreResult<()>;
    fn snapshot_for(&self, session: &Session) -> CoreResult<Value>;
    fn sync_tool_definitions(&self, snapshot: &mut Value, session: &Session) -> CoreResult<()>;
    fn plan_session(&self, project: &Project, fields: NewSession) -> CoreResult<Value>;
    /// `inline` writes on the calling task, so the caller can add the first messages before anything runs.
    async fn create_session_ready(
        &self,
        project: &Project,
        fields: NewSession,
        before_create: Option<BeforeCreate>,
        inline: bool,
    ) -> CoreResult<Session>;
    async fn delete_session(&self, session_id: &str, drop_inputs: bool) -> CoreResult<()>;
    fn archive_session(&self, session_id: &str, archived: bool, drop_inputs: bool) -> CoreResult<Session>;
    fn archive_stale_sessions(&self, older_than: f64, now: Option<f64>) -> CoreResult<Vec<String>>;
    async fn archive_stale_sessions_async(&self, older_than: f64, now: Option<f64>) -> CoreResult<Vec<String>>;

    // Turns and messages.
    fn prompt(&self, session_id: &str, text: &str, options: PromptOptions) -> CoreResult<Value>;
    /// Create the Manager-kind session of a General agent's routine run, owned by that agent but not its
    /// current conversation. `Err` when no General agents are wired.
    async fn create_general_run_session(&self, _request: RoutineRunRequest) -> CoreResult<Session> {
        Err(CoreError::Internal("General agent routine runs are not available".into()))
    }
    /// The agent's memory as a `<manager_memory>` block, or empty.
    fn general_agent_memory(&self, _agent_id: &str) -> CoreResult<String> {
        Ok(String::new())
    }
    async fn interrupt(&self, session_id: &str, reason: &str) -> CoreResult<bool>;
    /// Session ids with a turn task (`turns`).
    fn running_sessions(&self) -> Vec<String>;
    fn is_running(&self, session_id: &str) -> bool;
    /// Wait for the session's current turn task, however it ends.
    async fn wait_turn(&self, session_id: &str);
    /// Keep the body of this session's next turn from starting until the returned value is dropped. Python's
    /// turn task cannot run before its caller yields; here the caller says what it publishes first.
    fn hold_turn(&self, _session_id: &str) -> Box<dyn Send> {
        Box::new(())
    }
    fn publish_message(&self, session_id: &str, stored: &StoredMessage) -> CoreResult<()>;
    fn publish_turn_summary_sync(&self, session_id: &str, turn_id: &str, recovery: Option<&str>) -> CoreResult<()>;
    fn render_media(&self, message: Message, model: &str) -> CoreResult<Message>;
    async fn stop_cache_warmer(&self, session_id: &str);
    fn spent_tokens(&self, session_id: &str) -> CoreResult<i64>;
    fn retry_policy(&self) -> RetryPolicy;
    fn mutation_lifetime(&self) -> f64;

    // Approvals, questions and notifications.
    /// Whether a call would need an approval prompt, without publishing one or waiting: `None` is allowed,
    /// `Some(reason)` would ask, and an error is a denial or refusal.
    async fn approval_reason(
        &self,
        _session_id: &str,
        _call: &ToolCall,
        _args: &Value,
        _builtin_lsp: bool,
    ) -> CoreResult<Option<String>> {
        Ok(None)
    }
    async fn approve(&self, session_id: &str, call: &ToolCall, args: &Value, builtin_lsp: bool) -> CoreResult<bool>;
    fn approvals(&self) -> Vec<Approval>;
    fn reply(&self, session_id: &str, approval_id: &str, allow: bool, options: ReplyOptions) -> CoreResult<()>;
    /// Each as `PendingQuestion::json`.
    fn pending_questions(&self, session_id: Option<&str>) -> Vec<Value>;
    fn reply_question(
        &self,
        session_id: &str,
        question_id: &str,
        answers: &Value,
        via: Option<&str>,
        heard: Option<&str>,
    ) -> CoreResult<()>;
    /// Record a tombstone in `resolved_questions`, so a late reply gets 409.
    fn mark_question_resolved(&self, question_id: &str, outcome: &str);
    /// Blocks per session (`escalations`).
    fn escalations(&self) -> BTreeMap<String, Vec<String>>;
    /// `notify.update(...)`: pending sub agent reports.
    fn update_notify(&self, reports: BTreeMap<String, String>);

    /// Session ids the attention store marks `finished`: a result no client has shown yet
    /// (`attention.finished()`). `None` means the source is unavailable, never "nothing unread".
    fn finished_unread(&self) -> Option<Vec<String>> {
        None
    }

    // MCP and browser.
    fn mcp(&self) -> Arc<dyn McpApi>;
    fn project_mcp(&self, project: &Project) -> Arc<dyn McpApi>;
    fn mcp_allowed(&self, session: &Session) -> CoreResult<Vec<String>>;
    async fn mcp_search(&self, session_id: &str, args: &Value) -> CoreResult<ToolOutput>;
    async fn mcp_call(&self, session_id: &str, args: &Value) -> CoreResult<ToolOutput>;
    async fn browser_call(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        call_id: Option<&str>,
    ) -> CoreResult<ToolOutput>;
}

// `CoreApi` must stay object safe.
const _: Option<&dyn CoreApi> = None;
