//! Antigravity transports (`workers/antigravity.py`): the legacy agy stream-json worker and the ACP v1 worker.
//!
//! The stream-json worker remains for existing sessions. ACP setup is fail-closed: local `agy` session probes were
//! blocked by authentication, so session/resume, mode ids and the `session/set_model` extension are not treated as
//! verified; only advertised options or a successful request are used.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use nx_base::compat::py_repr;
use nx_base::json::{PyOptions, loads, py_dumps};
use nx_types::ToolCall;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdout;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::acp::{AcpClient, AcpError, AcpOptions, BoxFuture, HandlerError, permission_outcome};
use crate::base::{
    BoundedLines, Emit, MAX_DIAGNOSTIC_BYTES, MAX_DIAGNOSTIC_CHARS, MAX_PROMPT_BYTES, MAX_RESULT_CHARS, OwnedProc,
    PROBE_TIMEOUT, WorkerError, WorkerEvent, WorkerPolicy, WorkerResult, child_env, clip, diagnostic_text, failed,
    head, invalid, probe, py_str, re, truthy,
};

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDOUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_STEPS: u64 = 1000;
/// Live 11-12: agy 1.5.6 took 0.6-2.2 s to exit after stdin closed; 3 s failed once.
const EXIT_GRACE: Duration = Duration::from_secs(10);
const MIN_VERSION: (u64, u64, u64) = (1, 4, 12);
pub const ACP_TRANSPORT: &str = "acp-v1";
pub const LEGACY_TRANSPORT: &str = "stream-json-v1";
const SETUP_UPDATE_TIMEOUT: Duration = Duration::from_secs(5);
/// Expected ACP ids from the draft/scout. The worker only uses an id the agent actually advertises in its modes
/// response, so an unverified id cannot be assumed.
pub const ACP_MODES: [&str; 4] = ["default", "accept-edits", "auto", "plan"];
/// A resumed child may switch between these; the mode is re-applied and confirmed by session/set_mode every run.
pub const RESUME_SWITCHABLE_MODES: [&str; 2] = ["default", "auto"];
pub const AUTH_INSTRUCTION: &str = "Antigravity ACP is not signed in. Run `agy acp --login` interactively, then retry.";
const RESOLVE_INSTRUCTION: &str = "Run `agy` interactively in the workspace to resolve sign-in, trust or permissions.";

static MODEL: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$"));
static EFFORT: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z][a-z0-9_-]{0,19}$"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| re(r"\b([0-9]+)\.([0-9]+)\.([0-9]+)\b"));
static ASK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)permission|approv|confirm|consent|login|auth|trust|prompt|question"));
static ATTENTION: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)not (?:logged|signed) in|(?:log|sign) ?in (?:is )?required|please (?:log|sign) ?in|authentication (?:required|failed)|unauthenticated|credentials? (?:expired|missing|invalid)|trust (?:this|the) (?:folder|workspace|directory)|untrusted (?:folder|workspace|directory)|permission (?:required|prompt|request)|requires? (?:your )?(?:approval|permission)",
    )
});
static MODE_FALLBACK: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)--mode \S+ is not available[^\n]*"));
static ACP_AUTH: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)authentication required|not (?:logged|signed) in|(?:log|sign) ?in (?:is )?required|unauthenticated|credentials? (?:expired|missing|invalid)",
    )
});
static ACP_ID: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,199}$"));
static CONVERSATION: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,199}$"));

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

async fn send_event(emit: Option<&Emit>, event: WorkerEvent) -> Result<(), WorkerError> {
    match emit {
        Some(emit) => emit(event).await,
        None => Ok(()),
    }
}

fn resolve_directory(workspace: &Path) -> Result<PathBuf, WorkerError> {
    let workspace = std::fs::canonicalize(workspace)?;
    if !workspace.is_dir() {
        return Err(invalid("agy workspace must be a directory"));
    }
    Ok(workspace)
}

fn version_of(text: &str) -> Option<(String, (u64, u64, u64))> {
    let found = VERSION.captures(text)?;
    let part = |i: usize| found[i].parse().unwrap_or(u64::MAX);
    Some((found[0].to_owned(), (part(1), part(2), part(3))))
}

/// Whether a stored Antigravity worker row can be resumed by the ACP worker.
pub fn acp_resumable(worker: &Value) -> bool {
    let text = |key: &str| worker[key].as_str().is_some_and(|s| !s.is_empty());
    worker["transport"] == ACP_TRANSPORT && text("session_id") && text("policy_fingerprint")
}

/// ACP session policy. `default` prompts; `auto` declines requests left over by the CLI's classifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpPolicy {
    permission_mode: String,
    effort: Option<String>,
}

impl Default for AcpPolicy {
    fn default() -> Self {
        Self { permission_mode: "default".into(), effort: None }
    }
}

impl AcpPolicy {
    pub fn new(permission_mode: &str, effort: Option<&str>) -> Result<Self, WorkerError> {
        if !ACP_MODES.contains(&permission_mode) {
            return Err(invalid(
                "ACP permission mode must be default, accept-edits, auto or plan; bypass is not supported",
            ));
        }
        if effort.is_some_and(|e| !EFFORT.is_match(e)) {
            return Err(invalid("invalid ACP reasoning effort"));
        }
        Ok(Self { permission_mode: permission_mode.into(), effort: effort.map(str::to_owned) })
    }

    /// Map legacy ask/allow policies to ACP default; only an explicit plan stays plan.
    pub fn from_worker_policy(policy: &WorkerPolicy, effort: Option<&str>) -> Result<Self, WorkerError> {
        Self::new(if policy.permission_mode() == "plan" { "plan" } else { "default" }, effort)
    }

    pub fn permission_mode(&self) -> &str {
        &self.permission_mode
    }

    pub fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    fn fingerprint_as(&self, mode: &str, model: &str, workspace: &Path) -> String {
        let body = json!({"transport": ACP_TRANSPORT, "mode": mode, "model": model, "effort": self.effort,
            "directory": workspace.to_string_lossy(), "mcp_servers": [], "system_prompt": null});
        sha_hex(py_dumps(&body, &PyOptions::default().sorted()).as_bytes())
    }

    pub fn fingerprint(&self, model: &str, workspace: &Path) -> String {
        self.fingerprint_as(&self.permission_mode, model, workspace)
    }

    /// Whether a stored fingerprint may continue under this policy: everything must match except a
    /// default <-> auto mode switch, which session/set_mode applies and confirms on every run.
    pub fn resumes(&self, previous: Option<&str>, model: &str, workspace: &Path) -> bool {
        let matches = |mode: &str| previous == Some(self.fingerprint_as(mode, model, workspace).as_str());
        matches(&self.permission_mode)
            || (RESUME_SWITCHABLE_MODES.contains(&self.permission_mode.as_str())
                && RESUME_SWITCHABLE_MODES.into_iter().any(matches))
    }

    pub fn authority(&self, workspace: &Path) -> String {
        let permissions = if self.permission_mode == "auto" {
            "Nexus declines any CLI permission requests without prompting"
        } else {
            "the CLI's permission requests go to Nexus for approval"
        };
        format!(
            "ACP · Antigravity ran its own tools in {} (ACP mode {}); the CLI's settings, MCP servers and plugins are \
             inherited. Nexus tools and step limits do not apply; {permissions}. The CLI adds context Nexus cannot \
             see; this is not its full model context.",
            workspace.display(),
            self.permission_mode
        )
    }
}

/// Interpretation of the legacy `agy` stream-json output.
pub struct StreamParser {
    pub model: String,
    pub workspace: PathBuf,
    pub policy: WorkerPolicy,
    pub initialized: bool,
    pub finished: bool,
    pub session_id: Option<String>,
    pub text: String,
    pub error: Option<String>,
    pub attention: Option<String>,
    pub usage: Option<Value>,
    pub notes: Vec<String>,
    pub denied: Vec<String>,
    /// Open tool steps by step index.
    pub tools: BTreeMap<u64, Map<String, Value>>,
    closed_tools: HashSet<u64>,
}

fn tool_end(tool: &Map<String, Value>, extra: Value) -> WorkerEvent {
    let mut data = tool.clone();
    if let Value::Object(extra) = extra {
        data.extend(extra);
    }
    WorkerEvent::new("tool.end", Value::Object(data))
}

impl StreamParser {
    pub fn new(model: &str, workspace: &Path, policy: WorkerPolicy) -> Self {
        Self {
            model: model.into(),
            workspace: workspace.to_path_buf(),
            policy,
            initialized: false,
            finished: false,
            session_id: None,
            text: String::new(),
            error: None,
            attention: None,
            usage: None,
            notes: Vec::new(),
            denied: Vec::new(),
            tools: BTreeMap::new(),
            closed_tools: HashSet::new(),
        }
    }

