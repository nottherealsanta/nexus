//! Workspace control: session-directory moves and worktrees (`workspace.py`).
//!
//! These are control-plane tools, not task tools: they change Nexus state, never files. No permission setting
//! guards them. Legacy activation never asks a question, moves the session or changes its frozen system prompt.

use std::path::{Path, PathBuf};

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Value, json};

pub const EXPOSE: &str = "expose_workspace_tools";
pub const CHANGE_DIRECTORY: &str = "change_session_directory";
pub const WORKTREE: &str = "worktree";
pub const WORKSPACE_TOOLS: [&str; 2] = [CHANGE_DIRECTORY, WORKTREE];
/// Never available inside `code`.
pub const CONTROL_NAMES: [&str; 3] = [EXPOSE, CHANGE_DIRECTORY, WORKTREE];

/// A snapshot-shaped tool definition (name, description, parameters).
pub fn definition(name: &str) -> Option<Value> {
    Some(match name {
        EXPOSE => json!({
            "name": EXPOSE,
            "description": "Make the workspace control tools available: moving this session's working directory, and listing, creating or deleting Git worktrees. Call it when the task needs work in a different directory or a worktree. It adds their definitions to this conversation and to the next request; it does not move the session, change files or ask the user.",
            "parameters": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
        CHANGE_DIRECTORY => json!({
            "name": CHANGE_DIRECTORY,
            "description": "Move this session's working directory to an existing directory. Subsequent tool and model calls resolve from the new directory, and that directory's AGENTS.md arrives as forward context. It does not create a worktree or move files, and it never rewrites the frozen system prompt.",
            "parameters": {
                "type": "object",
                "properties": {
                    "directory": {
                        "type": "string",
                        "description": "An existing directory: absolute, or relative to the current session directory.",
                    },
                },
                "required": ["directory"],
                "additionalProperties": false,
            },
        }),
        WORKTREE => json!({
            "name": WORKTREE,
            "description": "List, create or delete Git worktrees for this session's repository. create returns the worktree path and leaves the session directory unchanged; call change_session_directory to work there. delete refuses the main checkout, dirty worktrees and worktrees used by any session, and never deletes a branch.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "create", "delete"]},
                    "path": {
                        "type": "string",
                        "description": "Absolute or relative to main checkout. create defaults to ../<repo>-<branch>; delete requires path.",
                    },
                    "branch": {
                        "type": "string",
                        "description": "create: reuse this branch, or create it if it does not exist.",
                    },
                    "base": {
                        "type": "string",
                        "description": "create: commit or branch to start a new branch from (default HEAD).",
                    },
                },
                "required": ["action"],
                "additionalProperties": false,
            },
        }),
        _ => return None,
    })
}

fn enabled_tools(enabled: Option<&[String]>) -> (Vec<&'static str>, Vec<&'static str>) {
    WORKSPACE_TOOLS.iter().partition(|name| enabled.is_none_or(|e| e.iter().any(|n| n == *name)))
}

fn render_definition(name: &str) -> String {
    let item = definition(name).unwrap_or_default();
    let options = PyOptions::default().sorted().indented(2);
    format!(
        "### `{name}`\n{}\nParameters:\n{}",
        item["description"].as_str().unwrap_or(""),
        py_dumps(&item["parameters"], &options)
    )
}

/// Resolve a directory argument like `change_session_directory`: expand user, relative to `base`, resolved.
pub fn resolve_directory(directory: &str, base: &str) -> Result<PathBuf, String> {
    if directory.trim().is_empty() {
        return Err("directory must be a non-empty string".into());
    }
    let mut target = nx_base::paths::expand_user(directory);
    if !target.is_absolute() {
        target = Path::new(base).join(target);
    }
    Ok(nx_types::resolve_path(&target))
}

