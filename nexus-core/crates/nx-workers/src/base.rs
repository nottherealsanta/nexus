//! Shared, runtime-independent external-worker transport helpers (`nexus/workers/base.py`).

use std::collections::HashMap;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use nx_base::compat::{py_repr, py_strip};
use regex::Regex;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
pub const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;
pub const MAX_DIAGNOSTIC_CHARS: usize = 1500;
pub const MAX_RESULT_CHARS: usize = 64 * 1024;
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(2);

static CURSOR_FORWARD: LazyLock<Regex> = LazyLock::new(|| re(r"\x1b\[([0-9]*)C"));
static ANSI: LazyLock<Regex> =
    LazyLock::new(|| re(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[@-_]"));
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"(?i)(\bauthorization\s*:\s*bearer\s+|\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token)["']?\s*[=:]\s*["']?)[^\s,;"']+"#,
    )
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:sk|gh[pousr]|xox[bap])[-_][A-Za-z0-9_-]{16,}"));

/// Compile a pattern written in this crate.
pub(crate) fn re(pattern: &str) -> Regex {
    #[allow(clippy::expect_used)]
    Regex::new(pattern).expect("constant pattern")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerError {
    /// A transport or launch failure, separate from Nexus provider failures.
    Failed(String),
    /// Refused input (Python `ValueError`).
    Invalid(String),
    /// A legacy stream-json Antigravity session cannot be continued over ACP.
    Legacy(String),
    Cancelled,
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(text) | Self::Invalid(text) | Self::Legacy(text) => f.write_str(text),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for WorkerError {}

impl From<std::io::Error> for WorkerError {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

pub(crate) fn failed(text: impl Into<String>) -> WorkerError {
    WorkerError::Failed(text.into())
}

pub(crate) fn invalid(text: impl Into<String>) -> WorkerError {
    WorkerError::Invalid(text.into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerPolicy {
    permission_mode: String,
}

impl Default for WorkerPolicy {
    fn default() -> Self {
        Self { permission_mode: "auto".into() }
    }
}

impl WorkerPolicy {
    pub fn new(permission_mode: &str) -> Result<Self, WorkerError> {
        if !["auto", "accept-edits", "plan"].contains(&permission_mode) {
            return Err(invalid(
                "External-worker permission mode must be auto, accept-edits or plan; bypass is not supported",
            ));
        }
        Ok(Self { permission_mode: permission_mode.into() })
    }

    pub fn permission_mode(&self) -> &str {
        &self.permission_mode
    }

    pub fn authority(&self, workspace: &Path, vendor: &str) -> String {
        format!(
            "CLI · {vendor} ran its own tools in {} (--mode {}); the CLI's settings, MCP servers and plugins are \
             inherited. Nexus permissions, tool restrictions and step limits do not apply; no sandbox is requested. \
             The CLI adds context Nexus cannot see.",
            workspace.display(),
            self.permission_mode
        )
    }
}

/// Internal transport event, not a persisted event or a second UI protocol. A `wire` event precedes every
/// interpretation, including malformed and unknown lines.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerEvent {
    pub kind: String,
    pub data: Value,
    pub raw: Option<Vec<u8>>,
}

impl WorkerEvent {
    pub fn new(kind: &str, data: Value) -> Self {
        Self { kind: kind.into(), data, raw: None }
    }

    pub fn wire(raw: &[u8]) -> Self {
        Self { kind: "wire".into(), data: Value::Object(Default::default()), raw: Some(raw.to_vec()) }
    }

    pub(crate) fn notice(text: impl Into<String>) -> Self {
        Self::new("notice", serde_json::json!({"text": text.into()}))
    }
}

/// An event consumer; its failure stops the worker.
pub type Emit = Arc<dyn Fn(WorkerEvent) -> Pin<Box<dyn Future<Output = Result<(), WorkerError>> + Send>> + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerResult {
    /// `completed`, `failed` or `needs_attention`.
    pub status: String,
    pub text: String,
    pub authority: String,
    pub session_id: Option<String>,
    /// An object of token counts.
    pub usage: Option<Value>,
    pub error: Option<String>,
    pub diagnostics: String,
    pub notes: Vec<String>,
    pub denied_actions: Vec<String>,
    pub transcript_path: Option<String>,
    pub policy_fingerprint: Option<String>,
}

/// The allowlisted environment of an external CLI; `None` reads this process's environment.
pub fn child_env(environ: Option<&HashMap<String, String>>) -> HashMap<String, String> {
    const KEEP: [&str; 12] = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
    ];
    KEEP.iter()
        .filter_map(|&key| {
            let value = match environ {
                Some(map) => map.get(key).cloned(),
                None => std::env::var(key).ok(),
            };
            value.map(|value| (key.to_owned(), value))
        })
        .collect()
}

pub fn diagnostic_text(raw: &[u8]) -> String {
    let decoded = String::from_utf8_lossy(raw);
    let text = CURSOR_FORWARD.replace_all(&decoded, |found: &regex::Captures<'_>| {
        let digits = &found[1];
        let count = if digits.len() > 3 { 200 } else { digits.parse::<usize>().unwrap_or(1).min(200) };
        " ".repeat(count)
    });
    let text = ANSI.replace_all(&text, "").replace('\r', "\n");
    let text: String =
        text.chars().filter(|&c| c == '\n' || c == '\t' || (c >= ' ' && !('\u{7f}'..='\u{9f}').contains(&c))).collect();
    let text = SECRET.replace_all(&text, "${1}[redacted]");
    py_strip(&TOKEN.replace_all(&text, "[redacted]")).to_owned()
}

/// The first `limit` characters, and a note when something was cut.
pub fn clip(text: &str, limit: usize) -> (String, Option<String>) {
    match text.char_indices().nth(limit) {
        None => (text.to_owned(), None),
        Some((at, _)) => (text[..at].to_owned(), Some(format!("clipped {} characters", text[at..].chars().count()))),
    }
}

/// The first `limit` characters.
pub(crate) fn head(text: &str, limit: usize) -> String {
    text.char_indices().nth(limit).map_or(text, |(at, _)| &text[..at]).to_owned()
}

/// Python truthiness of a JSON value.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python's `str()` of a decoded JSON value.
pub(crate) fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => py_value_repr(other),
    }
}

