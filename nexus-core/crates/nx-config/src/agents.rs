//! Agents: Markdown files whose frontmatter configures a session and whose body is the system prompt
//! (after OpenCode's agent files).
//!
//! ```text
//! ---
//! description: Reviews code without changing it   # required: what it is for
//! mode: subagent                                   # primary | subagent | all (default all)
//! color: "#7aa2f7"                                 # optional: a colour name or #rrggbb for clients
//! model: copilot/claude-sonnet-5                   # preferred model, if the session sets none
//! effort: high                                     # preferred reasoning effort
//! tools: [read, bash]                              # allowed task tools; omit for all task tools
//! control: [session]                               # control tools; none unless listed
//! delegates: [quick, scout]                        # agents `session` may launch (default: DELEGATES)
//! steps: 20                                        # max loop steps per turn (default 500)
//! permission: {"bash(git push*)": deny, web_fetch: ask}   # narrows the user's rules; ask or deny only
//! ---
//! You review code. Point out bugs and risks; do not edit files.
//! ```
//!
//! `mode` says where an agent may run: `primary` only as a root session (started by a user),
//! `subagent` only as a sub agent, `all` in both. The daemon refuses a session whose agent's mode does
//! not fit.
//!
//! The file name is the agent's name (`review.md` → `review`). Agents load from three places, and a
//! later one replaces an earlier one with the same name:
//!
//! 1. built-in: `nexus/builtin_agents/*.md` (embedded in core)
//! 2. global: `<home>/agents/*.md` (`~/.nexus/agents`)
//! 3. project: `<project>/.agents/agents/*.md`
//!
//! A file that fails to parse is reported in `problems`; it is never silently skipped.
//!
//! The system prompt is built by [`render_prompt`]: the body plus an environment block. It does not
//! list tools: each tool is described once, by its definition in the request. A session with no tools
//! gets one line saying so. A leftover `{{tools}}` placeholder in a body is removed. Agent bodies
//! should not name tools, so turning a tool off removes every description of it. The whole prompt is
//! visible in a session's context (`GET …/context`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use nx_base::compat::{py_repr, py_strip};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{ConfigError, nexus_home};
use crate::{permissions, yaml};

pub use nx_types::AgentDef;

macro_rules! builtin {
    ($name:literal) => {
        ($name, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../nexus/builtin_agents/", $name, ".md")))
    };
}

/// Where the built-in agents' files are, for clients that show or open them: the checkout's own, else copies this binary
/// writes under the Nexus home. What the agents say always comes from the binary.
pub fn builtin_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let core = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2);
        if let Some(dir) = core.map(|core| core.join("nexus/builtin_agents")).filter(|dir| dir.is_dir()) {
            return dir;
        }
        let dir = nexus_home().unwrap_or_else(|_| std::env::temp_dir()).join("cache/builtin_agents");
        if let Err(error) = write_builtins(&dir) {
            tracing::warn!("the built-in agents were not written to {}: {error}", dir.display());
        }
        dir
    })
    .clone()
}

fn write_builtins(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    for (name, text) in BUILTINS {
        let file = dir.join(format!("{name}.md"));
        if fs::read_to_string(&file).ok().as_deref() != Some(text) {
            fs::write(file, text)?;
        }
    }
    Ok(())
}

/// `(name, file contents)`, sorted by file name.
pub const BUILTINS: [(&str, &str); 4] =
    [builtin!("build"), builtin!("orchestrate"), builtin!("quick"), builtin!("scout")];

pub const DEFAULT_AGENT: &str = "build";
/// The children an agent with the `session` tool delegates to. Without a model of their own they
/// inherit the parent's, usually the strong one an orchestrator runs, so clients warn while one is unset.
pub const DELEGATES: [&str; 3] = ["scout", "quick", "build"];
/// The `fork` tool's child is a copy of the calling session, not an agent file, so no file may take the name.
pub const FORK_AGENT: &str = "fork";
pub const RESERVED_NAMES: [&str; 1] = [FORK_AGENT];
pub const MAX_FILE_BYTES: usize = 256 * 1024;
const FIELDS: [&str; 10] =
    ["color", "control", "delegates", "description", "effort", "mode", "model", "permission", "steps", "tools"];
