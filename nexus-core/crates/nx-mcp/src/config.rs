//! `[mcp.servers.<name>]` entries: dialects, interpolation and validation.
//!
//! Entries use the keys other MCP clients write, so a server copied from VS Code, Claude Code or
//! Desktop, Cursor, Cline, Windsurf, Gemini CLI, OpenCode or Zed works as it is (`nexus config
//! import-mcp` copies a whole file). A bad entry is an error for that server only.
//!
//! Keys that other clients write for approval or UI (`autoApprove`, `trust`, `description`…) are
//! accepted and reported, never acted on; a tool call stays with the permission rules.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use nx_base::compat::{py_repr, py_strip};
use nx_config::url::urlsplit;
use regex::Regex;
use serde_json::{Map, Value, json};

pub const DEFAULT_CONNECT_TIMEOUT: f64 = 20.0;
pub const DEFAULT_CALL_TIMEOUT: f64 = 60.0;
pub const MAX_TIMEOUT: f64 = 600.0;
pub const TRANSPORTS: [&str; 3] = ["stdio", "http", "sse"];
const KEYS: [&str; 22] = [
    "command",
    "args",
    "env",
    "environment",
    "cwd",
    "url",
    "serverUrl",
    "httpUrl",
    "headers",
    "transport",
    "type",
    "transportType",
    "enabled",
    "disabled",
    "includeTools",
    "excludeTools",
    "disabledTools",
    "timeout",
    "call_timeout_s",
    "connect_timeout_s",
    "oauth",
    "",
];
// The last two: loading is a global setting now ([mcp] full_definitions).
const SHOWN_ONLY: [&str; 16] = [
    "autoApprove",
    "alwaysAllow",
    "trust",
    "auth",
    "headersHelper",
    "description",
    "gallery",
    "version",
    "dev",
    "icon",
    "source",
    "networkTimeout",
    "settings",
    "sandboxEnabled",
    "watchPaths",
    "$schema",
];
const SHOWN_ONLY_LOADING: [&str; 2] = ["tool_loading", "alwaysLoad"];

static VAR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\$\{([^}]+)\}|\{env:([A-Za-z_][A-Za-z0-9_]*)\}").ok());

/// One server's entry is unusable.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct McpConfigError(pub String);

