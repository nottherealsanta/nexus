//! Worker behavior against fake CLIs (the Python tests' fakes). No real worker CLI is ever started.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::acp::{AcpClient, AcpError, AcpOptions, METHOD_NOT_FOUND};
use crate::agent::{AgentError, AgentEvent, ExternalAgent};
use crate::antigravity::*;
use crate::base::{Emit, WorkerError, WorkerEvent, WorkerPolicy, WorkerResult, child_env, diagnostic_text};
use crate::claude_code::{ClaudeCodeWorker, ClaudePolicy, ClaudeRun, attention_for, run_hook, trust_target};
use crate::records::{Records, process_start, terminate, transcript_path};
use crate::registry::Registry;
use crate::transcript::{SubagentReader, TranscriptReader};
use nx_types::{Message, Part, Role, Text};

mod guard;

const MODEL: &str = "gemini-test";

fn core() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixtures() -> PathBuf {
    core().join("tests/fixtures/workers")
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/usr/bin/env python3\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn environ(home: &Path) -> HashMap<String, String> {
    HashMap::from([
        ("HOME".into(), home.to_string_lossy().into_owned()),
        ("PATH".into(), std::env::var("PATH").unwrap()),
        ("OPENAI_API_KEY".into(), "secret".into()),
    ])
}

type Events = Arc<Mutex<Vec<WorkerEvent>>>;

fn collector() -> (Events, Emit) {
    let events: Events = Arc::default();
    let sink = events.clone();
    let emit: Emit = Arc::new(move |event| {
        sink.lock().unwrap().push(event);
        Box::pin(async { Ok(()) })
    });
    (events, emit)
}

fn kinds(events: &Events) -> Vec<String> {
    events.lock().unwrap().iter().map(|e| e.kind.clone()).collect()
}

async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

fn gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks existence.
    unsafe { libc::kill(pid, 0) != 0 }
}

fn read_pids(path: &Path) -> Vec<i32> {
    std::fs::read_to_string(path).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect()
}

// -- transcript -----------------------------------------------------------------------------------------

/// The Python reader, loaded without the `nexus` package (the two modules only need the standard library).
const PYTHON_PARSE: &str = r#"
import sys, json, types, importlib, pathlib
pkg = types.ModuleType("w"); pkg.__path__ = [sys.argv[1]]; sys.modules["w"] = pkg
sys.dont_write_bytecode = True
t = importlib.import_module("w.claude_transcript")
path = pathlib.Path(sys.argv[2]); reader = t.TranscriptReader(path, sys.argv[3]); events = []
while reader.offset < path.stat().st_size:
    events += reader.poll()
events += t.SubagentReader(path).poll()
print(json.dumps([[e.kind, e.data] for e in events]))
"#;

#[test]
fn recorded_claude_transcript_and_subagents_parse_exactly_as_python() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixtures().join("claude-2.1.322");
    let path = dir.path().join("t.jsonl");
    std::fs::copy(source.join("transcript.jsonl"), &path).unwrap();
    std::fs::create_dir_all(dir.path().join("t/subagents")).unwrap();
    for entry in std::fs::read_dir(source.join("subagents")).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dir.path().join("t/subagents").join(entry.file_name())).unwrap();
    }
    let session = "9aa2490a-afd1-4a95-9e89-6009078623a8";
    let mut reader = TranscriptReader::new(&path, session, 0);
    let mut events = Vec::new();
    while reader.offset < std::fs::metadata(&path).unwrap().len() {
        events.extend(reader.poll().unwrap());
    }
    events.extend(SubagentReader::new(&path).poll());
    let ours: Vec<Value> = events.iter().map(|e| json!([e.kind, e.data])).collect();
    let output = std::process::Command::new("python3")
        .args(["-c", PYTHON_PARSE])
        .arg(core().join("nexus/workers"))
        .arg(&path)
        .arg(session)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let theirs: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(ours.len() > 5 && ours.iter().any(|e| e[0] == "subagent"));
    assert_eq!(ours.len(), theirs.len());
    for (ours, theirs) in ours.iter().zip(&theirs) {
        assert_eq!(ours, theirs);
    }
}

#[test]
fn transcript_reader_dedups_skips_sidechains_tracks_requests_and_refuses_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    let line = |v: Value| format!("{v}\n");
    let answer =
        json!({"type": "assistant", "sessionId": "s", "uuid": "u1", "message": {"role": "assistant", "content": "hi"}});
    let text = line(json!({"type": "api-request", "sessionId": "s", "querySource": "repl_main_thread"}))
        + &line(json!({"type": "assistant", "sessionId": "other", "message": {"content": "no"}}))
        + &line(json!({"type": "assistant", "isSidechain": true, "message": {"content": "no"}}));
    std::fs::write(&path, &text).unwrap();
    let mut reader = TranscriptReader::new(&path, "s", 0);
    let events = reader.poll().unwrap();
    assert!(reader.awaiting_model && events.iter().all(|e| e.kind != "assistant"));
    let more = format!("{}{}not json\n[1]\n{{\"part", line(answer.clone()), line(answer));
    std::fs::write(&path, text.clone() + &more).unwrap();
    let kinds: Vec<String> = reader.poll().unwrap().into_iter().map(|e| e.kind).collect();
    assert_eq!(kinds, ["wire", "assistant", "wire", "wire", "notice", "wire", "notice"]);
    assert!(!reader.awaiting_model);
    std::fs::write(&path, "short\n").unwrap();
    assert!(reader.poll().unwrap_err().to_string().contains("rewritten"));
}