pub const MODES: [&str; 3] = ["primary", "subagent", "all"];
/// Launches a fork of the calling session; granted by an agent file's `control`.
pub const FORK_TOOL: &str = "fork";
/// Manages automations (plan 56); its writes always ask the user.
pub const AUTOMATION_TOOL: &str = "automation";
/// The control tools an agent file may grant.
pub const CONTROL_TOOLS: [&str; 3] = ["session", FORK_TOOL, AUTOMATION_TOOL];
/// Offered with session/fork from the start, never granted directly by an agent file.
pub const MESSAGE_TOOL: &str = "message_session";
/// Offered with `message_session` (new sessions only); lists the caller's child agents.
pub const LIST_TOOL: &str = "list_session";
/// Offered beside `list_session` in new snapshots only; inspects a direct child.
pub const INSPECT_TOOL: &str = "inspect_session";
/// Every sub agent has it; a root session never does; never granted by an agent file.
pub const ESCALATE_TOOL: &str = "escalate";
/// An automation's run session only (plan 56); never granted by an agent file.
pub const NOTIFY_TOOL: &str = "notify";
/// Tickets for work that outlives a session (plan 102); frozen for new root sessions, never granted by an agent file.
pub const TICKET_TOOL: &str = "ticket";
/// Every control tool, whether granted by an agent or always available: none of these is ever bound
/// inside a `code` cell.
pub const NEXUS_CONTROL_TOOLS: [&str; 14] = [
    "session",
    FORK_TOOL,
    MESSAGE_TOOL,
    LIST_TOOL,
    INSPECT_TOOL,
    ESCALATE_TOOL,
    AUTOMATION_TOOL,
    NOTIFY_TOOL,
    TICKET_TOOL,
    "expose_workspace_tools",
    "change_session_directory",
    "worktree",
    // Grantable task tools, but bound to the session's browser process, so not inside `code` either.
    "browser_exec",
    "browser_screenshot",
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Problem {
    pub path: String,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct AgentSet {
    /// In load order; a later source replaces an agent in place.
    pub agents: Vec<AgentDef>,
    pub problems: Vec<Problem>,
}

pub fn fits(agent: &AgentDef, child: bool) -> bool {
    agent.mode == "all" || agent.mode == if child { "subagent" } else { "primary" }
}

impl AgentSet {
    pub fn find(&self, name: &str) -> Option<&AgentDef> {
        self.agents.iter().find(|a| a.name == name)
    }

    fn names(&self) -> String {
        let mut names: Vec<&str> = self.agents.iter().map(|a| a.name.as_str()).collect();
        names.sort_unstable();
        names.join(", ")
    }

    /// The agent `name`; with `child` set, it must be allowed as a child (true) or a root (false) session.
    pub fn get(&self, name: &str, child: Option<bool>) -> Result<&AgentDef, ConfigError> {
        let agent = self.find(name).ok_or_else(|| {
            ConfigError::Invalid(format!("unknown agent {}; available: {}", py_repr(name), self.names()))
        })?;
        if let Some(child) = child
            && !fits(agent, child)
        {
            let place = if child { "a sub agent" } else { "a root session" };
            let allowed: Vec<&str> = self.allowed(child).iter().map(|a| a.name.as_str()).collect();
            return Err(ConfigError::Invalid(format!(
                "agent {} (mode {}) cannot run as {place}; allowed: {}",
                py_repr(name),
                agent.mode,
                allowed.join(", ")
            )));
        }
        Ok(agent)
    }

    pub fn allowed(&self, child: bool) -> Vec<&AgentDef> {
        self.agents.iter().filter(|a| fits(a, child)).collect()
    }

    /// The `DELEGATES` that `agent` can start as children; empty for an agent without the `session` tool.
    pub fn delegates(&self, agent: &AgentDef) -> Vec<String> {
        if !agent.control.iter().any(|c| c == "session") {
            return Vec::new();
        }
        let names: Vec<&str> = match &agent.delegates {
            None => DELEGATES.to_vec(),
            Some(names) => names.iter().map(String::as_str).collect(),
        };
        names.into_iter().filter(|n| self.find(n).is_some_and(|a| fits(a, true))).map(str::to_string).collect()
    }

    /// Agents `session` may launch: the file's `delegates`, or every sub-agent-eligible agent when it
    /// lists none (so custom agents stay launchable from an orchestrator).
    pub fn launchable(&self, agent: &AgentDef) -> Vec<String> {
        if !agent.control.iter().any(|c| c == "session") {
            return Vec::new();
        }
        match agent.delegates {
            None => self.allowed(true).iter().map(|a| a.name.clone()).collect(),
            Some(_) => self.delegates(agent),
        }
    }

    /// Delegates with no `[agents.models]` pool and no `model` in their file: they run on the parent's model.
    pub fn unset_delegates(&self, agent: &AgentDef, pools: &HashMap<String, Vec<String>>) -> Vec<String> {
        self.delegates(agent)
            .into_iter()
            .filter(|name| {
                pools.get(name).is_none_or(Vec::is_empty)
                    && self.find(name).is_some_and(|a| a.model.as_ref().is_none_or(String::is_empty))
            })
            .collect()
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn valid_color(color: &str) -> bool {
    match color.strip_prefix('#') {
        Some(hex) => hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => {
            color.starts_with(|c: char| c.is_ascii_lowercase())
                && color.len() <= 32
                && color.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        }
    }
}

/// `---\n(frontmatter)\n---\n?(body)`.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let body = &rest[end + 4..];
    Some((&rest[..end], body.strip_prefix('\n').unwrap_or(body)))
}

/// Parse the contents of the agent file at `path`.
pub fn parse_bytes(path: &Path, source: &str, raw: &[u8]) -> Result<AgentDef, String> {
    let name = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    if !valid_name(&name) {
        return Err("file name must be lowercase letters, digits, '-' or '_'".into());
    }
    if RESERVED_NAMES.contains(&name.as_str()) {
        let quoted = py_repr(&name);
        return Err(format!(
            "{quoted} is reserved: the {quoted} tool's child copies the calling session; rename this file"
        ));
    }
    if raw.len() > MAX_FILE_BYTES {
        return Err("file is too large".into());
    }
    let text = std::str::from_utf8(raw)
        .map_err(|e| format!("'utf-8' codec can't decode byte in position {}", e.valid_up_to()))?;
    let (front, body) = split_frontmatter(text).ok_or("missing frontmatter (--- ... ---)")?;
    let meta = yaml::safe_load(front)?;
    let meta = match meta {
        Value::Object(map) => map,
        Value::Null | Value::Bool(false) => Default::default(),
        Value::Array(a) if a.is_empty() => Default::default(),
        _ => return Err("frontmatter must be a mapping".into()),
    };
    let mut unknown: Vec<&str> = meta.keys().map(String::as_str).filter(|k| !FIELDS.contains(k)).collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(format!("unknown frontmatter keys: {}; allowed: {}", unknown.join(", "), FIELDS.join(", ")));
    }
    let get = |key: &str| meta.get(key).filter(|v| !v.is_null());
    let list = |value: &Value| -> Option<Vec<String>> {
        value.as_array()?.iter().map(|v| v.as_str().map(str::to_string)).collect()
    };
    let description = get("description")
        .and_then(Value::as_str)
        .map(py_strip)
        .filter(|d| !d.is_empty())
        .ok_or("description is required")?;
    let tools = match get("tools") {
        None => None,
        Some(value) => Some(list(value).ok_or("tools must be a list of tool names")?),
    };
    // `meta.get("control") or []`: any falsy value means none.
    let control = match get("control") {
        None | Some(Value::Bool(false)) => Vec::new(),
        Some(Value::String(s)) if s.is_empty() => Vec::new(),
        Some(Value::Object(o)) if o.is_empty() => Vec::new(),
        Some(value) if value.as_i64() == Some(0) => Vec::new(),
        Some(value) => list(value).ok_or("control must be a list of control tool names")?,
    };
    let unknown: Vec<&str> = control.iter().map(String::as_str).filter(|t| !CONTROL_TOOLS.contains(t)).collect();
    if !unknown.is_empty() {
        return Err(format!("unknown control tools: {}; available: {}", unknown.join(", "), CONTROL_TOOLS.join(", ")));
    }
    let delegates = match get("delegates") {
        None => None,
        Some(value) => Some(
            list(value)
                .filter(|names| names.iter().all(|n| valid_name(n)))
                .ok_or("delegates must be a list of agent names")?,
        ),
    };
    let mode = match meta.get("mode") {
        None => "all",
        Some(value) => value
            .as_str()
            .filter(|m| MODES.contains(m))
            .ok_or_else(|| format!("mode must be one of: {}", MODES.join(", ")))?,
    };
    let steps = match get("steps") {
        None => None,
        // Python's bool is an int, so `true` is 1.
        Some(value) => Some(
            value
                .as_i64()
                .or_else(|| value.as_bool().map(i64::from))
                .filter(|s| (1..=500).contains(s))
                .ok_or("steps must be an integer from 1 to 500")?,
        ),
    };
    let color = match get("color") {
        None => None,
        Some(value) => {
            Some(value.as_str().filter(|c| valid_color(c)).ok_or("color must be a colour name or #rrggbb")?.to_string())
        }
    };
    let string = |key: &str| match get(key) {
        None => Ok(None),
        Some(value) => value.as_str().map(|s| Some(s.to_string())).ok_or(format!("{key} must be a string")),
    };
    let (model, effort) = (string("model")?, string("effort")?);
    let mut permission = Vec::new();
    if let Some(value) = get("permission") {
        let (rules, problems) = permissions::parse_rules(value, true);
        if !problems.is_empty() {
            return Err(format!("permission: {}", problems.join("; ")));
        }
        permission = rules.iter().map(|r| (r.text(), r.action.as_str().to_string())).collect();
    }
    let prompt = py_strip(body);
    if prompt.is_empty() {
        return Err("the body (system prompt) is empty".into());
    }
    Ok(AgentDef {
        description: description.to_string(),
        prompt: prompt.to_string(),
        source: source.to_string(),
        path: path.to_string_lossy().into_owned(),
        mode: mode.to_string(),
        model,
        effort,
        tools,
        control,
        steps,
        permission,
        color,
        delegates,
        name,
    })
}

pub fn parse(path: &Path, source: &str) -> Result<AgentDef, String> {
    let raw = fs::read(path).map_err(|e| e.to_string())?;
    parse_bytes(path, source, &raw)
}

/// `(source, directory)` in precedence order.
pub fn directories(project_path: Option<&str>) -> Result<Vec<(&'static str, PathBuf)>, ConfigError> {
    let mut dirs = vec![("builtin", builtin_dir()), ("global", nexus_home()?.join("agents"))];
    if let Some(project) = project_path.filter(|p| !p.is_empty()) {
        dirs.push(("project", Path::new(project).join(".agents").join("agents")));
    }
    Ok(dirs)
}

/// The `*.md` files of a directory, sorted.
pub(crate) fn markdown(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".md")))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
}

