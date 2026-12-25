//! Command hooks (PLAN.md H).
//!
//! Command hooks configured as `[[hooks.<Event>]]` in config.toml. A hook is argv run with no shell
//! (unless `shell = true`), with the invocation as JSON on stdin and a fixed safe environment. Exit 0
//! allows. Its stdout may be one JSON object:
//!
//! ```text
//! {"decision": "allow|warn|block|modify", "message": "...", "tool_input": {...}, "context": "..."}
//! ```
//!
//! A non-zero exit, a timeout or a crash is handled by `on_nonzero` (`warn` by default; `block` or
//! `ignore`). Hooks are policy, not permission: a `modify` result is validated and approved again by
//! the caller.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use nx_base::compat::{py_repr, py_strip};
use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::config::{ConfigError, ConfigFile};
use crate::permissions::{Action, Rule, call_keys, matches, parse_rule};

pub const EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "TurnEnd", "SessionEnd"];
pub const DECISIONS: [&str; 4] = ["allow", "warn", "block", "modify"];
pub const ON_NONZERO: [&str; 3] = ["warn", "block", "ignore"];
pub const DEFAULT_TIMEOUT: f64 = 10.0;
pub const MAX_TIMEOUT: f64 = 600.0;
pub const MAX_STDIN: usize = 256 * 1024;
pub const MAX_STDOUT: usize = 64 * 1024;
pub const MAX_HOOKS: usize = 64;
const SAFE_ENV: [&str; 8] = ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "TZ", "USER", "SHELL"];

#[derive(Clone, Debug, PartialEq)]
pub struct Hook {
    pub event: String,
    pub name: String,
    pub command: Vec<String>,
    pub shell: bool,
    pub matcher: Option<Rule>,
    pub on_nonzero: String,
    pub timeout: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookOutcome {
    pub hook: String,
    pub event: String,
    /// `allow`, `warn`, `block`, `modify` or `ignored`.
    pub decision: String,
    pub message: String,
    pub tool_input: Option<Value>,
    pub context: String,
    pub error: String,
    pub seconds: f64,
}

/// Hooks in file order and a problem per rejected entry; good entries still apply.
pub fn parse_hooks(value: &Value) -> (Vec<Hook>, Vec<String>) {
    let mut hooks = Vec::new();
    let mut problems = Vec::new();
    let Some(events) = value.as_object() else { return (hooks, vec!["hooks: expected a table".into()]) };
    for (event, entries) in events {
        if !EVENTS.contains(&event.as_str()) {
            problems.push(format!("hooks.{event}: unknown event (one of {})", EVENTS.join(", ")));
            continue;
        }
        let Some(entries) = entries.as_array() else {
            problems.push(format!("hooks.{event}: expected an array of tables"));
            continue;
        };
        for (index, entry) in entries.iter().enumerate() {
            let parsed = if hooks.len() >= MAX_HOOKS {
                Err(format!("more than {MAX_HOOKS} hooks"))
            } else {
                parse_one(event, entry)
            };
            match parsed {
                Ok(hook) => hooks.push(hook),
                Err(error) => problems.push(format!("hooks.{event}[{index}]: {error}")),
            }
        }
    }
    (hooks, problems)
}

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

fn parse_one(event: &str, entry: &Value) -> Result<Hook, String> {
    let entry = entry.as_object().ok_or("expected a table")?;
    if entry.get("type").is_some_and(|t| t != "command") {
        return Err("only type = \"command\" is supported".into());
    }
    let shell = match entry.get("shell") {
        None => false,
        Some(value) => value.as_bool().ok_or("shell must be true or false")?,
    };
    let command = entry.get("command");
    let argv: Vec<String> = if shell {
        let text = command.and_then(Value::as_str).filter(|c| !py_strip(c).is_empty());
        vec![text.ok_or("with shell = true, command must be a string")?.to_string()]
    } else {
        command
            .and_then(Value::as_array)
            .and_then(|a| a.iter().map(|v| v.as_str().map(str::to_string)).collect::<Option<Vec<_>>>())
            .filter(|a| a.first().is_some_and(|first| !first.is_empty()))
            .ok_or("command must be a non-empty list of strings (argv, no shell)")?
    };
    let name = match entry.get("name").filter(|v| truthy(v)) {
        Some(name) => name.as_str().map(str::to_string),
        None => Some(Path::new(&argv[0]).file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())),
    };
    let name = name
        .filter(|n| !py_strip(n).is_empty() && n.chars().count() <= 80)
        .ok_or("name must be short text")?;
    let on_nonzero = match entry.get("on_nonzero") {
        None => "warn",
        Some(value) => value
            .as_str()
            .filter(|v| ON_NONZERO.contains(v))
            .ok_or_else(|| format!("on_nonzero must be one of {}", ON_NONZERO.join(", ")))?,
    };
    let timeout = match entry.get("timeout_s") {
        None => Some(DEFAULT_TIMEOUT),
        Some(value) => value.is_number().then(|| value.as_f64()).flatten(),
    };
    let timeout = timeout
        .filter(|t| *t > 0.0 && *t <= MAX_TIMEOUT)
        .ok_or_else(|| format!("timeout_s must be above 0 and at most {}", MAX_TIMEOUT as i64))?;
    let matcher = match entry.get("matcher").filter(|v| !v.is_null()) {
        None => None,
        Some(text) => {
            if !["PreToolUse", "PostToolUse"].contains(&event) {
                return Err("matcher applies to PreToolUse and PostToolUse only".into());
            }
            let (tool, pattern) = parse_rule(text.as_str().ok_or("rule must be text")?)?;
            Some(Rule { tool, pattern, action: Action::Deny }) // any-key matching, as for deny rules
        }
    };
    Ok(Hook {
        event: event.to_string(),
        name: py_strip(&name).to_string(),
        command: argv,
        shell,
        matcher,
        on_nonzero: on_nonzero.to_string(),
        timeout,
    })
}

