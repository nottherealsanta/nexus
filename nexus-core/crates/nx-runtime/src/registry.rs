//! Session tool names and definitions, ported from `runtime.py`'s tool registry.
//!
//! Tool ordering is part of the frozen request prefix: never sort or otherwise normalize these lists.

use std::collections::HashSet;

use serde_json::{Value, json};
use nx_types::{CoreError, ToolSpec};

/// The default task tools, in prompt-prefix order (`nx_tools::default_tools`).
pub const DEFAULT_TOOL_NAMES: &[&str] = &[
    "read", "grep", "glob", "bash", "edit", "patch", "write", "web_search", "web_fetch", "firecrawl",
    "ask", "code",
];
/// Tools granted together with `bash` unless individually switched off.
pub const BASH_JOB_TOOL_NAMES: &[&str] = &["bash_output", "bash_kill"];
pub const RETIRED_TOOL_NAMES: &[&str] = &["ls"];
pub const MCP_TOOL_NAMES: &[&str] = &["mcp_tool_search", "mcp_call"];
pub const SKILL_TOOL_NAME: &str = "skill";
pub const DISABLED_PREFIX: &str = "!";

/// Tools a definition grants; when omitted, grant the default task tools followed by user tools.
pub fn granted_tool_names(granted: Option<&[String]>, extra: &[String]) -> Vec<String> {
    match granted {
        Some(names) => names.to_vec(),
        None => DEFAULT_TOOL_NAMES.iter().map(|n| (*n).to_owned()).chain(extra.iter().cloned()).collect(),
    }
}

/// The names which cannot be disabled as user extensions. The order mirrors `builtin_names`.
pub fn builtin_names(control: &[String], nexus_control: &[String]) -> HashSet<String> {
    DEFAULT_TOOL_NAMES.iter().chain(BASH_JOB_TOOL_NAMES).copied()
        .chain(RETIRED_TOOL_NAMES.iter().copied())
        .chain(control.iter().map(String::as_str))
        .chain(nexus_control.iter().map(String::as_str))
        .chain(["code", SKILL_TOOL_NAME])
        .chain(MCP_TOOL_NAMES.iter().copied())
        .map(str::to_owned).collect()
}

/// Whether a session is a child receiving the restricted sub-agent tool set.
pub fn is_child(parent_id: Option<&str>, fork: bool) -> bool {
    parent_id.is_some() && !fork
}