    pub fn feed(&mut self, raw: &[u8]) -> Vec<WorkerEvent> {
        let mut events = vec![WorkerEvent::wire(raw)];
        if self.finished || self.error.is_some() || self.attention.is_some() {
            return events;
        }
        let Some(event) = std::str::from_utf8(raw).ok().and_then(|t| loads(t).ok()) else {
            events.push(self.notice("malformed stream line was not interpreted"));
            return events;
        };
        let Some(kind) = event["event"].as_str() else {
            events.push(self.notice("unknown stream shape was not interpreted"));
            return events;
        };
        let data = &event[kind];
        let known = matches!(kind, "init" | "step_update" | "result");
        if known && !data.is_object() {
            self.error = Some(format!("malformed {kind} payload"));
        } else if kind == "init" {
            let differs = |key: &str, expected: &str| !data[key].is_null() && data[key].as_str() != Some(expected);
            if self.initialized {
                self.error = Some("duplicate init event".into());
            } else if data["permission_mode"] == "always-proceed" {
                self.error = Some("agy inherited always-proceed; bypass is not supported by this transport".into());
            } else if differs("cwd", &self.workspace.to_string_lossy()) {
                self.error = Some("agy reported a different working directory".into());
            } else if differs("model", &self.model) {
                self.error = Some("agy reported a different model".into());
            } else {
                self.initialized = true;
                self.session_id = event["conversation_id"].as_str().map(|s| head(s, 200));
                let mut payload = data.as_object().cloned().unwrap_or_default();
                payload.insert("conversation_id".into(), json!(self.session_id));
                events.push(WorkerEvent::new("init", Value::Object(payload)));
            }
        } else if kind == "result" && !self.initialized && data["status"] != "SUCCESS" {
            self.finished = true;
            self.result(data);
            let error = if truthy(&data["error"]) {
                py_str(&data["error"])
            } else {
                self.error.clone().unwrap_or_else(|| "None".into())
            };
            self.error = Some(head(&diagnostic_text(error.as_bytes()), 500));
            events.push(WorkerEvent::new("result", data.clone()));
        } else if known && !self.initialized {
            self.error = Some("agy emitted work or success before init".into());
        } else if kind == "step_update" {
            events.extend(self.step(data));
        } else if kind == "result" {
            self.finished = true;
            self.result(data);
            events.push(WorkerEvent::new("result", data.clone()));
        } else if ASK.is_match(kind) {
            self.attention = Some(format!(
                "agy requested {}. Run `agy` interactively in the workspace; Nexus approved nothing.",
                py_repr(kind)
            ));
        } else {
            let name = py_repr(&head(kind, 100));
            events.push(self.notice(&format!("unknown agy event {name} was not interpreted")));
        }
        events
    }

    fn notice(&mut self, note: &str) -> WorkerEvent {
        if !self.notes.iter().any(|n| n == note) {
            self.notes.push(note.to_owned());
        }
        WorkerEvent::notice(note)
    }

    fn step(&mut self, data: &Value) -> Vec<WorkerEvent> {
        let (kind, state) = (&data["step_type"], &data["state"]);
        let Some(index) = data["step_index"].as_u64().filter(|&i| i < MAX_STEPS) else {
            self.error =
                Some("invalid step index or transport step-record limit reached (not an agent step limit)".into());
            return Vec::new();
        };
        match kind.as_str() {
            Some("agent_response") => {
                // A closing agent_response step without text (agy 1.5.0 sends usage here).
                let Some(delta) = data["text_delta"].as_str() else { return Vec::new() };
                let (text, note) = clip(&format!("{}{delta}", self.text), MAX_RESULT_CHARS);
                self.text = text;
                let mut events = vec![WorkerEvent::new("text", json!({"index": index, "text": delta}))];
                if let Some(note) = note {
                    events.push(self.notice(&format!("partial answer {note}")));
                }
                events
            }
            // Recorded in the wire event; nothing to interpret (seen live on agy 1.5.0).
            Some("user_input" | "system_message") => Vec::new(),
            Some("tool") => {
                if self.closed_tools.contains(&index) {
                    return Vec::new();
                }
                let info = data["tool_info"].as_object().cloned().unwrap_or_default();
                let mut events = Vec::new();
                if let std::collections::btree_map::Entry::Vacant(slot) = self.tools.entry(index) {
                    let name = if truthy(&data["tool_name"]) { Some(&data["tool_name"]) } else { info.get("name") };
                    let name = name.and_then(Value::as_str).unwrap_or("unknown");
                    let input = info.get("parameters").cloned().unwrap_or_else(|| json!({}));
                    let tool = Map::from_iter([
                        ("index".to_owned(), json!(index)),
                        ("name".to_owned(), json!(name)),
                        ("input".to_owned(), input),
                    ]);
                    events.push(WorkerEvent::new("tool.start", Value::Object(tool.clone())));
                    slot.insert(tool);
                }
                let Some(state) = state.as_str() else {
                    self.error = Some("malformed tool step state".into());
                    return events;
                };
                if ["DONE", "ERROR", "CANCELED", "CANCELLED"].contains(&state)
                    && let Some(tool) = self.tools.remove(&index)
                {
                    events.push(tool_end(
                        &tool,
                        json!({"state": state, "output": info.get("output"), "error": info.get("error")}),
                    ));
                    self.closed_tools.insert(index);
                }
                events
            }
            _ => {
                let name = py_repr(&head(&py_str(kind), 100));
                vec![self.notice(&format!("unknown step type {name} was not interpreted"))]
            }
        }
    }

    fn result(&mut self, data: &Value) {
        if let Some(session) = data["conversation_id"].as_str() {
            self.session_id = Some(head(session, 200));
        }
        if let Some(usage) = data["usage"].as_object() {
            let counts: Map<String, Value> = usage
                .iter()
                .take(32)
                .filter(|(_, v)| v.as_u64().is_some())
                .map(|(k, v)| (head(k, 80), v.clone()))
                .collect();
            self.usage = (!counts.is_empty()).then_some(Value::Object(counts));
        }
        if let Some(denied) = data["denied_actions"].as_array() {
            self.denied = denied
                .iter()
                .take(20)
                .map(|item| head(&diagnostic_text(py_dumps(item, &PyOptions::default().unicode()).as_bytes()), 500))
                .collect();
            if denied.len() > 20 {
                self.notice("denied actions clipped to 20 entries; full result is in the wire event");
            }
        }
        let answer = data["response"].as_str();
        let blank = answer.is_none_or(|a| a.trim().is_empty());
        if let Some(answer) = answer.filter(|_| !blank) {
            let (text, note) = clip(answer, MAX_RESULT_CHARS);
            self.text = text;
            if let Some(note) = note {
                self.notice(&format!("answer {note}"));
            }
        }
        if data["status"] != "SUCCESS" {
            self.error = Some("agy terminal result did not report SUCCESS".into());
            if ATTENTION.is_match(&data.get("error").map(py_str).unwrap_or_default()) {
                self.attention = Some(RESOLVE_INSTRUCTION.into());
            }
        } else if answer.is_none() {
            self.error = Some("agy success did not contain a response string".into());
        } else if !self.denied.is_empty() || blank {
            self.attention = Some(
                "agy denied actions or returned an empty answer; headless mode cannot ask for approval. Run `agy` \
                 interactively in the workspace and review its own permission settings. Nexus approved nothing."
                    .into(),
            );
        } else if !self.tools.is_empty() {
            self.error = Some("agy reported success with unfinished tool steps".into());
        }
    }
}

#[derive(Default)]
struct Stderr {
    tail: Vec<u8>,
    clipped: bool,
}

#[derive(Default)]
pub struct LegacyRun<'a> {
    pub prompt: &'a str,
    pub model: &'a str,
    pub workspace: PathBuf,
    pub policy: WorkerPolicy,
    pub emit: Option<Emit>,
    pub conversation: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub cancel: CancellationToken,
}

/// Run state of the legacy stream reader.
struct Stream {
    lines: BoundedLines<ChildStdout>,
    parser: StreamParser,
    emit: Option<Emit>,
    emitted_notes: HashSet<String>,
}

enum Line {
    Fed,
    Eof,
    /// A transport limit or read failure, already recorded in the parser.
    Broken,
}

impl Stream {
    fn settled(&self) -> bool {
        self.parser.finished || self.parser.attention.is_some() || self.parser.error.is_some()
    }

    fn broke(&mut self, error: &WorkerError) {
        self.parser.error = Some(error.to_string());
        self.parser.notice(&error.to_string());
    }

    async fn handle(&mut self, line: Result<Option<Vec<u8>>, WorkerError>) -> Result<Line, WorkerError> {
        let raw = match line {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(Line::Eof),
            Err(error) => {
                self.broke(&error);
                return Ok(Line::Broken);
            }
        };
        send_event(self.emit.as_ref(), WorkerEvent::wire(&raw)).await?;
        for event in self.parser.feed(&raw).into_iter().skip(1) {
            if self.emit.is_some() {
                let note = (event.kind == "notice").then(|| py_str(&event.data["text"]));
                send_event(self.emit.as_ref(), event).await?;
                self.emitted_notes.extend(note);
            }
        }
        Ok(Line::Fed)
    }

