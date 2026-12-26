//! Interactive Claude Code PTY + isolated hooks (`workers/claude_code.py`, from nexus01 c3f18489).
//!
//! Only cursor-position replies are ever written to the PTY. Stop hooks, not quiet terminal output or process
//! exit, establish completion. No SDK or proxy is used. The hook command is the `nexus` binary itself in the
//! hidden [`HOOK_SUBCOMMAND`].

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use nx_base::json::{PyOptions, loads, py_dumps};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::base::{
    Emit, MAX_DIAGNOSTIC_BYTES, MAX_DIAGNOSTIC_CHARS, MAX_PROMPT_BYTES, MAX_RESULT_CHARS, OwnedProc, PROBE_TIMEOUT,
    WorkerError, WorkerEvent, WorkerResult, child_env, clip, command, diagnostic_text, failed, head, invalid, probe,
    py_str, re, resolve, truthy,
};
use crate::records::{private_directory, safe_id, transcript_path};
use crate::transcript::{SubagentReader, TranscriptReader};

/// `nexus claude-hook <root> <session> <yes|no>`, hook input on stdin; the binary exits with [`run_hook`]'s code.
pub const HOOK_SUBCOMMAND: &str = "claude-hook";
const RECONCILE: Duration = Duration::from_secs(2);
/// A main-thread model request with no transcript line (main or subagent) and no hook for this long is treated
/// as hung. A long answer or a big Write is one transcript line written when the block ends, so this stays
/// generous; a running tool never counts (the CLI enforces its own tool timeouts).
const STALL: Duration = Duration::from_secs(600);
const HOOK_INPUT: u64 = 2 * 1024 * 1024;
const MIN_VERSION: (u64, u64, u64) = (2, 1, 296);
const EVENTS: [&str; 3] = ["SessionStart", "Stop", "StopFailure"];

static EFFORT: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z][a-z0-9_-]{0,19}$"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| re(r"\b([0-9]+)\.([0-9]+)\.([0-9]+)\b"));
static FRAMING: LazyLock<Regex> = LazyLock::new(|| re(r"[\s|│┃┌┐└┘─━╭╮╰╯]+"));

fn canonical_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

fn random_bytes<const N: usize>() -> Result<[u8; N], WorkerError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| failed(format!("no random bytes: {e}")))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn uuid4() -> Result<String, WorkerError> {
    let mut bytes = random_bytes::<16>()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let text = hex(&bytes);
    Ok(format!("{}-{}-{}-{}-{}", &text[..8], &text[8..12], &text[12..16], &text[16..20], &text[20..]))
}

