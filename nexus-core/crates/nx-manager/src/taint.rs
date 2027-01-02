//! Conversation taint: a General agent's conversation is tainted once it has received text from outside.
//!
//! Core decides this from what was delivered, never from the model. The mark lasts for the life of the
//! conversation and is stored in the existing preference table, so it survives a restart without a migration.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use crate::service::ManagerService;

static MEMORY_MARK: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn memory_tainted(episode_id: &str) -> bool {
    MEMORY_MARK.lock().unwrap_or_else(|e| e.into_inner()).contains(episode_id)
}

fn remember_in_memory(episode_id: &str) {
    MEMORY_MARK.lock().unwrap_or_else(|e| e.into_inner()).insert(episode_id.to_owned());
}

/// Tools whose result never carries text from outside a General agent's conversation. Everything not listed
/// here taints, including unknown tools. `ask_agent` is separate: it taints only when the answer came from a
/// tainted conversation, which Core knows from that conversation's own mark.
pub const NON_TAINTING_TOOLS: &[&str] = &[
    "remember",
    "forget",
    "routine",
    // Marks the conversation itself when what it found stands in one that holds outside text.
    "search_conversations",
    "read_soul",
    "edit_soul",
    "run_confirmed",
    "skill",
    "report_progress",
    "write",
    "edit",
    "patch",
    "bash_kill",
    "start_session",
    "send_to_session",
    "answer_question",
    "decide_approval",
    "answer_report",
    "interrupt_session",
    "archive_session",
    "unarchive_session",
    "start_recording",
    "show",
    "clear_stage",
    "navigate",
    "open_website",
    "open_project",
    "open_session",
    "weather",
];

/// Whether a result of `tool` taints the conversation that received it. `ask_agent` is decided by the answer:
/// `ask_agent_result_taints`.
pub fn tool_taints(tool: &str) -> bool {
    if tool == "ask_agent" {
        return false;
    }
    !NON_TAINTING_TOOLS.contains(&tool)
}

fn key(episode_id: &str) -> String {
    format!("manager.tainted.{episode_id}")
}

/// Whether this conversation has received text from outside. A failed read fails closed; a mark kept in
/// memory after a failed write lasts for the life of the process.
pub fn episode_tainted(svc: &ManagerService, episode_id: &str) -> bool {
    if memory_tainted(episode_id) {
        return true;
    }
    match svc.store.db().preference(&key(episode_id)) {
        Ok(Some(value)) => value == "1",
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(episode_id, %error, "could not read the taint mark; treating the conversation as tainted");
            remember_in_memory(episode_id);
            true
        }
    }
}

/// Mark a conversation as tainted for the rest of its life. Idempotent and durable; a failed write keeps
/// the mark in memory and logs a warning.
pub fn mark_episode_tainted(svc: &ManagerService, episode_id: &str) {
    if episode_id.is_empty() {
        return;
    }
    remember_in_memory(episode_id);
    let already = matches!(svc.store.db().preference(&key(episode_id)), Ok(Some(value)) if value == "1");
    if !already && let Err(error) = svc.store.db().set_preference(&key(episode_id), Some("1")) {
        tracing::warn!(episode_id, %error, "could not write the taint mark; keeping it in memory");
    }
}

/// Whether the target's toolboxes include one that can act on the computer, coding sessions or connections.
pub fn privileged_target(toolboxes: &[String]) -> bool {
    toolboxes.iter().any(|toolbox| matches!(toolbox.as_str(), "computer" | "sessions" | "connections"))
}

/// A rollover recap from a tainted conversation taints the next conversation.
pub fn carry_taint_on_rollover(svc: &ManagerService, from: Option<&str>, to: &str) {
    if let Some(from) = from
        && episode_tainted(svc, from)
    {
        mark_episode_tainted(svc, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tool definition an agent can see is classified: either listed as non-tainting or treated as
    /// tainting. Unknown tools taint.
    #[test]
    fn every_tool_definition_is_classified() {
        let mut names: Vec<String> = Vec::new();
        for definition in crate::definitions::definitions() {
            if let Some(name) = definition.get("name").and_then(serde_json::Value::as_str) {
                names.push(name.to_owned());
            }
        }
        for definition in crate::tools::mcp_definitions("") {
            if let Some(name) = definition.get("name").and_then(serde_json::Value::as_str) {
                names.push(name.to_owned());
            }
        }
        names.sort();
        names.dedup();
        assert!(names.contains(&"ask_agent".to_owned()));
        for name in &names {
            if name == "ask_agent" {
                assert!(!tool_taints(name), "ask_agent is decided by the answer's source");
                continue;
            }
            let expected = !NON_TAINTING_TOOLS.contains(&name.as_str());
            assert_eq!(tool_taints(name), expected, "tool {name} classification");
        }
        assert!(tool_taints("some_unknown_tool"), "unknown tools must taint");
        assert!(!tool_taints("remember"));
        assert!(!tool_taints("weather"));
        assert!(tool_taints("web_fetch"));
        assert!(tool_taints("read_session"));
        assert!(!tool_taints("search_conversations"), "decided by the conversations it found");
        assert!(tool_taints("mcp_call"));
    }
}
