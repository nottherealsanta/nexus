//! Daemon client flows shared by the CLI commands (`cli.py`: sessions, turns, questions, approvals).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::client::{CallError, Client, Watch};
use crate::error::{Error, Result};
use crate::render::{BOLD, CYAN, DIM, RED, Renderer, RESET, YELLOW};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn py_resolve_simple(path: &str) -> String {
    let path = nx_base::paths::expand_user(path);
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    if let Ok(real) = std::fs::canonicalize(&absolute) {
        return real.display().to_string();
    }
    let mut existing = absolute.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => tail.push(name.to_os_string()),
            None => break,
        }
        if !existing.pop() {
            break;
        }
    }
    let mut base = std::fs::canonicalize(&existing).unwrap_or(existing);
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base.display().to_string()
}

pub fn resolve_path(raw: &str) -> String {
    py_resolve_simple(raw)
}

/// Cancellable stdin read without a background thread that can steal later input.
pub async fn read_answer(prompt: &str, cancelled: &CancellationToken) -> Option<String> {
    {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{prompt}");
        let _ = out.flush();
    }
    let mut pending: Vec<u8> = Vec::new();
    loop {
        if cancelled.is_cancelled() {
            return None;
        }
        let mut fds = [libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 }];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) };
        if ready < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error();
            if errno == Some(libc::EINTR) {
                continue;
            }
            return None;
        }
        if ready == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            continue;
        }
        let mut byte = [0u8; 1];
        let n = unsafe { libc::read(0, byte.as_mut_ptr().cast(), 1) };
        if n < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error();
            if errno == Some(libc::EINTR) {
                continue;
            }
            return None;
        }
        if n == 0 {
            if pending.is_empty() {
                return None;
            }
            let text = String::from_utf8_lossy(&pending).into_owned();
            return Some(text.trim_end_matches('\r').to_string());
        }
        if byte[0] == b'\n' {
            let text = String::from_utf8_lossy(&pending).into_owned();
            return Some(text.trim_end_matches('\r').to_string());
        }
        pending.push(byte[0]);
    }
}

/// The option ids named by `line` (numbers or ids), or None when it is not a selection.
pub fn option_tokens(line: &str, question: &Value) -> Option<Vec<String>> {
    let options = question.get("options").and_then(Value::as_array)?;
    let mut by_number: HashMap<String, String> = HashMap::new();
    let mut by_id: HashMap<String, String> = HashMap::new();
    for (i, option) in options.iter().enumerate() {
        let id = text(option, "id").to_string();
        by_number.insert((i + 1).to_string(), id.clone());
        by_id.insert(id.clone(), id);
    }
    let tokens: Vec<&str> = line
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    let mut chosen: Vec<String> = Vec::new();
    for token in tokens {
        let option_id = by_number.get(token).or_else(|| by_id.get(token))?;
        if !chosen.contains(option_id) {
            chosen.push(option_id.clone());
        }
    }
    Some(chosen)
}

async fn abandon_question(client: &Client, session_id: &str, renderer: &Renderer) -> std::result::Result<(), CallError> {
    renderer.print(&format!("{YELLOW}no answer submitted; interrupting the turn{RESET}"));
    client.post(&format!("/api/session/{session_id}/interrupt"), &json!({})).await.map(|_| ())
}