fn private_file(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

fn hook(args: &[String], input: impl Read) -> Result<(), WorkerError> {
    let [root, expected, resumed] = args else { return Err(invalid("arguments")) };
    let root = Path::new(root);
    let mut raw = Vec::new();
    input.take(HOOK_INPUT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > HOOK_INPUT {
        return Err(invalid("hook input too large"));
    }
    let data = std::str::from_utf8(&raw).ok().and_then(|t| loads(t).ok()).ok_or_else(|| invalid("json"))?;
    let event = data["hook_event_name"].as_str().filter(|e| EVENTS.contains(e)).ok_or_else(|| invalid("event"))?;
    let session = data["session_id"].as_str().filter(|s| canonical_uuid(s)).ok_or_else(|| invalid("session id"))?;
    let mut expected = expected.clone();
    if resumed == "yes" {
        let pin = root.join("session");
        if event == "SessionStart" {
            match private_file(&pin) {
                Ok(mut out) => out.write_all(session.as_bytes())?,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        expected.clear();
        File::open(pin)?.take(100).read_to_string(&mut expected)?;
    }
    if session != expected {
        return Err(invalid("foreign session"));
    }
    let mut record = Map::from_iter([("event".to_owned(), json!(event)), ("session_id".to_owned(), json!(session))]);
    for key in ["transcript_path", "last_assistant_message", "error", "reason"] {
        if let Some(text) = data[key].as_str() {
            record.insert(key.into(), head(text, 65536).into());
        }
    }
    let target = root.join(format!("{event}.json"));
    let temporary = root.join(format!("{event}.json.{}.part", std::process::id()));
    private_file(&temporary)?.write_all(py_dumps(&Value::Object(record), &PyOptions::default()).as_bytes())?;
    std::fs::rename(temporary, target)?;
    Ok(())
}

/// The hidden hook subcommand: `args` are what follows [`HOOK_SUBCOMMAND`]. Returns the exit code.
pub fn run_hook(args: &[String], input: impl Read) -> i32 {
    i32::from(hook(args, input).is_err())
}

/// `shlex.join`.
fn shell_join(words: &[String]) -> String {
    let quote = |word: &String| {
        let safe = !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b));
        if safe { word.clone() } else { format!("'{}'", word.replace('\'', "'\"'\"'")) }
    };
    words.iter().map(quote).collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudePolicy {
    permission_mode: String,
    effort: Option<String>,
}

impl Default for ClaudePolicy {
    fn default() -> Self {
        Self { permission_mode: "auto".into(), effort: None }
    }
}

impl ClaudePolicy {
    pub fn new(permission_mode: &str, effort: Option<&str>) -> Result<Self, WorkerError> {
        if !["auto", "dontAsk"].contains(&permission_mode) {
            return Err(invalid(
                "The Claude Code external worker permits auto or dontAsk only; never bypassPermissions",
            ));
        }
        if effort.is_some_and(|e| !EFFORT.is_match(e)) {
            return Err(invalid("invalid Claude reasoning effort"));
        }
        Ok(Self { permission_mode: permission_mode.into(), effort: effort.map(str::to_owned) })
    }

    pub fn fingerprint(&self, model: &str, workspace: &Path) -> String {
        let body = json!({"mode": self.permission_mode, "model": model, "effort": self.effort,
            "directory": workspace.to_string_lossy(), "disallowed": ["AskUserQuestion"], "settings": "inherited"});
        hex(&Sha256::digest(py_dumps(&body, &PyOptions::default().sorted()).as_bytes()))
    }

    pub fn authority(&self, workspace: &Path) -> String {
        format!(
            "PTY · Claude Code ran its own tools in {} (--permission-mode {}); CLI settings, memory, MCP servers and \
             plugins are inherited. Nexus permission rules, tool restrictions and step limits do not apply. The CLI \
             adds context Nexus cannot see; this is not its full model context.",
            workspace.display(),
            self.permission_mode
        )
    }
}

pub fn derived_transcript(config_dir: &Path, workspace: &Path, session: &str) -> PathBuf {
    let munged: String =
        workspace.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    config_dir.join("projects").join(munged).join(format!("{session}.jsonl"))
}

fn normalized(text: &str) -> String {
    FRAMING.replace_all(text, "").to_lowercase()
}

/// What an interactive screen is waiting for, ignoring echoes of the prompt and the answers.
pub fn attention_for(terminal: &str, prompt: &str, replies: &[String]) -> Option<&'static str> {
    let mut text = normalized(terminal);
    for echo in std::iter::once(prompt).chain(replies.iter().map(String::as_str)).filter(|e| !e.is_empty()) {
        let echo = normalized(echo);
        if !echo.is_empty() {
            text = text.replace(&echo, "");
        }
    }
    let any = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    if any(&["yes,itrustthisfolder", "doyoutrustthefilesinthisfolder", "trustthisworkspace"]) {
        return Some(
            "Workspace trust required. Run `claude` interactively in this directory, approve trust, then retry.",
        );
    }
    if any(&["notloggedin", "pleaselogin", "signintoclaude", "loginrequired", "selectloginmethod"]) {
        return Some("Sign-in required. Run `claude auth login` interactively, then retry.");
    }
    if text.contains("1.yes") && any(&["doyouwanttoproceed", "allowthistool", "allowthiscommand", "permissionrequired"])
    {
        return Some(
            "Claude Code is asking for approval. Run `claude` interactively and review its permissions; Nexus approved nothing.",
        );
    }
    if any(&["selectthetextstyle", "chooseatheme"]) {
        return Some("Claude Code onboarding required. Run `claude` interactively once, then retry.");
    }
    None
}

/// The main checkout of a linked git worktree, read from its `.git` file (no subprocess).
pub fn worktree_main(workspace: &Path) -> Option<PathBuf> {
    let marker = workspace.join(".git");
    if !marker.is_file() {
        return None;
    }
    let text = String::from_utf8_lossy(&std::fs::read(marker).ok()?).into_owned();
    let line = text.lines().next()?;
    let gitdir = Path::new(line.strip_prefix("gitdir:")?.trim());
    let worktrees = gitdir.parent()?;
    let git = worktrees.parent()?;
    let named = |path: &Path, name: &str| path.file_name().is_some_and(|n| n == name);
    if !named(worktrees, "worktrees") || !named(git, ".git") {
        return None;
    }
    git.parent().map(Path::to_path_buf)
}

/// The folder to pre-trust for a workspace of a Nexus project: the project, or the workspace if it is one of its
/// linked worktrees. Nothing for a workspace outside the project, and never a home or root directory.
pub fn trust_target(workspace: &Path, project: Option<&Path>, home: &Path) -> Option<PathBuf> {
    let project = resolve(project?);
    let target = if workspace.starts_with(&project) {
        project
    } else if worktree_main(workspace).is_some_and(|main| resolve(&main) == project) {
        workspace.to_path_buf()
    } else {
        return None;
    };
    (target != resolve(home) && target.parent().is_some()).then_some(target)
}

pub struct ClaudeRun<'a> {
    pub prompt: &'a str,
    pub model: &'a str,
    pub workspace: PathBuf,
    pub policy: ClaudePolicy,
    pub emit: Option<Emit>,
    pub resume: Option<&'a str>,
    pub previous_fingerprint: Option<&'a str>,
    pub previous_transcript: Option<&'a str>,
    pub project: Option<PathBuf>,
    pub cancel: CancellationToken,
}

/// A directory removed when the run ends.
struct RunDir(PathBuf);

impl Drop for RunDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!("Claude run directory was not removed: {error}");
        }
    }
}