    /// Read to the end of the output; false when it did not end within the exit grace.
    async fn drain(&mut self) -> Result<bool, WorkerError> {
        let deadline = tokio::time::Instant::now() + EXIT_GRACE;
        loop {
            let Ok(line) = tokio::time::timeout_at(deadline, self.lines.next()).await else { return Ok(false) };
            if !matches!(self.handle(line).await?, Line::Fed) {
                return Ok(true);
            }
        }
    }
}

pub struct AntigravityWorker {
    pub executable: String,
    env: HashMap<String, String>,
}

fn checked_executable(executable: &str) -> Result<String, WorkerError> {
    if executable.is_empty() || executable.contains('\0') {
        return Err(invalid("agy executable must be a non-empty path or name"));
    }
    Ok(executable.to_owned())
}

fn check_prompt(prompt: &str) -> Result<(), WorkerError> {
    if prompt.contains('\0') || prompt.len() > MAX_PROMPT_BYTES {
        return Err(invalid("agy prompt contains NUL or exceeds 64 KiB; refusing to truncate"));
    }
    Ok(())
}

fn check_model(model: &str) -> Result<(), WorkerError> {
    if !MODEL.is_match(model) {
        return Err(invalid("agy requires an exact model ID, not an option or an alias"));
    }
    Ok(())
}

impl AntigravityWorker {
    pub const TRANSPORT: &'static str = LEGACY_TRANSPORT;

    pub fn new(executable: &str, environ: Option<&HashMap<String, String>>) -> Result<Self, WorkerError> {
        Ok(Self { executable: checked_executable(executable)?, env: child_env(environ) })
    }

    pub async fn preflight(
        &self,
        policy: &WorkerPolicy,
        conversation: bool,
        effort: bool,
    ) -> Result<String, WorkerError> {
        let cwd = std::env::temp_dir();
        let text = probe(&self.executable, "--version", &self.env, &cwd, PROBE_TIMEOUT).await?;
        let Some((version, _)) = version_of(&text).filter(|(_, v)| *v >= MIN_VERSION) else {
            return Err(failed("agy 1.4.12 or newer is required; CLI version could not be verified"));
        };
        let help = probe(&self.executable, "--help", &self.env, &cwd, PROBE_TIMEOUT).await?;
        let mut required = vec![
            "--input-format",
            "--output-format",
            "stream-json",
            "--model",
            "--mode",
            "--print-timeout",
            policy.permission_mode(),
        ];
        if conversation {
            required.push("--conversation");
        }
        if effort {
            required.push("--effort");
        }
        let missing: Vec<&str> = required.into_iter().filter(|flag| !has_word(&help, flag)).collect();
        if !missing.is_empty() {
            return Err(failed(format!("agy lacks required headless flags/values: {}", missing.join(", "))));
        }
        Ok(version)
    }

    pub fn build_argv(
        &self,
        model: &str,
        policy: &WorkerPolicy,
        conversation: Option<&str>,
        effort: Option<&str>,
    ) -> Vec<String> {
        let mut argv: Vec<String> = [
            &self.executable,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--model",
            model,
            "--mode",
            policy.permission_mode(),
            "--print-timeout",
            "0s",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        for (flag, value) in [("--conversation", conversation), ("--effort", effort)] {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                argv.extend([flag.to_owned(), value.to_owned()]);
            }
        }
        argv
    }

    pub async fn run(&self, run: LegacyRun<'_>) -> Result<WorkerResult, WorkerError> {
        let conversation = run.conversation.filter(|c| !c.is_empty());
        let effort = run.effort.filter(|e| !e.is_empty());
        if conversation.is_some_and(|c| !CONVERSATION.is_match(c)) {
            return Err(invalid("invalid agy conversation id"));
        }
        if effort.is_some_and(|e| !EFFORT.is_match(e)) {
            return Err(invalid("invalid agy effort"));
        }
        check_model(run.model)?;
        check_prompt(run.prompt)?;
        let workspace = resolve_directory(&run.workspace)?;
        let version = tokio::select! {
            version = self.preflight(&run.policy, conversation.is_some(), effort.is_some()) => version?,
            () = run.cancel.cancelled() => return Err(WorkerError::Cancelled),
        };
        let argv = self.build_argv(run.model, &run.policy, conversation, effort);
        let mut process = OwnedProc::piped(&argv, &workspace, &self.env)?;
        let child = process.child();
        let (Some(mut stdin), Some(stdout), Some(mut errors)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(failed("agy pipes are missing"));
        };
        let diagnostics = Arc::new(Mutex::new(Stderr::default()));
        let attention = CancellationToken::new();
        let (buffer, found) = (Arc::clone(&diagnostics), attention.clone());
        let mut stderr = tokio::spawn(async move {
            let mut chunk = [0; 4096];
            // Stderr is diagnostic only; a read failure ends it.
            while let Ok(read @ 1..) = errors.read(&mut chunk).await {
                let mut state = lock(&buffer);
                state.tail.extend_from_slice(&chunk[..read]);
                if state.tail.len() > MAX_DIAGNOSTIC_BYTES {
                    let excess = state.tail.len() - MAX_DIAGNOSTIC_BYTES;
                    state.tail.drain(..excess);
                    state.clipped = true;
                }
                if ATTENTION.is_match(&diagnostic_text(&state.tail)) {
                    found.cancel();
                }
            }
        });
        let message = json!({"event": "user", "message": {"content": run.prompt}});
        let payload = py_dumps(&message, &PyOptions::default().unicode()) + "\n";
        let mut writer = tokio::spawn(async move {
            let written = async {
                stdin.write_all(payload.as_bytes()).await?;
                stdin.flush().await
            }
            .await;
            (stdin, written)
        });
        let mut stream = Stream {
            lines: BoundedLines::new(stdout, MAX_LINE_BYTES, MAX_STDOUT_BYTES),
            parser: StreamParser::new(run.model, &workspace, run.policy.clone()),
            emit: run.emit.clone(),
            emitted_notes: HashSet::new(),
        };
        let pid = process.pid();
        let body = async {
            send_event(
                stream.emit.as_ref(),
                WorkerEvent::new(
                    "launch",
                    json!({"cli_version": version, "argv": argv, "directory": workspace.to_string_lossy(), "pid": pid,
                           "transport": LEGACY_TRANSPORT}),
                ),
            )
            .await?;
            let undelivered = || failed("agy closed stdin before prompt delivery completed");
            // The writer task hands stdin back; keeping it open until the loop ends.
            let mut sent = None;
            let (mut exited, mut ended, mut broken) = (false, false, false);
            loop {
                tokio::select! {
                    written = &mut writer, if sent.is_none() => {
                        let delivered = written.ok().map(|(stdin, result)| (result.is_ok(), stdin));
                        match delivered {
                            Some((true, stdin)) => sent = Some(Some(stdin)),
                            _ => {
                                sent = Some(None);
                                stream.broke(&undelivered());
                                broken = true;
                                break;
                            }
                        }
                    }
                    line = stream.lines.next() => match stream.handle(line).await? {
                        Line::Fed if stream.settled() => break,
                        Line::Fed => {}
                        Line::Eof => { ended = true; break; }
                        Line::Broken => { broken = true; break; }
                    },
                    () = attention.cancelled() => break,
                    status = process.child().wait() => { status?; exited = true; break; }
                }
            }
            if exited && !ended && !broken && !stream.drain().await? {
                stream.parser.error =
                    Some("agy exited but its stdout remained open; descendants may still be running".into());
            }
            // Close stdin so the CLI can exit.
            let unsent = sent.is_none();
            drop(sent.take());
            let parser = &stream.parser;
            if parser.finished && parser.error.is_none() && parser.attention.is_none() {
                let finish = async {
                    if unsent {
                        match (&mut writer).await {
                            Ok((_, Ok(()))) => {}
                            _ => stream.broke(&undelivered()),
                        }
                    }
                    let complete = ended || stream.drain().await?;
                    let status = tokio::time::timeout(EXIT_GRACE, process.child().wait()).await;
                    Ok::<_, WorkerError>(status.ok().filter(|_| complete))
                };
                match finish.await? {
                    None => {
                        stream.parser.error = Some(
                            "agy did not close its process/stream after the terminal result; descendants may still be running"
                                .into(),
                        );
                    }
                    Some(status) => {
                        let status = status?;
                        if !status.success() {
                            use std::os::unix::process::ExitStatusExt;
                            let code = status.code().unwrap_or_else(|| -status.signal().unwrap_or(0));
                            stream.parser.error =
                                Some(format!("agy exited with code {code} after its terminal result"));
                        }
                    }
                }
            }
            Ok::<_, WorkerError>(())
        };
        let outcome = tokio::select! {
            outcome = body => outcome,
            () = run.cancel.cancelled() => Err(WorkerError::Cancelled),
        };
        writer.abort();
        let stopped = process.stop().await;
        // A descendant may keep stderr open; its tail is then whatever arrived.
        if tokio::time::timeout(Duration::from_millis(200), &mut stderr).await.is_err() {
            stderr.abort();
        }
        outcome?;
        stopped?;

        let mut parser = stream.parser;
        let full = {
            let state = lock(&diagnostics);
            if state.clipped {
                parser.notice("stderr clipped to its last 16 KiB");
            }
            diagnostic_text(&state.tail)
        };
        if attention.is_cancelled() {
            parser.attention = Some(RESOLVE_INSTRUCTION.into());
        }
        let (diag, note) = clip(&full, MAX_DIAGNOSTIC_CHARS);
        if let Some(note) = note {
            parser.notice(&format!("diagnostics {note}"));
        }
        if let Some(fallback) = MODE_FALLBACK.find(&full) {
            parser.notice(&format!("agy mode fallback: {}", fallback.as_str()));
        }
        if ATTENTION.is_match(&diag) && (!parser.finished || parser.error.is_some()) {
            parser.attention = Some(RESOLVE_INSTRUCTION.into());
        }
        if !parser.finished && parser.error.is_none() && parser.attention.is_none() {
            parser.error = Some("agy stream ended without a terminal result; completion is not known".into());
        }
        let status = if parser.attention.is_some() {
            "needs_attention"
        } else if parser.error.is_some() {
            "failed"
        } else {
            "completed"
        };
        if run.emit.is_some() {
            for (index, tool) in &parser.tools {
                let end = tool_end(
                    tool,
                    json!({"index": index, "state": "CANCELED", "error": "stream ended without a tool result"}),
                );
                send_event(run.emit.as_ref(), end).await?;
            }
            for note in &parser.notes {
                if !stream.emitted_notes.contains(note) {
                    send_event(run.emit.as_ref(), WorkerEvent::notice(note.clone())).await?;
                }
            }
        }
        Ok(WorkerResult {
            status: status.into(),
            authority: run.policy.authority(&workspace, "Antigravity"),
            session_id: parser.session_id,
            usage: parser.usage,
            error: parser.attention.or(parser.error),
            diagnostics: diag,
            notes: parser.notes,
            denied_actions: parser.denied,
            text: parser.text,
            ..WorkerResult::default()
        })
    }
}

