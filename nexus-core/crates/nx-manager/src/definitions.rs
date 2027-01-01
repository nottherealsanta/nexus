//! The Manager tool catalog: the Manager's own tools plus the ordinary workspace tools frozen into a new
//! episode, with the skills that were available when it started.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};

static DEFINITIONS: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("definitions.json")).unwrap_or_else(|_| Vec::new()));

/// The ordinary session tools the Manager shares with ordinary sessions, in the same schemas.
pub const WORKSPACE_TOOLS: [&str; 10] = [
    "read", "grep", "glob", "bash", "bash_output", "bash_kill", "edit", "patch", "write", "code",
];

/// The catalog for one episode's frozen prefix: the Manager's tools, the ordinary workspace tools and the
/// global skills available when the episode starts.
pub fn definitions_for(skills: &Map<String, Value>) -> Vec<Value> {
    let mut all = DEFINITIONS.clone();
    for name in WORKSPACE_TOOLS {
        if let Some(spec) = nx_tools::spec(name) {
            all.push(json!({"name": spec.name, "description": spec.description, "parameters": spec.parameters}));
        }
    }
    all.push(nx_tools::skills::definition(skills));
    all
}

/// The catalog with the user's global skills as they are now.
pub fn definitions() -> Vec<Value> {
    let found = nx_tools::skills::discover(None);
    let items = nx_tools::skills::records(&found, &[]);
    definitions_for(&items)
}

/// The catalog for one General agent: only the tools of its toolboxes, the basics and Nex's voice tools, in the
/// same order.
pub fn definitions_for_agent(skills: &Map<String, Value>, agent_id: &str, toolboxes: &[String]) -> Vec<Value> {
    definitions_for(skills)
        .into_iter()
        .filter(|definition| {
            definition
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| crate::toolboxes::allows(agent_id, toolboxes, name))
        })
        .collect()
}
