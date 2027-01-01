//! `bash`, plus what the companion tools for background jobs share.
//!
//! A foreground command runs in the workspace with a 120-second default and 600-second maximum timeout.
//! Dropping the call (an interrupted turn, or a code cell's timeout) kills the command's process group.
//! `background: true` is bound by the runtime to its job registry ([`crate::bash_jobs`]).

use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use nx_types::{MAX_OUTPUT_CHARS, ToolContext, ToolError, ToolOutput, clip};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

use crate::bash_jobs::{Job, Jobs, Until, WaitResult};
use crate::output_filter::filter_build_output;
use crate::{Settings, py};

pub const JOB_ID_HINT: &str = "Use bash_output(job_id=…) to read it; a notice arrives when it finishes.";
const DEFAULT_FOREGROUND_TIMEOUT: f64 = 120.0;
const MAX_FOREGROUND_TIMEOUT: f64 = 600.0;
const BASH_OUTPUT_CHARS: usize = 8_000; // bash's own cap; other tools keep MAX_OUTPUT_CHARS

/// Records the exit codes of the command's last pipeline, so `cmd 2>&1 | tail` cannot report a failing `cmd`
/// as plain "exit code 0".
pub const PIPESTATUS_TRAP: &str =
    "trap 'printf \"%s\" \"${PIPESTATUS[*]}\" > \"$NEXUS_PIPESTATUS_FILE\" 2>/dev/null' EXIT; ";

/// Runtime checks around a foreground command (`checks.begin`).
#[async_trait]
pub trait CommandCheck: Send + Sync {
    async fn begin(
        &self,
        command: &str,
        cwd: &Path,
        call_id: Option<&str>,
    ) -> Result<Option<Box<dyn PendingCheck>>, ToolError>;
}

#[async_trait]
pub trait PendingCheck: Send {
    fn abort(self: Box<Self>);
    async fn finish(
        self: Box<Self>,
        code: i32,
        timed_out: bool,
        hidden: &str,
        pipestatus: &str,
    ) -> Result<(), ToolError>;
}

/// Where long foreground output is retained for `bash_output`.
pub struct Archive {
    pub jobs: Arc<Jobs>,
    pub session_id: String,
    pub root: String,
}

/// SIGKILL the process group led by `pid`; a process that already exited is fine.
pub fn kill_process(pid: u32) {
    Group(Some(pid)).kill();
}

/// SIGKILL a command's process group unless disarmed.
pub(crate) struct Group(pub Option<u32>);

impl Group {
    pub(crate) fn kill(&self) {
        if let Some(pid) = self.0.and_then(|p| i32::try_from(p).ok()).filter(|&p| p > 1) {
            // It may have exited between the timeout or cancel and the signal; that is fine.
            // SAFETY: killpg only sends a signal.
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Make the child a session leader, as `start_new_session=True`.
pub(crate) fn new_session(command: &mut Command) {
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A temp file the shell's EXIT trap writes; removed on drop.
pub(crate) struct StatusFile(pub PathBuf);

impl StatusFile {
    pub(crate) fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("nexus-pipestatus-{}", nx_base::ids::token_hex(8)));
        nx_base::files::create_new(&path, 0o600)?;
        Ok(Self(path))
    }
}

impl Drop for StatusFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) type Output = tokio::net::unix::pipe::Receiver;

/// Start `/bin/bash -c` with stdout and stderr on one pipe, in its own session.
pub(crate) fn spawn_shell(
    command: &str,
    cwd: &Path,
    extra_env: Vec<(String, String)>,
    status: &Path,
) -> std::io::Result<(Child, Output)> {
    let (reader, writer) = std::io::pipe()?;
    let mut shell = Command::new("/bin/bash");
    // Same line as the command, so bash's "line N" in error messages is unchanged.
    shell
        .arg("-c")
        .arg(format!("{PIPESTATUS_TRAP}{command}"))
        .current_dir(cwd)
        .envs(extra_env)
        .env("NEXUS_PIPESTATUS_FILE", status)
        .stdin(std::process::Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    new_session(&mut shell);
    nx_base::spawn::close_inherited_descriptors(shell.as_std_mut());
    let child = shell.spawn()?;
    drop(shell); // the builder holds the write ends
    Ok((child, Output::from_owned_fd(OwnedFd::from(reader))?))
}

/// Python's `returncode`: negative for a signal.
pub(crate) fn return_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| -status.signal().unwrap_or(1))
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|_| value.is_number())
}