// -- ACP client -----------------------------------------------------------------------------------------

fn client_options(dir: &Path, scenario: &str) -> AcpOptions {
    let fake = fixtures().join("fake_acp_agent.py");
    let marker = dir.join("marker");
    let mut options = AcpOptions::new("python3", &[fake.to_str().unwrap(), scenario, marker.to_str().unwrap()], dir);
    options.environ = Some(environ(dir));
    options
}

#[tokio::test]
async fn a_request_is_answered_once_its_answer_is_on_the_way() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("agent");
    // Ends the prompt after the first bytes of an answer too big for the pipe: the client is still writing it.
    script(
        &agent,
        "import json, os, time\n\
         def send(message):\n os.write(1, (json.dumps(message) + '\\n').encode())\n\
         prompt = b''\n\
         while not prompt.endswith(b'\\n'):\n\x20prompt += os.read(0, 1)\n\
         send({'jsonrpc': '2.0', 'id': 100, 'method': 'session/request_permission', 'params': {}})\n\
         os.read(0, 10)\n\
         send({'jsonrpc': '2.0', 'id': json.loads(prompt)['id'], 'result': {}})\n\
         time.sleep(60)\n",
    );
    let mut options = AcpOptions::new(agent.to_str().unwrap(), &[], dir.path());
    options.environ = Some(environ(dir.path()));
    options.on_permission =
        Some(Arc::new(|_| Box::pin(async { Ok(Some(json!({"outcome": {"outcome": "x".repeat(512 * 1024)}}))) })));
    let client = AcpClient::start(options).unwrap();
    client.request("session/prompt", json!({}), Some(Duration::from_secs(8))).await.unwrap();
    assert_eq!(client.pending_inbound(), 0);
    client.close().await;
}

#[tokio::test]
async fn acp_client_correlates_cancels_and_reports_bad_agents() {
    let dir = tempfile::tempdir().unwrap();
    let start = |scenario: &str| AcpClient::start(client_options(dir.path(), scenario)).unwrap();
    let marker = dir.path().join("marker");
    let limit = Some(Duration::from_secs(8));

    let client = start("out-of-order");
    client.initialize(json!({}), limit).await.unwrap();
    let (first, second) =
        tokio::join!(client.request("a", Value::Null, limit), client.request("b", Value::Null, limit));
    assert_eq!((first.unwrap()["which"].clone(), second.unwrap()["which"].clone()), (json!("first"), json!("second")));
    client.close().await;
    client.close().await;

    let client = start("slow");
    client.initialize(json!({}), limit).await.unwrap();
    let timed = client.request("slow", Value::Null, Some(Duration::from_millis(200))).await;
    assert!(matches!(timed, Err(AcpError::Timeout(_))), "{timed:?}");
    eventually("the cancel", || std::fs::read_to_string(&marker).is_ok_and(|m| m == "cancelled")).await;
    client.close().await;

    let client = start("unknown");
    client.initialize(json!({}), limit).await.unwrap();
    let result = client.request("session/prompt", json!({"sessionId": "s1", "prompt": []}), limit).await.unwrap();
    assert_eq!(result["unknown"]["code"], METHOD_NOT_FOUND);
    client.close().await;

    let client = start("wrong-version");
    let refused = client.initialize(json!({}), limit).await.unwrap_err();
    assert!(refused.to_string().contains("protocol version 1"));
    client.close().await;

    for (scenario, expected) in [("malformed", "malformed JSON"), ("oversize", "line limit")] {
        let mut options = client_options(dir.path(), scenario);
        options.message_limit = 512;
        let client = AcpClient::start(options).unwrap();
        client.initialize(json!({}), limit).await.unwrap();
        let error = client.request("boom", Value::Null, limit).await.unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        let pid = client.pid();
        eventually("the agent to stop", || gone(pid)).await;
        client.close().await;
    }

    let client = start("death");
    client.initialize(json!({}), limit).await.unwrap();
    let error = client.request("die", Value::Null, limit).await.unwrap_err();
    assert!(matches!(error, AcpError::Process(_)) && !error.to_string().contains("SECRET"), "{error}");
    eventually("the exit code", || client.exit_code() == Some(7)).await;
    client.close().await;
    assert_eq!(client.diagnostics(), "api_key=[redacted]");

    let client = start("error");
    client.initialize(json!({}), limit).await.unwrap();
    let error = client.request("boom", Value::Null, limit).await.unwrap_err();
    assert!(matches!(error, AcpError::Response { code: -32602, .. }) && !error.to_string().contains("SECRET"));
    client.close().await;
}

#[tokio::test]
async fn acp_client_kills_an_agent_that_ignores_term_on_close_and_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    for close in [true, false] {
        let _ = std::fs::remove_file(&marker);
        let client = AcpClient::start(client_options(dir.path(), "linger")).unwrap();
        client.initialize(json!({}), None).await.unwrap();
        let pid = client.pid();
        if close {
            client.close().await;
            assert!(gone(pid));
        } else {
            drop(client);
            eventually("the dropped agent", || gone(pid)).await;
        }
    }
}

// -- ACP worker -----------------------------------------------------------------------------------------

