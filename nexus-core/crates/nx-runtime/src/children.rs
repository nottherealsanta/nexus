//! runtime.py 4559-5230: sub agents, forks, messaging.
//!
//! Report routes are serialized with handoff route moves. A route is cleared durably before a
//! report is published, so a restart never delivers it twice.

use std::collections::HashSet;

use nx_types::{CoreError, Session, ToolError};
use serde_json::Value;

use crate::Runtime;

const MAX_DEPTH: usize = 2;
const MAX_ESCALATIONS: usize = 5;
const MAX_ESCALATION_FIELD: usize = 500;
const CHILD_RESULT_CHARS: usize = 30_000;
const FORK_RESULT_CHARS: usize = 4_000;

impl Runtime {
    /// Construct the live session tool schema for the parent's current launchable agents.
    pub fn session_tool(&self, parent: &Session) -> Result<Value, CoreError> {
        self._session_tool(parent)
    }

    /// Launch a named child or a bounded fork.
    pub async fn launch(
        &self,
        parent_id: &str,
        args: &Value,
        call_id: Option<&str>,
        wait_default: bool,
    ) -> Result<String, ToolError> {
        self._launch(parent_id, args, call_id, wait_default).await
    }

    /// Make a read-only child with the parent's settled conversation prefix.
    pub async fn fork(
        &self,
        parent: &Session,
        prompt: &str,
        title: Option<&str>,
        call_id: Option<&str>,
        btw: bool,
        max_steps: usize,
    ) -> Result<Session, CoreError> {
        self._fork(parent, prompt, title, call_id, btw, max_steps).await
    }

    /// How messages from the agent that launched this child are labelled in its timeline.
    pub fn agent_origin(&self, launcher_id: &str) -> Result<String, CoreError> {
        let launcher = self.session(launcher_id)?;
        Ok(if launcher.parent_id.is_none() { "root agent" } else { "sub agent" }.to_owned())
    }

    /// Send a follow-up to a child owned by the requesting session.
    pub async fn message_child(&self, parent_id: &str, args: &Value) -> Result<String, ToolError> {
        self._message_child(parent_id, args).await
    }

    /// List direct and carried sub agents.
    pub fn list_children(&self, parent_id: &str) -> Result<String, ToolError> {
        self._list_children(parent_id)
    }

    /// Inspect one child and its recent activity.
    pub fn inspect_child(&self, parent_id: &str, args: &Value) -> Result<String, ToolError> {
        self._inspect_child(parent_id, args)
    }

    /// Record a block for the parent; escalation grants no access and asks the user nothing.
    pub fn escalate(&self, child: &Session, args: &Value) -> Result<String, ToolError> {
        let mut fields = Vec::with_capacity(2);
        for key in ["needed", "why"] {
            let value = args.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ToolError::new("escalate needs non-empty 'needed' and 'why'"))?;
            fields.push(value.split_whitespace().collect::<Vec<_>>().join(" ").chars()
                .take(MAX_ESCALATION_FIELD).collect::<String>());
        }
        let mut state = self.state();
        let recorded = state.escalations.entry(child.id.clone()).or_default();
        if recorded.len() >= MAX_ESCALATIONS {
            return Err(ToolError::new(format!(
                "escalation limit reached ({MAX_ESCALATIONS}); stop and report what you have"
            )));
        }
        recorded.push(format!("{} (why: {})", fields[0], fields[1]));
        drop(state);
        self.bus.publish("session.escalated", serde_json::json!({
            "needed": fields[0], "why": fields[1], "parent_id": child.parent_id,
        }), Some(&child.id));
        Ok("Escalation recorded for the agent that launched you. It grants nothing. Stop now and give a final report: what you finished, what is left, and what you need.".to_owned())
    }

    /// Consume escalation blocks for a finished child report.
    pub fn attention(&self, child_id: &str) -> String {
        let blocks = self.state().escalations.remove(child_id).unwrap_or_default();
        if blocks.is_empty() { return String::new(); }
        format!("\n\nAttention: a sub agent reported it is blocked. You are the escalation point: resolve what you can (then send that sub agent a follow-up with `message_session`), and ask the user for anything only they can decide. The sub agent does not wait for an answer.\n{}",
            blocks.iter().map(|b| format!("- {b}")).collect::<Vec<_>>().join("\n"))
    }

    /// Label child tool results as a fork or named agent.
    pub fn child_label(child: &Session) -> String {
        if child.fork_info().is_some() { "fork".to_owned() } else { format!("agent {}", child.agent) }
    }


    pub(crate) fn resume_hint(&self, parent_id: Option<&str>, child_id: &str) -> Result<String, CoreError> {
        self._resume_hint(parent_id, child_id)
    }

    pub(crate) fn child_size_parts(&self, child_id: &str) -> Result<Option<(usize, Option<u8>, bool)>, CoreError> {
        self._child_size_parts(child_id)
    }

    pub(crate) fn child_size(&self, child_id: &str) -> Result<String, CoreError> {
        self._child_size(child_id)
    }

    /// The child launched by a particular `session` tool call, if still present.
    pub(crate) fn child_for_call(&self, parent_id: &str, call_id: &str) -> Result<Option<Session>, CoreError> {
        self._child_for_call(parent_id, call_id)
    }

    /// The newest session in a continuation chain.
    pub(crate) fn continuation_head(&self, session_id: &str) -> Result<Option<Session>, CoreError> {
        let Some(mut session) = self.store.session(session_id)? else { return Ok(None); };
        let mut seen = HashSet::from([session.id.clone()]);
        loop {
            let Some(newer_id) = self.store.continuation_of(&session.id)? else { return Ok(Some(session)); };
            if !seen.insert(newer_id.clone()) { return Ok(Some(session)); }
            let Some(newer) = self.store.session(&newer_id)? else { return Ok(Some(session)); };
            session = newer;
        }
    }

    /// Direct children and carried children from continued-from ancestors, as continuation heads.
    pub(crate) fn owned_children(&self, parent_id: &str) -> Result<Vec<Session>, CoreError> {
        self._owned_children(parent_id)
    }

    /// Resolve a child id, allowing carried children owned through a continuation chain.
    pub(crate) fn owned_child(&self, parent_id: &str, child_id: &str) -> Result<Option<Session>, CoreError> {
        self._owned_child(parent_id, child_id)
    }

    /// Save a durable report route for a child launched without waiting.
    pub(crate) fn route_report(&self, child_id: &str, parent_id: &str) -> Result<(), CoreError> {
        self.state().notify.insert(child_id.to_owned(), parent_id.to_owned());
        self.store.set_report_pending(child_id, Some(parent_id))?;
        Ok(())
    }

    /// Format the final result of a completed child.
    pub(crate) fn child_report(&self, child_id: &str) -> Result<String, CoreError> {
        self._child_report(child_id)
    }
}