/// Foreground work is bounded; background jobs may run until stopped.
pub fn timeout_value(value: Option<&Value>, foreground: bool) -> Result<Option<f64>, ToolError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(foreground.then_some(DEFAULT_FOREGROUND_TIMEOUT));
    };
    let Some(seconds) = number(value).filter(|s| s.is_finite() && *s > 0.0) else {
        return Err(ToolError::new("timeout must be a number of seconds greater than 0"));
    };
    if foreground && seconds > MAX_FOREGROUND_TIMEOUT {
        return Err(ToolError(format!(
            "foreground timeout must be at most {}s; use background=true for longer work",
            py::g(MAX_FOREGROUND_TIMEOUT)
        )));
    }
    Ok(Some(seconds))
}

/// `args[key]`, also accepted as `timeout_s`.
pub fn seconds<'a>(args: &'a Value, key: &str) -> Result<Option<&'a Value>, ToolError> {
    match (args.get(key), args.get("timeout_s")) {
        (Some(_), Some(_)) => Err(ToolError(format!("use only one of {key} and timeout_s"))),
        (value, other) => Ok(value.or(other)),
    }
}

fn capture(args: &Value, ctx: &ToolContext) -> Result<bool, ToolError> {
    match args.get("capture") {
        None => Ok(false),
        Some(Value::Bool(capture)) if !(*capture && ctx.model_visible) => Ok(*capture),
        _ => Err(ToolError::new("capture=True is only available inside code")),
    }
}

fn collapse(text: &str) -> String {
    static PROGRESS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?m)^ *(?:Compiling|Downloaded|Checking|Fresh) [\w-]+ v\d+\.\d+\.\d+[\w.+-]*(?: \([^\n]*\))?\n")
            .ok()
    });
    let Some(progress) = PROGRESS.as_ref() else { return text.to_owned() };
    let count = progress.find_iter(text).count();
    if count >= 3 {
        format!("[{count} cargo progress lines collapsed]\n{}", progress.replace_all(text, ""))
    } else {
        text.to_owned()
    }
}

fn mentions_cargo(command: &str) -> bool {
    static CARGO: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\bcargo\b").ok());
    CARGO.as_ref().is_some_and(|c| c.is_match(command))
}

pub(crate) fn facts(code: Option<i32>, status: &str, hidden: &str, job_id: Option<&str>) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("status".into(), json!(status));
    map.insert("exit_code".into(), json!(code.filter(|c| *c >= 0)));
    map.insert("signal".into(), json!(code.filter(|c| *c < 0).map(|c| -c)));
    map.insert("warning".into(), json!(hidden));
    map.insert("job_id".into(), json!(job_id));
    map
}

/// A note for a successful exit that hides a failure: a failing earlier stage of the last pipeline, or a
/// command bash could not find anywhere in the list. 141 (SIGPIPE, from a reader such as `head` closing early)
/// is normal and not reported.
pub fn hidden_failures(pipestatus: &str, output: &str) -> String {
    static NOT_FOUND: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?m)^/bin/bash: (?:line \d+: )?([^\s:]+): command not found$").ok());
    let mut notes = Vec::new();
    let codes: Vec<&str> = pipestatus.split_whitespace().collect();
    if codes.len() > 1 && codes[..codes.len() - 1].iter().any(|c| !matches!(*c, "0" | "141")) {
        notes.push(format!("pipeline exit codes {}", codes.join(" ")));
    }
    let mut missing: Vec<&str> = Vec::new();
    for found in NOT_FOUND.iter().flat_map(|r| r.captures_iter(output)) {
        if let Some(name) = found.get(1).map(|m| m.as_str())
            && !missing.contains(&name)
        {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        missing.truncate(5);
        notes.push(format!("command not found: {}", missing.join(", ")));
    }
    notes.iter().map(|n| format!(" · {n}")).collect()
}

