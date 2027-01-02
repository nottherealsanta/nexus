//! Tool permission decisions and the approval lifecycle (`runtime.py`, "approvals").
//!
//! This is a security boundary: whatever cannot be established here asks or denies.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use nx_base::json::{PyOptions, py_dumps};
use nx_browser::tools as browser;
use nx_config::permissions::{self, Action, Verdict};
use nx_types::{Approval, CoreError, EventSink, Part, Publish, ReplyOptions, Session, ToolCall, ToolError, clip};

use crate::{Runtime, state::PendingApproval};

const AUTOMATION_TOOL: &str = nx_config::agents::AUTOMATION_TOOL;
const TICKET_TOOL: &str = nx_config::agents::TICKET_TOOL;

/// Calls which never need approval unless a permission rule says otherwise.
pub(crate) const AUTO_APPROVED: &[&str] = &[
    "read",
    "grep",
    "glob",
    "ls",
    "patch",
    "skill",
    "mcp_search",
    "bash_output",
    "bash_kill",
    "session",
    "fork",
    "message_session",
    "list_session",
    "inspect_session",
    "lsp",
    "escalate",
    "notify",
    "ticket",
    "code",
    "ask",
    "edit",
    "write",
    "expose_project",
    "change_session_directory",
    "worktree",
];

const FORK_REFUSED: &[&str] = &[
    "edit",
    "write",
    "patch",
    "bash_kill",
    "expose_project",
    "change_session_directory",
    "worktree",
    "browser_exec",
    "browser_screenshot",
    "automation",
    "notify",
    "ticket",
];

/// The waiting side of one approval. Dropping it (an interrupted turn) removes the request and says so.
struct Waiting<'a> {
    runtime: &'a Runtime,
    id: String,
    session_id: String,
    reply: oneshot::Receiver<bool>,
    answered: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.runtime.state().approvals.shift_remove(&self.id);
        // An answer that arrived but was not read yet has already been published by `reply`.
        if self.answered || self.reply.try_recv().is_ok() {
            return;
        }
        self.runtime.publish_logged(
            "permission.replied",
            json!({"id": self.id, "session_id": self.session_id, "allow": false, "outcome": "cancelled",
                   "reason": "the turn ended before this approval was answered"}),
            &self.session_id,
        );
    }
}

fn truthy_text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// A bounded, sanitized copy of an ACP payload for the approval card, never the execution argument.
fn external_display(value: &Value, depth: usize) -> Value {
    let shown = |text: &str, limit| clip(&nx_workers::base::diagnostic_text(text.as_bytes()), limit);
    match value {
        Value::String(text) => shown(text, 1000).into(),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        _ if depth >= 2 => "…".into(),
        Value::Array(items) => items.iter().take(20).map(|item| external_display(item, depth + 1)).collect(),
        Value::Object(items) => {
            let mut out = Map::new();
            for (key, item) in items.iter().take(20) {
                let label = shown(key, 80);
                let label = if label.is_empty() { "key".to_owned() } else { label };
                out.insert(label, external_display(item, depth + 1));
            }
            out.into()
        }
    }
}

struct AskInfo {
    grant: String,
    chrome: bool,
    verdict: Option<Verdict>,
    reason: String,
    manager: bool,
}

enum ApprovalDecision {
    Allow,
    Ask(AskInfo),
}

impl Runtime {
    /// A publish whose failure must not stop the caller; startup recovery closes what was never stored.
    pub(crate) fn publish_logged(&self, kind: &str, data: Value, session_id: &str) {
        if let Err(error) = self.bus.publish(kind, data, Publish::session(session_id)) {
            tracing::warn!("publishing {kind} for {session_id}: {error}");
        }
    }

    fn stored_session(&self, session_id: &str) -> Result<Option<Session>, CoreError> {
        self.store.peek(|db| db.session(session_id)).map_err(|error| CoreError::Internal(error.to_string()))
    }

    fn frozen(&self, session_id: &str) -> Value {
        self.store.peek(|db| db.snapshot(session_id)).ok().flatten().unwrap_or(Value::Null)
    }

