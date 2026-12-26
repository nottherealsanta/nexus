//! Permission rules: `allow`, `ask` or `deny` per tool and per pattern (PLAN.md D7).
//!
//! A rule is `tool` (every call) or `tool(pattern)` (a glob over the call's key) with an action:
//!
//! ```text
//! bash                      = "ask"      # every bash command asks
//! "bash(git status*)"       = "allow"    # except this one
//! "bash(git push*)"         = "deny"     # never
//! "read(*.env)"             = "deny"
//! ```
//!
//! The key is `bash`: the command; `read`, `grep`, `glob`, `edit`, `patch`, `write`, `lsp`: the path
//! (relative to the session directory with symlinks resolved, or absolute when outside it; a `patch`
//! has one key per file it touches, and an `edit(...)` rule also governs `patch`); `web_fetch` and
//! `firecrawl`: the URL without credentials, query or fragment; `web_search`: the query. Other tools
//! have no key, so only a bare `tool` rule can match them. In a pattern `*` matches any characters
//! (including `/`), `?` one character, and `\` escapes.
//!
//! Order of decision:
//!
//! 1. Any matching `deny` wins, wherever it is (config or agent).
//! 2. Otherwise the last matching rule of `[tools.permission]` in the config file decides `allow` or `ask`.
//! 3. An agent file's `permission:` rules (only `ask` and `deny`: an agent narrows what the user
//!    allowed, it never widens it) add `ask`.
//! 4. No rule: the session's `permission` setting, and the tools that never ask.
//!
//! For `bash` a compound command (`;`, `&&`, `|`, `$(…)`, …) is never matched by an `allow` pattern,
//! and `deny`/`ask` patterns are tested on the whole command and on every part, so `bash(rm -rf*)`
//! also catches `cd build && rm -rf .`. This is a guard against mistakes, not a sandbox: bash can
//! still reach files that `read` would refuse.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use nx_base::compat::{fnmatchcase, is_py_space, py_repr, py_strip};
use regex::Regex;
use serde_json::Value;

use crate::config::{ConfigError, ConfigFile};
use crate::shell_syntax::analyze_command;
use crate::{patch_paths, url};

pub const ACTIONS: [&str; 3] = ["allow", "ask", "deny"];
pub const MAX_PATTERN: usize = 1024;
pub const MAX_RULES: usize = 256;
pub const PATH_TOOLS: [&str; 8] = ["ls", "read", "grep", "glob", "edit", "patch", "write", "lsp"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Allow,
    Ask,
    Deny,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Allow, Self::Ask, Self::Deny].into_iter().find(|a| a.as_str() == text)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// A tool name or a glob over names (`mcp__github__*`).
    pub tool: String,
    /// `None`: every call of the tool.
    pub pattern: Option<String>,
    pub action: Action,
}