pub(crate) fn py_value_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_repr(text),
        Value::Array(items) => format!("[{}]", items.iter().map(py_value_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            let items: Vec<String> =
                map.iter().map(|(key, value)| format!("{}: {}", py_repr(key), py_value_repr(value))).collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// Python's `Path.resolve()`: absolute, symlinks followed, and a missing tail kept.
pub(crate) fn resolve(path: &Path) -> PathBuf {
    fn walk(out: &mut PathBuf, path: &Path, depth: usize) {
        for part in path.components() {
            match part {
                Component::Prefix(_) | Component::RootDir => *out = PathBuf::from("/"),
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(name) => {
                    out.push(name);
                    if depth < 40
                        && let Ok(target) = std::fs::read_link(&out)
                    {
                        out.pop();
                        walk(out, &target, depth + 1);
                    }
                }
            }
        }
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::from("/");
    walk(&mut out, &absolute, 0);
    out
}

/// A child that leads its own session and process group. Its group is signalled only while the leader is
/// unreaped, so a reused PID is never hit; dropping an unreaped child kills the group.
pub(crate) struct OwnedProc {
    child: Child,
}

impl OwnedProc {
    pub(crate) fn spawn(command: &mut Command) -> std::io::Result<Self> {
        nx_base::spawn::close_inherited_descriptors(command.as_std_mut());
        // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self { child: command.spawn()? })
    }

    pub(crate) fn piped(argv: &[String], cwd: &Path, env: &HashMap<String, String>) -> std::io::Result<Self> {
        let mut command = command(argv, cwd, env);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        Self::spawn(&mut command)
    }

    pub(crate) fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub(crate) fn pid(&self) -> Option<i32> {
        self.child.id().and_then(|pid| i32::try_from(pid).ok())
    }

    /// The exit status if the leader has exited (and reaps it).
    pub(crate) fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    fn signal(&mut self, signal: i32) {
        if self.exited().is_none()
            && let Some(pid) = self.pid()
        {
            // SAFETY: the leader is unreaped, so this group id is still the one this process created.
            unsafe { libc::killpg(pid, signal) };
        }
    }

    /// TERM the live group, KILL it after the grace period, and reap the leader.
    pub(crate) async fn stop(&mut self) -> Result<(), WorkerError> {
        if self.exited().is_some() {
            return Ok(());
        }
        self.signal(libc::SIGTERM);
        if tokio::time::timeout(TERM_GRACE, self.child.wait()).await.is_err() {
            self.signal(libc::SIGKILL);
            tokio::time::timeout(TERM_GRACE, self.child.wait())
                .await
                .map_err(|_| failed("process did not exit after SIGKILL"))??;
        }
        Ok(())
    }
}

impl Drop for OwnedProc {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

pub(crate) fn command(argv: &[String], cwd: &Path, env: &HashMap<String, String>) -> Command {
    let mut command = Command::new(argv.first().map_or("", String::as_str));
    command.args(argv.iter().skip(1)).current_dir(cwd).env_clear().envs(env);
    command
}

/// Lines of a stream. Fails rather than dropping a record and later claiming a complete answer.
pub(crate) struct BoundedLines<R> {
    stream: R,
    pending: Vec<u8>,
    total: usize,
    line_limit: usize,
    total_limit: usize,
    ended: bool,
}

impl<R: AsyncRead + Unpin> BoundedLines<R> {
    pub(crate) fn new(stream: R, line_limit: usize, total_limit: usize) -> Self {
        Self { stream, pending: Vec::new(), total: 0, line_limit, total_limit, ended: false }
    }

    /// The next non-blank line. Cancel safe.
    pub(crate) async fn next(&mut self) -> Result<Option<Vec<u8>>, WorkerError> {
        let oversized = || failed("stream line limit reached; oversized record was not interpreted");
        let mut chunk = vec![0; 65536];
        loop {
            while let Some(cut) = self.pending.iter().position(|&b| b == b'\n') {
                if cut > self.line_limit {
                    return Err(oversized());
                }
                let mut line: Vec<u8> = self.pending.drain(..=cut).collect();
                line.pop();
                if !line.trim_ascii().is_empty() {
                    return Ok(Some(line));
                }
            }
            if self.pending.len() > self.line_limit {
                return Err(oversized());
            }
            if self.ended {
                let rest = std::mem::take(&mut self.pending);
                return Ok((!rest.trim_ascii().is_empty()).then_some(rest));
            }
            let read = self.stream.read(&mut chunk).await?;
            if read == 0 {
                self.ended = true;
                continue;
            }
            self.total += read;
            if self.total > self.total_limit {
                return Err(failed("stdout limit reached; later activity was not recorded"));
            }
            self.pending.extend_from_slice(&chunk[..read]);
        }
    }
}

/// Run `executable flag` and return its combined output as diagnostic text.
pub async fn probe(
    executable: &str,
    flag: &str,
    env: &HashMap<String, String>,
    cwd: &Path,
    timeout: Duration,
) -> Result<String, WorkerError> {
    let (reader, writer) = std::io::pipe()?;
    let argv = [executable.to_owned(), flag.to_owned()];
    let mut spawn = command(&argv, cwd, env);
    spawn.stdin(Stdio::null()).stdout(Stdio::from(writer.try_clone()?)).stderr(Stdio::from(writer));
    let mut process = OwnedProc::spawn(&mut spawn)?;
    drop(spawn);
    let mut reader = tokio::net::unix::pipe::Receiver::from_owned_fd(OwnedFd::from(reader))?;
    let collect = async {
        let mut output = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let read = reader.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            output.extend_from_slice(&chunk[..read]);
            if output.len() > MAX_PROMPT_BYTES {
                return Err(failed(format!("CLI {flag} probe output exceeds limit")));
            }
        }
        if !process.child().wait().await?.success() {
            return Err(failed(format!("CLI {flag} probe failed")));
        }
        Ok(diagnostic_text(&output))
    };
    let result = tokio::time::timeout(timeout, collect).await;
    process.stop().await?;
    result.map_err(|_| failed(format!("CLI {flag} probe timed out")))?
}