    /// The permission rules' verdict for a call, from the config file and the frozen agent. A config file that
    /// cannot be read denies.
    pub fn permission_verdict(&self, session: &Session, tool: &str, args: &Value) -> Option<Verdict> {
        let rules = match permissions::config_rules() {
            Ok(rules) => rules,
            Err(error) => {
                return Some(Verdict { action: Action::Deny, rule: error.to_string(), source: "config" });
            }
        };
        let agent = self.frozen(&session.id)["agent"]
            .get("permission")
            .map(|value| permissions::parse_rules(value, true).0)
            .unwrap_or_default();
        permissions::decide(tool, args, Path::new(&session.directory), &rules, &agent)
    }

    /// Calls the user must approve every time, in `allow` sessions and over allow rules and grants (plan 56):
    /// creating, changing, resuming or running an automation, and a file write into an automations folder.
    fn always_asks(&self, session: &Session, tool: &str, args: &Value) -> bool {
        if tool == AUTOMATION_TOOL {
            return args["action"]
                .as_str()
                .is_some_and(|action| nx_services::automations::tool::ASKING_ACTIONS.contains(&action));
        }
        if browser::BROWSER_TOOLS.contains(&tool) {
            return args[browser::BROWSER_ARG] == browser::CHROME && !self.chrome_allowed(&session.id);
        }
        if !matches!(tool, "write" | "edit" | "patch") {
            return false;
        }
        let Ok(keys) = permissions::call_keys(tool, args, Path::new(&session.directory)) else {
            return true;
        };
        let Ok(projects) = self.store.peek(|db| db.projects(false)) else {
            return true;
        };
        let projects: Vec<String> = projects.into_iter().map(|project| project.path).collect();
        keys.unwrap_or_default().iter().any(|key| {
            nx_services::automations::files::in_automation_folder(Path::new(&session.directory).join(key), &projects)
        })
    }

    /// The session may use the user's Chrome: a session grant, or `[browser] always_allow_chrome`.
    pub fn chrome_allowed(&self, session_id: &str) -> bool {
        if self.has_grant(session_id, browser::CHROME_GRANT) {
            return true;
        }
        nx_config::config::ConfigFile::user()
            .and_then(|config| config.read())
            .is_ok_and(|config| config["values"]["browser"]["always_allow_user"] == true)
    }

    fn has_grant(&self, session_id: &str, grant: &str) -> bool {
        self.state().grants.get(session_id).is_some_and(|grants| grants.contains(grant))
    }

    /// Whether a call of this session to that browser already has a result (so its process ran before).
    pub(crate) fn used_browser(&self, messages: &[nx_types::StoredMessage], which: &str) -> bool {
        let mut calls: HashSet<&str> = HashSet::new();
        for stored in messages {
            for part in &stored.message.parts {
                match part {
                    Part::ToolCall(call) if browser::BROWSER_TOOLS.contains(&call.name.as_str()) => {
                        let args = nx_base::json::loads(&call.arguments).unwrap_or(Value::Null);
                        if truthy_text(args.get(browser::BROWSER_ARG)).unwrap_or(browser::NEXUS) == which {
                            calls.insert(&call.id);
                        }
                    }
                    Part::ToolResult(result) if calls.contains(result.call_id.as_str()) => return true,
                    _ => {}
                }
            }
        }
        false
    }

    /// The browsers this session's calls went to (this daemon, or its history), and whether it holds a Chrome
    /// grant.
    pub fn browser_state(&self, session_id: &str) -> Value {
        let mut used: Vec<&str> =
            self.browser_service.get().map(|service| service.uses(session_id)).unwrap_or_default();
        let messages = self.store.peek(|db| db.messages(session_id)).unwrap_or_default();
        if !used.contains(&browser::CHROME) {
            let chrome = messages.iter().flat_map(|stored| &stored.message.parts).any(|part| {
                matches!(part, Part::ToolCall(call) if browser::BROWSER_TOOLS.contains(&call.name.as_str())
                    && call.arguments.contains("\"browser\"") && call.arguments.contains("\"user\""))
            });
            if chrome {
                used.push(browser::CHROME);
            }
        }
        let browsers: Vec<&str> = browser::BROWSERS
            .into_iter()
            .filter(|which| {
                used.contains(which) || *which == browser::NEXUS && self.used_browser(&messages, browser::NEXUS)
            })
            .collect();
        json!({"browsers": browsers, "chrome_granted": self.has_grant(session_id, browser::CHROME_GRANT)})
    }

