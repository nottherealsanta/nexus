//! Read subscription usage without prompting a model or rotating CLI credentials (`claude_usage.py`).

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::auth::claude::run_bounded;
use crate::util::{blocking, now};

const MAX_CREDENTIALS: u64 = 256 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;

#[derive(Debug, PartialEq)]
pub struct ExpiredCredentials;

impl std::fmt::Display for ExpiredCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claude OAuth credentials expired")
    }
}

impl std::error::Error for ExpiredCredentials {}

fn get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn home_of(env: &[(String, String)]) -> PathBuf {
    get(env, "HOME").map(str::to_owned).or_else(|| std::env::var("HOME").ok()).unwrap_or_default().into()
}

fn parse(raw: &[u8]) -> Result<Option<(String, String)>, ExpiredCredentials> {
    if raw.len() as u64 > MAX_CREDENTIALS {
        return Ok(None);
    }
    let Ok(value) = serde_json::from_slice::<Value>(raw) else { return Ok(None) };
    let credential = &value["claudeAiOauth"];
    let token = credential["accessToken"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 16384 && !t.chars().any(nx_base::compat::is_py_space));
    let Some(token) = token else { return Ok(None) };
    if credential["expiresAt"].as_f64().is_some_and(|at| at / 1000.0 <= now()) {
        return Err(ExpiredCredentials);
    }
    Ok(Some((token.into(), credential["subscriptionType"].as_str().unwrap_or_default().into())))
}

/// `(access token, subscription type)` of the CLI's own sign-in. Blocks.
pub fn oauth_credentials(env: &[(String, String)]) -> Result<Option<(String, String)>, ExpiredCredentials> {
    let home = home_of(env);
    let configured = match get(env, "CLAUDE_SECURESTORAGE_CONFIG_DIR") {
        Some(dir) => Some(dir),
        None => get(env, "CLAUDE_CONFIG_DIR"),
    };
    let root = configured.filter(|d| !d.is_empty()).map_or_else(|| home.join(".claude"), PathBuf::from);
    if cfg!(target_os = "macos") {
        let mut command = Command::new("security");
        command.args(["find-generic-password", "-s", "Claude Code-credentials", "-w"]);
        if let Some((0, out)) = run_bounded(&mut command, Duration::from_secs(5), MAX_CREDENTIALS + 1)
            && let Some(found) = parse(&out)?
        {
            return Ok(Some(found));
        }
    }
    let mut raw = Vec::new();
    let read =
        File::open(root.join(".credentials.json")).and_then(|f| f.take(MAX_CREDENTIALS + 1).read_to_end(&mut raw));
    if read.is_err() {
        return Ok(None);
    }
    parse(&raw)
}

#[derive(Clone, Copy, Debug)]
pub struct ProbeTimes {
    /// Seconds of silence after a parsed panel before it is trusted.
    pub quiet: f64,
    /// Seconds after launch (and after a trust answer) before /usage is typed.
    pub startup: f64,
}

impl Default for ProbeTimes {
    fn default() -> Self {
        Self { quiet: 2.0, startup: 2.0 }
    }
}

fn open_pty() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize { ws_row: 200, ws_col: 160, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: the out pointers are valid and the name and termios pointers may be null.
    let status =
        unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut size) };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just opened and are owned by nothing else.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // SAFETY: flags of descriptors this function owns.
    unsafe {
        libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(slave.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
    }
    Ok((master, slave))
}