/// Show one `question.asked` request and submit the answers through Core.
pub async fn question(
    client: &Client,
    session_id: &str,
    request: &Value,
    renderer: &Renderer,
    cancelled: &CancellationToken,
) -> std::result::Result<(), CallError> {
    renderer.brk();
    renderer.print(&format!(
        "{BOLD}? The agent asks{RESET} {DIM}{} · call {}{RESET}",
        text(request, "id"),
        request.get("call_id").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("-")
    ));
    let mut answers: Vec<Value> = Vec::new();
    let empty = Vec::new();
    let questions = request.get("questions").and_then(Value::as_array).unwrap_or(&empty);
    for question in questions {
        let options = question.get("options").and_then(Value::as_array).unwrap_or(&empty);
        let multiple = question.get("multiple").and_then(Value::as_bool).unwrap_or(false);
        let allow_free = question.get("allow_free_text").and_then(Value::as_bool).unwrap_or(false);
        let how_many = if multiple { "one or more" } else { "one" };
        let free = if allow_free { " or leave blank for free text" } else { "" };
        loop {
            renderer.print(&format!("{BOLD}  {}{RESET}", text(question, "question")));
            for (i, option) in options.iter().enumerate() {
                renderer.print(&format!(
                    "    {}. {} {DIM}(id {}){RESET}",
                    i + 1,
                    text(option, "label"),
                    text(option, "id")
                ));
                if let Some(preview) = option.get("preview").filter(|p| !p.is_null()) {
                    let rendered = match preview {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    for line in rendered.split('\n') {
                        renderer.print(&format!("       {DIM}{line}{RESET}"));
                    }
                }
            }
            let mut selected: Vec<String> = Vec::new();
            let mut answer_text: Option<String> = None;
            if !options.is_empty() {
                let prompt = format!("  select {how_many} (numbers or ids, comma-separated){free} > ");
                let line = read_answer(&prompt, cancelled).await;
                let Some(line) = line else {
                    if !cancelled.is_cancelled() {
                        abandon_question(client, session_id, renderer).await?;
                    }
                    return Ok(());
                };
                let line = line.trim().to_string();
                if !line.is_empty() {
                    let chosen = option_tokens(&line, question).unwrap_or_default();
                    if chosen.is_empty() {
                        if allow_free {
                            answer_text = Some(line);
                        } else {
                            renderer.print(&format!("{RED}  choose an option or its id{RESET}"));
                            continue;
                        }
                    } else if !multiple && chosen.len() > 1 {
                        renderer.print(&format!("{RED}  this question is single-select{RESET}"));
                        continue;
                    } else {
                        selected = chosen;
                    }
                } else if !allow_free {
                    renderer.print(&format!("{RED}  an option is required{RESET}"));
                    continue;
                }
            }
            if allow_free {
                let prompt = if options.is_empty() { "  answer > " } else { "  text (optional) > " };
                let note = read_answer(prompt, cancelled).await;
                let Some(note) = note else {
                    if !cancelled.is_cancelled() {
                        abandon_question(client, session_id, renderer).await?;
                    }
                    return Ok(());
                };
                if !note.trim().is_empty() {
                    answer_text = Some(note.trim().to_string());
                }
            }
            if selected.is_empty() && answer_text.is_none() {
                renderer.print(&format!("{RED}  an answer is required{RESET}"));
                continue;
            }
            let mut answer = Map::new();
            answer.insert("question_id".into(), Value::String(text(question, "id").to_string()));
            answer.insert("selected".into(), Value::Array(selected.iter().cloned().map(Value::String).collect()));
            answer.insert(
                "text".into(),
                answer_text.map_or(Value::Null, Value::String),
            );
            answers.push(Value::Object(answer));
            break;
        }
    }
    if cancelled.is_cancelled() {
        return Ok(());
    }
    let body = json!({"answers": answers});
    match client
        .post(&format!("/api/session/{session_id}/question/{}", text(request, "id")), &body)
        .await
    {
        Ok(_) => Ok(()),
        Err(CallError::Api(exc)) => {
            renderer.print(&format!("{RED}answer rejected: HTTP {}: {}{RESET}", exc.status, exc.message));
            if exc.status == 400 {
                // the CLI could not produce an acceptable answer; do not leave the ask pending
                abandon_question(client, session_id, renderer).await?;
            }
            Ok(())
        }
        Err(other) => Err(other),
    }
}

pub async fn ask(
    client: &Client,
    session_id: &str,
    request: &Value,
    renderer: &Renderer,
    cancelled: &CancellationToken,
) -> std::result::Result<(), CallError> {
    renderer.brk();
    let prompt = format!("  {YELLOW}allow {}? [y/N] {RESET}", text(request, "tool"));
    let answer = read_answer(&prompt, cancelled).await;
    if cancelled.is_cancelled() {
        return Ok(());
    }
    let Some(answer) = answer else {
        abandon_question(client, session_id, renderer).await?;
        return Ok(());
    };
    let lowered = answer.trim().to_lowercase();
    let reply = if lowered == "y" || lowered == "yes" { "allow" } else { "deny" };
    match client
        .post(&format!("/api/session/{session_id}/permission/{}", text(request, "id")), &json!({"reply": reply}))
        .await
    {
        Ok(_) => Ok(()),
        Err(CallError::Api(exc)) => {
            renderer.print(&format!("{RED}approval rejected: HTTP {}: {}{RESET}", exc.status, exc.message));
            Ok(())
        }
        Err(other) => Err(other),
    }
}

/// What `_open_session` reads from the parsed arguments.
#[derive(Clone, Debug, Default)]
pub struct OpenArgs {
    pub session: Option<String>,
    pub workspace: String,
    pub cont: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub yes: bool,
    pub disable: Option<String>,
}

fn session_str<'a>(session: &'a Value, key: &str) -> &'a str {
    session.get(key).and_then(Value::as_str).unwrap_or("")
}