pub struct ClaudeCodeWorker {
    pub executable: String,
    pub env: HashMap<String, String>,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    /// The hook command before `<root> <session> <yes|no>`; defaults to this binary's [`HOOK_SUBCOMMAND`].
    pub hook_command: Vec<String>,
    /// How long to keep reading the transcript after Stop or exit.
    pub reconcile: Duration,
    pub stall: Duration,
}

/// What one run has learned so far.
#[derive(Default)]
struct Seen {
    notes: Vec<String>,
    replies: Vec<String>,
    text: String,
    usage: Option<Value>,
    session: String,
    error: Option<String>,
    attention: Option<String>,
    terminal: Vec<u8>,
    stop: Option<Value>,
}

impl Seen {
    fn note(&mut self, note: String) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    async fn send(&mut self, emit: Option<&Emit>, event: WorkerEvent) -> Result<(), WorkerError> {
        if event.kind == "notice" {
            self.note(py_str(&event.data["text"]));
        }
        if event.kind == "assistant" {
            let parts = event.data["parts"].as_array().into_iter().flatten();
            let answer: String = parts.filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect();
            if !answer.is_empty() {
                let (text, note) = clip(&answer, MAX_RESULT_CHARS);
                self.text = text;
                self.replies.push(self.text.clone());
                if self.replies.len() > 200 {
                    self.replies.remove(0);
                }
                if let Some(note) = note {
                    self.notes.push(format!("answer {note}"));
                }
            }
            if event.data["usage"].is_object() {
                self.usage = Some(event.data["usage"].clone());
            }
        }
        match emit {
            Some(emit) => emit(event).await,
            None => Ok(()),
        }
    }
}

/// Answer every complete cursor-position request (`ESC [ ?6n`) in `pending`.
fn answer_cursor_requests(pending: &mut Vec<u8>, mut terminal: &File) -> std::io::Result<()> {
    loop {
        let found = (0..pending.len()).find_map(|at| {
            let rest = &pending[at..];
            if rest.starts_with(b"\x1b[6n") {
                Some((at + 4, &b""[..]))
            } else if rest.starts_with(b"\x1b[?6n") {
                Some((at + 5, &b"?"[..]))
            } else {
                None
            }
        });
        let Some((end, mark)) = found else { break };
        terminal.write_all(&[b"\x1b[", mark, b"1;1R"].concat())?;
        pending.drain(..end);
    }
    let excess = pending.len().saturating_sub(8);
    pending.drain(..excess);
    Ok(())
}

