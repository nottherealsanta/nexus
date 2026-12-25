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

impl crate::Runtime {
    /// Return the per-session warmer, creating it on first use.
    pub(crate) fn _cache_warmer(
        &self,
        session_id: &str,
    ) -> std::sync::Arc<nx_llm::cache_warmer::CacheWarmer> {
        self.state()
            .warmers
            .entry(session_id.to_owned())
            .or_insert_with(|| std::sync::Arc::new(nx_llm::cache_warmer::CacheWarmer::default()))
            .clone()
    }

    /// Stop the session's warmer, if one has been created.
    pub(crate) async fn _stop_cache_warmer(&self, session_id: &str) {
        let warmer = self.state().warmers.get(session_id).cloned();
        if let Some(warmer) = warmer {
            warmer.stop().await;
        }
    }

    /// Arm a warmer from the real request's retention policy and dispatch time.
    pub(crate) async fn arm_cache_warmer(
        &self,
        session_id: &str,
        retention: &str,
        refresh: nx_llm::cache_warmer::Refresh,
    ) {
        let warmer = self._cache_warmer(session_id);
        warmer.waiting(false).await;
        let dispatched = warmer.now();
        warmer.arm(retention, dispatched, refresh).await;
    }

    /// Mark whether the turn is blocked inside a tool, then update its warmer.
    pub(crate) async fn block_cache_warmer(&self, session_id: &str, blocked: bool) {
        self.state().cache_blocked.insert(session_id.to_owned(), blocked);
        self._cache_waiting(session_id).await;
    }

    /// Warm only while the turn is blocked in a tool, or it ended with notifying children.
    pub(crate) async fn _cache_waiting(&self, session_id: &str) {
        let (warmer, blocked, turn_active, notifying_child) = {
            let state = self.state();
            (
                state.warmers.get(session_id).cloned(),
                state.cache_blocked.get(session_id).copied().unwrap_or(false),
                state.turns.contains_key(session_id),
                state.notify.values().any(|parent| parent == session_id),
            )
        };
        if let Some(warmer) = warmer {
            warmer
                .waiting(cache_should_wait(blocked, turn_active, notifying_child))
                .await;
        }
    }
}

// Last Python function ported: _cache_waiting.
