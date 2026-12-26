//! `nx_types::CoreApi` on the runtime.
//!
//! Every method reaches the same `Runtime` code the server uses. Three methods wait on another builder's port
//! and return a clear error naming the gap instead of guessing:
//!
//! - `mcp_search` / `mcp_call` need `mcp_skills.rs` (`Runtime::mcp_search` / `mcp_call`).
//! - `browser_call` needs the browser service to be attached; when it is, the call runs without artifact media
//!   saving or the soft user yield (`_media_saver`, `_yield_to_user` are not ported yet).

use std::collections::BTreeMap;

use async_trait::async_trait;
use nx_store::NewMutation;
use nx_types::{
    Approval, BeforeCreate, CoreApi, CoreError, CoreResult, EventSink, McpApi, Message, NewSession, PromptOptions,
    Project, ReplyOptions, RetryPolicy, Session, StoredMessage, ToolCall, ToolOutput,
};
use serde_json::{Map, Value, json};

use crate::Runtime;

fn mutation_from_value(value: Value) -> Option<NewMutation> {
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(NewMutation {
        key: text("key").unwrap_or_default(),
        fingerprint: text("fingerprint").unwrap_or_default(),
        operation: text("operation").unwrap_or_default(),
        target: text("target").unwrap_or_default(),
        state: text("state"),
        status: object.get("status").and_then(Value::as_i64),
        body: object.get("body").cloned(),
        turn_id: text("turn_id"),
        resource: text("resource"),
        resolved: object.get("resolved").and_then(Value::as_f64),
        expires: object.get("expires").and_then(Value::as_f64),
    })
}