fn read_capped(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    File::open(path)?.take(limit).read_to_end(&mut raw)?;
    Ok(raw)
}

impl ClaudeCodeWorker {
    pub fn new(
        executable: &str,
        state_dir: impl Into<PathBuf>,
        config_dir: Option<PathBuf>,
        environ: Option<&HashMap<String, String>>,
    ) -> Result<Self, WorkerError> {
        let mut env = child_env(environ);
        let configured = match environ {
            Some(map) => map.get("CLAUDE_CONFIG_DIR").cloned(),
            None => std::env::var("CLAUDE_CONFIG_DIR").ok(),
        };
        let home = env.get("HOME").map_or_else(|| nx_base::paths::expand_user("~"), PathBuf::from);
        let config_dir = config_dir.unwrap_or_else(|| {
            configured.as_deref().filter(|s| !s.is_empty()).map_or_else(|| home.join(".claude"), PathBuf::from)
        });
        if let Some(configured) = configured {
            env.insert("CLAUDE_CONFIG_DIR".into(), configured);
        }
        for (key, value) in [
            ("TERM", "xterm-256color"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("DISABLE_AUTOUPDATER", "1"),
        ] {
            env.insert(key.into(), value.into());
        }
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        Ok(Self {
            executable: executable.into(),
            env,
            config_dir,
            state_dir: state_dir.into(),
            hook_command: vec![exe, HOOK_SUBCOMMAND.into()],
            reconcile: RECONCILE,
            stall: STALL,
        })
    }

    fn home(&self) -> PathBuf {
        self.env.get("HOME").map_or_else(|| nx_base::paths::expand_user("~"), PathBuf::from)
    }

    pub fn global_config(&self) -> PathBuf {
        match self.env.get("CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty()) {
            Some(base) => Path::new(base).join(".claude.json"),
            None => self.home().join(".claude.json"),
        }
    }

    /// Record workspace trust for a folder of a Nexus project, the way the CLI's own dialog does
    /// (`projects[path].hasTrustDialogAccepted` in its global config; the CLI documents this key). Returns a note
    /// when Nexus wrote it. Never creates the file, never touches an unreadable one, and never trusts a folder
    /// outside a registered project. Blocking.
    pub fn ensure_trust(&self, workspace: &Path, project: Option<&Path>) -> Option<String> {
        let target = trust_target(workspace, project, &self.home())?;
        let path = self.global_config();
        if !path.is_file() {
            return None;
        }
        // Strict JSON: a file holding something serde cannot write back unchanged is left alone.
        let mut data: Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
        let projects = data.get_mut("projects")?.as_object_mut()?;
        for folder in target.ancestors() {
            if projects.get(&*folder.to_string_lossy()).is_some_and(|e| e["hasTrustDialogAccepted"] == true) {
                return None;
            }
        }
        let entry = projects.entry(target.to_string_lossy().into_owned()).or_insert_with(|| json!({}));
        entry.as_object_mut()?.insert("hasTrustDialogAccepted".into(), true.into());
        let name = path.file_name()?.to_string_lossy();
        let temporary = path.with_file_name(format!("{name}.nexus-{}.part", std::process::id()));
        let mode = std::fs::metadata(&path).ok()?.permissions().mode() & 0o7777;
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&temporary).ok()?;
        let written = out
            .write_all(py_dumps(&data, &PyOptions::default().indented(2)).as_bytes())
            .and_then(|()| std::fs::rename(&temporary, &path));
        if written.is_err() {
            // The original is untouched; only the partial copy goes.
            let _ = std::fs::remove_file(&temporary);
            return None;
        }
        Some(format!(
            "Nexus marked {} trusted in Claude Code (a Nexus project folder) so its trust prompt does not block the run",
            target.display()
        ))
    }

