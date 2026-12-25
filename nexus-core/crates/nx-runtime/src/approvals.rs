//! Tool permission decisions and the approval lifecycle, ported from `runtime.py`.

use serde_json::{json, Value};
use tokio::sync::oneshot;

use nx_config::permissions::{self, Action, Verdict};
use nx_types::{CoreError, Session, ToolCall};

use crate::{state::PendingApproval, Runtime};

/// Calls which never need approval unless a permission rule says otherwise.
pub const AUTO_APPROVED: &[&str] = &[
    "read", "grep", "glob", "ls", "patch", "skill", "mcp_search", "bash_output", "bash_kill",
    "session", "fork", "message", "list", "inspect", "lsp", "web_search", "web_fetch",
];

impl Runtime {
    /// Resolve the configured permission rules for a call. Invalid/unreadable config fails closed.
    pub fn permission_verdict(&self, session: &Session, tool: &str, args: &Value) -> Option<Verdict> {
        let rules = match permissions::config_rules() {
            Ok(rules) => rules,
            Err(_) => return Some(Verdict { action: Action::Deny, rule: "permission configuration unavailable".into(), source: "config" }),
        };
        permissions::decide(tool, args, std::path::Path::new(&session.directory), &rules, &[])
    }

    /// Stable grant key; bash is exact-command scoped and MCP is exact-target scoped.
    pub fn grant_key(name: &str, tool: &str, args: &Value) -> String {
        if tool == "mcp" {
            if let Some(target) = args.get("tool").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return format!("mcp: {target}");
            }
        }
        if tool == "bash" {
            return args.get("command").and_then(Value::as_str)
                .map(|s| format!("bash: {s}")).unwrap_or_else(|| "bash".into());
        }
        if tool.starts_with("browser_") && args.get("browser").and_then(Value::as_str) == Some("user") {
            return "chrome".into();
        }
        name.to_owned()
    }

    pub fn pending_approvals(&self, session_id: &str) -> Vec<Value> {
        self.state.lock().expect("runtime state poisoned").approvals.values()
            .filter(|entry| entry.session_id == session_id).map(|entry| entry.request.clone()).collect()
    }

    pub fn session_grants(&self, session_id: &str) -> Vec<String> {
        let state = self.state.lock().expect("runtime state poisoned");
        let mut grants: Vec<_> = state.grants.get(session_id).into_iter().flatten().cloned().collect();
        grants.sort();
        grants
    }

    pub fn clear_grants(&self, session_id: &str) {
        self.state.lock().expect("runtime state poisoned").grants.remove(session_id);
        self.bus.publish("permission.grants_cleared", json!({"session_id": session_id}), Some(session_id));
    }

    pub fn reply(&self, session_id: &str, approval_id: &str, allow: bool, scope: &str, note: &str) -> Result<(), CoreError> {
        if !matches!(scope, "once" | "session") {
            return Err(CoreError::bad_request("scope must be 'once' or 'session'"));
        }
        if scope == "session" && !allow {
            return Err(CoreError::bad_request("only an allow can be for the session"));
        }
        if allow && !note.trim().is_empty() {
            return Err(CoreError::bad_request("a note goes with a deny"));
        }
        let mut state = self.state.lock().expect("runtime state poisoned");
        let entry = state.approvals.get(approval_id).ok_or_else(|| CoreError::NotFound(format!("no pending permission {approval_id}")))?;
        if entry.session_id != session_id {
            return Err(CoreError::NotFound(format!("no pending permission {approval_id}")));
        }
        let grant = entry.request.get("grant").and_then(Value::as_str).unwrap_or_default().to_owned();
        let request = entry.request.clone();
        let Some(entry) = state.approvals.shift_remove(approval_id) else {
            return Err(CoreError::NotFound(format!("no pending permission {approval_id}")));
        };
        if scope == "session" {
            state.grants.entry(session_id.to_owned()).or_default().insert(grant.clone());
        }
        drop(state);
        let mut event = json!({"id": approval_id, "session_id": session_id, "allow": allow,
            "outcome": if allow {"allowed"} else {"denied"}});
        if scope == "session" { event["scope"] = json!("session"); event["grant"] = json!(grant); }
        if !note.trim().is_empty() { event["note"] = json!(note.trim()); }
        self.bus.publish("permission.replied", event, Some(session_id));
        let _ = request;
        let _ = entry.reply.send(allow);
        Ok(())
    }

    /// Request a tool approval. Permission rules are evaluated before grants; children do not inherit grants.
    pub async fn approve(&self, session_id: &str, call: &ToolCall, args: &Value) -> Result<bool, nx_types::ToolError> {
        let session = self.session(session_id).map_err(|e| nx_types::ToolError::new(e.to_string()))?;
        let name = &call.name;
        let quiet = AUTO_APPROVED.contains(&name.as_str());
        let verdict = self.permission_verdict(&session, name, args);
        if verdict.as_ref().is_some_and(|v| v.action == Action::Deny) {
            return Err(nx_types::ToolError::new(format!("{name} refused by {}", verdict.unwrap().reason())));
        }
        let grant = Self::grant_key(name, name, args);
        let is_child = session.parent_id.is_some();
        let state = self.state.lock().expect("runtime state poisoned");
        let remembered = !is_child && state.grants.get(session_id).is_some_and(|g| g.contains(&grant));
        let must_ask = verdict.as_ref().is_some_and(|v| v.action == Action::Ask);
        if !must_ask && (quiet || (!is_child && session.permission == "allow") || verdict.as_ref().is_some_and(|v| v.action == Action::Allow) || remembered) {
            return Ok(true);
        }
        drop(state);
        let id = format!("per-{}", uuid::Uuid::new_v4());
        let request = json!({"id": id, "session_id": session_id, "tool": name, "call_id": call.id, "args": args, "grant": grant,
            "rule": verdict.map(|v| v.rule)});
        let (tx, rx) = oneshot::channel();
        self.state.lock().expect("runtime state poisoned").approvals.insert(id.clone(), PendingApproval {
            session_id: session_id.to_owned(), reply: tx, request: request.clone(),
        });
        self.bus.publish("permission.asked", request, Some(session_id));
        let answer = rx.await.unwrap_or(false);
        self.state.lock().expect("runtime state poisoned").approvals.shift_remove(&id);
        Ok(answer)
    }

    pub fn chrome_allowed(&self, session_id: &str) -> bool {
        self.state.lock().expect("runtime state poisoned").grants.get(session_id)
            .is_some_and(|grants| grants.contains("chrome"))
    }

    pub fn browser_state(&self, session_id: &str) -> Value {
        json!({"browsers": [], "chrome_granted": self.chrome_allowed(session_id)})
    }

    pub fn revoke_chrome(&self, session_id: &str) -> bool {
        let removed = self.state.lock().expect("runtime state poisoned").grants
            .get_mut(session_id).is_some_and(|grants| grants.remove("chrome"));
        if removed { self._publish_browser(session_id); }
        removed
    }

    fn _publish_browser(&self, session_id: &str) {
        self.bus.publish("browser.session", json!({"session_id": session_id,
            "browsers": self.browser_state(session_id)["browsers"],
            "chrome_granted": self.chrome_allowed(session_id)}), Some(session_id));
    }

    pub fn _session_title(&self, session_id: &str) -> String {
        self.session(session_id).ok().map(|s| s.title).unwrap_or_default()
    }

    pub fn browser_comment(&self, _body: Value) -> Result<Value, CoreError> {
        Err(CoreError::bad_request("browser comments are unavailable in this runtime"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(value: Value) -> Vec<nx_config::permissions::Rule> {
        permissions::parse_rules(&value, false).0
    }

    #[test]
    fn grant_key_is_stable_and_command_scoped() {
        assert_eq!(Runtime::grant_key("bash", "bash", &json!({"command":"git status"})), "bash: git status");
        assert_eq!(Runtime::grant_key("bash", "bash", &json!({"command":"git status"})), "bash: git status");
        assert_ne!(Runtime::grant_key("bash", "bash", &json!({"command":"git status"})), Runtime::grant_key("bash", "bash", &json!({"command":"git push"})));
    }

    #[test]
    fn auto_approved_default_is_explicit() { assert!(AUTO_APPROVED.contains(&"read")); }

    #[test]
    fn configured_deny_and_path_glob_are_enforced() {
        let deny = rules(json!({"bash": "deny"}));
        assert_eq!(permissions::decide("bash", &json!({"command":"echo ok"}), std::path::Path::new("."), &deny, &[]).unwrap().action, Action::Deny);
        let glob = rules(json!({"read(*.env)": "deny"}));
        assert_eq!(permissions::decide("read", &json!({"path":"secret.env"}), std::path::Path::new("."), &glob, &[]).unwrap().action, Action::Deny);
    }

    #[test]
    fn compound_shell_denial_matches_a_component() {
        let deny = rules(json!({"bash(rm -rf*)": "deny"}));
        assert_eq!(permissions::decide("bash", &json!({"command":"cd build && rm -rf ."}), std::path::Path::new("."), &deny, &[]).unwrap().action, Action::Deny);
    }
}
