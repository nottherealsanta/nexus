//! Editing a project's MCP files (`.mcp.json`, `.agents/mcp.json`) from the API.
//!
//! Reading stays in `project` and stays strict. Writing is deliberately narrow: it adds, replaces or
//! removes one named server and leaves every other key as it was. The server is written into the wrapper
//! that already holds it, else `mcpServers` of `.mcp.json`. A file that cannot be read strictly (a
//! symlink, comments, duplicate keys, too large) is never rewritten: the user fixes it first. The file is
//! replaced atomically and keeps its permissions.
//!
//! The files are committed to repositories. Secrets belong in `${env:NAME}` references, and the clients
//! say so.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use nx_base::compat::py_repr;
use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};

use crate::config::validate;
use crate::project::{FILE_NAME, FILE_NAMES, ProjectMcp, WRAPPERS, read, strict_json};

const MASK: &str = nx_config::config::MASK;

#[derive(Debug, thiserror::Error)]
pub enum ProjectEditError {
    /// The edit was refused; the message says why.
    #[error("{0}")]
    Refused(String),
    /// Python's `KeyError`: no such server.
    #[error("{0}")]
    Missing(String),
}

fn refused(message: impl Into<String>) -> ProjectEditError {
    ProjectEditError::Refused(message.into())
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into())
}

fn load(path: &Path) -> Result<Map<String, Value>, ProjectEditError> {
    let name = file_name(path);
    let (raw, exists, error) = read(path);
    if let Some(error) = error {
        return Err(refused(format!("{name}: {error}; fix it before editing from Nexus")));
    }
    if !exists {
        return Ok(Map::new());
    }
    let document = strict_json(&raw)
        .map_err(|e| refused(format!("{name} is not valid JSON ({e}); fix it before editing from Nexus")))?;
    match document {
        Value::Object(map) => Ok(map),
        _ => Err(refused(format!("{name} must contain a JSON object"))),
    }
}

fn save(path: &Path, document: Map<String, Value>) -> Result<(), ProjectEditError> {
    let io = |e: std::io::Error| refused(format!("{}: {e}", file_name(path)));
    let mode = fs::symlink_metadata(path).map_or(0o644, |m| m.permissions().mode() & 0o7777);
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(io)?;
    let temp = parent.join(format!(".{}-{}.tmp", file_name(path), nx_base::ids::token_hex(6)));
    let text = py_dumps(&document.into(), &PyOptions::default().unicode().indented(2)) + "\n";
    let result = nx_base::files::create_new(&temp, mode)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .and_then(|()| fs::set_permissions(&temp, fs::Permissions::from_mode(mode)))
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(io)
}

fn secret_name(key: &str) -> bool {
    let key = key.to_lowercase();
    ["authorization", "token", "secret", "key", "password", "credential"].iter().any(|s| key.contains(s))
}

/// The file may be committed: a credential must be an `${env:NAME}` reference, never the value itself.
fn check_no_literal_secrets(entry: &Value) -> Result<(), ProjectEditError> {
    let oauth = json!({"client_secret": entry["oauth"]["client_secret"]});
    let env = entry.get("env").or_else(|| entry.get("environment"));
    for (table, values) in [("headers", entry.get("headers")), ("env", env), ("oauth", Some(&oauth))] {
        for (key, value) in values.and_then(Value::as_object).into_iter().flatten() {
            if secret_name(key)
                && value.as_str().is_some_and(|v| !v.is_empty() && !v.contains("${") && !v.contains("{env:"))
            {
                return Err(refused(format!(
                    "{table}.{key} would be written to {FILE_NAME}, which may be committed: \
                     use ${{env:NAME}} and set NAME in the environment Nexus runs in"
                )));
            }
        }
    }
    Ok(())
}

/// Put stored secrets back where the replacement says `********`.
fn restore(value: &Value, original: &Value) -> Result<Value, ProjectEditError> {
    Ok(match value {
        Value::String(s) if s == MASK => match original {
            Value::String(_) => original.clone(),
            _ => return Err(refused("masked secret has no existing value")),
        },
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k.clone(), restore(v, &original[k.as_str()])?);
            }
            out.into()
        }
        Value::Array(items) => {
            items.iter().enumerate().map(|(i, v)| restore(v, &original[i])).collect::<Result<Vec<_>, _>>()?.into()
        }
        other => other.clone(),
    })
}

/// `(file, document, wrapper)` of the file that defines `name`.
pub type Located = (PathBuf, Map<String, Value>, &'static str);

pub fn locate(
    project: &ProjectMcp,
    name: &str,
) -> Result<Option<Located>, ProjectEditError> {
    for file in FILE_NAMES {
        let path = Path::new(&project.project_path).join(file);
        let document = load(&path)?;
        let wrapper = WRAPPERS.into_iter().find(|w| document.get(*w).is_some_and(|b| b.get(name).is_some()));
        if let Some(wrapper) = wrapper {
            return Ok(Some((path, document, wrapper)));
        }
    }
    Ok(None)
}

/// Add, replace or (entry `None`) remove one server; returns the file name written. Blocking.
pub fn edit(
    project: &ProjectMcp,
    name: &str,
    entry: Option<&Value>,
    create: bool,
    keep_secrets: bool,
) -> Result<String, ProjectEditError> {
    let found = locate(project, name)?;
    match &found {
        Some((path, ..)) if create => {
            return Err(refused(format!("a project MCP server named {name} already exists in {}", file_name(path))));
        }
        None if !create => return Err(ProjectEditError::Missing(name.into())),
        _ => {}
    }
    let mut entry = entry.cloned();
    if let Some(value) = &mut entry {
        if !create && !keep_secrets && let Some((_, document, wrapper)) = &found {
            *value = restore(value, &document[*wrapper][name])?;
        }
        validate(name, value, &project.project_path).map_err(|e| refused(e.0))?;
        if create && project.reserved().contains(name) {
            return Err(refused(format!(
                "name {} is already used by a global MCP server; choose another name",
                py_repr(name)
            )));
        }
        check_no_literal_secrets(value)?;
    }
    let (path, mut document, wrapper) = match found {
        Some(found) => found,
        None => {
            let path = project.file();
            let document = load(&path)?;
            let wrapper = WRAPPERS
                .into_iter()
                .find(|w| document.get(*w).is_some_and(Value::is_object))
                .unwrap_or("mcpServers");
            (path, document, wrapper)
        }
    };
    let block = document.entry(wrapper).or_insert_with(|| json!({}));
    let Some(block) = block.as_object_mut() else {
        return Err(refused(format!("{wrapper} must be an object")));
    };
    match entry {
        None => {
            block.shift_remove(name);
        }
        Some(entry) => {
            block.insert(name.into(), entry);
        }
    }
    let written = file_name(&path);
    save(&path, document)?;
    Ok(written)
}
