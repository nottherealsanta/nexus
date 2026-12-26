//! User tools: Python files in `~/.nexus/tools/` and `<project>/.agents/tools/`.
//!
//! The daemon never executes these files. The sidecar reads their metadata with `ast.literal_eval`, so a file
//! with side effects at import time runs only when called. A call runs in a child Python process (isolated mode,
//! scrubbed environment, the session's directory as cwd, a timeout, killed as a process group). That is process
//! quarantine, not a sandbox: the tool can do what the user can do.
//!
//! The session snapshot stores each tool's source as it was when the session started, so a running session keeps
//! running the code it started with. When the file on disk has changed since, the result says so.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use nx_types::{MAX_OUTPUT_CHARS, ToolError, clip};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::bash::{Group, new_session, return_code};
use crate::read::sha256_hex;

const DEFAULT_TIMEOUT: f64 = 60.0;
/// The parser's own limit (`extension.py`).
const MAX_SOURCE_BYTES: u64 = 256 * 1024;
const DEFAULT_MEMORY_MB: i64 = 2048;
const SAFE_ENV: [&str; 6] = ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "TZ"];

#[derive(Clone, Debug, PartialEq)]
pub struct UserTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub source: String,
    pub path: String,
    /// `global` or `project`.
    pub scope: String,
    pub sha256: String,
    pub timeout: f64,
    pub read_only: bool,
    pub memory_mb: i64,
}

impl UserTool {
    /// The snapshot form: the schema a request needs, and (with `source`) the frozen code.
    pub fn record(&self, source: bool) -> Value {
        let mut info = json!({"path": self.path, "scope": self.scope, "sha256": self.sha256,
            "timeout": self.timeout, "read_only": self.read_only, "memory_mb": self.memory_mb});
        if source {
            info["source"] = json!(self.source);
        }
        json!({"name": self.name, "description": self.description, "parameters": self.parameters, "extension": info})
    }
}

#[derive(Debug, Default)]
pub struct ExtensionSet {
    pub tools: BTreeMap<String, UserTool>,
    /// `(path, error)` in discovery order.
    pub problems: Vec<Value>,
    /// Tool names in discovery order (Python's dict order).
    pub order: Vec<String>,
}

fn directories(project_path: Option<&str>) -> Vec<(&'static str, PathBuf)> {
    let mut dirs = Vec::new();
    if let Ok(home) = crate::home() {
        dirs.push(("global", home.join("tools")));
    }
    if let Some(project) = project_path.filter(|p| !p.is_empty()) {
        dirs.push(("project", Path::new(project).join(".agents/tools")));
    }
    dirs
}

fn python_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(directory) else { return Vec::new() };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".py")))
        .collect();
    files.sort();
    files
}

/// Ask the sidecar for each file's metadata. Blocks.
fn parse(files: &[PathBuf], python: Result<PathBuf, String>) -> Result<Vec<Value>, String> {
    let python = python?;
    let request = json!({"files": files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>()});
    let mut child = std::process::Command::new(&python)
        .args(["-I", "-m", "nexus_sidecar.extension", "parse"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("the Python sidecar could not start ({}): {e}", python.display()))?;
    child
        .stdin
        .take()
        .ok_or("the Python sidecar could not start")?
        .write_all(&nx_base::json::dumps(&request))
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let reply: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        let error = String::from_utf8_lossy(&out.stderr);
        format!("the Python sidecar failed: {}", error.trim().lines().last().unwrap_or("no result"))
    })?;
    reply["files"].as_array().cloned().ok_or_else(|| "the Python sidecar failed: no result".into())
}

/// What the sidecar said about a file, by the hash of the content it read. Session creation discovers every
/// time, so an unchanged file must not cost a process.
static PARSED: LazyLock<Mutex<HashMap<PathBuf, (String, Value)>>> = LazyLock::new(Mutex::default);

/// The hash of as much of a file as the parser would accept.
fn content_key(path: &Path) -> Option<String> {
    let mut data = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut data).ok()?;
    Some(sha256_hex(&data))
}

