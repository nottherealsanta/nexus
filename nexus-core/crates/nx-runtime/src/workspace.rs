//! Workspace-control activation, ported from `runtime.py`.

use serde_json::{Value, json};

use nx_types::{CoreError, Session};

use crate::Runtime;

const CHANGE_DIRECTORY: &str = "change_session_directory";
const WORKTREE: &str = "worktree";
const WORKSPACE_TOOLS: [&str; 2] = [CHANGE_DIRECTORY, WORKTREE];

fn tool_definition(name: &str) -> Value {
    match name {
        CHANGE_DIRECTORY => json!({
            "name": CHANGE_DIRECTORY,
            "description": "Move this session's working directory to an existing directory. Subsequent tool and model calls resolve from the new directory, and that directory's AGENTS.md arrives as forward context. It does not create a worktree or move files, and it never rewrites the frozen system prompt.",
            "parameters": {
                "type": "object",
                "properties": {
                    "directory": {
                        "type": "string",
                        "description": "An existing directory: absolute, or relative to the current session directory."
                    }
                },
                "required": ["directory"],
                "additionalProperties": false
            }
        }),
        WORKTREE => json!({
            "name": WORKTREE,
            "description": "List, create or delete Git worktrees for this session's repository. create returns the worktree path and leaves the session directory unchanged; call change_session_directory to work there. delete refuses the main checkout, dirty worktrees and worktrees used by any session, and never deletes a branch.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "create", "delete"]},
                    "path": {"type": "string", "description": "Absolute or relative to main checkout. create defaults to ../<repo>-<branch>; delete requires path."},
                    "branch": {"type": "string", "description": "create: reuse this branch, or create it if it does not exist."},
                    "base": {"type": "string", "description": "create: commit or branch to start a new branch from (default HEAD)."}
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
        _ => Value::Null,
    }
}

fn enabled_tools(snapshot: &Value) -> Vec<String> {
    snapshot
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn definition_text(name: &str) -> String {
    let definition = tool_definition(name);
    let description = definition["description"].as_str().unwrap_or_default();
    let parameters = serde_json::to_string_pretty(&definition["parameters"]).unwrap_or_else(|_| "{}".into());
    format!("### `{name}`\n{description}\nParameters:\n{parameters}")
}

fn activation_text(enabled: &[String]) -> String {
    let available: Vec<&str> = WORKSPACE_TOOLS
        .into_iter()
        .filter(|name| enabled.iter().any(|enabled| enabled == name))
        .collect();
    let disabled: Vec<&str> = WORKSPACE_TOOLS
        .into_iter()
        .filter(|name| !available.contains(name))
        .collect();
    let mut text = format!(
        "[Nexus notice: workspace control tools activated]\nEnabled control tools below are callable in the next request. Activation changes no directory and asks for no approval.\n\n{}",
        available.iter().map(|name| definition_text(name)).collect::<Vec<_>>().join("\n\n")
    );
    if !disabled.is_empty() {
        text.push_str(&format!("\nSwitched off and unavailable: {}.", disabled.join(", ")));
    }
    text
}

fn already_active_text(enabled: &[String]) -> String {
    let available: Vec<&str> = WORKSPACE_TOOLS
        .into_iter()
        .filter(|name| enabled.iter().any(|enabled| enabled == name))
        .collect();
    format!(
        "[Nexus notice: workspace control tools already active]\nNothing changed. Currently enabled: {}.",
        if available.is_empty() { "none".to_owned() } else { available.join(", ") }
    )
}

fn sync_workspace_definitions(snapshot: &mut Value, names: &[String]) {
    let Some(definitions) = snapshot.get_mut("tool_definitions").and_then(Value::as_object_mut) else {
        return;
    };
    for name in WORKSPACE_TOOLS {
        if names.iter().any(|enabled| enabled == name) && !definitions.contains_key(name) {
            definitions.insert(name.to_owned(), tool_definition(name));
        }
    }
}

impl Runtime {
    /// Make `change_session_directory` and `worktree` available; idempotent per session.
    ///
    /// Workspace tools are appended to the frozen snapshot, not rebuilt from the live registry, so
    /// activation preserves the existing request prefix and affects the next model request only.
    pub async fn activate_workspace_tools(
        &self,
        session_id: &str,
        source: &str,
    ) -> Result<String, CoreError> {
        let session = self.session(session_id)?;
        let mut snapshot = self.snapshot_for(&session).await?;
        let workspace = snapshot
            .get("workspace")
            .cloned()
            .unwrap_or_else(|| json!({"entry": false, "activated": false}));
        let activated = workspace.get("activated").and_then(Value::as_bool).unwrap_or(false);
        let mut names = enabled_tools(&snapshot);
        if activated {
            return Ok(already_active_text(&names));
        }
        if source != "tool" {
            return Err(CoreError::Internal(
                "workspace activation from a non-tool source requires forward-notice support".into(),
            ));
        }

        let mut workspace = workspace;
        workspace["activated"] = Value::Bool(true);
        snapshot["workspace"] = workspace.clone();
        for name in WORKSPACE_TOOLS {
            if !names.iter().any(|enabled| enabled == name) {
                names.push(name.to_owned());
            }
        }
        snapshot["tools"] = Value::Array(names.iter().cloned().map(Value::String).collect());
        sync_workspace_definitions(&mut snapshot, &names);
        self.store.w.set_snapshot(session_id.to_owned(), snapshot).await?;

        self.bus.publish(
            "session.workspace_tools",
            json!({
                "active": true,
                "entry": workspace.get("entry").and_then(Value::as_bool).unwrap_or(false),
                "tools": WORKSPACE_TOOLS,
            }),
            Some(session_id),
        );
        let text = activation_text(&names);
        self.bus.publish("session.updated", self.session_json(&session, None), Some(session_id));
        Ok(text)
    }
}