fn fake_agy_acp(dir: &Path, scenario: &str) -> PathBuf {
    std::fs::write(dir.join("acp-scenario.txt"), scenario).unwrap();
    let launcher = dir.join("fake-agy");
    let fixture = fixtures().join("fake_agy_acp.py");
    script(&launcher, &format!("import runpy\nrunpy.run_path({:?}, run_name='__main__')\n", fixture.to_str().unwrap()));
    launcher
}

fn requests(dir: &Path) -> Vec<Value> {
    let log = std::fs::read_to_string(dir.join("acp-log.jsonl")).unwrap_or_default();
    log.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn methods(dir: &Path) -> Vec<String> {
    requests(dir).iter().filter_map(|r| r["method"].as_str().map(str::to_owned)).collect()
}

struct Acp<'a> {
    model: &'a str,
    effort: Option<&'a str>,
    mode: &'a str,
    resume: Option<(&'a str, &'a str)>,
    approve: Option<bool>,
}

impl Default for Acp<'_> {
    fn default() -> Self {
        Self { model: MODEL, effort: None, mode: "default", resume: None, approve: None }
    }
}

async fn acp(dir: &Path, scenario: &str, run: Acp<'_>) -> (WorkerResult, Events) {
    let launcher = fake_agy_acp(dir, scenario);
    let worker = AntigravityAcpWorker::new(launcher.to_str().unwrap(), Some(&environ(dir))).unwrap();
    let (events, emit) = collector();
    let approve =
        run.approve.map(|allow| -> Approve { Arc::new(move |_, _| Box::pin(async move { Ok(Some(allow)) })) });
    let result = worker
        .run(AcpRun {
            prompt: "assignment",
            model: run.model,
            workspace: dir.into(),
            policy: AcpPolicy::new(run.mode, run.effort).unwrap(),
            emit: Some(emit),
            resume: run.resume.map(|(id, _)| id),
            previous_transport: run.resume.map(|_| ACP_TRANSPORT),
            previous_fingerprint: run.resume.map(|(_, print)| print),
            approve,
            ..AcpRun::default()
        })
        .await
        .unwrap();
    (result, events)
}

#[tokio::test]
async fn acp_worker_completes_maps_tools_and_fails_closed() {
    let dirs: Vec<_> = (0..8).map(|_| tempfile::tempdir().unwrap()).collect();
    let dir = |i: usize| dirs[i].path();
    let (text, tool, unknown, usage) = tokio::join!(
        acp(dir(0), "text", Acp::default()),
        acp(dir(1), "tool", Acp::default()),
        acp(dir(2), "unknown", Acp::default()),
        acp(dir(3), "effort", Acp { effort: Some("high"), ..Acp::default() }),
    );
    assert_eq!((text.0.status.as_str(), text.0.text.as_str()), ("completed", "answer"), "{:?}", text.0.error);
    assert_eq!(text.0.session_id.as_deref(), Some("acp-1"));
    assert!(kinds(&text.1).starts_with(&["launch".to_owned()]));
    let tool_kinds = kinds(&tool.1);
    assert!(tool_kinds.contains(&"tool.start".into()) && tool_kinds.contains(&"tool.end".into()), "{tool_kinds:?}");
    assert!(unknown.0.notes.iter().any(|n| n.contains("future_update")));
    assert_eq!(usage.0.status, "completed", "{:?}", usage.0.error);

    for (scenario, expected) in
        [("no-modes", "modes"), ("mode-missing", "mode"), ("model-error", "failed"), ("mode-wrong", "mode")]
    {
        let (result, _) = acp(dir(4), scenario, Acp::default()).await;
        assert_eq!(result.status, "failed", "{scenario}");
        assert!(result.error.as_deref().unwrap().contains(expected), "{scenario}: {:?}", result.error);
        assert!(!methods(dir(4)).contains(&"session/prompt".into()), "{scenario}");
    }
    let (auth, _) = acp(dir(5), "init-auth", Acp::default()).await;
    assert_eq!((auth.status.as_str(), auth.error.as_deref()), ("needs_attention", Some(AUTH_INSTRUCTION)));

    for (at, scenario) in [(6, "resume-error"), (7, "no-resume")] {
        let (first, _) = acp(dir(at), scenario, Acp::default()).await;
        let print = first.policy_fingerprint.unwrap();
        let (second, _) = acp(dir(at), scenario, Acp { resume: Some(("acp-1", &print)), ..Acp::default() }).await;
        assert_eq!(second.status, "failed");
        assert!(second.error.as_deref().unwrap().contains("session/resume"), "{:?}", second.error);
        assert_eq!(methods(dir(at)).iter().filter(|m| *m == "session/prompt").count(), 1);
    }
}