pub async fn run(
    args: Value,
    ctx: ToolContext,
    settings: &dyn Settings,
    archive: Option<Archive>,
    check: Option<Arc<dyn CommandCheck>>,
) -> Result<ToolOutput, ToolError> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .filter(|c| !nx_base::compat::py_strip(c).is_empty())
        .ok_or_else(|| ToolError::new("command must be a non-empty string"))?;
    match args.get("background") {
        None | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => return Err(ToolError::new("background bash requires the daemon's job registry")),
        Some(_) => return Err(ToolError::new("background must be a boolean")),
    }
    let capture = capture(&args, &ctx)?;
    let timeout = timeout_value(seconds(&args, "timeout")?, true)?.unwrap_or(DEFAULT_FOREGROUND_TIMEOUT);
    let start = nx_base::time::now();
    let pending = match &check {
        Some(check) => check.begin(command, &ctx.workspace, ctx.call_id.as_deref()).await?,
        None => None,
    };
    let ran = execute(command, &ctx.workspace, settings, timeout).await;
    let (code, timed_out, text, pipestatus) = match ran {
        Ok(ran) => ran,
        Err(error) => {
            if let Some(pending) = pending {
                pending.abort();
            }
            return Err(error);
        }
    };
    let mut status =
        if timed_out { format!("killed after {}s timeout", py::g(timeout)) } else { format!("exit code {code}") };
    let mut hidden = String::new();
    if !timed_out && code == 0 {
        hidden = hidden_failures(&pipestatus, &text);
        status.push_str(&hidden);
    }
    if let Some(pending) = pending {
        pending.finish(code, timed_out, &hidden, &pipestatus).await?;
    }
    let prefix = if ctx.cwd_changed { format!("[cwd: {}]\n", ctx.workspace.display()) } else { String::new() };
    let mut shown =
        if capture || archive.is_none() || !mentions_cargo(command) { text.clone() } else { collapse(&text) };
    let mut filtered = false;
    if !capture {
        // Test/build filter: runs after cargo progress folding and before the clip.
        if let Some(out) = filter_build_output(command, &shown) {
            (shown, filtered) = (out, true);
        }
    }
    let mut body = if shown.is_empty() {
        format!("{prefix}[{status}, no output]")
    } else {
        format!("{prefix}[{status}]\n{shown}")
    };
    let body_chars = py::len(&body);
    let cut = !capture && body_chars > BASH_OUTPUT_CHARS;
    let changed = shown != text || cut;
    let total = py::len(&text);
    let job: Option<Arc<Job>> = match &archive {
        Some(a) if changed || (if capture { total } else { body_chars }) > MAX_OUTPUT_CHARS => Some(a.jobs.archive(
            &a.session_id,
            &a.root,
            &ctx.workspace,
            command,
            start,
            &text,
            code,
            timed_out,
            &hidden,
        )?),
        _ => None,
    };
    let job_id = job.as_ref().map(|j| j.id.clone());
    let mut facts = facts(Some(code), if timed_out { "timeout" } else { "done" }, &hidden, job_id.as_deref());
    let done = |text: String, facts: Map<String, Value>| ToolOutput {
        text,
        shell: Some(Value::Object(facts)),
        ..ToolOutput::default()
    };
    if capture {
        let end = total.min(MAX_OUTPUT_CHARS);
        let kept = job.as_ref().map_or(end, |j| j.size());
        facts.insert("capture".into(), json!(true));
        facts.insert("next_offset".into(), json!(end));
        facts.insert("remaining".into(), json!(kept - end));
        facts.insert("dropped".into(), json!(total - kept));
        return Ok(done(py::head(&text, MAX_OUTPUT_CHARS).to_owned(), facts));
    }
    if changed {
        let reference = match (&ctx.store_output, &ctx.call_id) {
            (Some(store), Some(call)) if ctx.model_visible => store(format!("bash:{call}"), text.clone()).await?,
            _ => None,
        };
        let verb = if filtered { "filtered" } else { "clipped" };
        let dropped = match job.as_ref().map(|j| j.dropped()) {
            Some(d) if d > 0 => format!("; retained prefix, {} characters dropped", py::commas(d)),
            _ => String::new(),
        };
        let mut note =
            format!("[{verb} {} → {} chars", py::commas(total), py::commas(body_chars.min(BASH_OUTPUT_CHARS)));
        match (&reference, &job_id) {
            (Some(reference), id) => {
                note.push_str(&format!("; full output in code as {}", reference.expr));
                if let Some(id) = id {
                    note.push_str(&format!(" (also bash_output job={id} offset=0{dropped})"));
                }
            }
            (None, Some(id)) => {
                note.push_str(&format!("; full output: bash_output(job_id=\"{id}\", offset=0{dropped})"));
            }
            (None, None) => {}
        }
        body = format!("{}\n{note}]", clip(&body, BASH_OUTPUT_CHARS));
    } else if let Some(id) = &job_id {
        body = format!("{}\n[full output: bash_output(job_id=\"{id}\", offset=0)]", clip(&body, MAX_OUTPUT_CHARS));
    } else {
        body = clip(&body, MAX_OUTPUT_CHARS);
    }
    Ok(done(body, facts))
}