/// `(?<![\w-])flag(?![\w-])`.
fn has_word(text: &str, flag: &str) -> bool {
    let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'));
    let mut from = 0;
    while let Some(found) = text[from..].find(flag) {
        let start = from + found;
        if boundary(text[..start].chars().next_back()) && boundary(text[start + flag.len()..].chars().next()) {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

// -- ACP ------------------------------------------------------------------------------------------------
//
// The ACP shapes below follow protocol v1. The local `agy` session probes were blocked by authentication, so
// session/resume, mode ids and the `session/set_model` extension are treated as unverified: the worker uses only
// what the agent advertises or what a successful request confirms, and refuses to continue otherwise. Live
// verification waits for `agy acp --login` in the user's home.

fn safe_acp(value: &str, limit: usize) -> String {
    head(&diagnostic_text(value.as_bytes()), limit)
}

/// `_safe_acp(value)` of a JSON value.
fn safe_value(value: &Value, limit: usize) -> String {
    safe_acp(&py_str(value), limit)
}

fn repr_safe(value: &str, limit: usize) -> String {
    py_repr(&safe_acp(value, limit))
}

fn repr_option(value: Option<&str>) -> String {
    py_repr(&value.map_or_else(|| "None".to_owned(), |v| safe_acp(v, 100)))
}

fn acp_args(value: &Value) -> Value {
    match value {
        Value::Object(_) => value.clone(),
        Value::Null => json!({}),
        other => json!({"value": other}),
    }
}

/// A bounded Nexus tool-call id matching the ACP tool call id for approval/timeline joins.
fn acp_call_id(call_id: &str) -> String {
    if ACP_ID.is_match(call_id) {
        format!("agy:{call_id}")
    } else {
        format!("agy:{}", &sha_hex(call_id.as_bytes())[..32])
    }
}

fn acp_tool_name(tool: &Value) -> String {
    if let Some(name) = tool["name"].as_str().filter(|n| !n.is_empty()) {
        return head(name, 200);
    }
    let known = match tool["kind"].as_str() {
        Some("read") => Some("read_file"),
        Some("edit") => Some("edit"),
        Some("delete") => Some("delete"),
        Some("move") => Some("move"),
        Some("search") => Some("Grep"),
        Some("execute") => Some("run_command"),
        Some("think") => Some("think"),
        Some("fetch") => Some("web_fetch"),
        Some("switch_mode") => Some("switch_mode"),
        _ => None,
    };
    let title = tool["title"].as_str().filter(|t| !t.is_empty());
    known.map(str::to_owned).or_else(|| title.map(|t| head(t, 200))).unwrap_or_else(|| "tool".into())
}

fn permission_option(options: &Value, allow: bool) -> Option<String> {
    let wanted = if allow { "allow_once" } else { "reject_once" };
    options.as_array()?.iter().find_map(|option| {
        (option["kind"] == wanted)
            .then(|| option["optionId"].as_str())
            .flatten()
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}

fn content_text(content: &Value) -> (String, Option<String>) {
    let found = |text: &str| (text.to_owned(), None);
    if !content.is_object() {
        return (String::new(), None);
    }
    let kind = &content["type"];
    match kind.as_str() {
        Some("text") if content["text"].is_string() => return found(content["text"].as_str().unwrap_or("")),
        Some("resource_link") if content["uri"].is_string() => return found(content["uri"].as_str().unwrap_or("")),
        Some("resource") if content["resource"].is_object() => {
            let resource = &content["resource"];
            if let Some(text) = resource["text"].as_str().or_else(|| resource["uri"].as_str()) {
                return found(text);
            }
        }
        Some(kind @ ("image" | "audio")) => return (format!("[{kind}]"), None),
        _ => {}
    }
    let note = (!kind.is_null()).then(|| format!("ACP content type {} is wire-only", py_repr(&safe_value(kind, 80))));
    (String::new(), note)
}

fn tool_content(content: &Value) -> (String, Vec<String>) {
    let (mut parts, mut notes) = (Vec::new(), Vec::new());
    for item in content.as_array().into_iter().flatten().filter(|i| i.is_object()) {
        let kind = &item["type"];
        let (text, note) = match kind.as_str() {
            Some("content") => content_text(&item["content"]),
            Some("diff") => {
                let path = item["path"].as_str().unwrap_or("file");
                let before = item["oldText"].as_str().unwrap_or("");
                let after = item["newText"].as_str().unwrap_or("");
                (format!("--- {path}\n{before}\n+++ {path}\n{after}"), None)
            }
            Some(name @ ("terminal" | "session")) => {
                let id = &item[if name == "terminal" { "terminalId" } else { "sessionId" }];
                (format!("[{name} {}]", head(&py_str(id), 100)), None)
            }
            _ => {
                let note = (!kind.is_null())
                    .then(|| format!("ACP tool content type {} is wire-only", py_repr(&safe_value(kind, 80))));
                (String::new(), note)
            }
        };
        notes.extend(note);
        if !text.is_empty() {
            parts.push(text);
        }
    }
    (parts.join("\n"), notes)
}

fn available_models(result: &Value) -> BTreeSet<String> {
    let models = result["models"]["availableModels"].as_array().into_iter().flatten();
    models.filter_map(|m| m["modelId"].as_str()).filter(|id| !id.is_empty()).map(str::to_owned).collect()
}

/// The base model and effort the config options should report for a requested per-effort model id.
fn model_confirmation<'a>(
    requested: &'a str,
    model_values: &[String],
    thought_values: &[String],
) -> (&'a str, Option<String>) {
    for effort in thought_values {
        if let Some(base) = requested.strip_suffix(effort.as_str()).and_then(|b| b.strip_suffix('-'))
            && model_values.iter().any(|m| m == base)
        {
            return (base, Some(effort.clone()));
        }
    }
    (requested, None)
}

/// The prompt result's per-turn usage as the Nexus Usage event's counts.
fn acp_usage(value: &Value) -> Option<Value> {
    let usage: Map<String, Value> = [
        ("inputTokens", "input_tokens"),
        ("outputTokens", "output_tokens"),
        ("thoughtTokens", "reasoning_tokens"),
        ("cachedReadTokens", "cache_read_input_tokens"),
    ]
    .into_iter()
    .filter(|(from, _)| value[*from].as_u64().is_some())
    .map(|(from, to)| (to.to_owned(), value[from].clone()))
    .collect();
    (!usage.is_empty()).then_some(Value::Object(usage))
}

fn available_modes(modes: &Value) -> BTreeSet<String> {
    let modes = modes["availableModes"].as_array().into_iter().flatten();
    modes.filter_map(|m| m["id"].as_str()).filter(|id| !id.is_empty()).map(str::to_owned).collect()
}

fn options_of<'a>(config_options: &'a Value, name: &str) -> Vec<&'a Value> {
    let options = config_options.as_array().into_iter().flatten();
    options.filter(|o| o.is_object() && (o["id"] == name || o["category"] == name)).collect()
}

fn config_values(option: &Value) -> Vec<String> {
    fn add(items: &Value, values: &mut Vec<String>) {
        for item in items.as_array().into_iter().flatten().filter(|i| i.is_object()) {
            values.extend(item["value"].as_str().map(str::to_owned));
            add(&item["options"], values);
        }
    }
    let mut values = Vec::new();
    add(&option["options"], &mut values);
    values
}

fn config_current<'a>(config_options: &'a Value, config_id: &str) -> Option<&'a str> {
    let options = config_options.as_array().into_iter().flatten();
    options.filter(|o| o["id"] == config_id).find_map(|o| o["currentValue"].as_str())
}