    pub async fn preflight(&self) -> Result<String, WorkerError> {
        let cwd = std::env::temp_dir();
        let text = probe(&self.executable, "--version", &self.env, &cwd, PROBE_TIMEOUT).await?;
        let version = VERSION.captures(&text).filter(|found| {
            let part = |i: usize| found[i].parse().unwrap_or(u64::MAX);
            (part(1), part(2), part(3)) >= MIN_VERSION
        });
        let Some(version) = version.map(|found| found[0].to_owned()) else {
            return Err(failed("Claude Code 2.1.296 or newer is required"));
        };
        let help = probe(&self.executable, "--help", &self.env, &cwd, PROBE_TIMEOUT).await?;
        let required = ["--model", "--session-id", "--resume", "--permission-mode", "--settings", "--disallowedTools"];
        let words: HashSet<&str> = help.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).collect();
        if required.iter().any(|flag| !words.contains(flag)) {
            return Err(failed("Claude Code lacks the required interactive worker flags; check `claude --help`"));
        }
        Ok(version)
    }

    pub fn build_argv(
        &self,
        prompt: &str,
        model: &str,
        session: &str,
        settings: &Path,
        policy: &ClaudePolicy,
        resume: bool,
    ) -> Vec<String> {
        let settings = settings.to_string_lossy();
        let mut argv: Vec<String> = [
            self.executable.as_str(),
            "--model",
            model,
            if resume { "--resume" } else { "--session-id" },
            session,
            "--permission-mode",
            policy.permission_mode.as_str(),
            "--settings",
            &*settings,
            "--disallowedTools",
            "AskUserQuestion",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if let Some(effort) = &policy.effort {
            argv.extend(["--effort".into(), effort.clone()]);
        }
        // The assignment alone: a Nexus agent's own prompt is never sent to an external CLI.
        argv.extend(["--".into(), prompt.into()]);
        argv
    }

    pub async fn run(&self, run: ClaudeRun<'_>) -> Result<WorkerResult, WorkerError> {
        let workspace = std::fs::canonicalize(&run.workspace)?;
        if !workspace.is_dir() || !safe_id(run.model) {
            return Err(invalid("The Claude Code external worker needs a workspace directory and exact model ID"));
        }
        if run.prompt.contains('\0') || run.prompt.len() + 100 > MAX_PROMPT_BYTES {
            return Err(invalid("The Claude Code assignment exceeds 64 KiB or contains NUL; refusing to truncate"));
        }
        let fingerprint = run.policy.fingerprint(run.model, &workspace);
        let resume = run.resume.filter(|r| !r.is_empty());
        if resume.is_some_and(|r| !canonical_uuid(r) || run.previous_fingerprint != Some(&fingerprint)) {
            return Err(invalid(
                "A Claude Code resume requires the recorded session and unchanged model/directory/permission/effort policy",
            ));
        }
        tokio::select! {
            version = self.preflight() => version?,
            () = run.cancel.cancelled() => return Err(WorkerError::Cancelled),
        };
        let state = private_directory(&self.state_dir)?;
        let session = match resume {
            Some(session) => session.to_owned(),
            None => uuid4()?,
        };
        let expected = match run.previous_transcript.filter(|p| !p.is_empty()) {
            Some(path) => transcript_path(path, &self.config_dir)?,
            None => derived_transcript(&self.config_dir, &workspace, &session),
        };
        let baseline = match std::fs::metadata(&expected) {
            Ok(info) if resume.is_some() => info.len(),
            _ => 0,
        };
        let mut reader = TranscriptReader::new(&expected, &session, baseline);
        let mut seen = Seen { session: session.clone(), ..Seen::default() };
        if let Some(note) = self.ensure_trust(&workspace, run.project.as_deref()) {
            seen.notes.push(note);
        }

        let root = RunDir(state.join(format!("claude-{}", hex(&random_bytes::<8>()?))));
        std::fs::DirBuilder::new().mode(0o700).create(&root.0)?;
        let mut hook = self.hook_command.clone();
        hook.extend([
            root.0.to_string_lossy().into_owned(),
            session.clone(),
            if resume.is_some() { "yes".into() } else { "no".into() },
        ]);
        let entry = json!([{"hooks": [{"type": "command", "command": shell_join(&hook)}]}]);
        let hooks: Map<String, Value> = EVENTS.iter().map(|e| ((*e).to_owned(), entry.clone())).collect();
        let settings = root.0.join("settings.json");
        std::fs::write(&settings, py_dumps(&json!({"hooks": hooks}), &PyOptions::default()))?;
        let argv = self.build_argv(run.prompt, run.model, &session, &settings, &run.policy, resume.is_some());

        let mut process = None;
        let exchange =
            self.exchange(&run, &workspace, &argv, &root.0, &expected, baseline, &mut reader, &mut seen, &mut process);
        let outcome = tokio::select! {
            outcome = exchange => outcome,
            () = run.cancel.cancelled() => Err(WorkerError::Cancelled),
        };
        let mut cancelled = false;
        match outcome {
            Ok(()) => self.conclude(&mut seen),
            Err(WorkerError::Cancelled) => cancelled = true,
            Err(error) => seen.error = Some(error.to_string()),
        }
        if let Some(process) = &mut process {
            let pid = process.pid().unwrap_or_default();
            if let Err(error) = process.stop().await {
                // A CLI slow to exit after its Stop hook must not turn a finished answer into a bare failure.
                seen.notes
                    .push(format!("Claude Code process {pid} did not stop cleanly ({error}); it may still be running"));
                if seen.stop.is_none() {
                    seen.error.get_or_insert(format!("Claude Code could not be stopped: {error}"));
                }
            }
        }
        if cancelled {
            return Err(WorkerError::Cancelled);
        }
        let (diagnostics, note) = clip(&diagnostic_text(&seen.terminal), MAX_DIAGNOSTIC_CHARS);
        if let Some(note) = note {
            seen.notes.push(format!("diagnostics {note}"));
        }
        let mut unique = HashSet::new();
        seen.notes.retain(|n| unique.insert(n.clone()));
        let status = if seen.attention.is_some() {
            "needs_attention"
        } else if seen.error.is_some() {
            "failed"
        } else {
            "completed"
        };
        Ok(WorkerResult {
            status: status.into(),
            text: seen.text,
            authority: run.policy.authority(&workspace),
            session_id: Some(seen.session),
            usage: seen.usage,
            error: seen.attention.or(seen.error),
            diagnostics,
            notes: seen.notes,
            denied_actions: Vec::new(),
            transcript_path: Some(reader.path.to_string_lossy().into_owned()),
            policy_fingerprint: Some(fingerprint),
        })
    }

    /// Judge a run whose loop ended without an error of its own.
    fn conclude(&self, seen: &mut Seen) {
        let Some(stop) = &seen.stop else {
            seen.error.get_or_insert("Claude Code exited without a Stop hook; completion is not known".into());
            return;
        };
        if stop["event"] != "Stop" || !seen.text.is_empty() {
            return;
        }
        if let Some(answer) = stop["last_assistant_message"].as_str() {
            let (text, note) = clip(answer, MAX_RESULT_CHARS);
            seen.text = text;
            if let Some(note) = note {
                seen.notes.push(format!("hook answer {note}"));
            }
        }
        if seen.text.is_empty() {
            seen.attention = Some(
                "Claude Code stopped without an answer. Run `claude` interactively to review its permissions.".into(),
            );
        }
    }

    /// Start the CLI on a PTY and follow its hooks and transcript until the turn is over.
    #[allow(clippy::too_many_arguments)]
    async fn exchange(
        &self,
        run: &ClaudeRun<'_>,
        workspace: &Path,
        argv: &[String],
        root: &Path,
        expected: &Path,
        baseline: u64,
        reader: &mut TranscriptReader,
        seen: &mut Seen,
        process: &mut Option<OwnedProc>,
    ) -> Result<(), WorkerError> {
        let emit = run.emit.as_ref();
        let resumed = run.resume.is_some_and(|r| !r.is_empty());
        let mut sidechains = SubagentReader::new(expected);
        let (master, slave) = crate::terminals::open_pty(40, 120)?;
        let master = File::from(master);
        let mut spawn = command(argv, workspace, &self.env);
        spawn.stdin(Stdio::from(slave.try_clone()?)).stdout(Stdio::from(slave.try_clone()?)).stderr(Stdio::from(slave));
        let process = process.insert(OwnedProc::spawn(&mut spawn)?);
        // The command holds the slave.
        drop(spawn);
        let fingerprint = run.policy.fingerprint(run.model, workspace);
        seen.send(
            emit,
            WorkerEvent::new(
                "process",
                json!({"pid": process.pid(), "session_id": seen.session,
                       "transcript_path": expected.to_string_lossy(), "policy_fingerprint": fingerprint}),
            ),
        )
        .await?;
        let mut progress = Instant::now();
        let mut ended = None;
        let mut dsr = Vec::new();
        let mut hooks = HashSet::new();
        let mut chunk = vec![0; 65536];
        loop {
            let read = match (&master).read(&mut chunk) {
                Ok(read) => read,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock || error.raw_os_error() == Some(libc::EIO) =>
                {
                    0
                }
                Err(error) => return Err(error.into()),
            };
            if read > 0 {
                seen.terminal.extend_from_slice(&chunk[..read]);
                if seen.terminal.len() > MAX_DIAGNOSTIC_BYTES {
                    let excess = seen.terminal.len() - MAX_DIAGNOSTIC_BYTES;
                    seen.terminal.drain(..excess);
                    seen.note("terminal diagnostics clipped".into());
                }
                dsr.extend_from_slice(&chunk[..read]);
                answer_cursor_requests(&mut dsr, &master)?;
            }
            for event in EVENTS {
                let path = root.join(format!("{event}.json"));
                if hooks.contains(event) || !path.exists() {
                    continue;
                }
                let raw = read_capped(&path, 256 * 1024 + 1)?;
                if raw.len() > 256 * 1024 {
                    return Err(failed("oversized Claude hook record"));
                }
                let value = std::str::from_utf8(&raw)
                    .ok()
                    .and_then(|t| loads(t).ok())
                    .filter(|v| v["event"] == event)
                    .ok_or_else(|| failed("malformed Claude hook record"))?;
                let Some(actual) = value["session_id"].as_str().filter(|s| canonical_uuid(s)) else {
                    return Err(failed("invalid Claude hook session"));
                };
                if event == "SessionStart" && resumed {
                    seen.session = actual.to_owned();
                }
                if actual != seen.session {
                    return Err(failed("foreign Claude hook session"));
                }
                hooks.insert(event);
                progress = Instant::now();
                seen.send(emit, WorkerEvent::wire(&raw)).await?;
                let selected = match value["transcript_path"].as_str().filter(|p| !p.is_empty()) {
                    Some(supplied) => transcript_path(supplied, &self.config_dir)?,
                    None => derived_transcript(&self.config_dir, workspace, &seen.session),
                };
                if selected != reader.path || seen.session != reader.session {
                    let offset = if selected == expected { baseline } else { 0 };
                    sidechains = SubagentReader::new(&selected);
                    *reader = TranscriptReader::new(selected, &seen.session, offset);
                }
                if event != "SessionStart" {
                    seen.stop = Some(value);
                    ended = Some(Instant::now());
                }
            }
            let mut events = reader.poll()?;
            events.extend(sidechains.poll());
            for event in events {
                progress = Instant::now();
                seen.send(emit, event).await?;
            }
            if seen.stop.is_none() && reader.awaiting_model && progress.elapsed() >= self.stall {
                seen.error = Some(format!(
                    "Claude Code got no model response for {} min (its API request appears hung), so Nexus stopped \
                     the CLI. Its session is kept: send a follow-up to resume it.",
                    self.stall.as_secs_f64() / 60.0
                ));
                break;
            }
            match &seen.stop {
                Some(stop) if stop["event"] == "StopFailure" => {
                    let reason = [&stop["error"], &stop["reason"]].into_iter().find(|v| truthy(v));
                    let reason = reason.map_or_else(|| "unknown failure".to_owned(), py_str);
                    seen.error = Some(format!("Claude Code StopFailure: {}", diagnostic_text(reason.as_bytes())));
                }
                Some(_) => {}
                None => {
                    seen.attention =
                        attention_for(&diagnostic_text(&seen.terminal), run.prompt, &seen.replies).map(str::to_owned);
                }
            }
            if seen.attention.is_some() || seen.error.is_some() {
                break;
            }
            if ended.is_none() && process.exited().is_some() {
                ended = Some(Instant::now());
            }
            if ended.is_some_and(|at| at.elapsed() >= self.reconcile) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        Ok(())
    }
}