impl Rule {
    pub fn text(&self) -> String {
        match &self.pattern {
            None => self.tool.clone(),
            Some(pattern) => format!("{}({pattern})", self.tool),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub action: Action,
    pub rule: String,
    /// `config` or `agent`.
    pub source: &'static str,
}

impl Verdict {
    pub fn reason(&self) -> String {
        format!("permission rule `{}` ({})", self.rule, self.source)
    }
}

/// `(tool, pattern)` of a rule key, or what is wrong with it.
pub fn parse_rule(text: &str) -> Result<(String, Option<String>), String> {
    let stripped = py_strip(text);
    let (name, pattern) = match stripped.split_once('(') {
        None => (stripped, None),
        Some((name, rest)) => {
            let Some(pattern) = rest.strip_suffix(')') else {
                return Err(format!("{}: missing closing ')'", py_repr(text)));
            };
            if pattern.is_empty() {
                return Err(format!("{}: empty pattern", py_repr(text)));
            }
            if pattern.chars().count() > MAX_PATTERN {
                return Err(format!("{}: pattern is too long", py_repr(text)));
            }
            (name, Some(pattern.to_string()))
        }
    };
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_*?".contains(&b));
    if !valid {
        return Err(format!("{}: {} is not a tool name", py_repr(text), py_repr(name)));
    }
    Ok((name.to_string(), pattern))
}

/// Rules from a config table or frontmatter map, in order, and a problem per rejected entry.
///
/// Each entry is `rule = action`. Order is the file's order. `agent` refuses `allow`.
pub fn parse_rules(value: &Value, agent: bool) -> (Vec<Rule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut problems = Vec::new();
    let Some(map) = value.as_object() else {
        return (rules, vec!["expected a table of rule = action".into()]);
    };
    for (key, action) in map {
        if rules.len() >= MAX_RULES {
            problems.push(format!("more than {MAX_RULES} rules"));
            continue;
        }
        let (tool, pattern) = match parse_rule(key) {
            Ok(parsed) => parsed,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        match action.as_str().and_then(Action::parse) {
            None => problems.push(format!("{}: action must be one of {}", py_repr(key), ACTIONS.join(", "))),
            Some(Action::Allow) if agent => problems.push(format!(
                "{}: an agent's rules can only ask or deny; allow comes from the config file",
                py_repr(key)
            )),
            Some(action) => rules.push(Rule { tool, pattern, action }),
        }
    }
    (rules, problems)
}

// -- keys ----------------------------------------------------------------------

/// `os.path.realpath`: resolve symlinks of what exists, keep the rest.
pub(crate) fn realpath(path: &Path) -> PathBuf {
    fn walk(out: &mut PathBuf, path: &Path, links: &mut u32) {
        for part in path.components() {
            match part {
                Component::RootDir => *out = PathBuf::from("/"),
                Component::CurDir | Component::Prefix(_) => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(name) => {
                    out.push(name);
                    if let Ok(target) = std::fs::read_link(&out)
                        && *links < 40
                    {
                        *links += 1;
                        out.pop();
                        walk(out, &target, links);
                    }
                }
            }
        }
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| "/".into()).join(path)
    };
    let mut out = PathBuf::from("/");
    walk(&mut out, &absolute, &mut 0);
    out
}

pub fn path_key(workspace: &Path, raw: &str) -> String {
    let root = realpath(workspace);
    let target = realpath(&root.join(raw));
    if target == root {
        return ".".into();
    }
    target.strip_prefix(&root).unwrap_or(&target).to_string_lossy().into_owned()
}

/// A path argument that cannot be turned into a key (Python raises here).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BadPath;

/// The strings a rule pattern is matched against, or `None` when this call has no key.
pub fn call_keys(tool: &str, args: &Value, workspace: &Path) -> Result<Option<Vec<String>>, BadPath> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let key = |raw: &str| if raw.contains('\0') { Err(BadPath) } else { Ok(path_key(workspace, raw)) };
    Ok(match tool {
        "bash" => text("command").map(|c| vec![c.to_string()]),
        "patch" => {
            let Some(patch) = args.get("patch").or_else(|| args.get("input")).and_then(Value::as_str) else {
                return Ok(None);
            };
            // A patch the tool would refuse has no key.
            let Some(paths) = patch_paths::paths(patch) else { return Ok(None) };
            let keys = paths.iter().map(|p| key(p)).collect::<Result<Vec<_>, _>>()?;
            (!keys.is_empty()).then_some(keys)
        }
        _ if PATH_TOOLS.contains(&tool) => {
            let raw = match args.get("path") {
                None if matches!(tool, "grep" | "glob" | "ls") => Some("."),
                value => value.and_then(Value::as_str),
            };
            match raw {
                Some(raw) => Some(vec![key(if raw.is_empty() { "." } else { raw })?]),
                None => None,
            }
        }
        "web_fetch" | "firecrawl" => text("url").and_then(|raw| {
            let parts = url::urlsplit(py_strip(raw))?;
            let host = parts.hostname();
            let mut authority = if host.contains(':') { format!("[{host}]") } else { host };
            if let Some(port) = parts.port().ok()?.filter(|p| *p != 0) {
                authority.push_str(&format!(":{port}"));
            }
            Some(vec![format!("{}://{authority}{}", parts.scheme, parts.path)])
        }),
        "web_search" => {
            text("query").map(|q| vec![q.split(is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")])
        }
        _ => None,
    })
}

// -- matching ------------------------------------------------------------------

fn compile(pattern: &str) -> Option<Regex> {
    static CACHE: LazyLock<Mutex<HashMap<String, Regex>>> = LazyLock::new(Default::default);
    if let Some(found) = CACHE.lock().ok().and_then(|c| c.get(pattern).cloned()) {
        return Some(found);
    }
    let mut out = String::from(r"\A(?s:");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek().is_some() => {
                out.push_str(&regex::escape(chars.next()?.encode_utf8(&mut [0; 4])));
            }
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            c => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    out.push_str(r")\z");
    let regex = Regex::new(&out).ok()?;
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(pattern.to_string(), regex.clone());
    }
    Some(regex)
}

/// A pattern that will not compile cannot be decided: it matches for `deny`/`ask`, never for `allow`.
fn glob(pattern: &str, text: &str, action: Action) -> bool {
    compile(pattern).map_or(action != Action::Allow, |r| r.is_match(text))
}

fn bash_matches(pattern: &str, command: &str, action: Action) -> bool {
    let (parts, compound) = analyze_command(command);
    if action == Action::Allow {
        return !compound && glob(pattern, command, action);
    }
    glob(pattern, command, action) || (compound && parts.iter().any(|p| glob(pattern, p, action)))
}

pub fn matches(rule: &Rule, tool: &str, keys: Option<&[String]>) -> bool {
    // A rule written for `edit` also governs `patch`, which edits files the same way.
    let names: &[&str] = match tool {
        "patch" => &["patch", "edit"],
        "ls" => &["ls", "read"],
        _ => std::slice::from_ref(&tool),
    };
    if !names.iter().any(|name| fnmatchcase(name, &rule.tool)) {
        return false;
    }
    let Some(pattern) = &rule.pattern else { return true };
    let Some(first) = keys.and_then(<[String]>::first) else { return false };
    if tool == "bash" {
        return bash_matches(pattern, first, rule.action);
    }
    let mut keys = keys.unwrap_or_default().iter();
    // One denied file denies a patch.
    if rule.action == Action::Allow {
        keys.all(|k| glob(pattern, k, rule.action))
    } else {
        keys.any(|k| glob(pattern, k, rule.action))
    }
}

/// The verdict of the rules for this call, or `None` when none applies (see the module docs).
pub fn decide(tool: &str, args: &Value, workspace: &Path, config: &[Rule], agent: &[Rule]) -> Option<Verdict> {
    let keys = match call_keys(tool, args, workspace) {
        Ok(keys) => keys,
        Err(BadPath) => return Some(Verdict { action: Action::Deny, rule: "invalid path".into(), source: "config" }),
    };
    let hits: Vec<(&Rule, &'static str)> = config
        .iter()
        .map(|r| (r, "config"))
        .chain(agent.iter().map(|r| (r, "agent")))
        .filter(|(rule, _)| matches(rule, tool, keys.as_deref()))
        .collect();
    let verdict = |action, rule: &Rule, source| Some(Verdict { action, rule: rule.text(), source });
    if let Some((rule, source)) = hits.iter().find(|(r, _)| r.action == Action::Deny) {
        return verdict(Action::Deny, rule, source);
    }
    let last = hits.iter().rev().find(|(_, s)| *s == "config");
    if let Some((rule, _)) = last.filter(|(r, _)| r.action == Action::Ask) {
        return verdict(Action::Ask, rule, "config");
    }
    if let Some((rule, _)) = hits.iter().find(|(r, s)| r.action == Action::Ask && *s == "agent") {
        return verdict(Action::Ask, rule, "agent");
    }
    last.and_then(|(rule, _)| verdict(Action::Allow, rule, "config"))
}

// -- the config file's rules -----------------------------------------------------

/// `[tools.permission]` from the config file; rules that do not parse are skipped (and listed by
/// Settings). On `Err` the rules are unknown: the caller must refuse or ask, never allow.
pub fn config_rules() -> Result<Vec<Rule>, ConfigError> {
    config_rules_from(&ConfigFile::user()?)
}

pub fn config_rules_from(config: &ConfigFile) -> Result<Vec<Rule>, ConfigError> {
    let data = config.document()?.data;
    Ok(data["tools"].get("permission").map(|v| parse_rules(v, false).0).unwrap_or_default())
}