fn bad(message: impl Into<String>) -> McpConfigError {
    McpConfigError(message.into())
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerConfig {
    pub name: String,
    /// `stdio`, `http` or `sse`.
    pub transport: &'static str,
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub connect_timeout: f64,
    pub call_timeout: f64,
    /// Accepted keys that Nexus does not act on.
    pub ignored: Vec<String>,
    /// Remote only: `None` is off; a table (maybe empty) signs in through OAuth.
    pub oauth: Option<Map<String, Value>>,
}

impl ServerConfig {
    /// Facts for status and `/api/mcp/{name}`: no argument values, env values, header values or URL
    /// credentials.
    pub fn describe(&self) -> Map<String, Value> {
        let mut info = json!({
            "transport": self.transport, "enabled": self.enabled, "include": self.include, "exclude": self.exclude,
            "connect_timeout": self.connect_timeout, "call_timeout": self.call_timeout, "ignored_keys": self.ignored,
        });
        if self.transport == "stdio" {
            info["command"] =
                Path::new(&self.command).file_name().map_or(String::new(), |n| n.to_string_lossy().into()).into();
            info["arg_count"] = self.args.len().into();
            info["env_names"] = self.env.keys().cloned().collect::<Vec<_>>().into();
            info["cwd"] = self.cwd.clone().into();
        } else {
            let parts = urlsplit(&self.url).unwrap_or_default();
            let port = parts.port().ok().flatten().filter(|p| *p != 0);
            let mut host = parts.hostname();
            if host.contains(':') && !host.starts_with('[') {
                host = format!("[{host}]"); // a bracketed IPv6 literal stays a valid URL
            }
            let port = port.map_or(String::new(), |p| format!(":{p}"));
            info["url"] = format!("{}://{host}{port}{}", parts.scheme, parts.path).into();
            info["header_names"] = self.headers.keys().cloned().collect::<Vec<_>>().into();
            info["oauth"] = self.oauth.is_some().into();
        }
        match info {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

struct Context<'a> {
    workspace: &'a str,
    /// A write accepts a `${env:NAME}` that is not set here yet.
    allow_missing: bool,
}

/// `${env:VAR}`, `${VAR}`, `${VAR:-default}`, `{env:VAR}`, `${userHome}`; a missing variable is an error.
pub fn interpolate(text: &str, workspace: &str) -> Result<String, McpConfigError> {
    Context { workspace, allow_missing: false }.interpolate(text)
}

impl Context<'_> {
    fn expression(&self, expr: &str) -> Result<String, McpConfigError> {
        if expr.starts_with("input:") {
            return Err(bad("${input:…} is not supported: Nexus never prompts for server inputs"));
        }
        if expr == "workspaceFolder" || expr == "workspaceFolderBasename" {
            if self.workspace.is_empty() {
                return Err(bad("${workspaceFolder} is not available: servers are shared by every project"));
            }
            return Ok(if expr == "workspaceFolder" {
                self.workspace.to_string()
            } else {
                Path::new(self.workspace).file_name().map_or(String::new(), |n| n.to_string_lossy().into())
            });
        }
        if expr == "userHome" {
            return Ok(nx_base::paths::user_home().to_string_lossy().into());
        }
        if expr == "pathSeparator" || expr == "/" {
            return Ok("/".into());
        }
        self.variable(expr.strip_prefix("env:").unwrap_or(expr))
    }

    fn variable(&self, expr: &str) -> Result<String, McpConfigError> {
        let (name, default) = match expr.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (expr, None),
        };
        let value = (!name.is_empty() && !name.contains(['=', '\0'])).then(|| std::env::var_os(name)).flatten();
        match (value, default) {
            (Some(value), _) => Ok(value.to_string_lossy().into()),
            (None, Some(default)) => Ok(default.to_string()),
            (None, None) if self.allow_missing => Ok(String::new()),
            (None, None) => Err(bad(format!("environment variable {name} is not set"))),
        }
    }

    fn interpolate(&self, text: &str) -> Result<String, McpConfigError> {
        let Some(pattern) = VAR.as_ref() else { return Err(bad("interpolation is unavailable")) };
        let mut out = String::new();
        let mut at = 0;
        for found in pattern.captures_iter(text) {
            let Some(whole) = found.get(0) else { continue };
            out.push_str(text.get(at..whole.start()).unwrap_or(""));
            out.push_str(&match (found.get(1), found.get(2)) {
                (_, Some(name)) => self.variable(name.as_str())?,
                (Some(expr), None) => self.expression(expr.as_str())?,
                (None, None) => String::new(),
            });
            at = whole.end();
        }
        out.push_str(text.get(at..).unwrap_or(""));
        Ok(out)
    }

    fn mapping(&self, value: Option<&Value>, what: &str) -> Result<BTreeMap<String, String>, McpConfigError> {
        let mut out = BTreeMap::new();
        let Some(value) = value else { return Ok(out) };
        for (key, item) in table(value, what)? {
            let text = match item {
                Value::String(s) => s.clone(),
                Value::Bool(b) => if *b { "True" } else { "False" }.into(),
                Value::Number(n) => n.to_string(),
                _ => return Err(bad(format!("{what}.{key} must be a string"))),
            };
            out.insert(key.clone(), self.interpolate(&text)?);
        }
        Ok(out)
    }
}

fn strings(value: Option<&Value>, what: &str) -> Result<Vec<String>, McpConfigError> {
    let Some(value) = value else { return Ok(Vec::new()) };
    value
        .as_array()
        .and_then(|a| a.iter().map(|v| v.as_str().map(str::to_string)).collect())
        .ok_or_else(|| bad(format!("{what} must be a list of strings")))
}

fn table<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, McpConfigError> {
    value.as_object().ok_or_else(|| bad(format!("{what} must be a table of strings")))
}

fn seconds(entry: &Map<String, Value>, default: f64, keys: &[&str]) -> Result<f64, McpConfigError> {
    for key in keys {
        let Some(value) = entry.get(*key) else { continue };
        let mut value = value
            .as_f64()
            .filter(|v| value.is_number() && *v > 0.0)
            .ok_or_else(|| bad(format!("{key} must be a positive number")))?;
        if *key == "timeout" && value >= 1000.0 {
            value /= 1000.0; // milliseconds (Claude Code, OpenCode, Gemini)
        }
        return Ok(value.min(MAX_TIMEOUT));
    }
    Ok(default)
}

const OAUTH_KEYS: [&str; 4] = ["scope", "client_id", "client_secret", "redirect_port"];

/// `oauth = true`, `false` or a table (`scope`, `client_id`, `client_secret`). Unset: on unless the
/// entry sends its own `Authorization`.
fn oauth(
    entry: &Map<String, Value>,
    headers: &BTreeMap<String, String>,
) -> Result<Option<Map<String, Value>>, McpConfigError> {
    let Some(value) = entry.get("oauth") else {
        let own = headers.keys().any(|k| k.to_lowercase() == "authorization");
        return Ok((!own).then(Map::new));
    };
    if let Some(on) = value.as_bool() {
        return Ok(on.then(Map::new));
    }
    let value = value.as_object().ok_or_else(|| bad("oauth must be true, false or a table"))?;
    let mut unknown: Vec<&str> = value.keys().map(String::as_str).filter(|k| !OAUTH_KEYS.contains(k)).collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(bad(format!("unknown oauth keys: {}", unknown.join(", "))));
    }
    if value.get("redirect_port").is_some_and(|p| !p.as_i64().is_some_and(|p| (1024..=65535).contains(&p))) {
        return Err(bad("oauth.redirect_port must be a port from 1024 to 65535"));
    }
    if value.iter().any(|(k, v)| k != "redirect_port" && !v.as_str().is_some_and(|s| !s.is_empty())) {
        return Err(bad("oauth.scope, oauth.client_id and oauth.client_secret must be non-empty strings"));
    }
    if value.contains_key("client_secret") && !value.contains_key("client_id") {
        return Err(bad("oauth.client_secret needs oauth.client_id"));
    }
    let context = Context { workspace: "", allow_missing: false };
    let mut out = Map::new();
    for (key, item) in value {
        let item = match item.as_str() {
            Some(text) => context.interpolate(text)?.into(),
            None => item.clone(),
        };
        out.insert(key.clone(), item);
    }
    Ok(Some(out))
}