struct AcpTool {
    index: usize,
    call_id: String,
    name: String,
    input: Value,
    title: String,
    kind: String,
    status: String,
    content: String,
    raw_output: Value,
    ended: bool,
}

/// Interpretation of ACP `session/update` notifications.
#[derive(Default)]
struct AcpUpdates {
    text: String,
    notes: Vec<String>,
    tools: Vec<AcpTool>,
    mode: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    config_options: Option<Value>,
}

impl AcpUpdates {
    fn note(&mut self, text: &str) -> Option<WorkerEvent> {
        if self.notes.iter().any(|n| n == text) {
            return None;
        }
        self.notes.push(text.to_owned());
        Some(WorkerEvent::notice(text))
    }

    fn noted(&mut self, text: &str) -> Vec<WorkerEvent> {
        self.note(text).into_iter().collect()
    }

    fn feed(&mut self, update: &Value) -> Vec<WorkerEvent> {
        if !update.is_object() {
            return self.noted("malformed ACP session/update was not interpreted");
        }
        let Some(kind) = update["sessionUpdate"].as_str() else {
            return self.noted("ACP session/update without a sessionUpdate kind was not interpreted");
        };
        match kind {
            "agent_message_chunk" => self.text_chunk(&update["content"]),
            "agent_thought_chunk" => self.noted("ACP thought chunks are wire-only"),
            // The prompt is already in Nexus's timeline.
            "user_message_chunk" => Vec::new(),
            "tool_call" | "tool_call_update" => self.tool(update),
            "current_mode_update" => match update["currentModeId"].as_str().filter(|m| !m.is_empty()) {
                Some(mode) => {
                    self.mode = Some(mode.to_owned());
                    vec![WorkerEvent::new("process", json!({"permission_mode": mode}))]
                }
                None => self.noted("ACP current_mode_update without a mode id was not interpreted"),
            },
            "config_option_update" => {
                let options = &update["configOptions"];
                if !options.is_array() {
                    return Vec::new();
                }
                self.config_options = Some(options.clone());
                if let [model] = options_of(options, "model").as_slice()
                    && let Some(current) = model["currentValue"].as_str()
                {
                    self.model = Some(current.to_owned());
                }
                if let [thought] = options_of(options, "thought_level").as_slice()
                    && let Some(current) = thought["currentValue"].as_str()
                {
                    self.effort = Some(current.to_owned());
                    return vec![WorkerEvent::new("process", json!({"effort": current}))];
                }
                Vec::new()
            }
            "usage_update" => self.noted("ACP context-window usage updates are wire-only"),
            other => {
                let text = format!("ACP session update {} is wire-only", repr_safe(other, 100));
                self.noted(&text)
            }
        }
    }

    fn text_chunk(&mut self, content: &Value) -> Vec<WorkerEvent> {
        let Some(delta) = (content["type"] == "text").then(|| content["text"].as_str()).flatten() else {
            return self.noted("ACP non-text agent content is wire-only");
        };
        if delta.is_empty() {
            return Vec::new();
        }
        let (text, note) = clip(&format!("{}{delta}", self.text), MAX_RESULT_CHARS);
        self.text = text;
        let mut events = vec![WorkerEvent::new("text", json!({"text": delta}))];
        if let Some(note) = note {
            events.extend(self.note(&format!(
                "final result summary {note}; the full streamed answer remains in the assistant message"
            )));
        }
        events
    }

    fn tool(&mut self, update: &Value) -> Vec<WorkerEvent> {
        let Some(call_id) = update["toolCallId"].as_str().filter(|c| !c.is_empty()) else {
            return self.noted("ACP tool update without a toolCallId was not interpreted");
        };
        let mut events = Vec::new();
        let known = self.tools.iter().position(|t| t.call_id == call_id);
        let at = known.unwrap_or(self.tools.len());
        let text = |key: &str| update[key].as_str();
        match self.tools.get_mut(at) {
            None => {
                let or_empty = |key: &str| {
                    let value = &update[key];
                    if truthy(value) { py_str(value) } else { String::new() }
                };
                let status = or_empty("status");
                self.tools.push(AcpTool {
                    index: at,
                    call_id: call_id.to_owned(),
                    name: acp_tool_name(update),
                    input: acp_args(&update["rawInput"]),
                    title: head(&or_empty("title"), 500),
                    kind: or_empty("kind"),
                    status: if status.is_empty() { "pending".into() } else { status },
                    content: String::new(),
                    raw_output: update["rawOutput"].clone(),
                    ended: false,
                });
            }
            Some(tool) => {
                if let Some(title) = text("title") {
                    tool.title = head(title, 500);
                }
                if let Some(name) = text("name").filter(|n| !n.is_empty()) {
                    tool.name = head(name, 200);
                }
                if let Some(kind) = text("kind") {
                    tool.kind = kind.to_owned();
                }
                if update.get("rawInput").is_some() {
                    tool.input = acp_args(&update["rawInput"]);
                }
                if update.get("rawOutput").is_some() {
                    tool.raw_output = update["rawOutput"].clone();
                }
                if let Some(status) = text("status") {
                    tool.status = status.to_owned();
                }
            }
        }
        if known.is_none() {
            let tool = &self.tools[at];
            events.push(WorkerEvent::new(
                "tool.start",
                json!({"index": tool.index, "id": acp_call_id(&tool.call_id), "name": tool.name, "input": tool.input,
                       "tool_call_id": tool.call_id, "title": tool.title, "kind": tool.kind,
                       "state": tool.status.to_uppercase()}),
            ));
        }
        if let Some(content) = update.get("content") {
            let (content, notes) = tool_content(content);
            self.tools[at].content = content;
            for note in notes {
                events.extend(self.note(&note));
            }
        }
        let tool = &mut self.tools[at];
        let state = match tool.status.as_str() {
            "completed" => "DONE",
            "failed" => "ERROR",
            _ => return events,
        };
        if tool.ended {
            return events;
        }
        tool.ended = true;
        let output = match &tool.raw_output {
            Value::Null => tool.content.clone(),
            Value::String(text) => text.clone(),
            other => py_dumps(other, &PyOptions::default()),
        };
        let (output, note) = clip(&output, MAX_RESULT_CHARS);
        let mut data = json!({"index": tool.index, "id": acp_call_id(&tool.call_id), "state": state,
            "output": output, "tool_call_id": tool.call_id, "title": tool.title, "kind": tool.kind});
        if state == "ERROR" {
            data["error"] = "the ACP agent reported the tool call failed".into();
        }
        if let Some(note) = note {
            events.extend(self.note(&format!("tool output {note}")));
        }
        events.push(WorkerEvent::new("tool.end", data));
        events
    }

    fn close_tools(&mut self) -> Vec<WorkerEvent> {
        self.tools
            .iter_mut()
            .filter(|tool| !tool.ended)
            .map(|tool| {
                tool.ended = true;
                WorkerEvent::new(
                    "tool.end",
                    json!({"index": tool.index, "id": acp_call_id(&tool.call_id), "state": "CANCELED",
                           "output": tool.content, "error": "ACP stream ended without a tool result",
                           "tool_call_id": tool.call_id, "title": tool.title, "kind": tool.kind}),
                )
            })
            .collect()
    }
}

/// Ask Nexus's approval path about one call; `Ok(None)` is no decision, `Err` names a broken approval.
pub type Approve = Arc<dyn Fn(ToolCall, Value) -> BoxFuture<Result<Option<bool>, String>> + Send + Sync>;

#[derive(Default)]
struct Turn {
    updates: AcpUpdates,
    session_id: Option<String>,
    denied: Vec<String>,
    approval_unavailable: bool,
}

