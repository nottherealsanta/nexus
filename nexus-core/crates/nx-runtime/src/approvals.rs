//! Tool permission decisions and the approval lifecycle (`runtime.py`, "approvals").

use serde_json::{Value, json};

use nx_config::permissions::Verdict;
use nx_types::{Approval, CoreError, ReplyOptions, Session, ToolCall, ToolError};

use crate::Runtime;

impl Runtime {
    /// The permission rules' verdict for a call, from the config file and the frozen agent.
    pub fn permission_verdict(&self, _session: &Session, _tool: &str, _args: &Value) -> Option<Verdict> {
        None
    }

    /// Whether the call may run. `Ok(false)` is the user declining; an error is a refusal.
    pub async fn approve(
        &self,
        _session_id: &str,
        _call: &ToolCall,
        _args: &Value,
        _builtin_lsp: bool,
    ) -> Result<bool, ToolError> {
        Ok(false)
    }

    /// An ACP permission request of an external worker.
    pub async fn approve_external(&self, _session_id: &str, _call: &ToolCall, _args: &Value) -> bool {
        false
    }

    pub fn pending_approvals(&self, session_id: &str) -> Vec<Value> {
        self.state()
            .approvals
            .values()
            .filter(|entry| entry.session_id == session_id)
            .map(|entry| entry.request.clone())
            .collect()
    }

    /// Every pending approval (`CoreApi::approvals`).
    pub fn all_approvals(&self) -> Vec<Approval> {
        self.state()
            .approvals
            .iter()
            .map(|(id, entry)| Approval {
                id: id.clone(),
                session_id: entry.session_id.clone(),
                request: entry.request.clone(),
            })
            .collect()
    }

    pub fn session_grants(&self, session_id: &str) -> Vec<String> {
        let mut grants: Vec<String> =
            self.state().grants.get(session_id).into_iter().flatten().cloned().collect();
        grants.sort();
        grants
    }

    pub fn reply(
        &self,
        _session_id: &str,
        approval_id: &str,
        _allow: bool,
        _options: ReplyOptions,
    ) -> Result<(), CoreError> {
        Err(CoreError::NotFound(format!("no pending permission {approval_id}")))
    }

    pub fn clear_grants(&self, session_id: &str) {
        self.state().grants.remove(session_id);
    }

    pub fn browser_comment(&self, _body: &Value) -> Result<Value, CoreError> {
        Err(CoreError::Internal("browser comments are not ported yet".into()))
    }

    pub fn browser_state(&self, _session_id: &str) -> Value {
        json!({"browsers": [], "chrome_granted": false})
    }
}