#[tokio::test]
async fn acp_permissions_go_through_approval_and_never_allow_by_default() {
    let dirs: Vec<_> = (0..6).map(|_| tempfile::tempdir().unwrap()).collect();
    let dir = |i: usize| dirs[i].path();
    let model = "gemini-3.8-flash-low";
    let live = |approve| Acp { model, approve, ..Acp::default() };
    let (allowed, denied, unasked, auto, persistent, wrong) = tokio::join!(
        acp(dir(0), "live", live(Some(true))),
        acp(dir(1), "live", live(Some(false))),
        acp(dir(2), "permission", Acp::default()),
        acp(dir(3), "permission", Acp { mode: "auto", approve: Some(true), ..Acp::default() }),
        acp(dir(4), "permission-persistent", Acp { approve: Some(true), ..Acp::default() }),
        acp(dir(5), "live-wrong", live(None)),
    );
    let chosen =
        |i: usize| requests(dir(i)).iter().find_map(|r| r["permission"]["optionId"].as_str().map(str::to_owned));
    assert_eq!(allowed.0.session_id.as_deref(), Some("live-session"));
    assert_eq!(
        allowed.0.usage,
        Some(json!({"input_tokens": 10404, "output_tokens": 74, "reasoning_tokens": 0, "cache_read_input_tokens": 0}))
    );
    assert!(allowed.0.denied_actions.is_empty() && !denied.0.denied_actions.is_empty());
    assert!(chosen(0).is_some() && chosen(1).is_some() && chosen(0) != chosen(1));
    for result in [&unasked.0, &auto.0, &persistent.0] {
        assert_eq!(result.status, "needs_attention", "{:?}", result.error);
    }
    assert!(auto.0.error.as_deref().unwrap().contains("Auto mode"));
    // Auto mode declines with the per-call reject option even though an approval callback would allow.
    assert!(chosen(3).is_some_and(|c| c.contains("reject")), "{:?}", chosen(3));
    assert!(wrong.0.error.as_deref().unwrap().contains("reported model"), "{:?}", wrong.0.error);
    assert!(!methods(dir(5)).contains(&"session/prompt".into()));
}

#[tokio::test]
async fn acp_cancellation_sends_session_cancel_and_stops_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = fake_agy_acp(dir.path(), "cancel");
    let worker = AntigravityAcpWorker::new(launcher.to_str().unwrap(), Some(&environ(dir.path()))).unwrap();
    let (events, emit) = collector();
    let cancel = CancellationToken::new();
    let run = worker.run(AcpRun {
        prompt: "assignment",
        model: MODEL,
        workspace: dir.path().into(),
        emit: Some(emit),
        cancel: cancel.clone(),
        ..AcpRun::default()
    });
    let marker = dir.path().join("acp-marker.txt");
    let stop = async {
        eventually("the prompt", || std::fs::read_to_string(&marker).is_ok_and(|m| m == "started")).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(run, stop);
    assert_eq!(result.unwrap_err(), WorkerError::Cancelled);
    assert!(methods(dir.path()).contains(&"session/cancel".into()));
    let pid = events.lock().unwrap().iter().find(|e| e.kind == "launch").unwrap().data["pid"].as_i64().unwrap();
    assert!(gone(pid as i32));
}

// -- external agent -------------------------------------------------------------------------------------

async fn turn(agent: &mut ExternalAgent, prompt: &str) -> (Result<(), AgentError>, Vec<AgentEvent>) {
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<crate::agent::Delivery>(1);
    let message = Message::new(Role::User, vec![Part::Text(Text { text: prompt.into(), ..Text::default() })]);
    let drain = async {
        let mut events = Vec::new();
        while let Some((event, handled)) = receiver.recv().await {
            // The turn waits until an event is handled.
            tokio::task::yield_now().await;
            assert!(receiver.is_empty(), "sent past an unhandled event");
            events.push(event);
            let _ = handled.send(());
        }
        events
    };
    tokio::join!(agent.turn(Some(message), Vec::new(), sender, CancellationToken::new()), drain)
}

#[tokio::test]
async fn external_agent_turns_record_order_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = fake_agy_acp(dir.path(), "tool");
    let registry = Registry::new(|| true, move |_| Some(launcher.clone()));
    let records = Records::new(dir.path().join("home"));
    let make = |worker: Option<&serde_json::Map<String, Value>>| {
        ExternalAgent::new(
            registry.clone(),
            records.clone(),
            "agy/gemini-test",
            dir.path(),
            Vec::new(),
            "allow",
            None,
            worker,
        )
        .unwrap()
    };
    let mut agent = make(None);
    agent.turn_id = "turn-1".into();
    let (outcome, events) = turn(&mut agent, "assignment").await;
    outcome.unwrap();
    assert!(matches!(&events[0], AgentEvent::WorkerState(w) if w["status"] == "running" && w["transport"] == "acp-v1"));
    assert!(matches!(&events[1], AgentEvent::MessageAdded { message, .. } if message.role == Role::User));
    assert!(matches!(events.last(), Some(AgentEvent::TurnEnd { .. })));
    let at = |f: fn(&AgentEvent) -> bool| events.iter().position(f).unwrap();
    assert!(at(|e| matches!(e, AgentEvent::ToolStart { .. })) < at(|e| matches!(e, AgentEvent::ToolEnd { .. })));
    let roles: Vec<Role> = agent.messages.iter().map(|m| m.role).collect();
    assert!(roles.starts_with(&[Role::User, Role::Assistant, Role::Tool]), "{roles:?}");
    assert_eq!(agent.worker["status"], "completed");
    assert_eq!(agent.worker["session_id"], "acp-1");
    assert!(records.read("turn-1").is_none());

    // The stored row resumes the same CLI session.
    let stored = agent.worker.clone();
    let mut again = make(Some(&stored));
    again.turn_id = "turn-2".into();
    turn(&mut again, "more").await.0.unwrap();
    assert!(methods(dir.path()).contains(&"session/resume".into()));

    // A row without a transport marker but with history is the legacy transport and is refused.
    let legacy = json!({"status": "completed", "session_id": "c1"});
    let mut old = make(legacy.as_object());
    let (outcome, events) = turn(&mut old, "more").await;
    assert!(outcome.unwrap_err().to_string().contains("legacy transport"));
    assert_eq!(events.len(), 1);
    assert_eq!(old.worker["transport"], "stream-json-v1");

    let off = Registry::new(|| false, |_| None);
    let mut disabled =
        ExternalAgent::new(off, records, "agy/gemini-test", dir.path(), Vec::new(), "ask", None, None).unwrap();
    assert!(turn(&mut disabled, "x").await.0.unwrap_err().to_string().contains("disabled"));
}