/// `format(x, "g")` for the range a time limit can have.
fn general(value: f64) -> String {
    if value < 1e-4 {
        return format!("{value:e}").replace("e-", "e-0");
    }
    let digits = (5 - value.log10().floor() as i64).max(0) as usize;
    let text = format!("{value:.digits$}");
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text }
}

fn environment(workspace: &Path, event: &str, payload: &Value) -> Vec<(String, std::ffi::OsString)> {
    let mut env: Vec<(String, std::ffi::OsString)> =
        SAFE_ENV.iter().filter_map(|k| Some((k.to_string(), std::env::var_os(k)?))).collect();
    env.push(("NEXUS_HOOK_EVENT".into(), event.into()));
    env.push(("NEXUS_WORKSPACE".into(), workspace.into()));
    env.push(("NEXUS_PROJECT_ROOT".into(), workspace.into()));
    for (key, name) in
        [("session_id", "NEXUS_SESSION_ID"), ("turn_id", "NEXUS_TURN_ID"), ("tool_name", "NEXUS_TOOL_NAME")]
    {
        if let Some(value) = payload[key].as_str() {
            env.push((name.into(), value.into()));
        }
    }
    env
}

/// Kills the hook's process group unless it was reaped; also covers a dropped (cancelled) call.
struct Group(Option<i32>);

impl Group {
    fn kill(&self) {
        if let Some(pid) = self.0 {
            // SAFETY: signalling a group we created; a stale id only yields ESRCH.
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Clone, Debug)]
pub struct HookRunner {
    pub hooks: Vec<Hook>,
    pub workspace: PathBuf,
    pub session_id: Option<String>,
}

impl HookRunner {
    pub fn new(hooks: Vec<Hook>, workspace: impl Into<PathBuf>, session_id: Option<String>) -> Self {
        Self { hooks, workspace: workspace.into(), session_id }
    }

    pub fn has(&self, event: &str) -> bool {
        self.hooks.iter().any(|h| h.event == event)
    }

    pub fn selected(&self, event: &str, tool: Option<&str>, args: Option<&Value>) -> Vec<Hook> {
        let empty = json!({});
        // An unusable path argument has no key, so only a hook for every call of the tool matches.
        let keys = tool
            .filter(|t| !t.is_empty())
            .map(|t| call_keys(t, args.unwrap_or(&empty), &self.workspace));
        let bad = matches!(keys, Some(Err(_)));
        let keys = keys.and_then(Result::ok).flatten();
        self.hooks
            .iter()
            .filter(|h| h.event == event)
            .filter(|h| match &h.matcher {
                None => true,
                // A matcher that cannot be decided runs its hook.
                Some(rule) => tool.is_some_and(|t| {
                    matches(rule, t, keys.as_deref())
                        || (bad && matches(&Rule { pattern: None, ..rule.clone() }, t, None))
                }),
            })
            .cloned()
            .collect()
    }

    /// Run the matching hooks in order. A `modify` feeds its input to the hooks after it; a `block`
    /// stops the rest.
    pub async fn fire(
        &self,
        event: &str,
        tool: Option<&str>,
        args: Option<&Value>,
        turn_id: Option<&str>,
        extra: Map<String, Value>,
    ) -> Vec<HookOutcome> {
        let mut outcomes = Vec::new();
        let mut current = args.cloned().unwrap_or(Value::Null);
        for hook in self.selected(event, tool, args) {
            let mut payload = json!({
                "event": event, "session_id": self.session_id, "turn_id": turn_id,
                "cwd": self.workspace.to_string_lossy(),
            });
            for (key, value) in &extra {
                payload[key.as_str()] = value.clone();
            }
            if let Some(tool) = tool {
                payload["tool_name"] = tool.into();
                payload["tool_input"] = current.clone();
            }
            let outcome = self.run(&hook, &payload).await;
            let blocked = outcome.decision == "block";
            if outcome.decision == "modify"
                && let Some(input) = &outcome.tool_input
            {
                current = input.clone();
            }
            outcomes.push(outcome);
            if blocked {
                break;
            }
        }
        outcomes
    }