/// The entry of every file, asking the sidecar (once, for all of them) only about new or changed content.
fn parsed_entries(files: &[PathBuf], python: Result<PathBuf, String>) -> Vec<Value> {
    let keys: Vec<Option<String>> = files.iter().map(|f| content_key(f)).collect();
    let cache = || PARSED.lock().unwrap_or_else(PoisonError::into_inner);
    let mut entries: Vec<Option<Value>> = {
        let cache = cache();
        files
            .iter()
            .zip(&keys)
            .map(|(file, key)| cache.get(file).filter(|c| Some(&c.0) == key.as_ref()).map(|c| c.1.clone()))
            .collect()
    };
    let missing: Vec<PathBuf> =
        files.iter().zip(&entries).filter(|(_, e)| e.is_none()).map(|(f, _)| f.clone()).collect();
    if !missing.is_empty() {
        let parsed = parse(&missing, python);
        let mut answers = parsed.as_ref().map(|p| p.iter()).unwrap_or_default();
        for ((file, key), entry) in files.iter().zip(&keys).zip(&mut entries) {
            if entry.is_some() {
                continue;
            }
            *entry = Some(match &parsed {
                Err(error) => json!({"error": error}),
                Ok(_) => {
                    let answer = answers.next().cloned().unwrap_or_default();
                    // A file that changed while it was parsed is asked about again next time.
                    if let Some(key) = key.as_ref().filter(|k| content_key(file).as_ref() == Some(k)) {
                        cache().insert(file.clone(), (key.clone(), answer.clone()));
                    }
                    answer
                }
            });
        }
    }
    entries.into_iter().map(Option::unwrap_or_default).collect()
}

/// Every valid user tool; the project's replaces the global one of the same name. A bad file is a problem.
/// Blocks: call from `spawn_blocking`.
pub fn discover(project_path: Option<&str>, reserved: &HashSet<String>) -> ExtensionSet {
    discover_in(&directories(project_path), reserved, nx_base::sidecar::sidecar_python())
}

pub(crate) fn discover_in(
    dirs: &[(&str, PathBuf)],
    reserved: &HashSet<String>,
    python: Result<PathBuf, String>,
) -> ExtensionSet {
    let mut result = ExtensionSet::default();
    let files: Vec<(&str, PathBuf)> = dirs
        .iter()
        .filter(|d| d.1.is_dir())
        .flat_map(|(scope, dir)| python_files(dir).into_iter().map(|f| (*scope, f)))
        .collect();
    if files.is_empty() {
        return result;
    }
    let paths: Vec<PathBuf> = files.iter().map(|f| f.1.clone()).collect();
    let entries = parsed_entries(&paths, python);
    for ((scope, path), entry) in files.iter().zip(entries) {
        let shown = path.display().to_string();
        let tool = &entry["tool"];
        let name = tool["name"].as_str().unwrap_or_default().to_owned();
        let error = if let Some(error) = entry["error"].as_str() {
            Some(error.to_owned())
        } else if name.is_empty() {
            Some("the Python sidecar failed: no result".into())
        } else if reserved.contains(&name) || name.starts_with("mcp__") {
            Some(format!("{} is the name of a built-in tool", crate::py::repr_str(&name)))
        } else {
            None
        };
        if let Some(error) = error {
            result.problems.push(json!({"path": shown, "error": error}));
            continue;
        }
        let text = |key: &str| tool[key].as_str().unwrap_or_default().to_owned();
        let user = UserTool {
            name: name.clone(),
            description: text("description"),
            parameters: tool["parameters"].clone(),
            source: text("source"),
            path: shown,
            scope: (*scope).to_owned(),
            sha256: text("sha256"),
            timeout: tool["timeout"].as_f64().unwrap_or(DEFAULT_TIMEOUT),
            read_only: tool["read_only"] == true,
            memory_mb: tool["memory_mb"].as_i64().unwrap_or(DEFAULT_MEMORY_MB),
        };
        if result.tools.insert(name.clone(), user).is_none() {
            result.order.push(name);
        }
    }
    result
}