struct Handlers {
    turn: Mutex<Turn>,
    emit: Option<Emit>,
    approve: Option<Approve>,
    auto: bool,
    config_seen: watch::Sender<bool>,
    /// Set once the run is cancelled or the prompt has ended: nothing may be allowed after that.
    over: CancellationToken,
}

/// Records an approval that was cancelled while pending.
struct Interrupted<'a> {
    handlers: &'a Handlers,
    title: Option<String>,
}

impl Drop for Interrupted<'_> {
    fn drop(&mut self) {
        if let Some(title) = self.title.take() {
            let mut turn = lock(&self.handlers.turn);
            turn.approval_unavailable = true;
            turn.denied.push(title);
            // Delivered with the other late notes once the client is closed.
            turn.updates.note("Antigravity permission approval was interrupted; the request was cancelled");
        }
    }
}

impl Handlers {
    async fn send(&self, event: WorkerEvent) -> Result<(), WorkerError> {
        send_event(self.emit.as_ref(), event).await
    }

    async fn note(&self, text: &str) -> Result<(), WorkerError> {
        let event = lock(&self.turn).updates.note(text);
        match event {
            Some(event) => self.send(event).await,
            None => Ok(()),
        }
    }

    async fn notification(&self, method: String, params: Value) -> Result<(), WorkerError> {
        if method != "session/update" {
            return self.note(&format!("ACP notification {} is wire-only", repr_safe(&method, 100))).await;
        }
        let update = &params["update"];
        if !update.is_object() {
            return self.note("malformed ACP session/update was not interpreted").await;
        }
        let events = {
            let mut turn = lock(&self.turn);
            let foreign = turn
                .session_id
                .as_deref()
                .zip(params["sessionId"].as_str())
                .is_some_and(|(ours, theirs)| ours != theirs);
            (!foreign).then(|| turn.updates.feed(update))
        };
        let Some(events) = events else {
            return self.note("an ACP update for a different session was wire-only").await;
        };
        for event in events {
            self.send(event).await?;
        }
        if update["sessionUpdate"] == "config_option_update" {
            self.config_seen.send_replace(true);
        }
        Ok(())
    }

    fn deny(&self, title: &str, unavailable: bool) {
        let mut turn = lock(&self.turn);
        turn.denied.push(safe_acp(title, 200));
        turn.approval_unavailable |= unavailable;
    }

    async fn permission(&self, params: Value) -> Result<Option<Value>, HandlerError> {
        let failed = |error: WorkerError| HandlerError::Failed(error.to_string());
        let cancelled = |text: &'static str| async move { self.note(text).await.map_err(failed).map(|()| None) };
        let session = lock(&self.turn).session_id.clone();
        if session.is_none() || params["sessionId"].as_str() != session.as_deref() {
            return cancelled("an ACP permission request for a different session was cancelled").await;
        }
        let tool = &params["toolCall"];
        if !tool.is_object() {
            return cancelled("ACP permission request without a tool call was cancelled").await;
        }
        let Some(call_id) = tool["toolCallId"].as_str().filter(|c| !c.is_empty()) else {
            return cancelled("ACP permission request without a tool call id was cancelled").await;
        };
        let call = ToolCall {
            id: acp_call_id(call_id),
            name: acp_tool_name(tool),
            arguments: py_dumps(&acp_args(&tool["rawInput"]), &PyOptions::default()),
            origin: Some("agy".into()),
            raw: Some(json!({"permission": params, "acp_tool_call_id": call_id})),
        };
        let title = if truthy(&tool["title"]) { py_str(&tool["title"]) } else { call.name.clone() };
        let title = head(&title, 200);
        let options = &params["options"];
        let selected = |id: String| Ok(Some(permission_outcome(Some(&id))));
        if permission_option(options, true).is_none() && permission_option(options, false).is_none() {
            self.deny(&title, true);
            return cancelled(
                "Antigravity offered only persistent permission options; Nexus refused them and cancelled the request",
            )
            .await;
        }
        if self.auto {
            self.deny(&title, false);
            return match permission_option(options, false) {
                Some(id) => selected(id),
                None => {
                    cancelled("Antigravity offered no per-call reject option; Nexus cancelled the request in Auto mode")
                        .await
                }
            };
        }
        let Some(approve) = &self.approve else {
            self.deny(&title, true);
            return cancelled(
                "Antigravity requested permission but no Nexus approval callback is configured; the request was cancelled",
            )
            .await;
        };
        if self.over.is_cancelled() {
            self.deny(&title, true);
            return Ok(None);
        }
        let mut guard = Interrupted { handlers: self, title: Some(safe_acp(&title, 200)) };
        let decision = approve(call, acp_args(&tool["rawInput"])).await;
        guard.title = None;
        if self.over.is_cancelled() {
            self.deny(&title, true);
            return Ok(None);
        }
        let allowed = match decision {
            Ok(Some(allowed)) => allowed,
            undecided => {
                self.deny(&title, false);
                let note = match undecided {
                    Err(kind) => format!("Antigravity permission approval failed ({kind}); the request was rejected"),
                    Ok(_) => "Antigravity permission approval returned no decision; the request was rejected".into(),
                };
                self.note(&note).await.map_err(failed)?;
                return match permission_option(options, false) {
                    Some(id) => selected(id),
                    None => {
                        lock(&self.turn).approval_unavailable = true;
                        Ok(None)
                    }
                };
            }
        };
        let Some(id) = permission_option(options, allowed) else {
            self.deny(&title, true);
            return cancelled("Antigravity offered no per-call option for this decision; Nexus cancelled the request")
                .await;
        };
        if !allowed {
            self.deny(&title, false);
        }
        selected(id)
    }
}

#[derive(Default)]
pub struct AcpRun<'a> {
    pub prompt: &'a str,
    pub model: &'a str,
    pub workspace: PathBuf,
    pub policy: AcpPolicy,
    pub emit: Option<Emit>,
    pub resume: Option<&'a str>,
    pub previous_transport: Option<&'a str>,
    pub previous_fingerprint: Option<&'a str>,
    pub approve: Option<Approve>,
    pub cancel: CancellationToken,
}

/// Why the ACP exchange ended early.
enum Halt {
    /// A fail-closed setup invariant, distinct from transport and remote errors.
    Setup(String),
    Acp(AcpError),
    Emit(WorkerError),
}

impl From<AcpError> for Halt {
    fn from(error: AcpError) -> Self {
        Self::Acp(error)
    }
}

impl From<WorkerError> for Halt {
    fn from(error: WorkerError) -> Self {
        Self::Emit(error)
    }
}

fn setup<T>(text: impl Into<String>) -> Result<T, Halt> {
    Err(Halt::Setup(text.into()))
}

/// Antigravity's ACP v1 transport, kept separate from the legacy stream-json worker.
///
/// ACP setup is fail-closed: an advertised mode, model confirmation, resume capability and effort option are
/// required where applicable. The agent's permission requests run through `approve`, Nexus's approval path.
pub struct AntigravityAcpWorker {
    pub executable: String,
    env: HashMap<String, String>,
}

impl AntigravityAcpWorker {
    pub const TRANSPORT: &'static str = ACP_TRANSPORT;

    pub fn new(executable: &str, environ: Option<&HashMap<String, String>>) -> Result<Self, WorkerError> {
        Ok(Self { executable: checked_executable(executable)?, env: child_env(environ) })
    }

    pub async fn preflight(&self) -> Result<String, WorkerError> {
        let text = probe(&self.executable, "--version", &self.env, &std::env::temp_dir(), PROBE_TIMEOUT).await?;
        version_of(&text).map(|(v, _)| v).ok_or_else(|| failed("agy version could not be verified for ACP"))
    }

    pub fn build_argv(&self) -> Vec<String> {
        vec![self.executable.clone(), "acp".into()]
    }