    pub(crate) fn publish_browser(&self, session_id: &str) {
        let mut data = json!({"session_id": session_id});
        if let (Some(data), Value::Object(state)) = (data.as_object_mut(), self.browser_state(session_id)) {
            data.extend(state);
        }
        self.publish_logged("browser.session", data, session_id);
    }

    /// Drop the session's Chrome grant (closes nothing). Whether there was one.
    pub fn revoke_chrome(&self, session_id: &str) -> Result<bool, CoreError> {
        if self.stored_session(session_id)?.is_none() {
            return Err(CoreError::NotFound(format!("no session {session_id}")));
        }
        let had = self.state().grants.get_mut(session_id).is_some_and(|grants| grants.remove(browser::CHROME_GRANT));
        if had {
            self.publish_browser(session_id);
        }
        Ok(had)
    }

    /// `(permission name, read-only)` of an MCP target, and whether another known target shares that name.
    fn mcp_facts(&self, session: &Session, snapshot: &Value, target: &str) -> (String, bool, bool) {
        let server = target.split('/').next().unwrap_or_default();
        let project = self.state().project_mcps.get(&session.project_id).cloned();
        let manager = self.mcp_manager.get();
        let is_project = |name: &str| match snapshot["mcp"]["scopes"].get(name) {
            Some(scope) => scope == "project",
            None => project.as_ref().is_some_and(|mcp| mcp.valid_names().iter().any(|valid| valid == name)),
        };
        let approval = if is_project(server) {
            project.as_ref().map(|mcp| mcp.approval_of(target))
        } else {
            manager.map(|mcp| mcp.approval_of(target))
        };
        // Unknown means a mutating call.
        let (name, quiet) = approval.unwrap_or_else(|| {
            let (server, tool) = target.split_once('/').unwrap_or((target, ""));
            (nx_mcp::bridge::qualified_name(server, tool), false)
        });
        let disabled = session.disabled();
        let mut targets = Vec::new();
        for allowed in snapshot["mcp"]["servers"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if disabled.contains(&format!("mcp:{allowed}")) {
                continue;
            }
            let names = [allowed.to_owned()];
            if is_project(allowed) {
                targets.extend(project.iter().flat_map(|mcp| mcp.targets(Some(&names))));
            } else {
                targets.extend(manager.iter().flat_map(|mcp| mcp.targets(Some(&names))));
            }
        }
        (name, quiet, nx_mcp::bridge::collision(target, &targets).is_some())
    }