// -- legacy stream-json worker --------------------------------------------------------------------------

const LEGACY_MODEL: &str = "gemini-3.8-flash-high";

fn fake_agy(dir: &Path, body: &str) -> AntigravityWorker {
    let cli = dir.join("fake-agy");
    script(
        &cli,
        &format!(
            "import json, os, sys, time, signal, subprocess, select\n\
             if '--version' in sys.argv:\n print('1.4.12'); sys.exit(0)\n\
             if '--help' in sys.argv:\n print('--input-format --output-format stream-json --model --mode auto accept-edits plan --print-timeout'); sys.exit(0)\n\
             def send(kind, data, **extra):\n print(json.dumps({{'event': kind, kind: data, **extra}}), flush=True)\n\
             def init():\n send('init', {{'cwd': os.getcwd(), 'model': '{LEGACY_MODEL}', 'permission_mode': 'auto'}}, conversation_id='c1')\n\
             if not os.path.exists('noread'):\n sys.stdin.readline()\n\
             {body}\n"
        ),
    );
    AntigravityWorker::new(cli.to_str().unwrap(), Some(&environ(dir))).unwrap()
}

fn legacy_run(dir: &Path) -> LegacyRun<'static> {
    LegacyRun { prompt: "test", model: LEGACY_MODEL, workspace: dir.into(), ..LegacyRun::default() }
}

#[tokio::test]
async fn a_cli_that_closes_stdin_before_reading_its_prompt_has_not_received_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("noread"), "").unwrap();
    // More than a pipe holds, so the write cannot finish first; the CLI lives on, so only the write can report it.
    let prompt = "\n".repeat(60_000);
    let run = LegacyRun { prompt: &prompt, ..legacy_run(dir.path()) };
    let result = fake_agy(dir.path(), "os.close(0); time.sleep(60)").run(run).await.unwrap();
    assert_eq!(result.status, "failed");
    assert_eq!(result.error.as_deref(), Some("agy closed stdin before prompt delivery completed"));
}

#[tokio::test]
async fn owned_children_do_not_inherit_unmarked_descriptors() {
    let dir = tempfile::tempdir().unwrap();
    let mut fds = [-1; 2];
    // SAFETY: pipe fills fds[0], fds[1]; both are closed below.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let cli = dir.path().join("fds");
    let report = dir.path().join("report");
    script(
        &cli,
        &format!(
            "import os\n\
             def open_fd(f):\n\
             \x20\x20\x20\x20try: os.fstat(f); return True\n\
             \x20\x20\x20\x20except OSError: return False\n\
             text = ','.join(str(f) for f in range(3, 1024) if open_fd(f))\n\
             open({:?}, 'w').write(text)\n",
            report.to_str().unwrap()
        ),
    );
    let env = environ(dir.path());
    // The probe starts its child only when awaited, so the pipe stays open until then.
    let result = crate::base::probe(cli.to_str().unwrap(), "--probe", &env, dir.path(), Duration::from_secs(5)).await;
    // SAFETY: fds were opened by pipe above.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
    result.unwrap();
    assert_eq!(std::fs::read_to_string(&report).unwrap(), "");
}

#[tokio::test]
async fn legacy_completion_is_never_inferred() {
    let cases = [
        ("init(); send('result', {'status': 'SUCCESS', 'response': 'ok'})", "completed", ""),
        ("init()", "failed", "without a terminal"),
        ("send('result', {'status': 'SUCCESS', 'response': 'ok'})", "failed", "before init"),
        ("init(); send('result', {'status': 'SUCCESS', 'response': 'ok'}); sys.exit(2)", "failed", "code 2"),
        (
            "init(); send('permission_request', {'tool': 'Bash'}); time.sleep(60)",
            "needs_attention",
            "Nexus approved nothing",
        ),
        ("print('Please sign in', file=sys.stderr, flush=True); time.sleep(60)", "needs_attention", "interactively"),
        ("init(); send('result', {'status': 'FAILED', 'response': 'partial'})", "failed", "did not report SUCCESS"),
        ("init(); print('not json', flush=True)", "failed", "without a terminal"),
        ("sys.exit(5)", "failed", "without a terminal"),
    ];
    let dirs: Vec<_> = cases.iter().map(|_| tempfile::tempdir().unwrap()).collect();
    let runs = cases.iter().zip(&dirs).map(|((body, status, expected), dir)| async move {
        let result = fake_agy(dir.path(), body).run(legacy_run(dir.path())).await.unwrap();
        assert_eq!(result.status, *status, "{body}: {:?}", result.error);
        assert!(result.error.unwrap_or_default().contains(expected), "{body}");
    });
    futures::future::join_all(runs).await;
}