    pub async fn run(&self, run: AcpRun<'_>) -> Result<WorkerResult, WorkerError> {
        check_prompt(run.prompt)?;
        check_model(run.model)?;
        let workspace = resolve_directory(&run.workspace)?;
        if run.resume.is_some_and(|r| !ACP_ID.is_match(r)) {
            return Err(invalid("invalid ACP session id"));
        }
        let fingerprint = run.policy.fingerprint(run.model, &workspace);
        if run.resume.is_some() {
            if run.previous_transport != Some(ACP_TRANSPORT) {
                return Err(WorkerError::Legacy(
                    "this Antigravity session was created by the legacy stream-json transport and cannot be \
                     continued; start a new sub agent session"
                        .into(),
                ));
            }
            if !run.policy.resumes(run.previous_fingerprint, run.model, &workspace) {
                return Err(failed(
                    "this Antigravity ACP session was created with a different model, mode, effort or directory; \
                     start a new sub agent session",
                ));
            }
        }
        let version = tokio::select! {
            version = self.preflight() => version?,
            () = run.cancel.cancelled() => return Err(WorkerError::Cancelled),
        };

        let handlers = Arc::new(Handlers {
            turn: Mutex::new(Turn { session_id: run.resume.map(str::to_owned), ..Turn::default() }),
            emit: run.emit.clone(),
            approve: run.approve.clone(),
            auto: run.policy.permission_mode == "auto",
            config_seen: watch::Sender::new(false),
            over: run.cancel.child_token(),
        });
        let mut options = AcpOptions::new(self.executable.clone(), &["acp"], &workspace);
        options.environ = Some(self.env.clone());
        let wire = Arc::clone(&handlers);
        options.on_message = Some(Arc::new(move |raw| {
            let handlers = Arc::clone(&wire);
            Box::pin(async move { handlers.send(WorkerEvent::wire(&raw)).await })
        }));
        let updates = Arc::clone(&handlers);
        options.on_notification = Some(Arc::new(move |method, params| {
            let handlers = Arc::clone(&updates);
            Box::pin(async move { handlers.notification(method, params).await })
        }));
        let permissions = Arc::clone(&handlers);
        options.on_permission = Some(Arc::new(move |params| {
            let handlers = Arc::clone(&permissions);
            Box::pin(async move { handlers.permission(params).await })
        }));

        let (mut failure, mut attention) = (None, None);
        let mut prompt_result = None;
        let mut client = None;
        let exchange = async {
            let client = client.insert(AcpClient::start(options)?);
            self.exchange(client, &run, &workspace, &version, &fingerprint, &handlers).await
        };
        let outcome = tokio::select! {
            outcome = exchange => Some(outcome),
            () = run.cancel.cancelled() => None,
        };
        handlers.over.cancel();
        let diagnostics = client.as_ref().map(AcpClient::diagnostics).unwrap_or_default();
        let mut emit_failure = None;
        match outcome {
            None => {
                let session = lock(&handlers.turn).session_id.clone();
                if let (Some(client), Some(session)) = (&client, session)
                    && let Err(error) = client.notify("session/cancel", json!({"sessionId": session})).await
                {
                    tracing::debug!("ACP session cancel was not sent: {error}");
                }
            }
            Some(Ok(result)) => prompt_result = Some(result),
            Some(Err(Halt::Setup(text))) => failure = Some(text),
            Some(Err(Halt::Emit(error))) => emit_failure = Some(error),
            Some(Err(Halt::Acp(error))) => match &error {
                AcpError::Response { code, .. } => {
                    if *code == -32000 || error.to_string().to_lowercase().contains("auth") {
                        attention = Some(AUTH_INSTRUCTION.to_owned());
                    } else {
                        failure =
                            Some(format!("Antigravity ACP request failed: {}", safe_acp(&error.to_string(), 1000)));
                    }
                }
                _ if ACP_AUTH.is_match(&diagnostics) => attention = Some(AUTH_INSTRUCTION.to_owned()),
                AcpError::Invalid(text) => emit_failure = Some(invalid(text.clone())),
                _ => {
                    failure = Some(format!("Antigravity ACP transport failed: {}", safe_acp(&error.to_string(), 1000)))
                }
            },
        }
        let cancelled = prompt_result.is_none() && run.cancel.is_cancelled();
        let closing = lock(&handlers.turn).updates.close_tools();
        for event in closing {
            if let Err(error) = handlers.send(event).await {
                emit_failure.get_or_insert(error);
            }
        }
        let noted = lock(&handlers.turn).updates.notes.len();
        let diagnostics = match &client {
            Some(client) => {
                client.close().await;
                client.diagnostics()
            }
            None => diagnostics,
        };
        let late = lock(&handlers.turn).updates.notes.split_off(noted);
        for text in late {
            // `split_off` removed them, so `note` records and emits each once.
            if let Err(error) = handlers.note(&text).await {
                emit_failure.get_or_insert(error);
            }
        }
        if cancelled {
            return Err(WorkerError::Cancelled);
        }
        if let Some(error) = emit_failure {
            return Err(error);
        }

        if failure.is_some() && ACP_AUTH.is_match(&diagnostics) {
            (failure, attention) = (None, Some(AUTH_INSTRUCTION.to_owned()));
        }
        let denied_count = lock(&handlers.turn).denied.len();
        if denied_count > 20 {
            handlers.note("denied actions were clipped to 20 entries").await?;
        }
        let turn = std::mem::take(&mut *lock(&handlers.turn));
        let stop_reason = prompt_result.as_ref().map_or(&Value::Null, |r| &r["stopReason"]);
        let usage = prompt_result.as_ref().and_then(|r| acp_usage(&r["usage"]));
        let text = turn.updates.text;
        let attention_status = |text: &str| ("needs_attention", Some(text.to_owned()));
        let (status, error) = if let Some(attention) = attention {
            ("needs_attention", Some(attention))
        } else if let Some(failure) = failure {
            ("failed", Some(failure))
        } else if turn.approval_unavailable {
            attention_status(
                "Antigravity requested permission, but Nexus could not obtain an approval; the request was cancelled. \
                 Nexus approved nothing.",
            )
        } else if !turn.denied.is_empty() {
            attention_status(if run.policy.permission_mode == "auto" {
                "Nexus declined Antigravity's permission request without prompting in Auto mode. To review requests, \
                 start a new sub agent with the Ask permission policy."
            } else {
                "Antigravity's permission request was declined; the CLI may have continued without the tool. Nexus \
                 approved nothing."
            })
        } else {
            match stop_reason.as_str() {
                Some("end_turn") if !text.trim().is_empty() => ("completed", None),
                Some("end_turn") => attention_status(
                    "Antigravity ended the turn without an answer; the CLI may have refused or still need attention.",
                ),
                Some("refusal") => attention_status(
                    "Antigravity refused this turn; rephrase the assignment or review the CLI's own settings.",
                ),
                Some("cancelled") => ("failed", Some("the Antigravity ACP agent cancelled the prompt".into())),
                Some(reason @ ("max_tokens" | "max_turn_requests")) => {
                    ("failed", Some(format!("the Antigravity ACP agent stopped with {reason}")))
                }
                _ if stop_reason.is_null() => {
                    ("failed", Some("the Antigravity ACP agent returned no terminal prompt result".into()))
                }
                _ => ("failed", Some(format!("unknown ACP stop reason {}", py_repr(&safe_value(stop_reason, 100))))),
            }
        };
        let mut seen = HashSet::new();
        let denied = turn.denied.into_iter().filter(|d| seen.insert(d.clone())).take(20).collect();
        Ok(WorkerResult {
            status: status.into(),
            text,
            authority: run.policy.authority(&workspace),
            session_id: turn.session_id,
            usage,
            error,
            diagnostics,
            notes: turn.updates.notes,
            denied_actions: denied,
            transcript_path: None,
            policy_fingerprint: Some(fingerprint),
        })
    }