fn prompt_args(text: String, options: PromptOptions) -> crate::prompt::Prompt {
    let notices: Vec<Map<String, Value>> = options
        .notices
        .into_iter()
        .filter_map(|notice| match notice {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .collect();
    crate::prompt::Prompt {
        text,
        images: options.images.map(Value::Array).unwrap_or(Value::Null),
        pastes: options.pastes.map(Value::Array).unwrap_or(Value::Null),
        parts: options.parts,
        mutation: options.mutation.and_then(mutation_from_value),
        mode: Some(if options.mode.is_empty() { "send".to_owned() } else { options.mode }),
        typed: options.typed,
        via: options.via,
        notices,
        notice: options.notice,
    }
}

fn used_browser(messages: &[StoredMessage], which: &str) -> bool {
    let mut calls: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for stored in messages {
        for part in &stored.message.parts {
            match part {
                nx_types::Part::ToolCall(call)
                    if nx_browser::tools::BROWSER_TOOLS.contains(&call.name.as_str()) =>
                {
                    let args = nx_base::json::loads(&call.arguments).unwrap_or(Value::Null);
                    let chosen = args
                        .get(nx_browser::tools::BROWSER_ARG)
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .unwrap_or(nx_browser::tools::NEXUS);
                    if chosen == which {
                        calls.insert(&call.id);
                    }
                }
                nx_types::Part::ToolResult(result) if calls.contains(result.call_id.as_str()) => return true,
                _ => {}
            }
        }
    }
    false
}

#[async_trait]
impl CoreApi for Runtime {
    fn events(&self) -> std::sync::Arc<dyn EventSink> {
        std::sync::Arc::new(self.bus.clone())
    }

    // Projects, agents and sessions.

    fn project(&self, project_id: &str) -> CoreResult<Project> {
        Runtime::project(self, project_id)
    }

    fn open_project(&self, path: &str, name: Option<&str>, restore: bool) -> CoreResult<Project> {
        Runtime::open_project(self, path, name, restore)
    }

    fn session(&self, session_id: &str) -> CoreResult<Session> {
        Runtime::session(self, session_id)
    }

    fn root(&self, session: &Session) -> CoreResult<Session> {
        Runtime::root(self, session)
    }

    fn session_json(&self, session: &Session, _batch: Option<&Value>) -> CoreResult<Value> {
        // The Python `batch` only saves repeated lookups; the value is identical without it.
        Runtime::session_json(self, session)
    }

    fn check_agent(&self, project_path: Option<&str>, name: &str, child: Option<bool>) -> CoreResult<()> {
        let agents = self.agents(project_path)?;
        agents.get(name, child).map(|_| ()).map_err(|error| CoreError::Invalid(error.to_string()))
    }

    fn snapshot_for(&self, session: &Session) -> CoreResult<Value> {
        Runtime::snapshot_for(self, session)
    }

    fn sync_tool_definitions(&self, snapshot: &mut Value, session: &Session) -> CoreResult<()> {
        Runtime::sync_tool_definitions(self, snapshot, session)
    }

    fn plan_session(&self, project: &Project, fields: NewSession) -> CoreResult<Value> {
        Runtime::plan_session(self, project, &fields)
    }

    async fn create_session_ready(
        &self,
        project: &Project,
        fields: NewSession,
        before_create: Option<BeforeCreate>,
        inline: bool,
    ) -> CoreResult<Session> {
        Runtime::create_session_ready(self, project, fields, before_create, inline).await
    }

    async fn delete_session(&self, session_id: &str, drop_inputs: bool) -> CoreResult<()> {
        Runtime::delete_session(self, session_id, drop_inputs).await
    }

    fn archive_session(&self, session_id: &str, archived: bool, drop_inputs: bool) -> CoreResult<Session> {
        Runtime::archive_session(self, session_id, archived, drop_inputs)
    }

    fn archive_stale_sessions(&self, older_than: f64, now: Option<f64>) -> CoreResult<Vec<String>> {
        Runtime::archive_stale_sessions(self, older_than, now)
    }

    async fn archive_stale_sessions_async(&self, older_than: f64, now: Option<f64>) -> CoreResult<Vec<String>> {
        Runtime::archive_stale_sessions_async(self, older_than, now).await
    }

    // Turns and messages.

    fn prompt(&self, session_id: &str, text: &str, options: PromptOptions) -> CoreResult<Value> {
        Runtime::prompt(self, session_id, prompt_args(text.to_owned(), options))
    }

    async fn interrupt(&self, session_id: &str, reason: &str) -> CoreResult<bool> {
        let reason = if reason.is_empty() { "the turn was interrupted" } else { reason };
        Runtime::interrupt(self, session_id, Some(reason)).await
    }

    fn running_sessions(&self) -> Vec<String> {
        let mut running: Vec<String> = self.state().turns.keys().cloned().collect();
        running.sort();
        running
    }

    fn is_running(&self, session_id: &str) -> bool {
        Runtime::has_turn(self, session_id)
    }

    async fn wait_turn(&self, session_id: &str) {
        let Some(turn) = self.state().turns.get(session_id).cloned() else { return };
        let mut done = turn.done;
        let _ = done.wait_for(|finished| *finished).await;
    }

    fn publish_message(&self, session_id: &str, stored: &StoredMessage) -> CoreResult<()> {
        Runtime::publish_message(self, session_id, stored)
    }

    fn publish_turn_summary_sync(&self, session_id: &str, turn_id: &str, recovery: Option<&str>) -> CoreResult<()> {
        let db = self.store.db();
        if db.session(session_id)?.is_none() {
            return Ok(());
        }
        let Some(mut summary) = db.turn_summary(turn_id)? else { return Ok(()) };
        if let Some(recovery) = recovery {
            summary["recovery"] = recovery.into();
        }
        drop(db);
        self.bus.publish("turn.summary", summary, nx_types::Publish::session(session_id))?;
        Ok(())
    }

    fn render_media(&self, message: Message, model: &str) -> CoreResult<Message> {
        Ok(Runtime::render_media(self, &message, model))
    }

    async fn stop_cache_warmer(&self, session_id: &str) {
        Runtime::stop_cache_warmer(self, session_id).await;
    }

    fn spent_tokens(&self, session_id: &str) -> CoreResult<i64> {
        self.tokens_spent(session_id)
    }

    fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy
    }

    fn mutation_lifetime(&self) -> f64 {
        self.mutation_lifetime
    }

    // Approvals, questions and notifications.

    async fn approve(&self, session_id: &str, call: &ToolCall, args: &Value, builtin_lsp: bool) -> CoreResult<bool> {
        Runtime::approve(self, session_id, call, args, builtin_lsp)
            .await
            .map_err(|error| CoreError::Tool(error.0))
    }

    fn approvals(&self) -> Vec<Approval> {
        self.all_approvals()
    }

    fn reply(&self, session_id: &str, approval_id: &str, allow: bool, options: ReplyOptions) -> CoreResult<()> {
        Runtime::reply(self, session_id, approval_id, allow, options)
    }

    fn pending_questions(&self, session_id: Option<&str>) -> Vec<Value> {
        Runtime::pending_questions(self, session_id)
    }

    fn reply_question(
        &self,
        session_id: &str,
        question_id: &str,
        answers: &Value,
        via: Option<&str>,
        heard: Option<&str>,
    ) -> CoreResult<()> {
        Runtime::reply_question(self, session_id, question_id, answers, via, heard)
    }

    fn mark_question_resolved(&self, question_id: &str, outcome: &str) {
        Runtime::mark_question_resolved(self, question_id, outcome);
    }

    fn escalations(&self) -> BTreeMap<String, Vec<String>> {
        self.state().escalations.iter().map(|(id, blocks)| (id.clone(), blocks.clone())).collect()
    }

    fn update_notify(&self, reports: BTreeMap<String, String>) {
        let mut state = self.state();
        for (child, parent) in reports {
            state.notify.insert(child, parent);
        }
    }

    fn finished_unread(&self) -> Option<Vec<String>> {
        self.services.get().and_then(|services| services.attention_finished())
    }

    // MCP and browser.

    fn mcp(&self) -> std::sync::Arc<dyn McpApi> {
        self.mcp_manager()
    }

    fn project_mcp(&self, project: &Project) -> std::sync::Arc<dyn McpApi> {
        Runtime::project_mcp(self, project)
    }

    fn mcp_allowed(&self, session: &Session) -> CoreResult<Vec<String>> {
        let snapshot = self.snapshot_for(session)?;
        let frozen = snapshot
            .get("mcp")
            .and_then(|mcp| mcp.get("servers"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let disabled = session.disabled();
        Ok(frozen
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| !disabled.contains(&format!("mcp:{name}")))
            .map(str::to_owned)
            .collect())
    }

    async fn mcp_search(&self, _session_id: &str, _args: &Value) -> CoreResult<ToolOutput> {
        Err(CoreError::Internal(
            "mcp_search is not wired yet: Runtime::mcp_search is still being ported in mcp_skills.rs".into(),
        ))
    }

    async fn mcp_call(&self, _session_id: &str, _args: &Value) -> CoreResult<ToolOutput> {
        Err(CoreError::Internal(
            "mcp_call is not wired yet: Runtime::mcp_call is still being ported in mcp_skills.rs".into(),
        ))
    }

    async fn browser_call(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        _call_id: Option<&str>,
    ) -> CoreResult<ToolOutput> {
        use nx_browser::tools as browser;
        let Some(service) = self.browser_service.get().cloned() else {
            return Err(CoreError::Internal(
                "browser_call is not wired yet: the Runtime's browser service has not been attached".into(),
            ));
        };
        let before: Vec<String> = service.uses(session_id).into_iter().map(str::to_owned).collect();
        let messages = self.store.peek(|db| db.messages(session_id)).unwrap_or_default();
        let (result, notice) = service
            .call(session_id, tool, args, |which| used_browser(&messages, which))
            .await
            .map_err(|error| match error {
                browser::BrowserError::Timeout => CoreError::Tool(browser::error_summary(tool, "timed out")),
                browser::BrowserError::Unavailable(message) => {
                    let fenced = nx_mcp::bridge::fence_from(
                        &browser::scrub(&message),
                        browser::SERVER,
                        "tool-error",
                        2000,
                        browser::FENCE_SOURCE,
                    );
                    CoreError::Tool(format!(
                        "{fenced}\nThe next browser call starts browser-use again, with no tabs or variables."
                    ))
                }
                other => CoreError::Tool(other.to_string()),
            })?;
        let after: Vec<String> = service.uses(session_id).into_iter().map(str::to_owned).collect();
        if after != before {
            self.publish_browser(session_id);
        }
        let payload = json!({"is_error": result.is_error, "content": result.content});
        let (text, is_error) =
            nx_mcp::bridge::convert_result(&payload, browser::SERVER, None, browser::FENCE_SOURCE);
        let mut text = browser::scrub(&text);
        if is_error {
            text = format!("{}\n{text}", browser::error_summary(tool, &text));
        }
        if let Some(notice) = notice.filter(|notice| !notice.is_empty()) {
            text = format!("{notice}\n{text}");
        }
        if is_error {
            return Err(CoreError::Tool(text));
        }
        Ok(ToolOutput::from(text))
    }
}

