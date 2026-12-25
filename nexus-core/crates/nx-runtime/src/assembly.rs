//! Prompt-cache lifecycle decisions and frozen agent-assembly checks ported from `runtime.py`.
//!
//! The cache warmer's provider-facing refresh and the concrete tool runners are owned by the
//! runtime's other sections. Keep the decisions here independent so they can be shared by those
//! sections without rebuilding the session's frozen prompt or definitions per turn.

use std::collections::{HashMap, HashSet};

/// Whether a previously armed warmer should run while the session is idle.
///
/// Warm only while the turn is blocked in a tool, or it ended with children that will notify it.
pub fn cache_should_wait(blocked: bool, turn_active: bool, notifying_child: bool) -> bool {
    blocked || (!turn_active && notifying_child)
}

/// Validate that a session's frozen snapshot has a definition for each effective tool.
///
/// Definitions are frozen with the session; silently reconstructing a missing definition would
/// change the request prefix and invalidate provider-side prompt caching.
pub fn validate_tool_definitions(
    names: &[String],
    definitions: &HashMap<String, serde_json::Value>,
) -> Result<(), String> {
    let missing: Vec<&str> = names
        .iter()
        .filter(|name| !definitions.contains_key(name.as_str()))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "session snapshot is missing definitions for: {}; switch the agent or clear the tool switch that re-enabled them",
            missing.join(", ")
        ))
    }
}

/// Validate that this build can execute every effective frozen tool.
///
/// Tools supplied by the kernel, control plane, skill, MCP, or session-frozen extensions are
/// executable even when they are not in the ordinary runtime registry.
pub fn validate_tool_executors(
    names: &[String],
    registry: &HashSet<String>,
    control_tools: &HashSet<String>,
    frozen_extensions: &HashSet<String>,
    has_code_kernel: bool,
    skill_tool: &str,
    mcp_tools: &[String],
) -> Result<(), String> {
    let missing: Vec<&str> = names
        .iter()
        .filter(|name| {
            !registry.contains(name.as_str())
                && !control_tools.contains(name.as_str())
                && name.as_str() != "code"
                && name.as_str() != skill_tool
                && !mcp_tools.iter().any(|tool| tool == name.as_str())
                && !frozen_extensions.contains(name.as_str())
        })
        .map(String::as_str)
        .collect();
    // The built-in `code` tool is recognized by the frozen snapshot even when its kernel is
    // unavailable; its runner reports that execution failure at call time.
    let _ = has_code_kernel;
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "session snapshot needs tools this Nexus build cannot execute: {}; start a new session or switch the agent",
            missing.join(", ")
        ))
    }
}