    /// Set the session up, confirm model, mode and effort, and send the prompt.
    async fn exchange(
        &self,
        client: &AcpClient,
        run: &AcpRun<'_>,
        workspace: &Path,
        version: &str,
        fingerprint: &str,
        handlers: &Handlers,
    ) -> Result<Value, Halt> {
        let policy = &run.policy;
        let mode_wanted = policy.permission_mode.as_str();
        let model = run.model;
        let directory = workspace.to_string_lossy();
        let pid = client.pid();
        handlers
            .send(WorkerEvent::new(
                "launch",
                json!({"pid": pid, "argv": self.build_argv(), "directory": directory, "transport": ACP_TRANSPORT,
                       "cli_version": version, "policy_fingerprint": fingerprint, "permission_mode": mode_wanted,
                       "effort": policy.effort}),
            ))
            .await?;
        let info = client.initialize(json!({}), None).await?;
        if !info.is_object() {
            return setup("the ACP initialize result was not an object");
        }
        let capabilities = &info["agentCapabilities"];
        let mut session_caps = &capabilities["sessionCapabilities"];
        if !session_caps.is_object() {
            session_caps = &capabilities["session_capabilities"];
        }
        let (result, session_id) = match run.resume {
            Some(resume) => {
                if session_caps.get("resume").is_none() {
                    return setup(
                        "the ACP agent does not advertise session/resume; this sub agent cannot be continued",
                    );
                }
                let params = json!({"sessionId": resume, "cwd": directory, "mcpServers": []});
                (client.request("session/resume", params, None).await?, resume.to_owned())
            }
            None => {
                let result = client.request("session/new", json!({"cwd": directory, "mcpServers": []}), None).await?;
                if !result.is_object() {
                    return setup("the ACP session/new result was not an object");
                }
                let Some(id) = result["sessionId"].as_str().filter(|s| !s.is_empty()).map(str::to_owned) else {
                    return setup("the ACP agent did not return a session id");
                };
                (result, id)
            }
        };
        lock(&handlers.turn).session_id = Some(session_id.clone());
        if !result.is_object() {
            return setup("the ACP session result was not an object");
        }
        handlers
            .send(WorkerEvent::new("init", json!({"conversation_id": session_id, "transport": ACP_TRANSPORT})))
            .await?;
        handlers
            .send(WorkerEvent::new(
                "process",
                json!({"pid": pid, "session_id": session_id, "transport": ACP_TRANSPORT}),
            ))
            .await?;
        handlers.note("Antigravity ACP ran its own tools; the CLI adds context Nexus cannot see").await?;

        // The live ACP server advertises exact per-effort ids under `models.availableModels`, but its
        // `configOptions.model` values are base model ids. An exact advertised model id uses the agy
        // `session/set_model` extension and is verified through the subsequent configOptionUpdate; an exact model
        // config value is the spec fallback. `models.currentModelId` is stale on this server and is deliberately
        // never treated as confirmation.
        let initial = &result["configOptions"];
        let model_options = options_of(initial, "model");
        if model_options.len() > 1 {
            return setup("the ACP agent advertised more than one model option; model selection is ambiguous");
        }
        let model_option = model_options.first().copied();
        let model_values = model_option.map(config_values).unwrap_or_default();
        let advertised_models = result["models"]["availableModels"].is_array();
        let available = available_models(&result);
        let thought_values = match options_of(initial, "thought_level").as_slice() {
            [only] => config_values(only),
            _ => Vec::new(),
        };
        let mut strict = false;
        let model_result = if available.contains(model) {
            client.flush_notifications().await;
            {
                let mut turn = lock(&handlers.turn);
                turn.updates.model = None;
                turn.updates.effort = None;
                turn.updates.config_options = None;
            }
            handlers.config_seen.send_replace(false);
            let params = json!({"sessionId": session_id, "modelId": model});
            let answer = client.request("session/set_model", params, None).await?;
            if !(answer.is_null() || answer.is_object()) {
                return setup("the ACP model result was not an object");
            }
            strict = true;
            answer
        } else if model_values.iter().any(|v| v == model) {
            let Some(config_id) = model_option.and_then(|o| o["id"].as_str()).filter(|s| !s.is_empty()) else {
                return setup("the ACP model option had no id");
            };
            let params = json!({"sessionId": session_id, "configId": config_id, "value": model});
            let answer = client.request("session/set_config_option", params, None).await?;
            if !answer["configOptions"].is_array() {
                return setup("the ACP model config result did not include configOptions");
            }
            if config_current(&answer["configOptions"], config_id) != Some(model) {
                return setup("the ACP agent did not confirm the requested model");
            }
            answer
        } else if model_option.is_none() && !advertised_models {
            // Older agents may expose only the agy session/set_model extension. It is accepted here only because
            // the agent advertised no model surface at all, and its own result must confirm the exact model; the
            // live 1.5.14 server uses the strict advertised-model path.
            let params = json!({"sessionId": session_id, "modelId": model});
            let answer = client.request("session/set_model", params, None).await?;
            if !answer.is_object() {
                return setup("the ACP model result was not an object");
            }
            let confirmed = answer.get("modelId").or_else(|| answer.get("model"));
            if confirmed.and_then(Value::as_str) != Some(model) {
                return setup("the ACP agent did not confirm the requested model");
            }
            client.flush_notifications().await;
            answer
        } else {
            let mut advertised: BTreeSet<String> = model_values.iter().cloned().collect();
            advertised.extend(available);
            let listed = advertised.into_iter().collect::<Vec<_>>().join(", ");
            return setup(format!(
                "the ACP agent did not advertise model {}; available: {}",
                repr_safe(model, 120),
                if listed.is_empty() { "none" } else { &listed }
            ));
        };

        let mut modes = &model_result["modes"];
        if !modes.is_object() {
            modes = &result["modes"];
        }
        let modes = available_modes(modes);
        if modes.is_empty() {
            return setup("the ACP agent did not advertise session modes; the permission mode cannot be guaranteed");
        }
        if !modes.contains(mode_wanted) {
            return setup(format!(
                "the ACP agent did not advertise mode {}; available modes: {}",
                repr_safe(mode_wanted, 100),
                modes.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        // Only the set_mode outcome and later updates count as confirmation.
        lock(&handlers.turn).updates.mode = None;
        let params = json!({"sessionId": session_id, "modeId": mode_wanted});
        let mode_result = client.request("session/set_mode", params, None).await?;
        if !(mode_result.is_null() || mode_result.is_object()) {
            return setup("the ACP mode result was not an object");
        }
        if mode_result["modes"]["currentModeId"].as_str().is_some_and(|m| m != mode_wanted) {
            return setup("the ACP agent did not confirm the requested mode");
        }
        client.flush_notifications().await;
        if let Some(mode) = lock(&handlers.turn).updates.mode.as_deref().filter(|m| *m != mode_wanted) {
            return setup(format!("the ACP agent changed to mode {} after the requested mode", repr_safe(mode, 100)));
        }
        if strict {
            // The live probe sends session/set_model and then session/set_mode before its config_option_update;
            // wait for that update after sending the mode as well.
            let unconfirmed = "the ACP agent did not confirm the requested model via configOptions";
            let mut seen = handlers.config_seen.subscribe();
            if tokio::time::timeout(SETUP_UPDATE_TIMEOUT, seen.wait_for(|s| *s)).await.is_err() {
                return setup(unconfirmed);
            }
            client.flush_notifications().await;
            let (reported, effort) = {
                let turn = lock(&handlers.turn);
                (turn.updates.model.clone(), turn.updates.effort.clone())
            };
            let Some(reported) = reported else { return setup(unconfirmed) };
            let (expected, expected_effort) = model_confirmation(model, &model_values, &thought_values);
            if reported != expected {
                return setup(format!(
                    "the ACP agent reported model {}, expected {}",
                    repr_safe(&reported, 100),
                    repr_safe(expected, 100)
                ));
            }
            if let Some(expected) = expected_effort
                && effort.as_deref() != Some(expected.as_str())
            {
                return setup(format!(
                    "the ACP agent reported thinking level {}, expected {}",
                    repr_option(effort.as_deref()),
                    py_repr(&expected)
                ));
            }
        }

        let config_options = if model_result["configOptions"].is_array() {
            model_result["configOptions"].clone()
        } else {
            lock(&handlers.turn).updates.config_options.clone().unwrap_or_else(|| initial.clone())
        };
        if let Some(effort) = policy.effort.as_deref() {
            let options = options_of(&config_options, "thought_level");
            let [option] = options.as_slice() else {
                return setup(
                    "the ACP agent did not advertise exactly one thought_level option; the reasoning effort cannot be \
                     guaranteed",
                );
            };
            let Some(config_id) = option["id"].as_str().filter(|s| !s.is_empty()) else {
                return setup("the ACP thought_level option had no id");
            };
            let values = config_values(option);
            if !values.iter().any(|v| v == effort) {
                let listed = values.join(", ");
                return setup(format!(
                    "the ACP thought_level option does not allow {}; available: {}",
                    repr_safe(effort, 100),
                    if listed.is_empty() { "none" } else { &listed }
                ));
            }
            client.flush_notifications().await;
            // Only the set_config_option outcome and later updates count.
            lock(&handlers.turn).updates.effort = None;
            let params = json!({"sessionId": session_id, "configId": config_id, "value": effort});
            let answer = client.request("session/set_config_option", params, None).await?;
            if !(answer.is_null() || answer.is_object()) {
                return setup("the ACP effort result was not an object");
            }
            if config_current(&answer["configOptions"], config_id).is_some_and(|c| c != effort) {
                return setup("the ACP agent did not confirm the requested thinking level");
            }
            client.flush_notifications().await;
            if let Some(reported) = lock(&handlers.turn).updates.effort.as_deref().filter(|e| *e != effort) {
                return setup(format!(
                    "the ACP agent reported thinking level {} after the requested {}",
                    repr_safe(reported, 100),
                    repr_safe(effort, 100)
                ));
            }
        }

        let (mode, effort) = {
            let turn = lock(&handlers.turn);
            (turn.updates.mode.clone(), turn.updates.effort.clone())
        };
        handlers
            .send(WorkerEvent::new(
                "process",
                json!({"permission_mode": mode.unwrap_or_else(|| mode_wanted.to_owned()),
                       "effort": effort.or_else(|| policy.effort.clone())}),
            ))
            .await?;
        let params = json!({"sessionId": session_id, "prompt": [{"type": "text", "text": run.prompt}]});
        let answer = client.request("session/prompt", params, None).await;
        handlers.over.cancel();
        let answer = answer?;
        client.flush_notifications().await;
        if !answer.is_object() {
            return setup("the ACP prompt result was not an object");
        }
        if client.pending_inbound() > 0 {
            lock(&handlers.turn).approval_unavailable = true;
            handlers
                .note("Antigravity still had an unanswered permission or client request when the prompt ended; it was cancelled")
                .await?;
        }
        Ok(answer)
    }
}