/// Load every agent for a project. Reads files: call from a blocking thread.
pub fn load(project_path: Option<&str>) -> Result<AgentSet, ConfigError> {
    let mut result = AgentSet::default();
    let add = |result: &mut AgentSet, path: &Path, parsed: Result<AgentDef, String>| match parsed {
        Ok(agent) => match result.agents.iter_mut().find(|a| a.name == agent.name) {
            Some(old) => *old = agent,
            None => result.agents.push(agent),
        },
        Err(error) => result.problems.push(Problem {
            path: path.to_string_lossy().into_owned(),
            error: error.lines().next().unwrap_or("").to_string(),
        }),
    };
    for (source, directory) in directories(project_path)? {
        if source == "builtin" {
            for (name, contents) in BUILTINS {
                let path = directory.join(format!("{name}.md"));
                let parsed = parse_bytes(&path, source, contents.as_bytes());
                add(&mut result, &path, parsed);
            }
        } else if directory.is_dir() {
            for path in markdown(&directory) {
                let parsed = parse(&path, source);
                add(&mut result, &path, parsed);
            }
        }
    }
    let names: Vec<String> = result.agents.iter().map(|a| a.name.clone()).collect();
    for name in names {
        let Some(agent) = result.find(&name) else { continue };
        let unknown: Vec<&str> =
            agent.delegates.iter().flatten().map(String::as_str).filter(|d| result.find(d).is_none()).collect();
        if !unknown.is_empty() {
            let problem = Problem {
                path: agent.path.clone(),
                error: format!("delegates names unknown agents: {}; available: {}", unknown.join(", "), result.names()),
            };
            result.problems.push(problem);
            result.agents.retain(|a| a.name != name);
        }
    }
    Ok(result)
}