/// `(returncode, timed out, output, pipestatus)`.
async fn execute(
    command: &str,
    workspace: &Path,
    settings: &dyn Settings,
    timeout: f64,
) -> Result<(i32, bool, String, String), ToolError> {
    let fail = |e: std::io::Error| ToolError(format!("{e}"));
    let status_file = StatusFile::new().map_err(fail)?;
    let (mut child, mut pipe) =
        spawn_shell(command, workspace, settings.cargo_env(workspace), &status_file.0).map_err(fail)?;
    // A dropped call must stop its command too; otherwise it keeps changing the workspace.
    let mut group = Group(child.id());
    let mut out = Vec::new();
    let mut timed_out = false;
    let finished = {
        let drain = async {
            pipe.read_to_end(&mut out).await?;
            child.wait().await
        };
        tokio::pin!(drain);
        match tokio::time::timeout(std::time::Duration::from_secs_f64(timeout), &mut drain).await {
            Ok(status) => status,
            Err(_) => {
                group.kill();
                timed_out = true;
                drain.await
            }
        }
    };
    let code = return_code(finished.map_err(fail)?);
    group.0 = None;
    let pipestatus = tokio::fs::read(&status_file.0).await.map_err(fail)?;
    Ok((code, timed_out, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&pipestatus).into_owned()))
}

pub fn started(job: &Job) -> String {
    format!(
        "started background job {} (pid {}) in {}\n{JOB_ID_HINT}",
        job.id,
        job.pid().unwrap_or_default(),
        job.directory
    )
}

fn page(offset: Option<&Value>, default_offset: usize, limit: Option<&Value>) -> Result<(usize, usize), ToolError> {
    let offset = match offset {
        None => default_offset,
        Some(v) => v.as_u64().ok_or_else(|| ToolError::new("offset must be an integer of 0 or more"))? as usize,
    };
    let limit = match limit {
        None => 30_000,
        Some(v) => v
            .as_u64()
            .filter(|l| (1..=30_000).contains(l))
            .ok_or_else(|| ToolError::new("limit must be an integer from 1 to 30000"))? as usize,
    };
    Ok((offset, limit))
}

/// `bash_output`. `reader` keeps a cursor per session; `steering` skips the wait.
pub async fn read_job(
    job: &Job,
    args: Value,
    ctx: &ToolContext,
    reader: Option<&str>,
    steering: bool,
) -> Result<ToolOutput, ToolError> {
    let capture = capture(&args, ctx)?;
    let until_exit = match args.get("until") {
        None | Some(Value::Null) => false,
        Some(Value::String(v)) if v == "exit" => true,
        Some(_) => return Err(ToolError::new("until must be \"exit\"")),
    };
    let until_text = match args.get("until_text") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if !text.is_empty() => Some(text.as_str()),
        Some(_) => return Err(ToolError::new("until_text must be a non-empty string")),
    };
    if until_exit && until_text.is_some() {
        return Err(ToolError::new("use only one of until and until_text"));
    }
    let default_wait = if until_exit || until_text.is_some() { 600.0 } else { 0.0 };
    let wait = match seconds(&args, "wait")? {
        None | Some(Value::Null) => default_wait,
        Some(v) => number(v)
            .filter(|s| (0.0..=600.0).contains(s))
            .ok_or_else(|| ToolError::new("wait must be from 0 to 600 seconds"))?,
    };
    let (mut offset, limit) = page(args.get("offset"), job.cursor(reader), args.get("limit"))?;
    let until = match (until_exit, until_text) {
        (_, Some(text)) => Until::Text(text),
        (true, None) => Until::Exit,
        _ => Until::Output,
    };
    let outcome = if steering {
        match until {
            Until::Text(_) => match job.wait_until(offset, 0.0, until).await {
                WaitResult::Found(found) => WaitResult::Found(found),
                WaitResult::Finished => WaitResult::Finished,
                WaitResult::Full => WaitResult::Full,
                _ => WaitResult::Message,
            },
            Until::Exit => WaitResult::Message,
            Until::Output => WaitResult::Ready,
        }
    } else {
        job.wait_until(offset, wait, until).await
    };
    let note = until_text.map(|text| match outcome {
        WaitResult::Found(found) => format!("found \"{text}\" at offset {found}"),
        WaitResult::Finished => format!("not found \"{text}\": job finished"),
        WaitResult::Timeout => format!("not found \"{text}\": timeout"),
        WaitResult::Message => format!("not found \"{text}\": message arrived"),
        WaitResult::Full => format!("not found \"{text}\": output limit reached"),
        WaitResult::Ready => format!("found \"{text}\""),
    });
    // Concurrent reads using the same cursor must not consume the same page twice.
    let mut cursors = job.cursors();
    if args.get("offset").is_none()
        && let Some(reader) = reader
    {
        offset = cursors.get(reader).copied().unwrap_or(0);
    }
    let result = report_with(job, offset, limit, capture, note.as_deref());
    if let Some(reader) = reader {
        let next = result.shell.as_ref().and_then(|s| s["next_offset"].as_u64()).unwrap_or(0);
        cursors.insert(reader.to_owned(), next as usize);
        if ctx.model_visible && !capture {
            job.note_shown(reader, offset.min(next as usize), next as usize);
        }
    }
    Ok(result)
}

