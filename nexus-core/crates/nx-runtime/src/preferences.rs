//! Remembered model, effort, and agent preferences ported from `runtime.py`.

use nx_store::{Result as StoreResult, Store};

/// Global last-selected model preference.
pub const LAST_MODEL: &str = "model.last";
/// Global last-selected root agent preference.
pub const LAST_AGENT: &str = "agent.last";

pub fn agent_model_key(agent: &str) -> String {
    format!("model.agent.{agent}")
}

pub fn agent_effort_key(agent: &str) -> String {
    format!("effort.agent.{agent}")
}

pub fn model_effort_key(reference: &str) -> String {
    format!("effort.model.{reference}")
}

/// Model and source a new root session uses when no explicit model was chosen.
pub fn remembered_model(store: &Store, agent: Option<&str>) -> StoreResult<(String, String)> {
    if let Some(agent) = agent {
        if let Some(reference) = store.preference(&agent_model_key(agent))? {
            if !reference.is_empty() {
                return Ok((reference, "agent".to_owned()));
            }
        }
    }
    if let Some(reference) = store.preference(LAST_MODEL)? {
        if !reference.is_empty() {
            return Ok((reference, "last".to_owned()));
        }
    }
    Ok((String::new(), "none".to_owned()))
}

/// Resolve the remembered effort in model, agent, then global precedence order.
pub fn remembered_effort(store: &Store, agent: Option<&str>, model: Option<&str>) -> StoreResult<Option<String>> {
    if let Some(model) = model {
        if let Some(value) = store.preference(&model_effort_key(model))? {
            return Ok(Some(value));
        }
    }
    if let Some(agent) = agent {
        if let Some(value) = store.preference(&agent_effort_key(agent))? {
            return Ok(Some(value));
        }
    }
    store.preference("effort.last")
}

/// Record an explicit effort selection for global, agent, and (when provided) model scopes.
pub fn remember_effort(store: &Store, agent: &str, effort: &str, model: Option<&str>) -> StoreResult<()> {
    store.set_preference("effort.last", Some(effort))?;
    store.set_preference(&agent_effort_key(agent), Some(effort))?;
    if let Some(model) = model.filter(|model| !model.is_empty()) {
        store.set_preference(&model_effort_key(model), Some(effort))?;
    }
    Ok(())
}

/// The effort last selected with exactly this model, if one is remembered.
pub fn model_effort(store: &Store, reference: &str) -> StoreResult<Option<String>> {
    store.preference(&model_effort_key(reference))
}

/// Record an explicit model selection for global and agent scopes.
pub fn remember_model(store: &Store, agent: &str, reference: &str) -> StoreResult<()> {
    store.set_preference(LAST_MODEL, Some(reference))?;
    store.set_preference(&agent_model_key(agent), Some(reference))?;
    Ok(())
}

/// Record a root-session agent selection; an empty selection does not erase the previous preference.
pub fn remember_agent(store: &Store, agent: &str) -> StoreResult<()> {
    if !agent.is_empty() {
        store.set_preference(LAST_AGENT, Some(agent))?;
    }
    Ok(())
}

/// Choose the remembered agent only when it is currently allowed for a root session.
pub fn resolve_agent(preferred: Option<&str>, allowed: &[String]) -> String {
    preferred.filter(|agent| allowed.iter().any(|candidate| candidate == *agent)).unwrap_or_default().to_owned()
}

/// Return the remembered root-session agent, empty if none was selected or it is unavailable here.
pub fn remembered_agent(store: &Store, allowed: &[String]) -> StoreResult<String> {
    let preferred = store.preference(LAST_AGENT)?;
    Ok(resolve_agent(preferred.as_deref(), allowed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_resolution_requires_root_allowed_agent() {
        let allowed = vec!["default".to_owned(), "reviewer".to_owned()];
        assert_eq!(resolve_agent(Some("reviewer"), &allowed), "reviewer");
        assert_eq!(resolve_agent(Some("child-only"), &allowed), "");
        assert_eq!(resolve_agent(None, &allowed), "");
    }

    #[test]
    fn preference_keys_match_runtime_names() {
        assert_eq!(agent_model_key("reviewer"), "model.agent.reviewer");
        assert_eq!(agent_effort_key("reviewer"), "effort.agent.reviewer");
        assert_eq!(model_effort_key("vendor/model"), "effort.model.vendor/model");
        assert_eq!(LAST_AGENT, "agent.last");
        assert_eq!(LAST_MODEL, "model.last");
    }
}