/// The model-visible result of `expose_workspace_tools`.
pub fn activation_text(enabled: Option<&[String]>) -> String {
    let (available, disabled) = enabled_tools(enabled);
    let rendered: Vec<String> = available.iter().map(|name| render_definition(name)).collect();
    let mut text = format!(
        "[Nexus notice: workspace control tools activated]\nEnabled control tools below are callable in the next \
         request. Activation changes no directory and asks for no approval.\n\n{}",
        rendered.join("\n\n")
    );
    if !disabled.is_empty() {
        text += &format!("\nSwitched off and unavailable: {}.", disabled.join(", "));
    }
    text
}

pub fn already_active_text(enabled: Option<&[String]>) -> String {
    let names = enabled_tools(enabled).0.join(", ");
    let names = if names.is_empty() { "none" } else { &names };
    format!("[Nexus notice: workspace control tools already active]\nNothing changed. Currently enabled: {names}.")
}

/// Forward guidance when a client activates the tools without a tool call.
pub fn api_activation_text() -> String {
    activation_text(None)
}

/// The one announcement used by the tool result and by a client-driven move.
pub fn directory_notice(
    previous: &str,
    current: &str,
    git: Option<&Value>,
    instruction_section: &str,
    source: &str,
) -> String {
    let branch = match git {
        None => "not a Git repository",
        Some(git) => git["branch"].as_str().filter(|b| !b.is_empty()).unwrap_or("detached or no branch"),
    };
    let mut lines = vec![
        "[Nexus notice: session directory changed]".to_string(),
        format!("Previous directory: {previous}"),
        format!("Current directory: {current}"),
        format!("Branch: {branch}"),
        "Subsequent model and tool calls resolve paths from the current directory. Earlier messages, the frozen \
         system prompt and the instructions file loaded at session start are unchanged. Project identity is \
         unchanged as well."
            .to_string(),
        instruction_section.to_string(),
    ];
    if source == "tool" {
        lines.insert(
            5,
            "This result is the forward context for the change. The call that made it kept the previous directory, \
             and later calls resolve from the current one."
                .to_string(),
        );
    }
    lines.join("\n\n")
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// The model-visible result of a worktree control call.
pub fn worktree_text(action: &str, data: &Value) -> String {
    let branch_or = |item: &Value, fallback: &str| {
        item["branch"].as_str().filter(|b| !b.is_empty()).unwrap_or(fallback).to_string()
    };
    match action {
        "list" => {
            let mut lines = vec![format!(
                "Git worktrees of {} (main checkout {}):",
                shown(&data["repository"]),
                shown(&data["main"])
            )];
            let items = data["worktrees"].as_array().map(Vec::as_slice).unwrap_or_default();
            for item in items {
                let set = |key: &str| item[key] == true || item[key].as_str().is_some_and(|s| !s.is_empty());
                let mut flags: Vec<&str> =
                    ["main", "detached", "bare", "prunable", "locked"].into_iter().filter(|k| set(k)).collect();
                if item["exists"] == false {
                    flags.push("missing");
                }
                let suffix = if flags.is_empty() { String::new() } else { format!(" [{}]", flags.join(" ")) };
                let state = if item["dirty"] == true {
                    format!("{} uncommitted change(s)", item["changes"].as_u64().unwrap_or(0))
                } else if item["dirty"] == false {
                    "clean".into()
                } else {
                    "status unavailable".into()
                };
                lines.push(format!(
                    "- {}{suffix} · branch {} · {state}",
                    shown(&item["path"]),
                    branch_or(item, "no branch")
                ));
            }
            if items.is_empty() {
                lines.push("- (none)".into());
            }
            lines.join("\n")
        }
        "create" => format!(
            "{} worktree {} on branch {} (repository {}).\nThe session directory is unchanged: {}.",
            if data["reused"] == true { "reused existing" } else { "created" },
            shown(&data["path"]),
            branch_or(data, "(no branch)"),
            shown(&data["repository"]),
            shown(&data["session_directory"])
        ),
        "delete" => format!(
            "deleted worktree {} (branch {}; repository {}).\nThe branch was kept. The session directory is \
             unchanged: {}.",
            shown(&data["path"]),
            branch_or(data, "(no branch)"),
            shown(&data["repository"]),
            shown(&data["session_directory"])
        ),
        _ => data.to_string(),
    }
}