pub fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Validate one entry. The error names the problem (never including a secret value).
pub fn parse(name: &str, entry: &Value, workspace: &str) -> Result<ServerConfig, McpConfigError> {
    parse_with(name, entry, &Context { workspace, allow_missing: false })
}

/// [`parse`] for a write: a `${env:NAME}` that is not set here yet is accepted (the row then says which
/// one is missing). Everything else is checked as it is when a server starts.
pub fn validate(name: &str, entry: &Value, workspace: &str) -> Result<ServerConfig, McpConfigError> {
    parse_with(name, entry, &Context { workspace, allow_missing: true })
}

fn parse_with(name: &str, entry: &Value, context: &Context) -> Result<ServerConfig, McpConfigError> {
    let workspace = context.workspace;
    if !valid_name(name) {
        return Err(bad("server names use letters, digits, '.', '_' and '-' (up to 32 characters)"));
    }
    let entry = entry.as_object().ok_or_else(|| bad("a server entry must be a table"))?;
    let shown = |k: &str| SHOWN_ONLY.contains(&k) || SHOWN_ONLY_LOADING.contains(&k);
    let mut unknown: Vec<&str> =
        entry.keys().map(String::as_str).filter(|k| (k.is_empty() || !KEYS.contains(k)) && !shown(k)).collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(bad(format!("unknown keys: {}", unknown.join(", "))));
    }
    let mut ignored: Vec<String> = entry.keys().filter(|k| shown(k)).cloned().collect();
    ignored.sort();
    let first = |keys: &[&str]| keys.iter().find_map(|k| entry.get(*k));
    let truthy = |v: Option<&Value>| match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(v) => v.as_f64() != Some(0.0),
    };
    let command = entry.get("command");
    let url = first(&["url", "serverUrl", "httpUrl"]);
    let transport = if let Some(declared) = first(&["transport", "type", "transportType"]).filter(|v| !v.is_null()) {
        match declared.as_str().map(str::to_lowercase).as_deref() {
            Some("stdio" | "local") => "stdio",
            Some("http" | "streamable-http" | "streamablehttp" | "remote") => "http",
            Some("sse") => "sse",
            _ => {
                let shown = declared.as_str().map_or_else(|| declared.to_string(), py_repr);
                return Err(bad(format!("transport {shown} is not supported (stdio, http or sse)")));
            }
        }
    } else if truthy(command) {
        "stdio"
    } else if truthy(url) {
        let path = url.and_then(Value::as_str).map(|u| u.split('?').next().unwrap_or("").trim_end_matches('/'));
        if path.is_some_and(|p| p.ends_with("/sse")) { "sse" } else { "http" }
    } else {
        return Err(bad("give `command` (a local server) or `url` (a remote one)"));
    };
    let disabled = truthy(entry.get("disabled"));
    let enabled = match entry.get("enabled") {
        None => !disabled,
        Some(value) => value.as_bool().ok_or_else(|| bad("enabled and disabled must be true or false"))?,
    };
    let mut config = ServerConfig {
        name: name.to_string(),
        transport,
        enabled,
        command: String::new(),
        args: Vec::new(),
        env: BTreeMap::new(),
        cwd: None,
        url: String::new(),
        headers: BTreeMap::new(),
        include: strings(entry.get("includeTools"), "includeTools")?,
        exclude: strings(entry.get("excludeTools").or_else(|| entry.get("disabledTools")), "excludeTools")?,
        connect_timeout: seconds(entry, DEFAULT_CONNECT_TIMEOUT, &["connect_timeout_s"])?,
        call_timeout: seconds(entry, DEFAULT_CALL_TIMEOUT, &["call_timeout_s", "timeout"])?,
        ignored,
        oauth: None,
    };
    let env_value = entry.get("env").or_else(|| entry.get("environment"));
    if transport == "stdio" {
        let mut env = env_value.cloned();
        let (command, args) = match command {
            // OpenCode: the whole argv
            Some(value @ Value::Array(_)) => {
                let mut argv = strings(Some(value), "command")?;
                let command = if argv.is_empty() { String::new() } else { argv.remove(0) };
                (Some(command), argv)
            }
            // Zed: {path, args, env}
            Some(Value::Object(zed)) => {
                let mut args = strings(zed.get("args"), "command.args")?;
                let mut merged = match zed.get("env") {
                    Some(v) => table(v, "command.env")?.clone(),
                    None => Map::new(),
                };
                if let Some(outer) = env_value {
                    merged.extend(table(outer, "env")?.clone());
                }
                env = Some(Value::Object(merged));
                if entry.contains_key("args") {
                    args.extend(strings(entry.get("args"), "args")?);
                }
                (zed.get("path").and_then(Value::as_str).map(str::to_string), args)
            }
            value => (value.and_then(Value::as_str).map(str::to_string), strings(entry.get("args"), "args")?),
        };
        let command =
            command.filter(|c| !py_strip(c).is_empty()).ok_or_else(|| bad("command must be a non-empty string"))?;
        config.env = context.mapping(env.as_ref(), "env")?;
        config.cwd = match entry.get("cwd").filter(|v| !v.is_null()) {
            Some(value) => {
                let cwd = value.as_str().ok_or_else(|| bad("cwd must be a string"))?;
                let mut cwd = context.interpolate(cwd)?;
                if !workspace.is_empty() && !Path::new(&cwd).is_absolute() {
                    cwd = Path::new(workspace).join(&cwd).to_string_lossy().into();
                }
                Some(cwd)
            }
            None => (!workspace.is_empty()).then(|| workspace.to_string()),
        };
        config.command = context.interpolate(&command)?;
        config.args = args.iter().map(|a| context.interpolate(a)).collect::<Result<_, _>>()?;
        return Ok(config);
    }
    let url = url
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .ok_or_else(|| bad("url must start with http:// or https://"))?;
    config.headers = context.mapping(entry.get("headers"), "headers")?;
    config.url = context.interpolate(url)?;
    config.oauth = oauth(entry, &config.headers)?;
    Ok(config)
}