pub fn report(job: &Job, offset: usize, limit: usize, capture: bool) -> ToolOutput {
    report_with(job, offset, limit, capture, None)
}

pub fn report_with(job: &Job, offset: usize, limit: usize, capture: bool, note: Option<&str>) -> ToolOutput {
    let state = job.snapshot();
    let size = state.size;
    let offset = offset.min(size);
    let part = py::head(state.output.get(state.byte_offset(offset)..).unwrap_or(""), limit);
    let part_chars = py::len(part);
    let end = offset + part_chars;
    let mut facts = facts(state.exit_code, state.status, &state.hidden, Some(&job.id));
    facts.insert("next_offset".into(), json!(end));
    facts.insert("remaining".into(), json!(size - end));
    facts.insert("dropped".into(), json!(state.dropped));
    facts.insert("error".into(), json!(state.error));
    let done = |text: String, mut facts: Map<String, Value>| {
        if capture {
            facts.insert("capture".into(), json!(true));
        }
        if let Some(note) = note {
            facts.insert("until_text".into(), json!(note));
        }
        ToolOutput { text, shell: Some(Value::Object(facts)), ..ToolOutput::default() }
    };
    if capture {
        return done(part.to_owned(), facts);
    }
    let mut header = format!("job {} · {}", job.id, state.status);
    if let Some(note) = note {
        header.push_str(&format!(" · {note}"));
    }
    if let Some(code) = state.exit_code {
        header.push_str(&format!(" · exit code {code}{}", state.hidden));
    }
    if let Some(timeout) = job.timeout {
        header.push_str(&format!(" · timeout {}s", py::g(timeout)));
    }
    header.push_str(&format!(" · {:.1}s · {size} chars", state.duration_s));
    if state.dropped > 0 {
        header.push_str(&format!(" · {} chars dropped (output limit reached)", state.dropped));
    }
    let mut lines =
        vec![header, format!("command: {}", clip(&job.command, 500)), format!("directory: {}", job.directory)];
    if let Some(error) = state.error.as_deref().filter(|e| !e.is_empty()) {
        lines.push(format!("error: {error}"));
    }
    if part.is_empty() {
        lines.push(
            if size > 0 {
                "(no new output)"
            } else if state.status == "running" {
                "(no output yet)"
            } else {
                "(no output)"
            }
            .into(),
        );
        return done(lines.join("\n"), facts);
    }
    let mut part = part.to_owned();
    if offset > 0 || part_chars < size {
        part = format!("[showing {offset}–{end} of {size} characters]\n{part}");
        if size > offset + limit {
            part.push_str(&format!(
                "\n[… {} more characters; call bash_output with offset={} …]",
                size - (offset + limit),
                offset + limit
            ));
        }
    }
    lines.push(part);
    done(lines.join("\n"), facts)
}

/// `bash_kill`'s answer.
pub fn killed(job: &Job) -> ToolOutput {
    let state = job.snapshot();
    if state.status == "running" {
        // The process was signalled, but its reader has not finished yet.
        return format!(
            "stopping job {} (pid {}); its status will become 'killed'",
            job.id,
            job.pid().unwrap_or_default()
        )
        .into();
    }
    let code = state.exit_code.map(|c| format!(" · exit code {c}{}", state.hidden)).unwrap_or_default();
    ToolOutput {
        text: format!("job {} · {}{code}\ncommand: {}", job.id, state.status, clip(&job.command, 500)),
        shell: Some(Value::Object(facts(state.exit_code, state.status, &state.hidden, Some(&job.id)))),
        ..ToolOutput::default()
    }
}