pub async fn open_session(client: &Client, args: &OpenArgs) -> std::result::Result<Value, Error> {
    let mut session;
    if let Some(sid) = args.session.clone().filter(|s| !s.is_empty()) {
        session = client.get(&format!("/api/session/{sid}"), &[]).await.map_err(display_err)?;
        if session.get("archived").and_then(Value::as_bool).unwrap_or(false) {
            let mut root = session.clone();
            while let Some(parent) = root.get("parent_id").and_then(Value::as_str).filter(|p| !p.is_empty()) {
                root = client.get(&format!("/api/session/{parent}"), &[]).await.map_err(display_err)?;
            }
            return Err(Error::expected(format!(
                "session {sid} is archived; unarchive its root tree first: nexus session unarchive {}",
                session_str(&root, "id")
            )));
        }
    } else {
        let project = client
            .post("/api/project", &json!({"path": resolve_path(&args.workspace)}))
            .await
            .map_err(display_err)?;
        let project_id = session_str(&project, "id").to_string();
        let existing = if args.cont {
            client
                .get(
                    "/api/session",
                    &[("project".into(), project_id.clone()), ("archived".into(), "exclude".into())],
                )
                .await
                .map_err(display_err)?
        } else {
            Value::Array(Vec::new())
        };
        let mut body = Map::new();
        body.insert("project".into(), Value::String(project_id));
        body.insert("model".into(), args.model.clone().map_or(Value::Null, Value::String));
        body.insert("effort".into(), args.effort.clone().map_or(Value::Null, Value::String));
        body.insert("agent".into(), args.agent.clone().map_or(Value::Null, Value::String));
        let first = existing.as_array().and_then(|a| a.first()).cloned();
        session = match first {
            Some(found) => found,
            None => client
                .post("/api/session", &Value::Object(body))
                .await
                .map_err(display_err)?,
        };
    }
    let sid = session_str(&session, "id").to_string();
    if let Some(agent) = &args.agent
        && session.get("agent").and_then(Value::as_str) != Some(agent.as_str()) {
            session = client
                .post(&format!("/api/session/{sid}/agent"), &json!({"agent": agent}))
                .await
                .map_err(display_err)?;
        }
    if let Some(model) = &args.model
        && session.get("model").and_then(Value::as_str) != Some(model.as_str()) {
            session = client
                .post(&format!("/api/session/{sid}/model"), &json!({"model": model}))
                .await
                .map_err(display_err)?;
        }
    if let Some(effort) = &args.effort {
        let wanted = if effort.is_empty() { None } else { Some(effort.as_str()) };
        let current = session.get("effort").and_then(Value::as_str).filter(|s| !s.is_empty());
        if current != wanted {
            session = client
                .patch(&format!("/api/session/{sid}"), &json!({"effort": effort}))
                .await
                .map_err(display_err)?;
        }
    }
    if args.yes && session.get("permission").and_then(Value::as_str) != Some("allow") {
        session = client
            .patch(&format!("/api/session/{sid}"), &json!({"permission": "allow"}))
            .await
            .map_err(display_err)?;
    }
    if let Some(disable) = &args.disable {
        let mut disabled: Vec<String> = disable
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        disabled.sort();
        disabled.dedup();
        let current: Vec<String> = session
            .get("disabled_tools")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if current != disabled {
            session = client
                .patch(&format!("/api/session/{sid}"), &json!({"disabled_tools": disabled}))
                .await
                .map_err(display_err)?;
        }
    }
    Ok(session)
}