/// A stamp of every tool file's path, time and size, to notice edits without parsing.
pub fn fingerprint(project_paths: &[String]) -> String {
    let mut projects = project_paths.to_vec();
    projects.sort();
    projects.dedup();
    let mut dirs: Vec<PathBuf> = directories(None).into_iter().map(|d| d.1).collect();
    dirs.extend(projects.iter().map(|p| Path::new(p).join(".agents/tools")));
    crate::skills::stamp(dirs.iter().flat_map(|d| python_files(d)))
}

/// Words for the model when the file differs from the code this session loaded; empty if it matches.
pub fn changed_note(record: &Value) -> String {
    let info = &record["extension"];
    let path = info["path"].as_str().unwrap_or_default();
    match std::fs::read(path) {
        Err(_) => format!("[Nexus: {path} no longer exists; this ran the version loaded when the session started.]"),
        Ok(data) if info["sha256"] == sha256_hex(&data).as_str() => String::new(),
        Ok(_) => format!(
            "[Nexus: {path} changed on disk after this session started; this ran the version loaded at the start. A \
             new session uses the current file.]"
        ),
    }
}

/// Run a stored tool record in a child process and return its text.
pub async fn call(record: &Value, args: &Value, workspace: &Path) -> Result<String, ToolError> {
    let python = nx_base::sidecar::sidecar_python().map_err(ToolError)?;
    call_with(&python, record, args, workspace).await
}

pub(crate) async fn call_with(
    python: &Path,
    record: &Value,
    args: &Value,
    workspace: &Path,
) -> Result<String, ToolError> {
    let info = &record["extension"];
    let name = record["name"].as_str().unwrap_or("tool");
    let memory = info["memory_mb"].as_i64().filter(|m| *m != 0).unwrap_or(DEFAULT_MEMORY_MB);
    let payload = nx_base::json::dumps(&json!({"source": info["source"], "path": info["path"], "args": args,
                                              "memory_mb": memory}));
    let timeout = info["timeout"].as_f64().filter(|t| *t > 0.0).unwrap_or(DEFAULT_TIMEOUT);
    let mut command = tokio::process::Command::new(python);
    command
        .args(["-I", "-m", "nexus_sidecar.extension"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir(workspace)
        .env_clear()
        .envs(SAFE_ENV.iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
        .env("NEXUS_WORKSPACE", workspace)
        .env("NEXUS_TOOL", name)
        .env("PYTHONIOENCODING", "utf-8")
        .kill_on_drop(true);
    new_session(&mut command);
    let mut child = command.spawn().map_err(|e| ToolError(format!("{name} could not start: {e}")))?;
    let mut group = Group(child.id());
    let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(ToolError(format!("{name} could not start: no pipes")));
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let exchange = async {
        let send = async move {
            // A tool that exits without reading its input still reports its result.
            let _ = stdin.write_all(&payload).await;
        };
        let (_, read_out, read_err) = tokio::join!(send, stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
        read_out.and(read_err)?;
        child.wait().await
    };
    let finished = tokio::time::timeout(std::time::Duration::from_secs_f64(timeout), exchange).await;
    let Ok(status) = finished else {
        group.kill();
        let _ = child.wait().await;
        return Err(ToolError(format!("{name} timed out after {}s and was killed", crate::py::g(timeout))));
    };
    let status = status.map_err(|e| ToolError(format!("{name} failed: {e}")))?;
    group.0 = None;
    let log = clip(String::from_utf8_lossy(&err).trim(), 4_000);
    let suffix = if log.is_empty() { String::new() } else { format!("\n{log}") };
    let Ok(reply) = serde_json::from_slice::<Value>(&out) else {
        return Err(ToolError(format!("{name} exited with code {} and no result{suffix}", return_code(status))));
    };
    if reply["ok"] != true {
        let error = reply["error"].as_str().unwrap_or("unknown error");
        return Err(ToolError(format!("{name} failed: {error}{suffix}")));
    }
    let text = clip(reply["result"].as_str().unwrap_or_default(), MAX_OUTPUT_CHARS);
    let note = changed_note(record);
    Ok(if note.is_empty() { text } else { format!("{text}\n{note}") })
}
