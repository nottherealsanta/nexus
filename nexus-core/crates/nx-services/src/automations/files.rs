//! Automation files: Markdown with frontmatter, from `<project>/.nexus/automations/*.md` and
//! `<home>/automations/*.md`.
//!
//! The file name is the automation's name (`ticket-triage.md` is `ticket-triage`). Its id is `<project id>:<name>` for
//! a project file and `global:<name>` for a global one. The body is the prompt each run sends; see
//! docs/automations.md for every field. A file that fails to parse is reported with its error and never fires.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use nx_base::compat::{py_repr, py_strip};
use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::condition::Selector;
use super::schedule::{Schedule, parse_duration};
use crate::util::resolve;
use crate::yaml;

pub const MAX_FILE_BYTES: usize = 128 * 1024;
pub const MAX_PROMPT_MATCH_CHARS: usize = 60_000;
const FIELDS: [&str; 16] = [
    "agent",
    "at",
    "batch",
    "condition",
    "cron",
    "description",
    "directory",
    "effort",
    "enabled",
    "every",
    "general_agent",
    "limits",
    "model",
    "notify",
    "repeat",
    "run_in",
];
const CONDITION_FIELDS: [&str; 7] = ["args", "check", "check_model", "key", "match", "mcp", "where"];
/// `(name, low, high, default)`; tokens 0: no token cap.
const LIMITS: [(&str, i64, i64, i64); 3] =
    [("steps", 1, 500, 200), ("minutes", 1, 24 * 60, 60), ("tokens", 0, 10_000_000_000, 0)];

pub fn global_dir() -> Result<PathBuf, String> {
    Ok(nx_base::paths::home().map_err(|e| e.to_string())?.join("automations"))
}

pub fn project_dir(project_path: impl AsRef<Path>) -> PathBuf {
    project_path.as_ref().join(".nexus").join("automations")
}

pub fn check_name(name: &Value) -> Result<&str, String> {
    let lower = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.as_str()
        .filter(|n| {
            (1..=64).contains(&n.len())
                && n.bytes().next().is_some_and(lower)
                && n.bytes().all(|b| lower(b) || b == b'_' || b == b'-')
        })
        .ok_or_else(|| {
            "an automation name is lowercase letters, digits, '-' or '_' (at most 64), such as ticket-triage".into()
        })
}

#[derive(Clone, Debug)]
pub struct Condition {
    pub server: String,
    pub tool: String,
    pub args: Map<String, Value>,
    /// Deterministic.
    pub selector: Option<Selector>,
    /// Natural language.
    pub check: Option<String>,
    pub check_model: Option<String>,
    pub raw: Value,
}