/// The enabled task and control tool names, preserving the grant's order exactly.
pub fn enabled_tool_names(
    granted: &[String], control: &[String], disabled: &HashSet<String>, child: bool, delegation: bool,
) -> Vec<String> {
    let mut names: Vec<String> = granted.iter().filter(|n| !disabled.contains(*n)).cloned().collect();
    if let Some(mut at) = names.iter().position(|n| n == "bash").map(|i| i + 1) {
        for tool in BASH_JOB_TOOL_NAMES {
            if !names.iter().any(|n| n == tool) && !disabled.contains(*tool) {
                names.insert(at, (*tool).to_owned());
                at += 1;
            }
        }
    }
    for name in ["session", "fork", "automation"] {
        if (!child || delegation) && control.iter().any(|n| n == name) && !disabled.contains(name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// Every tool offered on the next request, including activated workspace and messaging controls.
pub fn enabled_names(
    granted: &[String], control: &[String], disabled: &HashSet<String>, child: bool,
    workspace: Option<&Value>, messaging: Option<&Value>, escalation: bool,
    automation: Option<&Value>, delegation: bool,
) -> Vec<String> {
    let mut names = enabled_tool_names(granted, control, disabled, child, delegation);
    if let Some(automation) = automation {
        names.retain(|n| n != "automation");
        if !child && automation.get("notify").and_then(Value::as_str).unwrap_or("agent") != "off"
            && !disabled.contains("notify") { names.push("notify".into()); }
    }
    let state = workspace.unwrap_or(&Value::Null);
    if state.get("entry").and_then(Value::as_bool).unwrap_or(false) && !disabled.contains("workspace_expose") {
        names.push("workspace_expose".into());
    }
    if state.get("activated").and_then(Value::as_bool).unwrap_or(false) {
        for name in ["workspace_read", "workspace_write", "workspace_search"] {
            if !disabled.contains(name) && !names.iter().any(|n| n == name) { names.push(name.into()); }
        }
    }
    if messaging.and_then(|m| m.get("activated")).and_then(Value::as_bool).unwrap_or(false)
        && (names.iter().any(|n| n == "session") || names.iter().any(|n| n == "fork"))
        && !disabled.contains("message_session") {
        names.push("message_session".into());
        if messaging.and_then(|m| m.get("listing")).and_then(Value::as_bool).unwrap_or(false)
            && !disabled.contains("list_sessions") { names.push("list_sessions".into()); }
        if messaging.and_then(|m| m.get("inspect")).and_then(Value::as_bool).unwrap_or(false)
            && !disabled.contains("inspect_session") { names.push("inspect_session".into()); }
    }
    if child && escalation && !disabled.contains("escalate") { names.push("escalate".into()); }
    names
}

/// Effective request tools from frozen grants plus the current switch set.
pub fn effective_tool_names(
    snapshot: &Value, disabled: &HashSet<String>, child: bool,
) -> Result<Vec<String>, CoreError> {
    let granted = strings(snapshot.get("granted_tools"), "granted_tools")?;
    let control = strings(snapshot.get("control"), "control")?;
    Ok(enabled_names(
        &granted, &control, disabled, child, snapshot.get("workspace"), snapshot.get("messaging"),
        snapshot.get("escalation").and_then(Value::as_bool).unwrap_or(false), snapshot.get("automation"),
        snapshot.get("delegation").and_then(Value::as_bool).unwrap_or(false),
    ))
}

fn strings(value: Option<&Value>, field: &str) -> Result<Vec<String>, CoreError> {
    value.and_then(Value::as_array).ok_or_else(|| CoreError::Internal(format!("snapshot has no {field} list")))?
        .iter().map(|v| v.as_str().map(str::to_owned)
            .ok_or_else(|| CoreError::Internal(format!("snapshot {field} contains a non-string tool name"))))
        .collect()
}

/// A definition's common JSON representation. Dynamic registry providers supply the runtime-specific schemas.
pub fn definition(name: &str, description: &str, parameters: Value) -> Value {
    json!({"name": name, "description": description, "parameters": parameters})
}

/// JSON schema for the `message_session` control tool.
pub fn message_definition() -> Value {
    definition("message_session",
        "Send a message to a sub agent you launched with `session` or `fork`. `mode` says when it arrives: `steer` (default) adds information to work in progress and reaches it before its next model call; `queue` starts a follow-up turn after the current turn finishes; `interrupt` stops its current turn, including any running tool call, and starts a turn with this message first - use it to change direction or when the sub agent is stuck in a long command. An idle sub agent starts a new turn for every mode. Returns at once; the sub agent's answer arrives as a message when it finishes. External-worker sub agents cannot be interrupted; use `queue`.",
        json!({"type":"object","properties":{
            "session":{"type":"string","description":"Id of a sub agent this session launched"},
            "message":{"type":"string","description":"What to tell the sub agent"},
            "mode":{"type":"string","enum":["steer","queue","interrupt"],"default":"steer","description":"steer: add to work in progress; queue: next turn; interrupt: stop the current turn and run this first"}},
            "required":["session","message"],"additionalProperties":false}))
}

/// Rebuild the runtime tool objects and their definitions requires the MCP, browser, workspace, extension and skill
/// managers, which are initialized by their owning runtime sections. Returning an explicit error here avoids silently
/// producing a partial or reordered prompt prefix while those providers are unavailable.
pub fn tool_registry_unavailable() -> Result<Vec<ToolSpec>, CoreError> {
    Err(CoreError::Internal("session tool registry requires MCP, browser, workspace, extension and skill providers".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bash_companions_are_inserted_in_order_and_respect_switches() {
        let granted = vec!["read".into(), "bash".into(), "write".into()];
        let mut disabled = HashSet::new();
        assert_eq!(enabled_tool_names(&granted, &[], &disabled, false, false),
            ["read", "bash", "bash_output", "bash_kill", "write"]);
        disabled.insert("bash_output".into());
        assert_eq!(enabled_tool_names(&granted, &[], &disabled, false, false),
            ["read", "bash", "bash_kill", "write"]);
    }

    #[test]
    fn automation_and_child_controls_follow_snapshot_rules() {
        let base = vec!["read".into(), "session".into()];
        let controls = vec!["session".into(), "fork".into(), "automation".into()];
        let disabled = HashSet::new();
        assert_eq!(enabled_tool_names(&base, &controls, &disabled, true, false), ["read"]);
        let names = enabled_names(&base, &controls, &disabled, false, None, None, false,
            Some(&json!({"notify":"off"})), false);
        assert!(!names.contains(&"automation".into()));
        assert!(!names.contains(&"notify".into()));
    }
}