#[tokio::test]
async fn a_hung_or_refused_cli_is_killed_with_its_children_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    let body = "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n\
                child = subprocess.Popen([sys.executable, '-c', 'import signal,time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)'])\n\
                open('pids', 'w').write(f'{os.getpid()} {child.pid}')\n\
                init(); time.sleep(60)";
    let worker = fake_agy(dir.path(), body);
    let mut unrelated = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    // Cancelled, dropped, and a failing event consumer.
    for case in 0..3 {
        let _ = std::fs::remove_file(&pids);
        let ready = eventually("the fake", || read_pids(&pids).len() == 2);
        match case {
            0 => {
                let cancel = CancellationToken::new();
                let run = worker.run(LegacyRun { cancel: cancel.clone(), ..legacy_run(dir.path()) });
                let (result, ()) = tokio::join!(run, async {
                    ready.await;
                    cancel.cancel();
                });
                assert_eq!(result.unwrap_err(), WorkerError::Cancelled);
            }
            1 => tokio::select! {
                _ = worker.run(legacy_run(dir.path())) => panic!("the fake never finishes"),
                () = ready => {}
            },
            _ => {
                let emit: Emit = Arc::new(|event| {
                    Box::pin(async move {
                        if event.kind == "init" { Err(WorkerError::Failed("consumer failed".into())) } else { Ok(()) }
                    })
                });
                let result = worker.run(LegacyRun { emit: Some(emit), ..legacy_run(dir.path()) }).await;
                assert_eq!(result.unwrap_err().to_string(), "consumer failed");
            }
        }
        for pid in read_pids(&pids) {
            eventually("the group", || gone(pid)).await;
        }
    }
    assert!(unrelated.try_wait().unwrap().is_none());
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
}

#[test]
fn recorded_agy_streams_parse_without_unknown_steps() {
    for name in ["turn1", "turn2", "denial"] {
        let raw = std::fs::read(fixtures().join(format!("agy-1.5.0/{name}.ndjson"))).unwrap();
        let first: Value = serde_json::from_slice(raw.split(|b| *b == b'\n').next().unwrap()).unwrap();
        let mut parser = StreamParser::new(
            first["init"]["model"].as_str().unwrap_or(LEGACY_MODEL),
            Path::new(first["init"]["cwd"].as_str().unwrap_or("/")),
            WorkerPolicy::default(),
        );
        for line in raw.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            parser.feed(line);
        }
        assert!(parser.finished, "{name}");
        assert!(parser.notes.iter().all(|n| !n.contains("unknown")), "{name}: {:?}", parser.notes);
    }
}

#[test]
fn environment_diagnostics_and_policies() {
    let env = child_env(Some(&environ(Path::new("/h"))));
    assert_eq!(env.len(), 2);
    let text = diagnostic_text(b"\x1b[31mAuthorization: Bearer abc.def\x1b[0m a\x1b[3Cb sk-abcdefghijklmnop1234");
    assert_eq!(text, "Authorization: Bearer [redacted] a   b [redacted]");
    assert!(WorkerPolicy::new("always-proceed").is_err());
    assert!(ClaudePolicy::new("bypassPermissions", None).is_err());
    assert!(AcpPolicy::new("bypass", None).is_err());
    // The fingerprint is stored by Python Core too, so it must be byte for byte the same.
    assert_eq!(
        AcpPolicy::default().fingerprint("gemini-test", Path::new("/w")),
        python_sha(
            r#"{"directory": "/w", "effort": null, "mcp_servers": [], "mode": "default", "model": "gemini-test", "system_prompt": null, "transport": "acp-v1"}"#
        )
    );
}

fn python_sha(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// -- records and registry -------------------------------------------------------------------------------

#[test]
fn records_are_private_and_cleanup_needs_pid_and_start_time() {
    let dir = tempfile::tempdir().unwrap();
    let records = Records::new(dir.path().join("home"));
    assert!(records.write("../x", &Default::default()).is_err());
    let mut command = std::process::Command::new("sleep");
    // SAFETY: setsid in the child only.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.arg("30").pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let pid = i64::from(child.id());
    let data = json!({"pid": pid, "started": process_start(pid)});
    records.write("s1", data.as_object().unwrap()).unwrap();
    records.write("s2", json!({"pid": pid, "started": "Thu Jan  1 00:00:00 1970"}).as_object().unwrap()).unwrap();
    let mode = std::fs::metadata(dir.path().join("home/workers/records")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let orphans = records.orphans();
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0]["session_id"], "s1");
    assert!(!terminate(&records.read("s2").unwrap()));
    assert!(child.try_wait().unwrap().is_none());
    assert!(terminate(&orphans[0]));
    child.wait().unwrap();
    records.clear("s1");
    records.clear("s1");
    assert!(records.read("s1").is_none());
    std::fs::write(dir.path().join("t.txt"), "").unwrap();
    assert!(transcript_path("/etc/passwd", dir.path()).is_err());
    assert!(transcript_path(dir.path().join("t.txt").to_str().unwrap(), dir.path()).is_err());
    assert!(transcript_path(dir.path().join("t.jsonl").to_str().unwrap(), dir.path()).is_ok());
}

#[tokio::test]
async fn agy_models_are_parsed_cached_and_survive_a_failed_probe() {
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("agy");
    script(&cli, "print('Models\\ngemini-a\\tGemini A\\nbad id\\tx\\ngemini-a\\tagain\\ngemini-b\\tB')\n");
    let path = cli.clone();
    let registry = Registry::new(|| true, move |_| Some(path.clone()));
    assert_eq!(registry.agy_models().await.unwrap(), ["gemini-a", "gemini-b"]);
    script(&cli, "raise SystemExit(1)\n");
    assert_eq!(registry.agy_models().await.unwrap(), ["gemini-a", "gemini-b"]);
    assert_eq!(registry.connected_ids(), ["agy"]);
    assert!(registry.require("claude-code").is_err());
}