pub fn display_err(error: CallError) -> Error {
    Error::Expected(error.to_string())
}

struct PendingInput {
    kind: &'static str,
    session_id: String,
    request: Value,
    cancelled: CancellationToken,
}

/// Subscribe, start one turn, then render its tree until every session is idle.
///
/// The subscription is established before `start()` so the busy status, early deltas and a tool call that runs
/// immediately cannot be missed. A network failure while posting is reported as ambiguous and is never retried
/// here. Ctrl-C interrupts the turn (and its children) and abandons a question prompt without submitting an
/// answer.
pub async fn stream_turn<'a>(
    client: &Client,
    session_id: &'a str,
    renderer: &Arc<Renderer>,
    label: &str,
    start: impl FnOnce() -> BoxFuture<'a, std::result::Result<Value, CallError>>,
) -> Result<()> {
    let answering = CancellationToken::new();
    let input_readers: Arc<std::sync::Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<PendingInput>();

    let answer_client = client.clone();
    let answer_renderer = renderer.clone();
    let answer_readers = input_readers.clone();
    let answer_answering = answering.clone();
    let answer_task = tokio::spawn(async move {
        while let Some(request) = input_rx.recv().await {
            if request.cancelled.is_cancelled() {
                continue;
            }
            let result = if request.kind == "question" {
                question(&answer_client, &request.session_id, &request.request, &answer_renderer, &request.cancelled).await
            } else {
                ask(&answer_client, &request.session_id, &request.request, &answer_renderer, &request.cancelled).await
            };
            if let Err(exc) = result {
                answer_renderer.print(&format!("{RED}HTTP error: {exc}{RESET}"));
            }
        }
        let _ = (answer_readers, answer_answering);
    });

    struct Cleanup<'b> {
        answering: &'b CancellationToken,
        input_readers: &'b Arc<std::sync::Mutex<HashMap<String, CancellationToken>>>,
        task: &'b tokio::task::JoinHandle<()>,
    }
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            self.answering.cancel();
            for cancelled in self.input_readers.lock().unwrap_or_else(|e| e.into_inner()).values() {
                cancelled.cancel();
            }
            self.task.abort();
        }
    }
    let _cleanup = Cleanup { answering: &answering, input_readers: &input_readers, task: &answer_task };

    let mut watch = Watch::new(client.clone(), Some(session_id), None);
    watch.next().await.map_err(display_err)?; // server.connected: subscribed before the turn starts
    let started = match start().await {
        Ok(started) => started,
        Err(CallError::Transport(_)) => {
            return Err(Error::expected(format!(
                "{label} request failed (TransportError); it may or may not have started. It was not resubmitted \
                 as a new action; check the session or inspector before retrying."
            )));
        }
        Err(other) => return Err(display_err(other)),
    };
    let mut busy: HashSet<String> = HashSet::new();
    busy.insert(session_id.to_string());
    let target_turn = started
        .get("turn_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut root_started = false;
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut current = session_id.to_string();
    let mut interrupted_once = false;
    loop {
        let sigint = tokio::signal::ctrl_c();
        tokio::pin!(sigint);
        loop {
            let event = tokio::select! {
                _ = &mut sigint => {
                    if !interrupted_once {
                        interrupted_once = true;
                    }
                    answering.cancel();
                    for cancelled in input_readers.lock().unwrap_or_else(|e| e.into_inner()).values() {
                        cancelled.cancel();
                    }
                    let c = client.clone();
                    let sid = session_id.to_string();
                    tokio::spawn(async move {
                        let _ = c.post(&format!("/api/session/{sid}/interrupt"), &json!({})).await;
                    });
                    break;
                }
                next = watch.next() => next.map_err(display_err)?,
            };
            let kind = text(&event, "type").to_string();
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            let sid = event
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(session_id)
                .to_string();
            if kind == "client.resync" {
                let snapshot = data.get("snapshot").cloned().unwrap_or(Value::Null);
                let mut members: HashSet<String> = HashSet::new();
                members.insert(session_id.to_string());
                let sessions = snapshot.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
                loop {
                    let mut descendants: HashSet<String> = HashSet::new();
                    for row in &sessions {
                        let id = row.get("id").and_then(Value::as_str).unwrap_or("");
                        if let Some(parent) = row.get("parent_id").and_then(Value::as_str)
                            && members.contains(parent) && !id.is_empty() {
                                descendants.insert(id.to_string());
                            }
                    }
                    descendants = descendants.difference(&members).cloned().collect();
                    if descendants.is_empty() {
                        break;
                    }
                    members.extend(descendants);
                }
                busy = snapshot
                    .get("running")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|row| row.get("session_id").and_then(Value::as_str))
                            .filter(|s| members.contains(*s))
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let pick = |key: &str| -> Vec<Value> {
                    snapshot
                        .get(key)
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter(|item| {
                                    item.get("session_id")
                                        .and_then(Value::as_str)
                                        .is_some_and(|s| members.contains(s))
                                })
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let approvals = pick("approvals");
                let questions = pick("questions");
                root_started = true; // the snapshot supersedes the missed busy event
                let mut pending: HashSet<String> = HashSet::new();
                for item in approvals.iter().chain(questions.iter()) {
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        pending.insert(id.to_string());
                    }
                }
                {
                    let mut readers = input_readers.lock().unwrap_or_else(|e| e.into_inner());
                    let stale: Vec<String> =
                        readers.keys().filter(|id| !pending.contains(*id)).cloned().collect();
                    for wait_id in stale {
                        if let Some(cancelled) = readers.remove(&wait_id) {
                            cancelled.cancel(); // cancelled while the stream was away
                        }
                    }
                }
                for (label_kind, items) in [("permission", approvals), ("question", questions)] {
                    for item in items {
                        let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_string) else { continue };
                        let mut readers = input_readers.lock().unwrap_or_else(|e| e.into_inner());
                        if readers.contains_key(&id) {
                            continue;
                        }
                        let cancelled = CancellationToken::new();
                        if answering.is_cancelled() {
                            cancelled.cancel();
                        }
                        readers.insert(id, cancelled.clone());
                        drop(readers);
                        let _ = input_tx.send(PendingInput {
                            kind: label_kind,
                            session_id: item.get("session_id").and_then(Value::as_str).unwrap_or(session_id).to_string(),
                            request: item,
                            cancelled,
                        });
                    }
                }
                renderer.brk();
                renderer.print(&format!(
                    "{YELLOW}event stream resynced ({}); rebuilt state at event {}{RESET}",
                    data.get("reason").map(|r| match r {
                        Value::Null => "None".into(),
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    }).unwrap_or_else(|| "None".into()),
                    snapshot.pointer("/watermark/head").map(|h| match h {
                        Value::Null => "None".into(),
                        other => other.to_string(),
                    }).unwrap_or_else(|| "None".into())
                ));
                if busy.is_empty() {
                    renderer.brk();
                    return Ok(());
                }
                continue;
            }
            if sid == session_id && kind == "session.status" && !root_started {
                let status = text(&data, "status");
                let turn_matches = target_turn.is_none()
                    || data.get("turn_id").and_then(Value::as_str) == target_turn.as_deref();
                if status == "busy" && turn_matches {
                    root_started = true;
                } else {
                    continue; // a previous turn may finish between subscription and the POST
                }
            }
            if kind == "session.created" && data.get("parent_id").and_then(Value::as_str).is_some_and(|p| !p.is_empty()) {
                labels.insert(
                    sid.clone(),
                    format!(
                        "child {sid} · agent {} · {}",
                        text(&data, "agent"),
                        text(&data, "model")
                    ),
                );
            }
            if sid != current && !matches!(kind.as_str(), "session.status" | "session.created" | "session.updated") {
                renderer.brk();
                let header = if sid != session_id {
                    labels.get(&sid).cloned().unwrap_or_else(|| sid.clone())
                } else {
                    "back to the parent session".to_string()
                };
                renderer.print(&format!("{CYAN}── {header} ──{RESET}"));
                current = sid.clone();
            }
            if kind == "permission.asked" || kind == "question.asked" {
                let id = text(&data, "id").to_string();
                let cancelled = CancellationToken::new();
                if answering.is_cancelled() {
                    cancelled.cancel();
                }
                input_readers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, cancelled.clone());
                let _ = input_tx.send(PendingInput {
                    kind: if kind == "question.asked" { "question" } else { "permission" },
                    session_id: sid.clone(),
                    request: data.clone(),
                    cancelled,
                });
                continue;
            }
            if kind == "question.replied" || kind == "permission.replied" {
                let id = text(&data, "id");
                if let Some(cancelled) =
                    input_readers.lock().unwrap_or_else(|e| e.into_inner()).remove(id)
                {
                    cancelled.cancel();
                }
            }
            if kind == "session.notified" {
                renderer.brk();
                renderer.print(&format!(
                    "{CYAN}↩ child {} finished; its answer goes to the parent{RESET}",
                    text(&data, "from")
                ));
                continue;
            }
            renderer.event(&event);
            if kind == "session.status" {
                if text(&data, "status") == "busy" {
                    busy.insert(sid.clone());
                } else {
                    busy.remove(&sid);
                }
                if busy.is_empty() {
                    renderer.brk();
                    return Ok(());
                }
            }
        }
    }
}

