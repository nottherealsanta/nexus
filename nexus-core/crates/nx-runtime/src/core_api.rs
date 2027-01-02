//! `nx_types::CoreApi` on the runtime.
//!
//! Every method reaches the same `Runtime` code the server uses.

use std::collections::BTreeMap;

use async_trait::async_trait;
use nx_store::NewMutation;
use nx_types::{
    Approval, BeforeCreate, CoreApi, CoreError, CoreResult, EventSink, McpApi, Message, NewSession, Project,
    PromptOptions, ReplyOptions, RetryPolicy, RoutineRunRequest, Session, StoredMessage, ToolCall, ToolOutput,
};
use serde_json::{Map, Value};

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
        ticket_notice: false,
    }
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

    async fn create_general_run_session(&self, request: RoutineRunRequest) -> CoreResult<Session> {
        let services = self.services().ok_or_else(|| CoreError::Internal("the Manager is not available".into()))?;
        services.create_general_run_session(request).await
    }

    fn general_agent_memory(&self, agent_id: &str) -> CoreResult<String> {
        let Some(services) = self.services() else { return Ok(String::new()) };
        services.general_agent_memory(agent_id)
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

    fn hold_turn(&self, session_id: &str) -> Box<dyn Send> {
        let (release, held) = tokio::sync::watch::channel(());
        self.state().held_starts.insert(session_id.to_owned(), held);
        Box::new(release)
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
        Ok(self.render_media_owned(message, model))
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

    async fn approval_reason(
        &self,
        session_id: &str,
        call: &ToolCall,
        args: &Value,
        builtin_lsp: bool,
    ) -> CoreResult<Option<String>> {
        Runtime::approval_reason(self, session_id, call, args, builtin_lsp).map_err(|error| CoreError::Tool(error.0))
    }

    async fn approve(&self, session_id: &str, call: &ToolCall, args: &Value, builtin_lsp: bool) -> CoreResult<bool> {
        Runtime::approve(self, session_id, call, args, builtin_lsp).await.map_err(|error| CoreError::Tool(error.0))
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

    async fn mcp_search(&self, session_id: &str, args: &Value) -> CoreResult<ToolOutput> {
        Runtime::mcp_search(self, session_id, args).await
    }

    async fn mcp_call(&self, session_id: &str, args: &Value) -> CoreResult<ToolOutput> {
        Runtime::mcp_call(self, session_id, args).await
    }

    async fn browser_call(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        call_id: Option<&str>,
    ) -> CoreResult<ToolOutput> {
        Runtime::browser_call(self, session_id, tool, args, call_id).await
    }
}