const GENERIC_LABELS: [&str; 13] =
    ["www", "mcp", "api", "app", "server", "sse", "com", "net", "org", "io", "dev", "ai", "co"];

/// A server name from its address: `https://mcp.linear.app/sse` is `linear`; a number is added when it
/// is taken.
pub fn name_from_url(url: &str, taken: &[String]) -> String {
    let url = if url.contains("//") { url.to_string() } else { format!("https://{url}") };
    let host = urlsplit(&url).map(|p| p.hostname()).unwrap_or_default();
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    let useful = labels.iter().find(|l| !GENERIC_LABELS.contains(&l.to_lowercase().as_str()));
    let label = useful.or_else(|| labels.first()).copied().unwrap_or("mcp");
    let mut cleaned = String::new();
    for c in label.chars() {
        if c.is_ascii_alphanumeric() || "_.-".contains(c) {
            cleaned.push(c);
        } else if !cleaned.ends_with('-') {
            cleaned.push('-');
        }
    }
    let trimmed = cleaned.trim_matches(['-', '.', '_']);
    let mut base: String = if trimmed.is_empty() { "mcp".into() } else { trimmed.chars().take(28).collect() };
    if !base.starts_with(|c: char| c.is_alphanumeric()) {
        base = format!("mcp-{base}").chars().take(28).collect();
    }
    let taken: HashSet<&String> = taken.iter().collect();
    let mut name = base.clone();
    let mut number = 2;
    while taken.contains(&name) {
        name = format!("{base}-{number}");
        number += 1;
    }
    name
}

/// `(valid servers, {name: error})` for the whole `[mcp.servers]` table, in file order.
pub type Parsed = (Vec<(String, ServerConfig)>, Vec<(String, String)>);

pub fn parse_all(entries: &Value, workspace: &str) -> Parsed {
    let mut servers = Vec::new();
    let mut errors = Vec::new();
    for (name, entry) in entries.as_object().into_iter().flatten() {
        match parse(name, entry, workspace) {
            Ok(config) => servers.push((name.clone(), config)),
            Err(error) => errors.push((name.clone(), error.0)),
        }
    }
    (servers, errors)
}