/// Prompt, then render the events of this session and its children.
pub async fn send(client: &Client, session_id: &str, text: &str, renderer: &Arc<Renderer>) -> Result<()> {
    let key = Client::new_idempotency_key();
    let c = client.clone();
    let sid = session_id.to_string();
    let body = text.to_string();
    stream_turn(client, session_id, renderer, "prompt", move || {
        Box::pin(async move {
            c.call(
                "POST",
                &format!("/api/session/{sid}/prompt"),
                Some(&json!({"text": body})),
                Some(&key),
                &[],
            )
            .await
        })
    })
    .await
}

/// Continue from the stored context; the daemon adds no user message.
pub async fn continue_turn(client: &Client, session_id: &str, renderer: &Arc<Renderer>) -> Result<()> {
    let key = Client::new_idempotency_key();
    let c = client.clone();
    let sid = session_id.to_string();
    stream_turn(client, session_id, renderer, "continuation", move || {
        Box::pin(async move {
            c.call(
                "POST",
                &format!("/api/session/{sid}/continue"),
                Some(&json!({})),
                Some(&key),
                &[],
            )
            .await
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_tokens_accepts_numbers_and_ids() {
        let question = json!({"options": [{"id": "alpha"}, {"id": "beta"}, {"id": "gamma"}]});
        assert_eq!(option_tokens("1, 3", &question), Some(vec!["alpha".into(), "gamma".into()]));
        assert_eq!(option_tokens("beta alpha beta", &question), Some(vec!["beta".into(), "alpha".into()]));
        assert_eq!(option_tokens("nope", &question), None);
        assert_eq!(option_tokens("", &question), Some(Vec::new()));
    }

    #[test]
    fn resolve_path_makes_absolute_and_expands_user() {
        let _env = crate::test_support::lock(); // other tests change HOME
        let resolved = resolve_path(".");
        assert!(resolved.starts_with('/'));
        let home = resolve_path("~");
        let expected = std::fs::canonicalize(nx_base::paths::user_home())
            .unwrap_or_else(|_| nx_base::paths::user_home());
        assert_eq!(home, expected.display().to_string());
    }
}
