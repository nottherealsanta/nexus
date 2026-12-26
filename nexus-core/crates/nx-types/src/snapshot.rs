//! Session snapshots (`snapshot.py`): the configuration a session freezes when it is created. Stored and
//! replayed as JSON, so snapshots and records are `Value`s.

use std::io::{Read, Seek, SeekFrom};
use std::ops::Index;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{AgentDef, ToolSpec};

pub const SNAPSHOT_VERSION: i64 = 2;
pub const INSTRUCTIONS_FILE: &str = "AGENTS.md";
pub const INSTRUCTIONS_MAX_BYTES: usize = 256 * 1024;

pub const RECONSTRUCTED_NOTE: &str = "This session predates stored session snapshots. Its configuration was \
reconstructed from the agent files and AGENTS.md as they existed when the session was first used after the \
upgrade. It is not a record of the exact prompt this session used before that point. It is now stored and will \
not change on its own; start a new session to pick up file changes.";

fn sha256(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().fold(String::from("sha256:"), |out, b| out + &format!("{b:02x}"))
}

/// `sha256:<hex>` for a file's bytes, or `None` when it cannot be read.
pub fn file_fingerprint(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|data| sha256(&data))
}

/// `<directory>/AGENTS.md`, else the nearest one in a parent up to the Git root; with none, the path in
/// `directory`.
pub fn find_instruction_file(directory: &Path) -> PathBuf {
    for folder in directory.ancestors() {
        let candidate = folder.join(INSTRUCTIONS_FILE);
        if candidate.is_file() {
            return candidate;
        }
        if folder.join(".git").exists() {
            break;
        }
    }
    directory.join(INSTRUCTIONS_FILE)
}

/// Python's `f"{type(exc).__name__}: {exc}"` for an `OSError` on `path`.
fn os_error(error: &std::io::Error, path: &Path) -> String {
    let name = match error.kind() {
        std::io::ErrorKind::PermissionDenied => "PermissionError",
        std::io::ErrorKind::IsADirectory => "IsADirectoryError",
        std::io::ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    let text = error.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    match error.raw_os_error() {
        Some(code) => format!("{name}: [Errno {code}] {text}: '{}'", path.display()),
        None => format!("{name}: {text}"),
    }
}

/// Python's `UnicodeDecodeError` text.
fn decode_error(data: &[u8], error: std::str::Utf8Error) -> String {
    let at = error.valid_up_to();
    let byte = data[at];
    let reason = match error.error_len() {
        None => "unexpected end of data",
        Some(_) if !(0xc2..=0xf4).contains(&byte) => "invalid start byte",
        Some(_) => "invalid continuation byte",
    };
    format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: {reason}")
}

/// Bounded read: size and at most the limit plus one byte, even if the file grows meanwhile.
fn read_bounded(path: &Path) -> std::io::Result<(u64, Vec<u8>)> {
    let mut file = std::fs::File::open(path)?;
    if file.metadata()?.is_dir() {
        return Err(std::io::Error::from_raw_os_error(21));
    }
    let size = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    let mut raw = Vec::new();
    file.take(INSTRUCTIONS_MAX_BYTES as u64 + 1).read_to_end(&mut raw)?;
    Ok((size, raw))
}

/// The record of the session's `AGENTS.md`; every outcome is explicit.
pub fn read_instruction_file(directory: &Path) -> Value {
    let path = find_instruction_file(directory);
    let mut record = json!({"path": path.to_string_lossy(), "status": "missing", "content": null, "bytes": null,
                            "sha256": null, "error": null, "limit": INSTRUCTIONS_MAX_BYTES});
    let (size, raw) = match read_bounded(&path) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return record,
        Err(e) => {
            record["status"] = "unreadable".into();
            record["error"] = os_error(&e, &path).into();
            return record;
        }
    };
    let bytes = size.max(raw.len() as u64);
    record["bytes"] = bytes.into();
    if raw.len() > INSTRUCTIONS_MAX_BYTES {
        record["status"] = "too_large".into();
        record["error"] = format!("file is at least {bytes} bytes; the limit is {INSTRUCTIONS_MAX_BYTES} bytes").into();
        return record;
    }
    record["sha256"] = sha256(&raw).into();
    match std::str::from_utf8(&raw) {
        Ok(text) => {
            record["content"] = text.into();
            record["status"] = "loaded".into();
        }
        Err(e) => {
            record["status"] = "unreadable".into();
            record["error"] = format!("not valid UTF-8: {}", decode_error(&raw, e)).into();
        }
    }
    record
}