impl Condition {
    pub fn kind(&self) -> &'static str {
        if self.check.is_some() { "check" } else { "match" }
    }

    pub fn target(&self) -> String {
        format!("{}/{}", self.server, self.tool)
    }

    pub fn fingerprint(&self) -> String {
        let text = py_dumps(&self.raw, &PyOptions::default().sorted());
        Sha256::digest(text.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    pub fn describe(&self) -> String {
        let shown = |value: &Value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let mut test = match &self.check {
            Some(check) => format!("check: {check}"),
            None => shown(self.raw.get("match").unwrap_or(&Value::Null)),
        };
        if let Some(filter) = self.raw.get("where").and_then(Value::as_str).filter(|w| !w.is_empty()) {
            test = format!("{test} where {filter}");
        }
        py_strip(&format!("{} {test}", self.target())).to_owned()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Repeat {
    New,
    Always,
    Cooldown(u64),
}

impl Repeat {
    pub fn parse(value: &Value) -> Result<Repeat, String> {
        let bad = || "repeat must be new, always or \"cooldown 6h\"".to_owned();
        match value {
            Value::Null => Ok(Repeat::New),
            Value::String(text) if text == "new" => Ok(Repeat::New),
            Value::String(text) if text == "always" => Ok(Repeat::Always),
            Value::Object(map) if map.len() == 1 && map.contains_key("cooldown") => {
                Ok(Repeat::Cooldown(parse_duration(&map["cooldown"])?))
            }
            Value::String(text) => {
                let rest = text.strip_prefix("cooldown").ok_or_else(bad)?.trim_matches([' ', ':']);
                Ok(Repeat::Cooldown(parse_duration(&rest.into())?))
            }
            _ => Err(bad()),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Repeat::New => "new".into(),
            Repeat::Always => "always".into(),
            Repeat::Cooldown(seconds) => format!("cooldown {seconds}s"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub steps: i64,
    pub minutes: i64,
    pub tokens: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { steps: LIMITS[0].3, minutes: LIMITS[1].3, tokens: LIMITS[2].3 }
    }
}

impl Limits {
    pub fn json(&self) -> Value {
        json!({"steps": self.steps, "minutes": self.minutes, "tokens": self.tokens})
    }
}

#[derive(Clone, Debug)]
pub struct Automation {
    pub id: String,
    pub name: String,
    /// `project` or `global`.
    pub scope: String,
    pub project_id: Option<String>,
    pub path: String,
    /// Where runs work (a project file: its project path).
    pub directory: String,
    pub description: String,
    pub schedule: Schedule,
    pub prompt: String,
    pub agent: Option<String>,
    pub general_agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub run_in: String,
    pub enabled: bool,
    pub condition: Option<Condition>,
    pub repeat: Repeat,
    pub batch: String,
    pub limits: Limits,
    pub notify: String,
}

impl Automation {
    pub fn summary(&self) -> Map<String, Value> {
        let condition =
            self.condition.as_ref().map(|c| json!({"kind": c.kind(), "summary": c.describe(), "mcp": c.target()}));
        let value = json!({
            "id": self.id, "name": self.name, "scope": self.scope, "project_id": self.project_id, "path": self.path,
            "directory": self.directory, "description": self.description, "schedule": self.schedule.describe(),
            "agent": self.agent, "general_agent": self.general_agent, "model": self.model, "run_in": self.run_in,
            "enabled": self.enabled,
            "condition": condition,
            "repeat": self.repeat.describe(), "batch": self.batch, "limits": self.limits.json(),
            "notify": self.notify,
        });
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub id: String,
    pub name: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub path: String,
    pub error: String,
}

impl Problem {
    pub fn summary(&self) -> Map<String, Value> {
        let value = json!({"id": self.id, "name": self.name, "scope": self.scope, "project_id": self.project_id,
                           "path": self.path, "error": self.error});
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

pub fn automation_id(scope: &str, project_id: Option<&str>, name: &str) -> String {
    match scope {
        "project" => format!("{}:{name}", project_id.unwrap_or("None")),
        _ => format!("global:{name}"),
    }
}

/// `(frontmatter mapping, body)`.
pub fn split_frontmatter(text: &str) -> Result<(Map<String, Value>, String), String> {
    let text = text.replace("\r\n", "\n");
    let missing = || "missing frontmatter (--- ... ---)".to_owned();
    let rest = text.strip_prefix("---\n").ok_or_else(missing)?;
    let end = rest.find("\n---").ok_or_else(missing)?;
    let body = &rest[end + 4..];
    let body = body.strip_prefix('\n').unwrap_or(body);
    let meta = match yaml::safe_load(&rest[..end])? {
        Value::Object(map) => map,
        Value::Null | Value::Bool(false) => Map::new(),
        Value::String(s) if s.is_empty() => Map::new(),
        Value::Array(a) if a.is_empty() => Map::new(),
        Value::Number(n) if n.as_f64() == Some(0.0) => Map::new(),
        _ => return Err("frontmatter must be a mapping".into()),
    };
    Ok((meta, py_strip(body).to_owned()))
}

fn unknown_keys(map: &Map<String, Value>, allowed: &[&str]) -> Option<String> {
    let unknown: BTreeSet<&str> = map.keys().map(String::as_str).filter(|k| !allowed.contains(k)).collect();
    (!unknown.is_empty()).then(|| unknown.into_iter().collect::<Vec<_>>().join(", "))
}

fn falsy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Bool(true) => false,
    }
}

fn condition(value: &Value) -> Result<Option<Condition>, String> {
    let null = Value::Null;
    let map = match value {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        _ => return Err("condition must be a mapping with mcp and match (or check)".into()),
    };
    if let Some(unknown) = unknown_keys(map, &CONDITION_FIELDS) {
        return Err(format!("unknown condition keys: {unknown}; allowed: {}", CONDITION_FIELDS.join(", ")));
    }
    let get = |key: &str| map.get(key).unwrap_or(&null);
    let (server, tool) = get("mcp")
        .as_str()
        .filter(|t| t.trim_matches('/').contains('/'))
        .and_then(|t| t.split_once('/'))
        .ok_or("condition.mcp must name an MCP tool as server/tool")?;
    let args = match get("args") {
        value if falsy(value) => Map::new(),
        Value::Object(args) => args.clone(),
        _ => return Err("condition.args must be a mapping".into()),
    };
    let check = match get("check") {
        Value::Null => None,
        Value::String(check) if !py_strip(check).is_empty() => Some(py_strip(check).to_owned()),
        _ => return Err("condition.check must be a sentence saying when the condition holds".into()),
    };
    let has_match = !get("match").is_null();
    if check.is_some() == has_match {
        return Err("a condition needs exactly one of match (a fixed test) or check (plain words)".into());
    }
    if check.is_some() && (!get("where").is_null() || !get("key").is_null()) {
        return Err("where and key belong to a match condition; a check returns its own keys".into());
    }
    let check_model = match get("check_model") {
        Value::Null => None,
        Value::String(model) if model.contains('/') => Some(model.clone()),
        _ => return Err("condition.check_model must be a provider/model ref".into()),
    };
    let selector = match has_match {
        true => Some(Selector::parse(get("match"), get("where"), get("key")).map_err(|e| format!("condition: {e}"))?),
        false => None,
    };
    Ok(Some(Condition {
        server: py_strip(server).to_owned(),
        tool: py_strip(tool).to_owned(),
        args,
        selector,
        check,
        check_model,
        raw: value.clone(),
    }))
}

fn limits(value: &Value) -> Result<Limits, String> {
    let mut out = Limits::default();
    let map = match value {
        Value::Null => return Ok(out),
        Value::Object(map) => map,
        _ => return Err("limits must be a mapping of steps, minutes and tokens".into()),
    };
    if let Some(unknown) = unknown_keys(map, &["steps", "minutes", "tokens"]) {
        return Err(format!("unknown limits: {unknown}; allowed: steps, minutes, tokens"));
    }
    for (key, number) in map {
        for (name, low, high, _) in LIMITS {
            if name != key {
                continue;
            }
            let number = number
                .as_i64()
                .filter(|n| (low..=high).contains(n))
                .ok_or_else(|| format!("limits.{key} must be an integer from {low} to {high}"))?;
            match name {
                "steps" => out.steps = number,
                "minutes" => out.minutes = number,
                _ => out.tokens = number,
            }
        }
    }
    Ok(out)
}

/// One automation from file text; the error is a one-line reason.
pub fn parse_text(
    text: &str,
    name: &str,
    scope: &str,
    project_id: Option<&str>,
    project_path: Option<&str>,
    path: &str,
) -> Result<Automation, String> {
    check_name(&name.into())?;
    if text.len() > MAX_FILE_BYTES {
        return Err("file is too large".into());
    }
    let (meta, prompt) = split_frontmatter(text)?;
    if let Some(unknown) = unknown_keys(&meta, &FIELDS) {
        return Err(format!("unknown frontmatter keys: {unknown}; allowed: {}", FIELDS.join(", ")));
    }
    if prompt.is_empty() {
        return Err("the body (the prompt each run sends) is empty".into());
    }
    let null = Value::Null;
    let get = |key: &str| meta.get(key).unwrap_or(&null);
    let schedule = if get("at").is_null() {
        Schedule::parse(get("every"), get("cron"))?
    } else {
        if !get("every").is_null() || !get("cron").is_null() {
            return Err("set exactly one of every, cron or at".into());
        }
        if get("general_agent").is_null() {
            return Err("at is for a General agent's one-off reminder; it needs general_agent".into());
        }
        Schedule::At(super::schedule::parse_moment(get("at"))?)
    };
    let general_agent = match get("general_agent") {
        Value::Null => None,
        Value::String(id)
            if (1..=32).contains(&id.len())
                && id.starts_with(|c: char| c.is_ascii_lowercase())
                && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
        {
            if scope != "global" {
                return Err("general_agent is for global automations only (~/.nexus/automations)".into());
            }
            for (key, message) in [
                ("agent", "general_agent replaces agent; use one or the other"),
                ("directory", "general_agent replaces directory; a general agent routine has no directory"),
                ("condition", "a general_agent routine cannot have a condition; it checks its lines each run"),
                ("model", "a general_agent routine uses its agent's model; model is not allowed"),
                ("effort", "a general_agent routine uses its agent's effort; effort is not allowed"),
            ] {
                if !get(key).is_null() {
                    return Err(message.into());
                }
            }
            if get("run_in").as_str() == Some("worktree") {
                return Err("a general_agent routine cannot run in a worktree (run_in: worktree)".into());
            }
            Some(id.clone())
        }
        Value::String(_) => {
            return Err(
                "general_agent must be a General agent id: 1-32 lowercase letters, digits or '-', starting with a letter"
                    .into(),
            );
        }
        _ => return Err("general_agent must be a string".into()),
    };
    let directory = if general_agent.is_some() {
        String::new()
    } else if scope == "global" {
        let directory = get("directory")
            .as_str()
            .filter(|d| !py_strip(d).is_empty())
            .ok_or("a global automation needs directory: the folder its runs work in")?;
        let resolved = nx_base::paths::expand_user(directory);
        if !resolved.is_absolute() {
            return Err("directory must be an absolute path (or start with ~)".into());
        }
        // `str(Path(...))` drops repeated and trailing separators.
        resolved.components().collect::<PathBuf>().to_string_lossy().into_owned()
    } else {
        if !get("directory").is_null() {
            return Err("directory is for global automations; a project automation runs in its project".into());
        }
        project_path.unwrap_or("None").to_owned()
    };
    for key in ["description", "agent", "model", "effort"] {
        if !matches!(get(key), Value::Null | Value::String(_)) {
            return Err(format!("{key} must be a string"));
        }
    }
    let choice = |key: &str, default: &str, allowed: &[&str], message: &str| -> Result<String, String> {
        match meta.get(key) {
            None => Ok(default.to_owned()),
            // YAML reads a bare `off` as false.
            Some(Value::Bool(false)) if key == "notify" => Ok("off".into()),
            Some(Value::String(v)) if allowed.contains(&v.as_str()) => Ok(v.clone()),
            Some(_) => Err(message.to_owned()),
        }
    };
    let run_in = choice("run_in", "checkout", &["checkout", "worktree"], "run_in must be checkout or worktree")?;
    let batch = choice("batch", "one", &["one", "each", "auto"], "batch must be one, each or auto")?;
    let notify = choice("notify", "agent", &["agent", "failures", "off"], "notify must be agent, failures or off")?;
    let enabled = match meta.get("enabled") {
        None => true,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return Err("enabled must be true or false".into()),
    };
    let condition = condition(get("condition"))?;
    let text_of = |key: &str| get(key).as_str().map(str::to_owned);
    Ok(Automation {
        id: automation_id(scope, project_id, name),
        name: name.to_owned(),
        scope: scope.to_owned(),
        project_id: project_id.map(str::to_owned),
        path: path.to_owned(),
        directory,
        description: py_strip(get("description").as_str().unwrap_or_default()).to_owned(),
        schedule,
        prompt,
        agent: text_of("agent"),
        general_agent,
        model: text_of("model"),
        effort: text_of("effort"),
        run_in,
        enabled,
        condition,
        repeat: Repeat::parse(get("repeat"))?,
        batch,
        limits: limits(get("limits"))?,
        notify,
    })
}

/// `str(OSError)`.
pub(crate) fn os_error(error: &std::io::Error, path: &Path) -> String {
    let text = error.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    match error.raw_os_error() {
        Some(code) => format!("[Errno {code}] {text}: {}", py_repr(&path.to_string_lossy())),
        None => text.to_owned(),
    }
}

pub fn parse_file(
    path: &Path,
    scope: &str,
    project_id: Option<&str>,
    project_path: Option<&str>,
) -> Result<Automation, String> {
    use std::io::Read;
    // Only a regular file: a pipe or device named `*.md` would block the scheduler.
    let meta = std::fs::metadata(path).map_err(|e| os_error(&e, path))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", py_repr(&path.to_string_lossy())));
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut raw))
        .map_err(|e| os_error(&e, path))?;
    if raw.len() > MAX_FILE_BYTES {
        return Err("file is too large".into());
    }
    let text = String::from_utf8(raw).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        let byte = e.as_bytes().get(at).copied().unwrap_or_default();
        format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: invalid start byte")
    })?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    parse_text(&text, &stem, scope, project_id, project_path, &path.to_string_lossy())
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub automations: IndexMap<String, Automation>,
    pub problems: IndexMap<String, Problem>,
}

/// `(scope, project id, project path, folder)` for the global folder and every project's.
type Folder = (&'static str, Option<String>, Option<String>, PathBuf);

fn folders(projects: &[(String, String)]) -> Vec<Folder> {
    let mut out: Vec<Folder> = global_dir().ok().map(|d| ("global", None, None, d)).into_iter().collect();
    out.extend(projects.iter().map(|(id, path)| ("project", Some(id.clone()), Some(path.clone()), project_dir(path))));
    out
}

fn markdown(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".md"))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// Changes when any automation file is added, removed or edited.
pub fn stamps(projects: &[(String, String)]) -> Vec<(PathBuf, u128, u64)> {
    let mut out = Vec::new();
    for (_, _, _, folder) in folders(projects) {
        for path in markdown(&folder) {
            let Ok(meta) = std::fs::metadata(&path) else { break };
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            out.push((path, modified.map_or(0, |d| d.as_nanos()), meta.len()));
        }
    }
    out
}

pub fn load(projects: &[(String, String)]) -> Found {
    let mut found = Found::default();
    for (scope, pid, ppath, folder) in folders(projects) {
        for path in markdown(&folder) {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let id = automation_id(scope, pid.as_deref(), &stem);
            match parse_file(&path, scope, pid.as_deref(), ppath.as_deref()) {
                Ok(automation) => {
                    found.automations.insert(automation.id.clone(), automation);
                }
                Err(error) => {
                    let error = error.lines().next().unwrap_or("ValueError").to_owned();
                    found.problems.insert(
                        id.clone(),
                        Problem {
                            id,
                            name: stem,
                            scope: scope.into(),
                            project_id: pid.clone(),
                            path: path.to_string_lossy().into_owned(),
                            error,
                        },
                    );
                }
            }
        }
    }
    found
}

/// Whether `path` (absolute) is inside the global automations folder or a project's.
pub fn in_automation_folder(path: impl AsRef<Path>, project_paths: &[String]) -> bool {
    let target = resolve(&nx_base::paths::expand_user(&path.as_ref().to_string_lossy()));
    global_dir()
        .ok()
        .into_iter()
        .chain(project_paths.iter().map(project_dir))
        .any(|root| target.starts_with(resolve(&root)))
}

/// The run's first message: the body with placeholders filled; matches are fenced as untrusted data.
pub fn render_prompt(automation: &Automation, matches: &[Value], fired_at: &str) -> String {
    let mut block = String::new();
    if !matches.is_empty() {
        let values = Value::Array(matches.iter().map(|m| m.get("value").unwrap_or(m).clone()).collect());
        let payload = py_dumps(&values, &PyOptions::default().unicode().indented(2));
        let server = automation.condition.as_ref().map_or_else(|| "condition".to_owned(), Condition::target);
        block = nx_mcp::bridge::fence(&payload, &server, "automation-matches", MAX_PROMPT_MATCH_CHARS);
    }
    let mut body = automation
        .prompt
        .replace("{{count}}", &matches.len().to_string())
        .replace("{{name}}", &automation.name)
        .replace("{{fired_at}}", fired_at);
    if body.contains("{{matches}}") {
        body = body.replace("{{matches}}", if block.is_empty() { "(no matches)" } else { &block });
    } else if !block.is_empty() {
        body = format!("{body}\n\n{block}");
    }
    body
}

/// The first message of a General agent's routine run: check every line, tell what applies, or nothing.
pub fn render_routine_prompt(automation: &Automation, fired_at: &str) -> String {
    let lines = automation
        .prompt
        .replace("{{name}}", &automation.name)
        .replace("{{fired_at}}", fired_at);
    format!(
        "This is your routine \"{}\" ({fired_at}). Check every line below. Say what applies in one short message \
         with tell_user; if a check failed, say what could not be checked with tell_user; otherwise call \
         nothing_to_tell. You have no authority to act in this run: no user spoke, so you may only look and tell \
         the user what applies, nothing else.\n\n{lines}",
        automation.name
    )
}