    /// What approval this call needs: allowed, or would ask. A deny or invalid call is an error.
    fn approval_decision(
        &self,
        session_id: &str,
        call: &ToolCall,
        args: &Value,
        builtin_lsp: bool,
    ) -> Result<ApprovalDecision, ToolError> {
        let own_lsp = builtin_lsp && call.name == "lsp";
        // An extension tool that took the name `lsp` is not read-only by that name.
        let mut quiet = AUTO_APPROVED.contains(&call.name.as_str()) && (call.name != "lsp" || own_lsp);
        let session = match self.stored_session(session_id) {
            Ok(Some(session)) => session,
            Ok(None) if quiet => return Ok(ApprovalDecision::Allow),
            Ok(None) => return Err(ToolError::new(format!("no session {session_id}"))),
            Err(error) => return Err(ToolError::new(error.to_string())),
        };
        let tool = call.name.as_str();
        let fork = session.fork.as_deref().is_some_and(|fork| !fork.is_empty());
        if session.kind == "btw" && tool == "ask" {
            return Err(ToolError::new("refused: /btw cannot ask the user questions; answer with what you have"));
        }
        if fork && FORK_REFUSED.contains(&tool) {
            if tool == TICKET_TOOL {
                return Err(ToolError::new(
                    "refused: a fork cannot use the ticket tool; report back to the parent instead",
                ));
            }
            return Err(ToolError::new(format!(
                "refused: a fork is read-only, so `{tool}` is unavailable. Report the change you would make, and \
                 the session that forked you makes it."
            )));
        }
        let background = match &args["background"] {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::String(value) => !value.is_empty(),
            Value::Number(value) => value.as_f64() != Some(0.0),
            Value::Array(value) => !value.is_empty(),
            Value::Object(value) => !value.is_empty(),
        };
        if fork && tool == "bash" && background {
            return Err(ToolError::new(
                "refused: a fork cannot start background jobs; use bounded foreground read-only commands",
            ));
        }
        let snapshot = self.frozen(session_id);
        if fork
            && !own_lsp
            && let Some(extension) = snapshot["extensions"].get(tool)
            && extension["extension"]["read_only"] != true
        {
            return Err(ToolError::new(format!(
                "refused: a fork is read-only and `{tool}` is not declared READ_ONLY=True"
            )));
        }
        let mut name = tool.to_owned();
        let mut collides = false;
        if tool == nx_mcp::MCP_CALL {
            // Rules and the read-only hint apply to the target (`mcp__server__tool`), not to the proxy.
            let target = args["tool"].as_str().unwrap_or_default();
            (name, quiet, collides) = self.mcp_facts(&session, &snapshot, target);
            if fork && !quiet {
                let shown = if target.is_empty() { "this MCP tool" } else { target };
                return Err(ToolError::new(format!(
                    "refused: a fork is read-only, and {shown} is not marked read-only. Report what you would call, \
                     and the session that forked you calls it."
                )));
            }
        }
        let mut chrome = false;
        if browser::BROWSER_TOOLS.contains(&tool) {
            let which = args.get(browser::BROWSER_ARG).cloned().unwrap_or_else(|| browser::NEXUS.into());
            if !which.as_str().is_some_and(|which| browser::BROWSERS.contains(&which)) {
                return Err(ToolError::new(format!(
                    "browser must be \"nexus\" or \"user\", not {}",
                    which.as_str().map_or_else(|| which.to_string(), nx_base::compat::py_repr)
                )));
            }
            chrome = which == browser::CHROME;
            if chrome && args[browser::REASON_ARG].as_str().is_none_or(|reason| reason.trim().is_empty()) {
                return Err(ToolError::new(
                    "browser \"user\" needs a `reason` (why the user's browser is needed); the user reads it when \
                     approving. Nexus's own browser needs none.",
                ));
            }
        }
        let always_ask = self.always_asks(&session, tool, args);
        if tool == AUTOMATION_TOOL && !always_ask {
            quiet = true; // list, get, pause and delete need no approval
        }
        if tool == AUTOMATION_TOOL
            && let Some(action @ ("create" | "update")) = args["action"].as_str()
        {
            // A file that cannot work is refused before the user is asked to approve it.
            let scope = truthy_text(args.get("scope")).unwrap_or("project");
            let project = (scope == "project").then_some(session.project_id.as_str());
            let checked = match self.services.get() {
                Some(services) => services.validate_automation(scope, &args["name"], &args["content"], project),
                None => Err("automations are unavailable".to_owned()),
            };
            if let Err(error) = checked {
                return Err(ToolError::new(format!("automation not {action}d: {error}")));
            }
        }
        let empty = json!({});
        let mut verdict = self.permission_verdict(&session, &name, if name == tool { args } else { &empty });
        if own_lsp
            && let Some(path) = args["path"].as_str()
            && verdict.as_ref().is_none_or(|found| found.action != Action::Deny)
            && let Some(read) = self.permission_verdict(&session, "read", &json!({"path": path}))
            // A read deny or ask outranks what `lsp` allows; raised before any grant is consulted.
            && (read.action == Action::Deny
                || read.action == Action::Ask && verdict.as_ref().is_none_or(|found| found.action != Action::Ask))
        {
            verdict = Some(read);
        }
        if let Some(denied) = verdict.as_ref().filter(|found| found.action == Action::Deny) {
            return Err(ToolError::new(format!(
                "{name} was refused by {}; do not retry it, choose another approach or ask the user",
                denied.reason()
            )));
        }
        // The ticket tool changes only tickets and starts no agent: it never asks, even under an ask rule.
        if tool == TICKET_TOOL {
            return Ok(ApprovalDecision::Allow);
        }
        if collides && verdict.as_ref().is_some_and(|found| found.action == Action::Allow) {
            // The normalized key is shared with a different target, so this allow rule cannot say which one
            // the user meant. Fall through to the session's permission, an exact target grant, or an approval.
            verdict = None;
        }
        if chrome && (session.kind == "manager" || !always_ask) {
            return Ok(ApprovalDecision::Allow); // the Manager is always allowed; otherwise the Chrome grant or Always allow
        }
        let asked_by_rule = verdict.as_ref().is_some_and(|found| found.action == Action::Ask);
        if !always_ask && !asked_by_rule && (verdict.is_some() || quiet || session.permission == "allow") {
            return Ok(ApprovalDecision::Allow);
        }
        let grant = Self::grant_key(&name, tool, args);
        // A deny rule already raised above, so a grant never beats one; an always-asking call ignores grants.
        if !always_ask && self.has_grant(session_id, &grant) {
            return Ok(ApprovalDecision::Allow);
        }
        if session.kind == "btw" {
            return Err(ToolError::new(
                "refused: /btw cannot ask for approval, and this call needs one under the session's permissions; \
                 answer with read tools or what you have",
            ));
        }
        let reason = if always_ask {
            if tool == AUTOMATION_TOOL {
                "automations always need the user's confirmation".to_owned()
            } else if browser::BROWSER_TOOLS.contains(&tool) {
                "the user's browser needs the user's confirmation".to_owned()
            } else {
                "this writes inside an automations folder, which always needs the user's confirmation".to_owned()
            }
        } else if let Some(found) = verdict.as_ref().filter(|found| found.action == Action::Ask) {
            format!("{} asks before this action", found.reason())
        } else {
            "the session's permissions need the user's confirmation".to_owned()
        };
        Ok(ApprovalDecision::Ask(AskInfo {
            grant,
            chrome,
            verdict,
            reason,
            manager: matches!(session.kind.as_str(), "manager" | "chat"),
        }))
    }