// -- Claude Code on a PTY -------------------------------------------------------------------------------

const CLAUDE_MODEL: &str = "claude-haiku-4-5";

/// The hook command of the tests is this test binary, running [`hook_entry`].
#[test]
fn hook_entry() {
    let args: Vec<String> =
        ["NX_HOOK_ROOT", "NX_HOOK_SESSION", "NX_HOOK_RESUMED"].iter().filter_map(|k| std::env::var(k).ok()).collect();
    if args.len() == 3 {
        std::process::exit(run_hook(&args, std::io::stdin().lock()));
    }
}

/// The fake `claude` of tests/test_zmx_claude.py.
fn claude(dir: &Path, config: Value) -> ClaudeCodeWorker {
    let python = std::fs::read_to_string(core().join("tests/test_zmx_claude.py")).unwrap();
    let body = python.split_once("SCRIPT = r'''#!%(python)s\n").unwrap().1.split_once("\n'''\n").unwrap().0;
    let cli = dir.join("fake-claude");
    script(&cli, &body.replace("%%", "%"));
    let projects = dir.join("claude-config");
    let mut values = json!({"mode": "success", "config": projects});
    values.as_object_mut().unwrap().extend(config.as_object().unwrap().clone());
    std::fs::write(dir.join("fake.json"), values.to_string()).unwrap();
    std::fs::create_dir_all(dir.join("work")).unwrap();
    let mut worker =
        ClaudeCodeWorker::new(cli.to_str().unwrap(), dir.join("state"), Some(projects), Some(&environ(dir))).unwrap();
    let shim = "NX_HOOK_ROOT=\"$1\" NX_HOOK_SESSION=\"$2\" NX_HOOK_RESUMED=\"$3\" exec \"$0\" tests::hook_entry --exact --nocapture -q";
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    worker.hook_command = vec!["/bin/sh".into(), "-c".into(), shim.into(), exe];
    worker.reconcile = Duration::from_millis(600);
    worker
}