/// A value as Python's f-strings print it.
fn show(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// The labelled, model-visible section for the session's instruction file.
pub fn instruction_section(record: &Value) -> String {
    let head = format!("# Instructions file\nPath: {}\n", show(&record["path"]));
    let (bytes, error) = (show(&record["bytes"]), show(&record["error"]));
    match record["status"].as_str() {
        Some("loaded") => format!("{head}Status: loaded ({bytes} bytes)\n\n{}", show(&record["content"])),
        Some("missing") => format!(
            "{head}Status: not found\nNo instructions file was loaded: this path does not exist, and no parent \
             directory up to the Git root has one. Nested directories are not searched."
        ),
        Some("too_large") => format!(
            "{head}Status: too large ({bytes} bytes; limit {} bytes)\nNo instructions were loaded. {error}.",
            show(&record["limit"])
        ),
        _ => format!("{head}Status: unreadable\nNo instructions were loaded. {error}"),
    }
}

/// The frozen provider `instructions`: agent prompt, instruction file, and any note.
pub fn compose_prompt(agent_prompt: &str, instruction_file: &Value, notice: Option<&str>) -> String {
    let mut prompt = format!("{agent_prompt}\n\n{}", instruction_section(instruction_file));
    if let Some(notice) = notice.filter(|n| !n.is_empty()) {
        prompt.push_str("\n\n# Snapshot note\n");
        prompt.push_str(notice);
    }
    prompt
}

/// Serializable agent configuration; the body is kept verbatim.
pub fn agent_record(agent: &AgentDef) -> Value {
    let permission: Map<String, Value> = agent.permission.iter().map(|(k, v)| (k.clone(), v.as_str().into())).collect();
    json!({"name": agent.name, "description": agent.description, "source": agent.source, "path": agent.path,
           "fingerprint": file_fingerprint(Path::new(&agent.path)), "mode": agent.mode, "model": agent.model,
           "effort": agent.effort, "tools": agent.tools, "control": agent.control, "steps": agent.steps,
           "permission": permission, "prompt": agent.prompt})
}

/// What a parent's `session` tool needs to offer a child agent.
pub fn agent_summary(agent: &AgentDef) -> Value {
    json!({"name": agent.name, "description": agent.description, "mode": agent.mode, "source": agent.source,
           "path": agent.path, "fingerprint": file_fingerprint(Path::new(&agent.path))})
}

/// A tool's request schema, as plain JSON.
pub fn tool_record(spec: &ToolSpec) -> Value {
    json!({"name": spec.name, "description": spec.description, "parameters": spec.parameters})
}

/// Python truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn pick(source: &Value, keys: &[&str]) -> Value {
    Value::Object(keys.iter().map(|k| (k.to_string(), source[*k].clone())).collect())
}

/// The inspectable, bounded snapshot view returned with a session.
pub fn summary<S: for<'a> Index<&'a str, Output = Value>>(snapshot: &S) -> Value {
    let file = &snapshot["instruction_file"];
    let current = Some(&snapshot["current_instruction_file"]).filter(|v| truthy(v)).unwrap_or(file);
    let workspace = &snapshot["workspace"];
    let fields = ["path", "status", "bytes", "sha256"];
    let mut data = json!({
        "version": snapshot["version"],
        "origin": snapshot["origin"],
        "created": snapshot["created"],
        "directory": snapshot["directory"],
        "agent": pick(&snapshot["agent"], &["name", "source", "path", "fingerprint"]),
        "instructions": pick(file, &fields),
        "current_instructions": pick(current, &fields),
        "workspace": {"entry": truthy(&workspace["entry"]), "active": truthy(&workspace["activated"])},
        "directory_changes": snapshot["directory_changes"].as_array().map_or(0, Vec::len),
        "messaging": {"active": truthy(&snapshot["messaging"]["activated"])},
        "granted_tools": snapshot["granted_tools"],
        "child_agents": snapshot["child_agents"],
    });
    if !snapshot["tool_order"].is_null() {
        data["tool_order"] = snapshot["tool_order"].clone();
    }
    for key in ["model_pick", "model_fallbacks", "notice"] {
        if truthy(&snapshot[key]) {
            data[key] = snapshot[key].clone();
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_match_python() {
        let data: Value = serde_json::from_str(include_str!("../tests/fixtures/codec.json")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        for case in data["instructions"].as_array().unwrap() {
            let file = dir.path().join(INSTRUCTIONS_FILE);
            let _ = std::fs::remove_file(&file);
            if let Some(bytes) = case["bytes"].as_array() {
                let bytes: Vec<u8> = bytes.iter().map(|b| b.as_u64().unwrap() as u8).collect();
                std::fs::write(&file, bytes).unwrap();
            } else if let Some(fill) = case["fill"].as_array() {
                let (byte, count) = (fill[0].as_u64().unwrap() as u8, fill[1].as_u64().unwrap() as usize);
                std::fs::write(&file, vec![byte; count]).unwrap();
            }
            let record = read_instruction_file(dir.path());
            let prompt = compose_prompt("agent", &record, Some("note"));
            assert_eq!(prompt.replace(&*dir.path().to_string_lossy(), "DIR"), case["prompt"].as_str().unwrap());
        }
    }
}