    /// Whether a call would need the approval prompt, without publishing one or waiting: `None` is allowed,
    /// `Some(reason)` would ask, and an error is a denial or refusal.
    pub fn approval_reason(
        &self,
        session_id: &str,
        call: &ToolCall,
        args: &Value,
        builtin_lsp: bool,
    ) -> Result<Option<String>, ToolError> {
        Ok(match self.approval_decision(session_id, call, args, builtin_lsp)? {
            ApprovalDecision::Allow => None,
            ApprovalDecision::Ask(info) => Some(info.reason),
        })
    }

    /// Whether the call may run. `Ok(false)` is the user declining; an error is a refusal.
    pub async fn approve(
        &self,
        session_id: &str,
        call: &ToolCall,
        args: &Value,
        builtin_lsp: bool,
    ) -> Result<bool, ToolError> {
        let ApprovalDecision::Ask(info) = self.approval_decision(session_id, call, args, builtin_lsp)? else {
            return Ok(true);
        };
        if info.manager {
            // The Manager never opens a permission prompt: it asks in speech and runs the call through run_confirmed.
            return Err(ToolError::new(format!(
                "this action needs the user's spoken confirmation ({}) and cannot use the permission prompt",
                info.reason
            )));
        }
        let id = nx_base::ids::new_id("per");
        let mut request = json!({"id": id, "session_id": session_id, "tool": call.name, "call_id": call.id,
                                 "args": args, "grant": info.grant});
        if info.chrome {
            // The reason leads the args (a compact card shows the first value); `title` names the card.
            let reason = args[browser::REASON_ARG].as_str().unwrap_or_default().trim();
            let mut shown = Map::new();
            shown.insert(browser::REASON_ARG.into(), reason.into());
            for (key, value) in args.as_object().into_iter().flatten() {
                if key != browser::REASON_ARG {
                    shown.insert(key.clone(), value.clone());
                }
            }
            request["args"] = shown.into();
            request["title"] = "Use your browser".into();
            request["reason"] = reason.into();
            request["browser"] = browser::CHROME.into();
        }
        if let Some(found) = &info.verdict {
            request["rule"] = found.rule.clone().into();
        }
        self.wait_for_approval(session_id, id, request).await
    }

