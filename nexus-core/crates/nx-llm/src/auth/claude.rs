//! Claude sign-in through the user's own Claude Code (`auth/claude.py`).
//!
//! Nexus does not ship Claude Code. The CLI owns its credential store: Nexus asks `claude auth status
//! --json` whether it is signed in with a claude.ai subscription, and signs in by running `claude auth
//! login`, handing the printed URL to the client.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use super::*;

const STATUS_TTL: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(900);
pub const NOT_INSTALLED: &str = "Claude Code is not installed, so the Claude provider cannot run. Install Claude \
Code, sign in with `claude auth login`, and try again (a different `claude` can be named in $NEXUS10_CLAUDE_CLI).";

static URL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"https://[^\s\x1b]{1,4096}").ok());
static ANSI: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;?]*[ -/]*[@-~]").ok());
static STATUS: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
type Versions = HashMap<(String, Option<SystemTime>, u64), Option<String>>;
static VERSIONS: LazyLock<Mutex<Versions>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn cli_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("NEXUS10_CLAUDE_CLI").filter(|v| !v.is_empty()) {
        return Some(path.into());
    }
    if let Some(found) = nx_base::executables::find("claude") {
        return Some(found);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    [
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        "/usr/local/bin/claude".into(),
        "/opt/homebrew/bin/claude".into(),
    ]
    .into_iter()
    .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

pub fn child_env() -> Vec<(String, String)> {
    [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_SECURESTORAGE_CONFIG_DIR",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
    ]
    .iter()
    .filter_map(|k| Some(((*k).to_string(), std::env::var(k).ok()?)))
    .collect()
}

/// Run to completion within `timeout`; `(exit code, first limit bytes of stdout)`. Blocks.
pub(crate) fn run_bounded(command: &mut Command, timeout: Duration, limit: u64) -> Option<(i32, Vec<u8>)> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut limited = stdout.take(limit);
        let ok = limited.read_to_end(&mut out).is_ok();
        // Keep draining so a chatty child can exit.
        let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        ok.then_some(out)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok().flatten()?;
    Some((status.code().unwrap_or(-1), out))
}

fn command(cli: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(cli);
    command.args(args).env_clear().envs(child_env());
    command
}

/// Diagnostic version only; cached until the executable changes. Blocks.
pub fn cli_version(executable: &Path) -> Option<String> {
    let info = executable.metadata().ok()?;
    let key = (executable.to_string_lossy().into_owned(), info.modified().ok(), info.len());
    if let Some(found) = lock(&VERSIONS).get(&key) {
        return found.clone();
    }
    let version = run_bounded(&mut command(executable, &["--version"]), Duration::from_secs(2), 16384)
        .filter(|(code, _)| *code == 0)
        .and_then(|(_, out)| {
            let text = String::from_utf8_lossy(&out[..out.len().min(128)]).trim().to_string();
            let found = Regex::new(r"^([0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?)\b").ok()?;
            Some(found.captures(&text)?.get(1)?.as_str().to_string())
        });
    let mut cache = lock(&VERSIONS);
    if cache.len() >= 8 {
        cache.clear();
    }
    cache.insert(key, version.clone());
    version
}

/// The CLI's `auth status --json` object, or none when it cannot be read. Blocks.
pub fn status() -> Option<Value> {
    let cli = cli_path()?;
    let (code, out) = run_bounded(&mut command(&cli, &["auth", "status", "--json"]), Duration::from_secs(5), 16384)?;
    (code == 0).then(|| serde_json::from_slice::<Value>(&out).ok()).flatten().filter(Value::is_object)
}

pub struct ClaudeAuth;

#[async_trait]
impl HeaderSource for ClaudeAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl SignIn for ClaudeAuth {
    fn methods(&self) -> &'static [&'static str] {
        &["cli"]
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        if let Some((at, ok)) = *lock(&STATUS)
            && at.elapsed() < STATUS_TTL
        {
            return Ok(ok);
        }
        let ok = status().is_some_and(|v| v["loggedIn"] == true && v["authMethod"] == "claude.ai");
        *lock(&STATUS) = Some((Instant::now(), ok));
        Ok(ok)
    }

    fn logout(&self) -> Result<(), AuthError> {
        let cli = cli_path();
        *lock(&STATUS) = None;
        if let Some(cli) = cli {
            // A CLI that hangs or fails leaves its own sign-in; there is nothing of ours to remove.
            let _ = run_bounded(&mut command(&cli, &["auth", "logout"]), Duration::from_secs(15), 16384);
        }
        Ok(())
    }

    async fn login(&self, _method: &str, notify: Notify, _open: Option<BrowserOpen>) -> Result<(), AuthError> {
        let cli = cli_path().ok_or_else(|| AuthError::new(format!("claude: {NOT_INSTALLED}")))?;
        let (reader, writer) = std::io::pipe()?;
        let mut command = tokio::process::Command::new(cli);
        command
            .args(["auth", "login", "--claudeai"])
            .env_clear()
            .envs(child_env())
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        drop(command);
        let mut output = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into())?;
        let code = tokio::time::timeout(LOGIN_TIMEOUT, async {
            let mut told = false;
            let mut chunk = [0u8; 4096];
            loop {
                let n = output.read(&mut chunk).await?;
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&chunk[..n]);
                let (Some(ansi), Some(url)) = (ANSI.as_ref(), URL.as_ref()) else { continue };
                if let Some(found) = url.find(&ansi.replace_all(&text, ""))
                    && !told
                {
                    told = true;
                    notify(format!("Open {} to sign in to Claude.", found.as_str()));
                }
            }
            child.wait().await
        })
        .await
        .map_err(|_| AuthError::new("claude: sign-in timed out"))??;
        *lock(&STATUS) = None;
        let signed_in = crate::util::blocking(|| ClaudeAuth.logged_in()).await?;
        if !code.success() || !signed_in {
            return Err(AuthError::new("claude: sign-in did not complete"));
        }
        Ok(())
    }
}