fn claude_run(dir: &Path, prompt: &'static str) -> ClaudeRun<'static> {
    ClaudeRun {
        prompt,
        model: CLAUDE_MODEL,
        workspace: dir.join("work"),
        policy: ClaudePolicy::default(),
        emit: None,
        resume: None,
        previous_fingerprint: None,
        previous_transcript: None,
        project: None,
        cancel: CancellationToken::new(),
    }
}

#[tokio::test]
async fn claude_hooks_and_transcript_complete_a_turn_and_resume_it() {
    let dir = tempfile::tempdir().unwrap();
    let worker = claude(dir.path(), json!({"dsr": true}));
    let (events, emit) = collector();
    let first = worker.run(ClaudeRun { emit: Some(emit), ..claude_run(dir.path(), "assignment") }).await.unwrap();
    assert_eq!((first.status.as_str(), first.text.as_str()), ("completed", "All done for nment"), "{:?}", first.error);
    assert_eq!(first.usage, Some(json!({"input_tokens": 11, "output_tokens": 2})));
    let seen = kinds(&events);
    assert_eq!(seen.iter().filter(|k| *k == "tool.result").count(), 2);
    let argv = std::fs::read_to_string(dir.path().join("argv.jsonl")).unwrap();
    let invocation: Value = serde_json::from_str(argv.lines().next().unwrap()).unwrap();
    assert_eq!(invocation["tty"], true);
    assert!(!invocation["env"].as_array().unwrap().iter().any(|e| e == "OPENAI_API_KEY"));
    let args: Vec<&str> = invocation["args"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(args[args.len() - 2..], ["--", "assignment"]);
    assert!(!args.contains(&"--dangerously-skip-permissions"));

    let replacement = "0f0f0f0f-1111-4222-8333-444444444444";
    let worker = claude(dir.path(), json!({"replacement": replacement}));
    let (session, print, transcript) =
        (first.session_id.unwrap(), first.policy_fingerprint.unwrap(), first.transcript_path.unwrap());
    let resume = |print| ClaudeRun {
        resume: Some(session.as_str()),
        previous_fingerprint: Some(print),
        previous_transcript: Some(transcript.as_str()),
        ..claude_run(dir.path(), "assignment")
    };
    assert!(worker.run(resume("other")).await.unwrap_err().to_string().contains("unchanged"));
    let second = worker.run(resume(print.as_str())).await.unwrap();
    assert_eq!(
        (second.status.as_str(), second.session_id.as_deref()),
        ("completed", Some(replacement)),
        "{:?}",
        second.error
    );
}

#[tokio::test]
async fn claude_completion_is_never_inferred_and_a_hung_cli_is_stopped() {
    let cases = [
        ("failure", "failed", "StopFailure"),
        ("nohook", "failed", "without a Stop hook"),
        ("exit", "failed", "without a Stop hook"),
        ("trust", "needs_attention", "trust"),
        ("permission", "needs_attention", "approval"),
        ("badhook", "failed", "outside"),
        ("hang", "failed", "no model response"),
        ("slowtool", "completed", ""),
        ("echo", "completed", ""),
    ];
    let dirs: Vec<_> = cases.iter().map(|_| tempfile::tempdir().unwrap()).collect();
    let runs = cases.iter().zip(&dirs).map(|((mode, status, expected), dir)| async move {
        let mut worker = claude(dir.path(), json!({"mode": mode, "sleep": 1}));
        worker.stall = Duration::from_millis(if *mode == "slowtool" { 500 } else { 1000 });
        let prompt = if *mode == "echo" {
            "Explain: Do you want to proceed? 1. Yes 2. No. Also Yes, I trust this folder."
        } else {
            "assignment"
        };
        let result = worker.run(claude_run(dir.path(), prompt)).await.unwrap();
        assert_eq!(result.status, *status, "{mode}: {:?}", result.error);
        let error = result.error.unwrap_or_default();
        assert!(error.contains(expected), "{mode}: {error}");
        assert!(!format!("{error}{}", result.diagnostics).contains("sk-ant-abcdefghijklmnop1234"));
    });
    let started = Instant::now();
    futures::future::join_all(runs).await;
    assert!(started.elapsed() < Duration::from_secs(12));
}

#[tokio::test]
async fn cancelling_a_claude_run_kills_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let worker = claude(dir.path(), json!({"mode": "nohook", "sleep": 60}));
    let (events, emit) = collector();
    let cancel = CancellationToken::new();
    let long = "x".repeat(70_000);
    let too_long = ClaudeRun { prompt: &long, ..claude_run(dir.path(), "") };
    assert!(worker.run(too_long).await.unwrap_err().to_string().contains("64 KiB"));
    let run = worker.run(ClaudeRun { emit: Some(emit), cancel: cancel.clone(), ..claude_run(dir.path(), "x") });
    let (result, ()) = tokio::join!(run, async {
        eventually("the answer", || kinds(&events).contains(&"assistant".to_owned())).await;
        cancel.cancel();
    });
    assert_eq!(result.unwrap_err(), WorkerError::Cancelled);
    let pid = events.lock().unwrap().iter().find(|e| e.kind == "process").unwrap().data["pid"].as_i64().unwrap();
    assert!(gone(pid as i32));
    assert!(std::fs::read_dir(dir.path().join("state")).unwrap().next().is_none());
}

#[test]
fn hook_validates_and_pins_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let session = "0f0f0f0f-1111-4222-8333-444444444444";
    let args = |expected: &str, resumed: &str| vec![root.clone(), expected.into(), resumed.into()];
    let input = |event: &str, id: &str| {
        json!({"hook_event_name": event, "session_id": id, "error": "e", "extra": 1}).to_string()
    };
    let hook = |args: Vec<String>, input: String| run_hook(&args, input.as_bytes());
    assert_eq!(hook(args(session, "no"), "not json".into()), 1);
    assert_eq!(hook(args(session, "no"), input("PreToolUse", session)), 1);
    assert_eq!(hook(args(session, "no"), input("Stop", "nope")), 1);
    assert_eq!(hook(args("other", "no"), input("Stop", session)), 1);
    assert_eq!(hook(args("old", "yes"), input("SessionStart", session)), 0);
    assert_eq!(hook(args("old", "yes"), input("Stop", "1f0f0f0f-1111-4222-8333-444444444444")), 1);
    assert_eq!(hook(args("old", "yes"), input("Stop", session)), 0);
    let record: Value = serde_json::from_slice(&std::fs::read(dir.path().join("Stop.json")).unwrap()).unwrap();
    assert_eq!(record, json!({"event": "Stop", "session_id": session, "error": "e"}));
}

#[test]
fn trust_is_written_only_for_project_folders() {
    let dir = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(dir.path()).unwrap();
    let (project, stranger) = (home.join("project"), home.join("stranger"));
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::create_dir_all(&stranger).unwrap();
    std::fs::write(stranger.join(".git"), format!("gitdir: {}/elsewhere/.git/worktrees/x\n", home.display())).unwrap();
    assert_eq!(trust_target(&project.join("sub"), Some(&project), &home), Some(project.clone()));
    assert_eq!(trust_target(&stranger, Some(&project), &home), None);
    assert_eq!(trust_target(&home, Some(&home), &home), None);
    std::fs::write(stranger.join(".git"), format!("gitdir: {}/.git/worktrees/x\n", project.display())).unwrap();
    assert_eq!(trust_target(&stranger, Some(&project), &home), Some(stranger.clone()));

    let worker = ClaudeCodeWorker::new("claude", home.join("state"), None, Some(&environ(&home))).unwrap();
    assert!(worker.ensure_trust(&project, Some(&project)).is_none());
    let config = home.join(".claude.json");
    std::fs::write(&config, "broken").unwrap();
    assert!(worker.ensure_trust(&project, Some(&project)).is_none());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "broken");
    std::fs::write(&config, r#"{"keep": 1, "projects": {}}"#).unwrap();
    assert!(worker.ensure_trust(&project, Some(&project)).unwrap().contains("trusted"));
    assert!(worker.ensure_trust(&project, Some(&project)).is_none());
    let written: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    assert_eq!(written["keep"], 1);
    assert_eq!(written["projects"][project.to_str().unwrap()]["hasTrustDialogAccepted"], true);
    assert_eq!(attention_for("Do you want to proceed? 1. Yes", "Do you want to proceed? 1. Yes", &[]), None);
}
