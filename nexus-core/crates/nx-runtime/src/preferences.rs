//! Remembered model, effort, and agent preferences.

use crate::Runtime;
use crate::common::{CoreResult, invalid};

pub const LAST_MODEL: &str = "model.last";
pub const LAST_AGENT: &str = "agent.last";
const LAST_EFFORT: &str = "effort.last";

fn agent_model_key(agent: &str) -> String {
    format!("model.agent.{agent}")
}

fn agent_effort_key(agent: &str) -> String {
    format!("effort.agent.{agent}")
}

fn model_effort_key(reference: &str) -> String {
    format!("effort.model.{reference}")
}

/// Whether the provider a reference names exists (`provider_for`).
pub(crate) fn check_provider(reference: &str) -> CoreResult<()> {
    let (provider, _) = nx_llm::hub::split_ref(reference).map_err(|e| invalid(e.to_string()))?;
    if matches!(provider.as_str(), "claude-code" | "agy") {
        return Ok(());
    }
    nx_llm::hub::provider_for(reference, &|_| None).map(drop).map_err(|e| invalid(e.to_string()))
}

impl Runtime {
    fn preference(&self, name: &str) -> CoreResult<Option<String>> {
        self.read_db(|db| db.preference(name))
    }

    fn set_preference(&self, name: &str, value: &str) -> CoreResult<()> {
        self.write_db(|db| db.set_preference(name, Some(value)))
    }

    /// `(ref, source)` a new root session starts with when nothing names a model.
    ///
    /// The model last selected for this agent in any project (`"agent"`), else the model last selected anywhere
    /// (`"last"`), else none (`""`). A remembered ref is never replaced by another: if its provider is signed out
    /// the client says so and asks for a new choice.
    pub fn remembered_model(&self, agent: Option<&str>) -> CoreResult<(String, &'static str)> {
        if let Some(agent) = agent.filter(|a| !a.is_empty())
            && let Some(reference) = self.preference(&agent_model_key(agent))?.filter(|r| !r.is_empty())
        {
            return Ok((reference, "agent"));
        }
        if let Some(reference) = self.preference(LAST_MODEL)?.filter(|r| !r.is_empty()) {
            return Ok((reference, "last"));
        }
        Ok((String::new(), "none"))
    }

    /// The effort last selected for this model, else for this agent, else anywhere; `None` when never chosen.
    pub fn remembered_effort(&self, agent: Option<&str>, model: Option<&str>) -> CoreResult<Option<String>> {
        let mut keys = Vec::new();
        keys.extend(model.filter(|m| !m.is_empty()).map(model_effort_key));
        keys.extend(agent.filter(|a| !a.is_empty()).map(agent_effort_key));
        keys.push(LAST_EFFORT.to_owned());
        for key in keys {
            if let Some(value) = self.preference(&key)? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// Record an explicit effort selection: the last anywhere, for this agent and for this model.
    pub fn remember_effort(&self, agent: &str, effort: &str, model: Option<&str>) -> CoreResult<()> {
        self.set_preference(LAST_EFFORT, effort)?;
        self.set_preference(&agent_effort_key(agent), effort)?;
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            self.set_preference(&model_effort_key(model), effort)?;
        }
        Ok(())
    }

    /// The effort last selected with exactly this model, if any.
    pub fn model_effort(&self, reference: &str) -> CoreResult<Option<String>> {
        self.preference(&model_effort_key(reference))
    }

    /// Record an explicit selection: the last model anywhere and the last for this agent.
    pub fn remember_model(&self, agent: &str, reference: &str) -> CoreResult<()> {
        Self::guard_worker_model(reference, false)?;
        check_provider(reference)?;
        self.set_preference(LAST_MODEL, reference)?;
        self.set_preference(&agent_model_key(agent), reference)
    }

    /// Record an explicit root-session agent selection: what the next new-session draft starts with.
    pub fn remember_agent(&self, agent: &str) -> CoreResult<()> {
        if agent.is_empty() {
            return Ok(());
        }
        self.set_preference(LAST_AGENT, agent)
    }

    /// The agent last selected for a root session, or `""` when none was or it cannot run a root session here.
    pub fn remembered_agent(&self, project_path: Option<&str>) -> CoreResult<String> {
        let agent = self.preference(LAST_AGENT)?.unwrap_or_default();
        let found = self.agents(project_path)?;
        Ok(if found.allowed(false).iter().any(|a| a.name == agent) { agent } else { String::new() })
    }
}