/// The probe's child, group and transcript; dropping it kills and cleans up, also when cancelled.
struct Probe {
    child: Option<std::process::Child>,
    directory: PathBuf,
    config: PathBuf,
    session_id: String,
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take()
            && !matches!(child.try_wait(), Ok(Some(_)))
        {
            // SAFETY: the child leads its own group and is not reaped yet, so the id is still its own.
            // macOS answers EPERM for an exited group that is not reaped yet; `wait` handles both.
            unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            let _ = child.wait();
        }
        // Remove only this probe's exact transcript, never another session's history.
        if let Ok(projects) = std::fs::read_dir(self.config.join("projects")) {
            for project in projects.flatten() {
                let _ = std::fs::remove_file(project.path().join(format!("{}.jsonl", self.session_id)));
            }
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn uuid4() -> String {
    let h = nx_base::ids::token_hex(16);
    let variant = ["8", "9", "a", "b"][usize::from(h.as_bytes()[16] % 4)];
    format!("{}-{}-4{}-{variant}{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

fn screen_text(parser: &vt100::Parser) -> String {
    parser.screen().rows(0, 160).collect::<Vec<_>>().join("\n")
}

/// Type `/usage` into an interactive `claude` and return the panel. `None` when it cannot be read.
pub async fn interactive_usage(
    executable: &Path,
    env: &[(String, String)],
    timeout: Duration,
    times: ProbeTimes,
) -> Option<String> {
    let mut env = env.to_vec();
    for (key, value) in &mut env {
        if matches!(key.as_str(), "CLAUDE_CONFIG_DIR" | "CLAUDE_SECURESTORAGE_CONFIG_DIR") && !value.is_empty() {
            *value = std::path::absolute(value.as_str()).ok()?.to_string_lossy().into_owned();
        }
    }
    let config = get(&env, "CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| home_of(&env).join(".claude"), PathBuf::from);
    // All trust acceptance is confined to this empty, probe-owned directory.
    let directory = std::env::temp_dir().join(format!("nexus-claude-usage-{}", nx_base::ids::token_hex(6)));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&directory).ok()?;
    let mut probe = Probe { child: None, directory, config, session_id: uuid4() };
    let (master, slave) = open_pty().ok()?;
    let mut command = Command::new(executable);
    command
        .args(["--allowed-tools", "", "--strict-mcp-config", "--setting-sources", "", "--settings"])
        .arg(r#"{"remoteControlAtStartup":false,"disableAllHooks":true}"#)
        .args(["--session-id", &probe.session_id])
        .current_dir(&probe.directory)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env("TERM", "xterm-256color")
        .env("DISABLE_AUTOUPDATER", "1")
        .stdin(Stdio::from(slave.try_clone().ok()?))
        .stdout(Stdio::from(slave.try_clone().ok()?))
        .stderr(Stdio::from(slave));
    // SAFETY: `setsid` is async-signal-safe.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            libc::setsid();
            Ok(())
        });
    }
    probe.child = Some(command.spawn().ok()?);
    drop(command);
    let latest = tokio::time::timeout(timeout, drive(File::from(master), &mut probe, times)).await;
    blocking(move || drop(probe)).await;
    // Python returns nothing when the whole probe times out.
    latest.ok().flatten()
}

async fn drive(mut master: File, probe: &mut Probe, times: ProbeTimes) -> Option<String> {
    let mut parser = vt100::Parser::new(200, 160, 0);
    let started = Instant::now();
    let mut last_output = started;
    let startup = Duration::from_secs_f64(times.startup);
    let mut ready = started + startup;
    let (mut sent, mut confirmed) = (false, false);
    let (mut trust_keys, mut total) = (0, 0);
    let mut latest = None;
    let mut chunk = [0u8; 4096];
    let send = |file: &mut File, bytes: &[u8]| file.write_all(bytes).ok();
    while matches!(probe.child.as_mut()?.try_wait(), Ok(None)) {
        let read = match master.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
            Err(_) => break,
        };
        let now = Instant::now();
        if read > 0 {
            total += read;
            if total > MAX_OUTPUT {
                return None;
            }
            parser.process(&chunk[..read]);
            if chunk[..read].windows(4).any(|w| w == b"\x1b[6n") {
                send(&mut master, b"\x1b[1;1R")?;
            }
            last_output = now;
        }
        let panel = screen_text(&parser);
        if now.duration_since(last_output) >= Duration::from_millis(200) {
            let lines: Vec<&str> = panel.lines().collect();
            let stripped = || lines.iter().map(|l| nx_base::compat::py_strip(l));
            let trust = panel.contains("Yes, I trust this folder");
            if !sent && trust && trust_keys < 4 {
                let yes = lines.iter().position(|l| l.contains("Yes, I trust this folder"))?;
                let selected =
                    lines.iter().enumerate().find(|(i, l)| l.contains('❯') && i.abs_diff(yes) <= 3).map(|(i, _)| i);
                if let Some(selected) = selected {
                    let key: &[u8] = if selected == yes {
                        b"\r"
                    } else if selected > yes {
                        b"\x1b[A"
                    } else {
                        b"\x1b[B"
                    };
                    send(&mut master, key)?;
                    trust_keys += 1;
                    ready = now + startup;
                    last_output = now;
                }
            } else if !sent && !trust && now >= ready {
                // Never type into login, onboarding or unknown confirmation dialogs.
                let prompt =
                    stripped().any(|l| l == "❯" || l.starts_with("❯\u{a0}Try \"") || l.starts_with("❯ Try \""));
                let dialog =
                    ["Choose the text style", "Press Enter to continue", "Select login method", "Do you trust"];
                if !prompt || dialog.iter().any(|w| panel.contains(w)) {
                    return None;
                }
                send(&mut master, b"/usage")?;
                sent = true;
                parser = vt100::Parser::new(200, 160, 0);
            } else if sent {
                let selected = stripped().any(|l| {
                    l.starts_with("❯ /usage ")
                        && (l.contains("Show plan") || l.contains("Show session cost, plan usage"))
                });
                if selected && !confirmed {
                    send(&mut master, b"\r")?;
                    confirmed = true;
                    last_output = now;
                } else if !panel.contains("Loading") && !panel.contains("Refreshing") {
                    if crate::provider_usage::parse_claude(&panel, None).is_ok() {
                        if now.duration_since(last_output).as_secs_f64() >= times.quiet {
                            return Some(panel);
                        }
                        latest = Some(panel);
                    } else {
                        latest = None;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    latest
}