fn stamps(directory: &Path, out: &mut Vec<String>) {
    for path in markdown(directory) {
        let Ok(stat) = fs::metadata(&path) else { return };
        let nanos = stat.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        out.push(format!("({}, {nanos}, {})", py_repr(&path.to_string_lossy()), stat.len()));
    }
}

/// Changes when an agent file is added, removed or edited in the global folder or any project's.
/// Built-in agents ship with the code and are left out.
pub fn fingerprint(project_paths: &[String]) -> Result<String, ConfigError> {
    let mut all = Vec::new();
    stamps(&nexus_home()?.join("agents"), &mut all);
    let mut projects: Vec<&String> = project_paths.iter().collect();
    projects.sort();
    projects.dedup();
    for path in projects {
        stamps(&Path::new(path).join(".agents").join("agents"), &mut all);
    }
    let digest = format!("{:x}", Sha256::digest(format!("[{}]", all.join(", "))));
    Ok(digest.chars().take(16).collect())
}

pub const TOOLS_PLACEHOLDER: &str = "{{tools}}";
pub const NO_TOOLS: &str = "No tools are available in this session. Answer from the conversation alone.";

pub fn render_prompt(agent: &AgentDef, tools: &[String], workspace: &Path) -> String {
    let mut body = agent.prompt.clone();
    if body.contains(TOOLS_PLACEHOLDER) {
        body = body.replace(TOOLS_PLACEHOLDER, "");
        while body.contains("\n\n\n") {
            body = body.replace("\n\n\n", "\n\n");
        }
        body = py_strip(&body).to_string();
    }
    if tools.is_empty() {
        body = format!("{body}\n\n{NO_TOOLS}");
    }
    let today = nx_base::time::local_strftime("%Y-%m-%d", nx_base::time::now());
    format!("{body}\n\n# Environment\nWorkspace: {}\nToday: {today}", workspace.display())
}