    async fn run(&self, hook: &Hook, payload: &Value) -> HookOutcome {
        let started = Instant::now();
        let failed = |error: String| {
            let decision = match hook.on_nonzero.as_str() {
                "block" => "block",
                "ignore" => "ignored",
                _ => "warn",
            };
            HookOutcome {
                hook: hook.name.clone(),
                event: hook.event.clone(),
                decision: decision.into(),
                message: if decision == "ignored" { String::new() } else { error.clone() },
                error,
                seconds: started.elapsed().as_secs_f64(),
                ..Default::default()
            }
        };
        let body = py_dumps(payload, &PyOptions::default()).into_bytes();
        if body.len() > MAX_STDIN {
            return failed(format!("hook input is {} bytes, over the {MAX_STDIN} limit", body.len()));
        }
        let mut command = if hook.shell {
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(&hook.command[0]);
            command
        } else {
            let mut command = Command::new(&hook.command[0]);
            command.args(&hook.command[1..]);
            command
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .current_dir(&self.workspace)
            .env_clear()
            .envs(environment(&self.workspace, &hook.event, payload))
            .process_group(0)
            .kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return failed(format!("could not start: {error}")),
        };
        let mut group = Group(child.id().and_then(|id| i32::try_from(id).ok()));
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let talk = async {
            let write = async {
                if let Some(mut stdin) = stdin {
                    // A hook may not read its input; its exit status still decides.
                    let _ = stdin.write_all(&body).await;
                    let _ = stdin.shutdown().await;
                }
            };
            let read = async {
                let mut out = Vec::new();
                if let Some(stdout) = stdout {
                    stdout.take(MAX_STDOUT as u64 + 1).read_to_end(&mut out).await?;
                }
                let clipped = out.len() > MAX_STDOUT;
                if clipped {
                    group.kill();
                }
                Ok::<_, std::io::Error>((out, clipped))
            };
            let (_, read) = tokio::join!(write, read);
            let (out, clipped) = read?;
            let status = child.wait().await?;
            Ok::<_, std::io::Error>((out, clipped, status))
        };
        let result = tokio::time::timeout(Duration::from_secs_f64(hook.timeout), talk).await;
        let (out, clipped, status) = match result {
            Err(_) => {
                group.kill();
                let _ = child.wait().await;
                group.0 = None;
                return failed(format!("timed out after {}s", general(hook.timeout)));
            }
            Ok(Err(error)) => return failed(error.to_string()),
            Ok(Ok(done)) => done,
        };
        group.0 = None;
        if clipped {
            return failed(format!("output over {MAX_STDOUT} bytes"));
        }
        if !status.success() {
            use std::os::unix::process::ExitStatusExt;
            let code = status.code().unwrap_or_else(|| -status.signal().unwrap_or(0));
            return failed(format!("exited with status {code}"));
        }
        decode(hook, &out, started.elapsed().as_secs_f64())
    }
}

fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => py_repr(s),
        other => other.to_string(),
    }
}

fn decode(hook: &Hook, out: &[u8], seconds: f64) -> HookOutcome {
    let text = String::from_utf8_lossy(out);
    let text = py_strip(&text);
    let outcome = |decision: &str, message: &str, error: &str| HookOutcome {
        hook: hook.name.clone(),
        event: hook.event.clone(),
        decision: decision.into(),
        message: message.into(),
        error: error.into(),
        seconds,
        ..Default::default()
    };
    let warn = |problem: &str| outcome("warn", problem, problem);
    if text.is_empty() {
        return outcome("allow", "", "");
    }
    let Ok(data) = serde_json::from_str::<Value>(text) else {
        let error = "output was not JSON";
        return if hook.on_nonzero == "ignore" { outcome("ignored", "", error) } else { warn(error) };
    };
    let Some(data) = data.as_object() else { return warn("output was not a JSON object") };
    let decision = data.get("decision").cloned().unwrap_or_else(|| "allow".into());
    let Some(decision) = decision.as_str().filter(|d| DECISIONS.contains(d)) else {
        return warn(&format!("unknown decision {}", repr(&decision)));
    };
    let field = |key: &str| match data.get(key) {
        None => Some(String::new()),
        Some(value) => value.as_str().map(|s| s.chars().take(MAX_STDOUT).collect::<String>()),
    };
    let (Some(message), Some(context)) = (field("message"), field("context")) else {
        return outcome("warn", "message and context must be text", "bad fields");
    };
    let input = data.get("tool_input").filter(|v| v.is_object());
    if decision == "modify" && (hook.event != "PreToolUse" || input.is_none()) {
        return outcome("warn", "modify needs PreToolUse and a tool_input object", "bad modify");
    }
    HookOutcome {
        tool_input: if decision == "modify" { input.cloned() } else { None },
        context,
        ..outcome(decision, &message, "")
    }
}

/// `[[hooks.<Event>]]` from the config file; entries that do not parse are skipped and reported.
pub fn config_hooks() -> Result<(Vec<Hook>, Vec<String>), ConfigError> {
    let data = ConfigFile::user()?.document()?.data;
    Ok(match data.get("hooks") {
        Some(table) if table.is_object() => parse_hooks(table),
        _ => (Vec::new(), Vec::new()),
    })
}
