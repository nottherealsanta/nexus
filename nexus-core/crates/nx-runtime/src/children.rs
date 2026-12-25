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
const FORK_MAX_STEPS: usize = 16;
const FORK_MAX_CALLS: usize = 100;
const FORK_MAX_SECONDS: u64 = 180;
const FORK_MIN_FREE: f64 = 0.10;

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
        self._agent_origin(launcher_id)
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

    /// The live view, used by inspection. Turns use the session snapshot instead.
    pub(crate) fn _session_tool(&self, _parent: &Session) -> Result<Value, CoreError> {
        Err(CoreError::Internal(
            "_session_tool is not yet ported: live project agent discovery and launchable tool schema are required".into(),
        ))
    }

    /// Launch a named child or a bounded fork.
    pub(crate) async fn _launch(
        &self,
        parent_id: &str,
        args: &Value,
        _call_id: Option<&str>,
        wait_default: bool,
    ) -> Result<String, ToolError> {
        let parent = self.session(parent_id).map_err(|error| ToolError::new(error.to_string()))?;
        if parent.fork_info().is_some() {
            return Err(ToolError::new("refused: a fork cannot launch subagents or forks (`session` and `fork` are unavailable inside a fork). Do the task yourself with your own tools and report back to the session that forked you."));
        }
        let mut depth = 0;
        let mut ancestor = parent.parent_id.clone();
        let mut seen = HashSet::from([parent.id.clone()]);
        while let Some(id) = ancestor {
            if !seen.insert(id.clone()) { break; }
            depth += 1;
            ancestor = self.parent_of(&id).map_err(|error| ToolError::new(error.to_string()))?;
        }
        if depth >= MAX_DEPTH {
            return Err(ToolError::new("refused: sub agents of sub agents cannot launch (at most two levels below the root)"));
        }
        if !args.get("prompt").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
            return Err(ToolError::new("prompt must be a non-empty string"));
        }
        let Some(agent) = args.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return Err(ToolError::new("agent must be a non-empty string; choose one of the sub agent names in the tool schema"));
        };
        let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(wait_default);
        let share_kernel = match args.get("share_kernel") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(ToolError::new("share_kernel must be a boolean")),
        };
        if share_kernel && agent == "fork" {
            return Err(ToolError::new("`fork` does not take share_kernel; a fork has a private kernel"));
        }
        if share_kernel && !wait {
            return Err(ToolError::new("share_kernel requires wait=true; a background sub agent cannot share your kernel"));
        }
        Err(ToolError::new("child launch is not yet ported: agent catalog authorization, session creation, turn startup and report routing are required"))
    }

    /// Create a read-only child with the parent's settled conversation prefix.
    pub(crate) async fn _fork(
        &self,
        parent: &Session,
        _prompt: &str,
        _title: Option<&str>,
        _call_id: Option<&str>,
        btw: bool,
        max_steps: usize,
    ) -> Result<Session, CoreError> {
        if !(1..=FORK_MAX_STEPS).contains(&max_steps) {
            return Err(CoreError::Internal(format!("max_steps must be an integer from 1 to {FORK_MAX_STEPS}")));
        }
        let _fork_limits = (FORK_MAX_CALLS, FORK_MAX_SECONDS, FORK_MIN_FREE);
        if btw {
            return Err(CoreError::Internal("btw forks are not yet ported".into()));
        }
        let parent = self.session(&parent.id)?;
        if self.state().closing_sessions.contains(&parent.id) {
            return Err(CoreError::Internal("session is being deleted".into()));
        }
        if self.state().closing_projects.contains(&parent.project_id) {
            return Err(CoreError::Internal("project is being deleted".into()));
        }
        if parent.archived {
            return Err(CoreError::Internal(format!("session {} is archived; unarchive it before creating a sub agent", parent.id)));
        }
        Err(CoreError::Internal("_fork is not yet ported: model/window budget checks, settled history and frozen snapshot inheritance are required".into()))
    }

    /// How messages from the agent that launched this child are labelled in its timeline.
    pub(crate) fn _agent_origin(&self, launcher_id: &str) -> Result<String, CoreError> {
        let launcher = self.session(launcher_id)?;
        Ok(if launcher.parent_id.is_none() { "root agent" } else { "sub agent" }.to_owned())
    }

    /// Send a follow-up to a child owned by the requesting session.
    pub(crate) async fn _message_child(&self, _parent_id: &str, args: &Value) -> Result<String, ToolError> {
        if !args.get("message").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
            return Err(ToolError::new("message must be a non-empty string"));
        }
        if let Some(mode) = args.get("mode").and_then(Value::as_str) {
            if !matches!(mode, "steer" | "queue" | "interrupt") {
                return Err(ToolError::new("mode must be \"steer\", \"queue\" or \"interrupt\""));
            }
        }
        if !args.get("session").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
            return Err(ToolError::new("session must be the id of a sub agent you launched"));
        }
        Err(ToolError::new("_message_child is not yet ported: child ownership resolution and steer/queue/interrupt report routing are required"))
    }
}

// Last Python function ported: _message_child.