    async fn wait_for_approval(&self, session_id: &str, id: String, request: Value) -> Result<bool, ToolError> {
        let (sender, reply) = oneshot::channel();
        self.state().approvals.insert(
            id.clone(),
            PendingApproval { session_id: session_id.to_owned(), reply: sender, request: request.clone() },
        );
        let mut waiting = Waiting { runtime: self, id, session_id: session_id.to_owned(), reply, answered: false };
        self.bus
            .publish("permission.asked", request, Publish::session(session_id))
            .map_err(|error| ToolError::new(error.to_string()))?;
        let Ok(allowed) = (&mut waiting.reply).await else {
            return Ok(false); // dropped unanswered (shutdown): denied, and announced as cancelled
        };
        waiting.answered = true;
        let note = self
            .state()
            .approvals
            .get(&waiting.id)
            .and_then(|entry| truthy_text(entry.request.get("note")).map(str::to_owned));
        match note {
            Some(note) if !allowed => Err(ToolError::new(format!("the user declined this tool call: {note}"))),
            _ => Ok(allowed),
        }
    }

    /// An ACP permission request: prompt unless the user already granted this exact payload.
    ///
    /// The ACP payload is untrusted. Permission rules, the auto-approved names and the session's allow policy
    /// are deliberately not consulted: they would let the CLI's claimed tool name or arguments skip the user's
    /// approval card. A session grant is keyed by the full tool name and argument payload, so "Allow for
    /// session" cannot cover a different command.
    pub async fn approve_external(&self, session_id: &str, call: &ToolCall, args: &Value) -> bool {
        if !matches!(self.stored_session(session_id), Ok(Some(_))) {
            return false;
        }
        let permission = call.raw.as_ref().map_or(&Value::Null, |raw| &raw["permission"]);
        let allow_once = permission["options"].as_array().is_some_and(|options| {
            options.iter().any(|option| option["kind"] == "allow_once" && truthy_text(option.get("optionId")).is_some())
        });
        if !allow_once {
            // Do not show a card whose allow answer cannot be honored.
            return false;
        }
        let canonical = py_dumps(&json!({"tool": call.name, "args": args}), &PyOptions::compact().sorted());
        let digest: String = Sha256::digest(canonical.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
        let grant = format!("acp:{digest}");
        if self.has_grant(session_id, &grant) {
            return true;
        }
        let clean = |text: &str, limit| clip(&nx_workers::base::diagnostic_text(text.as_bytes()), limit);
        let name = clean(if call.name.is_empty() { "tool" } else { &call.name }, 80);
        let name = if name.is_empty() { "tool".to_owned() } else { name };
        let title = truthy_text(permission["toolCall"].get("title")).map(|title| clean(title, 120));
        let label = match title {
            Some(title) if !title.is_empty() && title != name => format!("{name} — {title}"),
            _ => name,
        };
        let call_id = clean(&call.id, 200);
        let call_id = if call_id.is_empty() { nx_base::ids::new_id("acp") } else { call_id };
        let mut display =
            if args.is_object() { external_display(args, 0) } else { json!({"args": external_display(args, 0)}) };
        let rendered = py_dumps(&display, &PyOptions::default().unicode());
        if rendered.chars().count() > 8000 {
            display = json!({"clipped": clip(&rendered, 8000)});
        }
        let id = nx_base::ids::new_id("per");
        let request = json!({"id": id, "session_id": session_id, "tool": format!("Antigravity · {label}"),
                             "call_id": call_id, "args": display, "grant": grant, "external": "agy"});
        self.wait_for_approval(session_id, id, request).await.unwrap_or(false)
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

    /// Close whatever a finished turn left waiting, so clients and retention do not treat it as pending forever.
    pub(crate) fn cancel_approvals(&self, session_id: &str) {
        let cancelled: Vec<(String, PendingApproval)> = {
            let mut state = self.state();
            let ids: Vec<String> = state
                .approvals
                .iter()
                .filter(|(_, entry)| entry.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| state.approvals.shift_remove(&id).map(|entry| (id, entry))).collect()
        };
        for (id, entry) in cancelled {
            if entry.reply.is_closed() {
                continue; // already answered
            }
            self.publish_logged(
                "permission.replied",
                json!({"id": id, "session_id": session_id, "allow": false, "outcome": "cancelled",
                       "reason": "the turn ended before this approval was answered"}),
                session_id,
            );
            // Delivering a refusal tells the waiter that this has been announced.
            let _ = entry.reply.send(false);
        }
    }

    /// What "allow for this session" covers: the tool, except bash, which is the exact command (K7).
    ///
    /// An MCP call is granted for its exact `server/tool` target. The qualified permission name normalizes both
    /// parts, so distinct targets can share it; using that name as the grant key would let a grant for one
    /// target silently cover another.
    pub fn grant_key(name: &str, tool: &str, args: &Value) -> String {
        if tool == nx_mcp::MCP_CALL
            && let Some(target) = truthy_text(args.get("tool"))
        {
            return format!("mcp: {target}");
        }
        if tool == "bash" {
            return match args["command"].as_str() {
                Some(command) => format!("bash: {command}"),
                None => "bash".to_owned(),
            };
        }
        if browser::BROWSER_TOOLS.contains(&tool) && args[browser::BROWSER_ARG] == browser::CHROME {
            return browser::CHROME_GRANT.to_owned(); // Chrome only: never covers the Nexus browser or other tools
        }
        name.to_owned()
    }

    pub fn session_grants(&self, session_id: &str) -> Vec<String> {
        let mut grants: Vec<String> = self.state().grants.get(session_id).into_iter().flatten().cloned().collect();
        grants.sort();
        grants
    }

    pub fn clear_grants(&self, session_id: &str) {
        let had = self.state().grants.remove(session_id).is_some_and(|grants| grants.contains(browser::CHROME_GRANT));
        if had {
            self.publish_browser(session_id);
        }
        self.publish_logged("permission.grants_cleared", json!({"session_id": session_id}), session_id);
    }

    /// Answer an approval. `scope: "session"` (allow only) also grants the same call for the rest of the
    /// session; `note` (deny only) goes to the model with the refusal.
    pub fn reply(
        &self,
        session_id: &str,
        approval_id: &str,
        allow: bool,
        options: ReplyOptions,
    ) -> Result<(), CoreError> {
        let ReplyOptions { scope, note, via, heard } = options;
        let note = note.trim();
        let mut event = json!({"id": approval_id, "session_id": session_id,
                               "outcome": if allow { "allowed" } else { "denied" }, "allow": allow});
        let (sender, chrome) = {
            let mut state = self.state();
            let Some(entry) = state.approvals.get_mut(approval_id).filter(|entry| entry.session_id == session_id)
            else {
                return Err(CoreError::NotFound(format!("no pending permission {approval_id}")));
            };
            if entry.reply.is_closed() {
                return Err(CoreError::conflict(format!("permission {approval_id} was already resolved")));
            }
            let invalid = |message: &str| Err(CoreError::Invalid(message.to_owned()));
            if scope != "once" && scope != "session" {
                return invalid("scope must be 'once' or 'session'");
            }
            let remember = scope == "session";
            if remember && !allow {
                return invalid("only an allow can be for the session");
            }
            if remember && entry.request["grantable"] == false {
                return invalid("this answer cannot be remembered for the session");
            }
            if !note.is_empty() && allow {
                return invalid("a note goes with a deny");
            }
            if let Some(origin) = via.filter(|origin| !origin.is_empty()) {
                event["origin"] = origin.into(); // "manager": an act on the user's spoken word
                if let Some(heard) = heard.filter(|heard| !heard.is_empty()) {
                    event["heard"] = heard.chars().take(500).collect::<String>().into();
                }
            }
            let grant = entry.request["grant"].as_str().map(str::to_owned);
            if !note.is_empty() {
                entry.request["note"] = note.into();
            }
            // A closed placeholder stays behind, so a second reply reads as already resolved.
            let sender = std::mem::replace(&mut entry.reply, oneshot::channel().0);
            let mut chrome = false;
            if remember && let Some(grant) = grant {
                event["scope"] = "session".into();
                event["grant"] = grant.clone().into();
                chrome = grant == browser::CHROME_GRANT;
                state.grants.entry(session_id.to_owned()).or_default().insert(grant);
            }
            (sender, chrome)
        };
        if chrome {
            self.publish_browser(session_id);
        }
        if !note.is_empty() {
            event["note"] = note.into();
        }
        let published = self.bus.publish("permission.replied", event, Publish::session(session_id));
        // The waiter may have gone meanwhile; the answer is recorded either way.
        let _ = sender.send(allow && published.is_ok());
        published.map(|_| ()).map_err(|error| CoreError::Internal(error.to_string()))
    }
}
