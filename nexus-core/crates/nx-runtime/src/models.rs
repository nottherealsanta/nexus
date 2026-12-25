//! Session JSON, busy state, and model resolution ported from `runtime.py`.

use serde_json::{Value, json};

use nx_types::Session;

/// Split a model reference into its provider and model id without changing either part.
/// References without a slash have an empty model id; callers decide whether that is valid.
pub fn parse_model_ref(reference: &str) -> (&str, &str) {
    reference.split_once('/').unwrap_or((reference, ""))
}

/// Resolve the model selected for a session, preserving Python's source labels.
/// Agent model applies only when the session has none; child sessions then inherit their parent.
pub fn resolve_model(session_model: &str, agent_model: &str, parent_model: Option<&str>) -> (String, String) {
    if !session_model.is_empty() {
        return (session_model.to_owned(), "session".to_owned());
    }
    if !agent_model.is_empty() {
        return (agent_model.to_owned(), "agent".to_owned());
    }
    if let Some(model) = parent_model.filter(|model| !model.is_empty()) {
        return (model.to_owned(), "parent".to_owned());
    }
    (String::new(), "none".to_owned())
}

/// Resolve reasoning effort and its source for the next turn.
pub fn resolve_effort(
    session_effort: Option<&str>,
    model_effort: Option<&str>,
    agent_effort: Option<&str>,
) -> (Option<String>, String) {
    if let Some(effort) = session_effort.filter(|effort| !effort.is_empty()) {
        return (Some(effort.to_owned()), "session".to_owned());
    }
    if let Some(effort) = model_effort.filter(|effort| !effort.is_empty()) {
        return (Some(effort.to_owned()), "config".to_owned());
    }
    match agent_effort.filter(|effort| !effort.is_empty()) {
        Some(effort) => (Some(effort.to_owned()), "agent".to_owned()),
        None => (None, "provider".to_owned()),
    }
}

/// Wire-compatible base fields for a session before snapshot/worker/service enrichments.
/// The order follows the Python literal in `Runtime.session_json`.
pub fn session_json_fields(
    session: &Session,
    model: &str,
    model_source: &str,
    effort: Option<&str>,
    effort_source: &str,
    busy: bool,
) -> Value {
    json!({
        "id": session.id,
        "project_id": session.project_id,
        "directory": session.directory,
        "title": session.title,
        "agent": session.agent,
        "kind": session.kind,
        "parent_id": session.parent_id,
        "parent_call_id": session.parent_call_id,
        "launched_by": session.launched_by,
        "automation": null,
        "fork": session.fork_info(),
        "worker": null,
        "children": [],
        "model": model,
        "model_source": model_source,
        "effort": effort,
        "effort_source": effort_source,
        "tools": [],
        "disabled_tools": session.disabled(),
        "snapshot": null,
        "skills": [],
        "mcp": [],
        "workspace": {"entry": false, "active": false},
        "starting_directory": session.directory,
        "worktree_request": null,
        "directory_changed": false,
        "directory_change": null,
        "permission": session.permission,
        "status": if busy { "busy" } else { "idle" },
        "handing_off": false,
        "handoff": null,
        "stopped_handoffs": [],
        "archived": session.archived != 0,
        "revision": session.revision,
        "state": null,
        "continued_from": session.continued_from,
        "continued_to": null,
        "carried_to": session.carried_to,
        "created": session.created,
        "updated": session.updated,
        "last_user_message_at": session.last_user_message_at,
        "run_started_at": session.run_started_at,
        "attention": null
    })
}

/// Whether a session or any of its descendants has an active turn.
pub fn session_busy(
    session_id: &str,
    active_sessions: &[String],
    child_links: &std::collections::HashMap<String, Vec<String>>,
) -> bool {
    let mut pending = vec![session_id.to_owned()];
    let mut seen = std::collections::HashSet::new();
    while let Some(current) = pending.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        if active_sessions.iter().any(|id| id == &current) {
            return true;
        }
        if let Some(children) = child_links.get(&current) {
            pending.extend(children.iter().cloned());
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_reference_parsing_and_resolution() {
        assert_eq!(parse_model_ref("provider/model/name"), ("provider", "model/name"));
        assert_eq!(resolve_model("", "", Some("parent/model")), ("parent/model".into(), "parent".into()));
        assert_eq!(resolve_model("session/model", "agent/model", None), ("session/model".into(), "session".into()));
    }

    #[test]
    fn effort_resolution_keeps_source() {
        assert_eq!(resolve_effort(None, None, None), (None, "provider".into()));
        assert_eq!(resolve_effort(None, Some("high"), Some("low")), (Some("high".into()), "config".into()));
    }

    #[test]
    fn busy_walk_handles_cycles() {
        let links = std::collections::HashMap::from([
            ("root".to_owned(), vec!["child".to_owned()]),
            ("child".to_owned(), vec!["root".to_owned()]),
        ]);
        assert!(session_busy("root", &["child".into()], &links));
        assert!(!session_busy("root", &[], &links));
    }
}
