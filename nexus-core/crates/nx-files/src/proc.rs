//! Git and other subprocesses: argument arrays (never a shell), bounded streams, killed when abandoned.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// A daemon's environment must not redirect every command to another repository.
const INHERITED: [&str; 5] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_NAMESPACE"];

/// A `git` command with Core's environment.
pub fn git_command(args: &[OsString], cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.args(args).current_dir(cwd);
    command.env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C").env("GIT_OPTIONAL_LOCKS", "0");
    for name in INHERITED {
        command.env_remove(name);
    }
    command
}

pub fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

pub struct Limits {
    pub timeout: Duration,
    /// Keep at most this much of stderr.
    pub stderr: usize,
    /// Kill the process when stderr passes its limit.
    pub kill_on_stderr: bool,
    /// `start_new_session=True`.
    pub new_session: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(120), stderr: 64 * 1024, kill_on_stderr: false, new_session: true }
    }
}

pub struct Done {
    /// The exit code, or minus the signal.
    pub code: i32,
    pub stderr: Vec<u8>,
    pub stderr_over: bool,
}

pub enum ProcError {
    Spawn(io::Error),
    Timeout,
}

/// Kills the process (and its group) unless it was reaped.
struct Guard {
    pid: Option<u32>,
    group: bool,
}

impl Guard {
    fn kill(&self) {
        if let Some(pid) = self.pid.and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: signals a child that has not been reaped, so the id is still ours.
            unsafe {
                if self.group {
                    libc::killpg(pid, libc::SIGKILL);
                } else {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Run `command`, feeding stdout to `sink`; the process is killed when `sink` returns false.
pub async fn run(
    mut command: Command,
    input: Option<&[u8]>,
    limits: Limits,
    mut sink: impl FnMut(&[u8]) -> bool,
) -> Result<Done, ProcError> {
    command
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if limits.new_session {
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = command.spawn().map_err(ProcError::Spawn)?;
    let mut guard = Guard { pid: child.id(), group: limits.new_session };
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut error_bytes = Vec::new();
    let mut error_over = false;
    let work = async {
        let write = async {
            if let (Some(mut pipe), Some(input)) = (stdin, input) {
                // A process that exits early closes the pipe; its exit status tells why.
                let _ = pipe.write_all(input).await;
                let _ = pipe.shutdown().await;
            }
        };
        let read = async {
            let Some(mut pipe) = stdout else { return };
            let mut chunk = vec![0; 65536];
            while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                if !sink(&chunk[..n]) {
                    guard.kill();
                    break;
                }
            }
        };
        let errors = async {
            let Some(mut pipe) = stderr else { return };
            let mut chunk = vec![0; 65536];
            while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                let room = limits.stderr.saturating_sub(error_bytes.len());
                error_bytes.extend_from_slice(&chunk[..n.min(room)]);
                if n > room {
                    error_over = true;
                    if limits.kill_on_stderr {
                        guard.kill();
                        break;
                    }
                }
            }
        };
        tokio::join!(write, read, errors);
        child.wait().await
    };
    let result = tokio::time::timeout(limits.timeout, work).await;
    match result {
        Ok(Ok(status)) => {
            guard.pid = None;
            let code = status.code().unwrap_or_else(|| -status.signal().unwrap_or(1));
            Ok(Done { code, stderr: error_bytes, stderr_over: error_over })
        }
        Ok(Err(error)) => Err(ProcError::Spawn(error)),
        Err(_) => {
            guard.kill();
            let _ = child.wait().await;
            guard.pid = None;
            Err(ProcError::Timeout)
        }
    }
}

/// Start a program the user asked for (file manager, default app) and leave it running.
pub fn spawn_detached(command: &[String], new_session: bool) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let Some((program, args)) = command.split_first() else { return Ok(()) };
    let mut process = std::process::Command::new(program);
    process.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if new_session {
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            process.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = process.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
