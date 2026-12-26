//! Agent and model resolution.

use std::ops::Index;

use serde_json::{Value, json};

use nx_config::agents::{self, AgentSet};
use nx_types::{AgentDef, Session};

use crate::Runtime;
use crate::common::{CoreResult, config_values, invalid};

impl Runtime {
    pub fn agents(&self, project_path: Option<&str>) -> CoreResult<AgentSet> {
        agents::load(project_path).map_err(|e| invalid(e.to_string()))
    }

    /// The model a session runs with and where it came from; `""` means none was ever selected.
    ///
    /// A root session's model is stored when it is created, so switching agents keeps it. An agent's own `model`
    /// applies only while the session holds none, and a subagent without either inherits its parent's.
    /// `agent` is the snapshot's agent record.
    pub fn resolve_model(&self, session: &Session, agent: &Value) -> CoreResult<(String, &'static str)> {
        if !session.model.is_empty() {
            return Ok((session.model.clone(), "session"));
        }
        if let Some(model) = agent["model"].as_str().filter(|m| !m.is_empty()) {
            return Ok((model.to_owned(), "agent"));
        }
        if let Some(parent_id) = &session.parent_id
            && let Some(parent) = self.read_db(|db| db.session(parent_id))?
        {
            let snapshot = self.snapshot_for(&parent)?;
            let reference = self.resolve_model(&parent, &snapshot["agent"])?.0;
            if !reference.is_empty() {
                return Ok((reference, "parent"));
            }
        }
        Ok((String::new(), "none"))
    }

    /// The reasoning effort a session runs `reference` with, and where it came from: the session's own, the
    /// `agents.efforts` entry frozen for that model at creation (`config`), the agent file's, else the provider's.
    pub fn resolve_effort<S: for<'a> Index<&'a str, Output = Value>>(
        session: &Session,
        snapshot: &S,
        reference: &str,
    ) -> (Option<String>, &'static str) {
        let filled = |value: Option<&str>| value.filter(|v| !v.is_empty()).map(str::to_owned);
        if let Some(effort) = filled(session.effort.as_deref()) {
            return (Some(effort), "session");
        }
        if let Some(effort) = filled(snapshot["model_efforts"][reference].as_str()) {
            return (Some(effort), "config");
        }
        match filled(snapshot["agent"]["effort"].as_str()) {
            Some(effort) => (Some(effort), "agent"),
            None => (None, "provider"),
        }
    }

    /// A child-capable agent's configured pool and fallbacks, and what a new subagent uses with an empty pool:
    /// the agent file's `model` (`agent`) or the parent session's model (`parent`).
    pub fn subagent_models(&self, spec: &AgentDef, values: Option<&Value>) -> CoreResult<Value> {
        let loaded;
        let values = match values {
            Some(values) => values,
            None => {
                loaded = config_values()?;
                &loaded
            }
        };
        let settings = &values["agents"];
        let entry = |key: &str, empty: Value| settings[key].get(&spec.name).cloned().unwrap_or(empty);
        let effective = match spec.model.as_deref().filter(|m| !m.is_empty()) {
            Some(model) => json!({"model": model, "source": "agent"}),
            None => json!({"model": "", "source": "parent"}),
        };
        Ok(json!({"pool": entry("models", json!([])), "fallbacks": entry("fallbacks", json!([])),
                  "efforts": entry("efforts", json!({})), "effective": effective}))
    }
}
