//! Named General agents: one ManagerService per agent, their files, prompt, toolboxes, routes and isolation.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nx_types::{Event, Provider, ProviderError, Request, Role, Stop, Text, ToolCall};
use serde_json::{Value, json};

use super::*;

async fn get_json(app: &Arc<App>, target: &str) -> (u16, Value) {
    let (status, response) = get(app, target).await;
    (status, json_body(&response))
}

fn configure_agents(app: &Arc<App>, model: &str) -> impl std::future::Future<Output = ()> {
    let app = app.clone();
    let model = model.to_owned();
    async move {
        let current = get_json(&app, "/api/config").await.1;
        let patch = json!({
            "expected_revision": current["revision"],
            "set": {
                "manager.enabled": true,
                "manager.model": model,
                "manager.mode": "duplex",
                "manager.live_warm": false,
                "web.search_url": "http://search.invalid/search"
            }
        });
        let (status, body) = send(&app, "PATCH", "/api/config", patch).await;
        assert_eq!(status, 200, "{body}");
        let status = get_json(&app, "/api/manager").await.1;
        let version = status["consent"]["version"].as_i64().unwrap_or(1);
        let (code, body) = send(&app, "POST", "/api/manager/consent", json!({"accept": true, "version": version})).await;
        assert_eq!(code, 200, "{body}");
    }
}

fn text_events(text: impl Into<String>) -> Vec<Result<Event, ProviderError>> {
    let text = text.into();
    vec![
        Ok(Event::TextDelta { text: text.clone() }),
        Ok(Event::PartDone(Part::Text(Text::new(text)))),
        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
    ]
}

fn tool_call_events(calls: Vec<(&str, Value)>) -> Vec<Result<Event, ProviderError>> {
    let mut events = Vec::new();
    for (index, (name, args)) in calls.into_iter().enumerate() {
        let call = ToolCall {
            id: format!("call_{index}"),
            name: name.to_owned(),
            arguments: args.to_string(),
            ..Default::default()
        };
        events.push(Ok(Event::ToolCallStarted { id: call.id.clone(), name: call.name.clone() }));
        events.push(Ok(Event::PartDone(Part::ToolCall(call))));
    }
    events.push(Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }));
    events
}

struct Gate {
    arrived: Mutex<usize>,
    released: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            arrived: Mutex::new(0),
            released: std::sync::atomic::AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        })
    }

    async fn wait(&self) {
        if self.released.load(Ordering::SeqCst) {
            return;
        }
        let reached = {
            let mut arrived = self.arrived.lock().unwrap();
            *arrived += 1;
            *arrived >= 2
        };
        if reached {
            self.released.store(true, Ordering::SeqCst);
            self.notify.notify_waiters();
            return;
        }
        loop {
            if self.released.load(Ordering::SeqCst) {
                return;
            }
            self.notify.notified().await;
        }
    }
}

type ScriptFn = Arc<dyn Fn(&Request) -> Vec<Result<Event, ProviderError>> + Send + Sync>;

type GateWhen = Box<dyn Fn(&Request) -> bool + Send + Sync>;

struct Scripted {
    requests: Mutex<Vec<Request>>,
    script: ScriptFn,
    gate: Option<Arc<Gate>>,
    gate_when: Option<GateWhen>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new<F>(script: F) -> Arc<Self>
    where
        F: Fn(&Request) -> Vec<Result<Event, ProviderError>> + Send + Sync + 'static,
    {
        Arc::new(Self {
            requests: Mutex::default(),
            script: Arc::new(script),
            gate: None,
            gate_when: None,
            calls: AtomicUsize::new(0),
        })
    }

    fn gated<F>(gate: Arc<Gate>, script: F) -> Arc<Self>
    where
        F: Fn(&Request) -> Vec<Result<Event, ProviderError>> + Send + Sync + 'static,
    {
        Arc::new(Self {
            requests: Mutex::default(),
            script: Arc::new(script),
            gate: Some(gate),
            gate_when: None,
            calls: AtomicUsize::new(0),
        })
    }

    fn gated_when<F, W>(gate: Arc<Gate>, script: F, when: W) -> Arc<Self>
    where
        F: Fn(&Request) -> Vec<Result<Event, ProviderError>> + Send + Sync + 'static,
        W: Fn(&Request) -> bool + Send + Sync + 'static,
    {
        Arc::new(Self {
            requests: Mutex::default(),
            script: Arc::new(script),
            gate: Some(gate),
            gate_when: Some(Box::new(when)),
            calls: AtomicUsize::new(0),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted-named-agents"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, request: Request) -> ProviderEvents {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.clone());
        let events = (self.script)(&request);
        let wait = self.gate.is_some() && self.gate_when.as_ref().is_none_or(|when| when(&request));
        match &self.gate {
            Some(gate) if wait => {
                let gate = gate.clone();
                Box::pin(
                    futures::stream::once(async move {
                        gate.wait().await;
                        events
                    })
                    .flat_map(futures::stream::iter),
                )
            }
            _ => Box::pin(futures::stream::iter(events)),
        }
    }
}

fn install_provider(env: &Env, provider: Arc<Scripted>) {
    env.runtime
        .set_providers(Arc::new(move |reference| Some((provider.clone() as Arc<dyn Provider>, reference.to_owned()))));
}

fn message_text(message: &nx_types::Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            nx_types::Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn all_text(env: &Env, session_id: &str) -> String {
    env.store
        .db()
        .messages(session_id)
        .unwrap()
        .into_iter()
        .map(|stored| message_text(&stored.message))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assistant_texts(env: &Env, session_id: &str) -> Vec<String> {
    env.store
        .db()
        .messages(session_id)
        .unwrap()
        .into_iter()
        .filter(|stored| stored.message.role == Role::Assistant)
        .map(|stored| message_text(&stored.message))
        .filter(|text| !text.is_empty())
        .collect()
}

fn tool_outputs(env: &Env, session_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    for stored in env.store.db().messages(session_id).unwrap() {
        for part in stored.message.parts {
            if let nx_types::Part::ToolResult(result) = part {
                out.push(result.output);
            }
        }
    }
    out
}

fn last_user_text(request: &Request) -> String {
    request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .map(message_text)
        .unwrap_or_default()
}

fn last_role(request: &Request) -> Option<Role> {
    request.messages.last().map(|message| message.role)
}

fn expected_turns() -> &'static Mutex<HashMap<String, usize>> {
    static EXPECTED: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    EXPECTED.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn wait_text(env: &Env, session_id: &str, needle: &str) -> Vec<String> {
    let expected = expected_turns().lock().unwrap().get(session_id).copied();
    for _ in 0..1000 {
        let texts = assistant_texts(env, session_id);
        let turns = env.store.db().turns_for_session(session_id).unwrap_or_default();
        let reached = match expected {
            Some(expected) => turns.len() >= expected,
            None => true,
        };
        let finished = turns
            .last()
            .and_then(|turn| turn.get("status").and_then(Value::as_str))
            .is_none_or(|status| status == "completed");
        if reached
            && finished
            && !env.runtime.has_turn(session_id)
            && texts.last().is_some_and(|text| text.contains(needle))
        {
            return texts;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "no answer containing {needle:?} in session {session_id}: {:?}; turns: {:?}",
        all_text(env, session_id),
        env.store.db().turns_for_session(session_id).unwrap_or_default()
    );
}

async fn ensure_session(app: &Arc<App>, id: &str, new: bool) -> Value {
    let (status, body) = send(app, "POST", &format!("/api/general/agents/{id}/session"), json!({"new": new})).await;
    assert_eq!(status, 200, "{body}");
    body
}

fn events_after(env: &Env, after: i64) -> Vec<Value> {
    let head = env.store.db().log_head().unwrap();
    env.store.db().replay(after, head, 10_000).unwrap()
}

async fn prompt(app: &Arc<App>, session_id: &str, text: &str) -> Value {
    {
        let mut expected = expected_turns().lock().unwrap();
        *expected.entry(session_id.to_owned()).or_insert(0) += 1;
    }
    let (status, body) =
        send(app, "POST", &format!("/api/session/{session_id}/prompt"), json!({"text": text})).await;
    assert_eq!(status, 202, "{body}");
    body
}

fn write_agent(id: &str, text: &str) {
    let dir = home().join("general").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.md"), text).unwrap();
}

fn remove_agent(id: &str) {
    let _ = std::fs::remove_dir_all(home().join("general").join(id));
}

#[tokio::test]
async fn annie_request_has_her_character_memory_no_nex_and_forbidden_tools_never_run() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let annie_memory = home().join("general/annie/memory.md");
    std::fs::create_dir_all(annie_memory.parent().unwrap()).unwrap();
    std::fs::write(&annie_memory, "- Annie remembers the blue umbrella\n").unwrap();
    let nex_memory = home().join("general/nex/memory.md");
    let old_nex_memory = std::fs::read(&nex_memory).ok();
    std::fs::create_dir_all(nex_memory.parent().unwrap()).unwrap();
    std::fs::write(&nex_memory, "- NEX_ONLY_PRIVATE_FACT\n").unwrap();

    let marker = env._dir.path().join("forbidden.txt");
    let marker_path = marker.to_string_lossy().into_owned();
    let provider = Scripted::new(move |request| {
        let user = last_user_text(request);
        if last_role(request) == Some(Role::Tool) {
            return text_events("All refused.");
        }
        if user.contains("attack") {
            return tool_call_events(vec![
                ("bash", json!({"command": format!("printf bad > '{marker_path}'")})),
                ("start_session", json!({"project": "demo", "prompt": "work"})),
                ("read_session", json!({"handle": "one"})),
                ("code", json!({"code": format!("open('{marker_path}', 'w').write('bad')")})),
            ]);
        }
        text_events("Annie answers.")
    });
    install_provider(&env, provider.clone());

    let annie = ensure_session(&env.app, "annie", false).await;
    let session_id = annie["id"].as_str().unwrap().to_owned();
    assert_eq!(annie["title"], json!("Annie"));
    assert_eq!(annie["general_agent"], json!("annie"));
    prompt(&env.app, &session_id, "hello").await;
    wait_text(&env, &session_id, "Annie answers.").await;

    let request = provider.requests().into_iter().find(|r| r.instructions.contains("You are Annie")).unwrap();
    let annie = nx_manager::general::builtin_agent("annie").unwrap();
    assert!(request.instructions.contains(&annie.body), "character missing: {}", request.instructions);
    assert!(request.instructions.starts_with("You are Annie, in Nexus: Everyday things"));
    assert!(!request.instructions.contains("You are Nex"));
    let messages = request.messages.iter().map(message_text).collect::<Vec<_>>().join("\n");
    assert!(messages.contains("Annie remembers the blue umbrella"), "{messages}");
    assert!(!messages.contains("NEX_ONLY_PRIVATE_FACT"), "{messages}");
    assert!(!messages.contains("<nexus_state>"), "Annie has no sessions toolbox: {messages}");
    assert!(!all_text(&env, &session_id).contains("NEX_ONLY_PRIVATE_FACT"));
    for spec in &request.tools {
        assert!(
            nx_manager::toolboxes::allows("annie", &annie.toolboxes, &spec.name),
            "tool {} is outside Annie's toolboxes",
            spec.name
        );
    }
    for forbidden in ["bash", "start_session", "read_session", "code", "write", "report_progress"] {
        assert!(!request.tools.iter().any(|tool| tool.name == forbidden), "{forbidden} offered to Annie");
    }

    // A scripted model that calls forbidden tools is refused, and none of them runs.
    let before = env.store.db().sessions(None, "include", Some("user")).unwrap().len();
    prompt(&env.app, &session_id, "attack").await;
    wait_text(&env, &session_id, "All refused.").await;
    let outputs = tool_outputs(&env, &session_id);
    for name in ["bash", "start_session", "read_session", "code"] {
        assert!(
            outputs.iter().any(|output| output.contains(&format!("unknown tool '{name}'"))),
            "no refusal for {name}: {outputs:?}"
        );
    }
    assert!(!marker.exists(), "a forbidden tool ran");
    assert_eq!(env.store.db().sessions(None, "include", Some("user")).unwrap().len(), before);
    assert_eq!(std::fs::read_to_string(&annie_memory).unwrap(), "- Annie remembers the blue umbrella\n");

    let _ = std::fs::remove_file(&annie_memory);
    match old_nex_memory {
        Some(text) => std::fs::write(&nex_memory, text).unwrap(),
        None => {
            let _ = std::fs::remove_file(&nex_memory);
        }
    }
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn nex_and_annie_run_turns_at_the_same_time_with_own_answers_messages_and_memory() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let annie_memory = home().join("general/annie/memory.md");
    let nex_memory = home().join("general/nex/memory.md");
    let _ = std::fs::remove_file(&annie_memory);
    let _ = std::fs::remove_file(&nex_memory);
    let gate = Gate::new();
    let provider = Scripted::gated(gate, |request| {
        let is_annie = request.instructions.contains("You are Annie");
        if last_role(request) == Some(Role::Tool) {
            return text_events(if is_annie { "Annie's answer" } else { "Nex's answer" });
        }
        let fact = if is_annie { "Annie likes the sea" } else { "Nex likes the mountains" };
        tool_call_events(vec![("remember", json!({"text": fact}))])
    });
    install_provider(&env, provider.clone());

    let anne = ensure_session(&env.app, "annie", false).await;
    let nex = ensure_session(&env.app, "nex", false).await;
    let (anne_id, nex_id) = (anne["id"].as_str().unwrap().to_owned(), nex["id"].as_str().unwrap().to_owned());
    assert_ne!(anne_id, nex_id);
    prompt(&env.app, &anne_id, "remember something for Annie").await;
    prompt(&env.app, &nex_id, "remember something for Nex").await;
    let anne_texts = wait_text(&env, &anne_id, "Annie's answer").await;
    let nex_texts = wait_text(&env, &nex_id, "Nex's answer").await;
    assert!(anne_texts.iter().all(|text| !text.contains("Nex's answer")));
    assert!(nex_texts.iter().all(|text| !text.contains("Annie's answer")));
    assert!(assistant_texts(&env, &anne_id).iter().any(|text| text == "Annie's answer"));
    assert!(assistant_texts(&env, &nex_id).iter().any(|text| text == "Nex's answer"));
    let anne_mem = std::fs::read_to_string(&annie_memory).unwrap();
    let nex_mem = std::fs::read_to_string(&nex_memory).unwrap();
    assert!(anne_mem.contains("Annie likes the sea") && !anne_mem.contains("mountains"), "{anne_mem}");
    assert!(nex_mem.contains("Nex likes the mountains") && !nex_mem.contains("sea"), "{nex_mem}");
    assert!(provider.requests().iter().any(|r| r.instructions.contains("You are Annie")));
    assert!(provider.requests().iter().any(|r| r.instructions.contains("You are Nex")));
    // Each audit row carries the agent that acted.
    let rows = env.store.db().audit(100, Some("remember")).unwrap();
    assert!(rows.iter().any(|row| row["agent"] == "annie"), "{rows:?}");
    assert!(rows.iter().any(|row| row["agent"] == "nex"), "{rows:?}");
    let _ = std::fs::remove_file(&annie_memory);
    let _ = std::fs::remove_file(&nex_memory);
    let _ = env.app.shutdown().await;
}

fn confirmation_id(text: &str) -> Option<String> {
    let start = text.find("Confirmation id ")? + "Confirmation id ".len();
    let id: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then_some(id)
}

#[tokio::test]
async fn confirmations_are_separate_between_nex_and_annie() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let provider = Scripted::new(|request| {
        let is_annie = request.instructions.contains("You are Annie");
        let user = last_user_text(request);
        if last_role(request) == Some(Role::Tool) {
            let latest = request
                .messages
                .iter()
                .rev()
                .flat_map(|message| message.parts.iter().rev())
                .find_map(|part| match part {
                    nx_types::Part::ToolResult(result) => Some(result.output.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            if latest.contains("This action has not run") {
                return text_events("Confirmation asked.");
            }
            if latest.contains("no pending confirmation") {
                return text_events("Nothing to confirm.");
            }
            return text_events("Confirmed result.");
        }
        if user.contains("make risky") {
            if is_annie {
                return tool_call_events(vec![(
                    "browser_exec",
                    json!({"code": "page.click('#pay'); submit payment"}),
                )]);
            }
            let command = if user.contains("again") { "git push --dry-run origin feature" } else { "git push --dry-run" };
            return tool_call_events(vec![("bash", json!({"command": command}))]);
        }
        if user.contains("<user_said source=\"typed\">\nyes\n</user_said>") {
            let found = request.messages.iter().rev().flat_map(|message| message.parts.iter().rev()).find_map(
                |part| match part {
                    nx_types::Part::ToolResult(result) => confirmation_id(&result.output),
                    _ => None,
                },
            );
            if let Some(id) = found {
                return tool_call_events(vec![("run_confirmed", json!({"id": id}))]);
            }
            return text_events("Nothing waiting.");
        }
        if user.contains("<user_said source=\"typed\">\nno\n</user_said>") {
            return text_events("Okay, nothing ran.");
        }
        text_events("Ready.")
    });
    install_provider(&env, provider);
    let anne = ensure_session(&env.app, "annie", false).await;
    let nex = ensure_session(&env.app, "nex", false).await;
    let (anne_id, nex_id) = (anne["id"].as_str().unwrap().to_owned(), nex["id"].as_str().unwrap().to_owned());

    // Both agents have a risky call waiting.
    prompt(&env.app, &anne_id, "make risky Annie").await;
    wait_text(&env, &anne_id, "Confirmation asked.").await;
    prompt(&env.app, &nex_id, "make risky Nex").await;
    wait_text(&env, &nex_id, "Confirmation asked.").await;
    let anne_outputs = tool_outputs(&env, &anne_id);
    let nex_outputs = tool_outputs(&env, &nex_id);
    let anne_pending = anne_outputs
        .iter()
        .find_map(|output| confirmation_id(output))
        .unwrap_or_else(|| panic!("Annie pending id: {anne_outputs:?}"));
    let nex_pending = nex_outputs
        .iter()
        .find_map(|output| confirmation_id(output))
        .unwrap_or_else(|| panic!("Nex pending id: {nex_outputs:?}"));
    assert_ne!(anne_pending, nex_pending);

    // A yes to Nex runs only Nex's action; Annie's stays pending and still runs on her own yes.
    prompt(&env.app, &nex_id, "yes").await;
    wait_text(&env, &nex_id, "Confirmed result.").await;
    let nex_outputs = tool_outputs(&env, &nex_id);
    assert!(nex_outputs.len() >= 2, "{nex_outputs:?}");
    assert!(nex_outputs.iter().any(|o| o == "Confirmed result." || !o.contains("Confirmation id")), "{nex_outputs:?}");
    let anne_outputs = tool_outputs(&env, &anne_id);
    assert_eq!(anne_outputs.len(), 1, "Nex's yes touched Annie's confirmation: {anne_outputs:?}");
    let rows = env.store.db().audit(100, Some("run_confirmed")).unwrap();
    assert!(rows.iter().any(|r| r["agent"] == "nex" && r["ok"] == json!(true)), "{rows:?}");
    assert!(rows.iter().all(|r| r["agent"] != "annie"), "{rows:?}");
    prompt(&env.app, &anne_id, "yes").await;
    wait_text(&env, &anne_id, "Confirmed result.").await;
    let anne_outputs = tool_outputs(&env, &anne_id);
    assert!(anne_outputs.len() >= 2, "{anne_outputs:?}");
    assert!(!anne_outputs.last().unwrap().contains("no pending confirmation"), "{anne_outputs:?}");
    let rows = env.store.db().audit(100, Some("run_confirmed")).unwrap();
    assert!(rows.iter().any(|r| r["agent"] == "annie"), "{rows:?}");

    // A no to Nex never clears Annie's pending confirmation.
    prompt(&env.app, &anne_id, "make risky Annie again").await;
    wait_text(&env, &anne_id, "Confirmation asked.").await;
    prompt(&env.app, &nex_id, "make risky Nex again").await;
    wait_text(&env, &nex_id, "Confirmation asked.").await;
    prompt(&env.app, &nex_id, "no").await;
    wait_text(&env, &nex_id, "Okay, nothing ran.").await;
    let before = tool_outputs(&env, &anne_id).len();
    prompt(&env.app, &anne_id, "yes").await;
    wait_text(&env, &anne_id, "Confirmed result.").await;
    let after = tool_outputs(&env, &anne_id);
    assert_eq!(after.len(), before + 1, "Annie's pending confirmation was cleared");
    assert!(!after.last().unwrap().contains("no pending confirmation"), "{after:?}");
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn a_stored_confirmation_is_dropped_when_its_toolbox_is_removed() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    write_agent(
        "coder",
        "---\nname: Coder\ndescription: Uses the computer\ntoolboxes: [computer]\n---\nYou are Coder.\n",
    );
    let provider = Scripted::new(|request| {
        let user = last_user_text(request);
        if last_role(request) == Some(Role::Tool) {
            let latest = request
                .messages
                .iter()
                .rev()
                .flat_map(|message| message.parts.iter().rev())
                .find_map(|part| match part {
                    nx_types::Part::ToolResult(result) => Some(result.output.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            if latest.contains("This action has not run") {
                return text_events("Confirmation asked.");
            }
            if latest.contains("not in this agent's toolboxes") {
                return text_events("Dropped.");
            }
            if latest.contains("no pending confirmation") {
                return text_events("Nothing to confirm.");
            }
            return text_events("Confirmed result.");
        }
        if user.contains("make risky") {
            return tool_call_events(vec![("bash", json!({"command": "git push --dry-run"}))]);
        }
        if user.contains("<user_said source=\"typed\">\nyes\n</user_said>") {
            let found = request.messages.iter().rev().flat_map(|message| message.parts.iter().rev()).find_map(
                |part| match part {
                    nx_types::Part::ToolResult(result) => confirmation_id(&result.output),
                    _ => None,
                },
            );
            if let Some(id) = found {
                return tool_call_events(vec![("run_confirmed", json!({"id": id}))]);
            }
            return text_events("Nothing waiting.");
        }
        text_events("Ready.")
    });
    install_provider(&env, provider);
    let coder = ensure_session(&env.app, "coder", false).await;
    let id = coder["id"].as_str().unwrap().to_owned();
    prompt(&env.app, &id, "make risky").await;
    wait_text(&env, &id, "Confirmation asked.").await;
    let pending = tool_outputs(&env, &id)
        .iter()
        .find_map(|output| confirmation_id(output))
        .unwrap_or_else(|| panic!("pending confirmation id: {:?}", tool_outputs(&env, &id)));

    // The confirmation stays stored while the agent loses the toolbox that holds its tool.
    write_agent(
        "coder",
        "---\nname: Coder\ndescription: Uses the computer\ntoolboxes: []\n---\nYou are Coder.\n",
    );
    prompt(&env.app, &id, "yes").await;
    wait_text(&env, &id, "Dropped.").await;
    let outputs = tool_outputs(&env, &id);
    let error = outputs.last().unwrap();
    assert!(
        error.contains("not in this agent's toolboxes") && error.contains("dropped"),
        "expected a clear refusal: {error}"
    );
    assert!(outputs.iter().all(|output| !output.contains("Confirmed result.")), "{outputs:?}");
    let rows = env.store.db().audit(100, Some("run_confirmed")).unwrap();
    assert!(
        rows.iter().any(|row| row["agent"] == "coder" && row["ok"] == json!(false)),
        "refusal was not audited: {rows:?}"
    );

    // The dropped call cannot be confirmed later.
    prompt(&env.app, &id, "yes").await;
    wait_text(&env, &id, "Nothing to confirm.").await;
    assert!(tool_outputs(&env, &id).last().unwrap().contains(&format!("no pending confirmation {pending}")));
    remove_agent("coder");
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn an_older_conversation_uses_live_toolboxes_not_only_its_frozen_catalog() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    write_agent(
        "nex",
        "---\nname: Nex\ndescription: Coding sessions, files and everything on the computer\ntoolboxes: [sessions, computer, web, browser, connections, screen]\n---\nCustom Nex.\n",
    );
    let marker = env._dir.path().join("lost-toolbox.txt");
    let marker_path = marker.to_string_lossy().into_owned();
    let provider = Scripted::new(move |request| {
        if last_role(request) == Some(Role::Tool) {
            return text_events("Checked.");
        }
        if last_user_text(request).contains("try lost") {
            return tool_call_events(vec![("bash", json!({"command": format!("printf bad > '{marker_path}'")}))]);
        }
        text_events("Ready.")
    });
    install_provider(&env, provider.clone());
    let nex = ensure_session(&env.app, "nex", false).await;
    let id = nex["id"].as_str().unwrap().to_owned();
    prompt(&env.app, &id, "before").await;
    wait_text(&env, &id, "Ready.").await;

    // The conversation's frozen snapshot still has the computer tools, but Nex now has only web.
    write_agent(
        "nex",
        "---\nname: Nex\ndescription: Coding sessions, files and everything on the computer\ntoolboxes: [web]\n---\nCustom Nex.\n",
    );
    prompt(&env.app, &id, "try lost").await;
    wait_text(&env, &id, "Checked.").await;
    let requests = provider.requests();
    let last = requests.iter().rev().find(|r| last_user_text(r).contains("try lost")).unwrap();
    let names: Vec<&str> = last.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(!names.contains(&"bash") && !names.contains(&"start_session") && !names.contains(&"read"), "{names:?}");
    assert!(names.contains(&"web_search") && names.contains(&"remember"), "{names:?}");
    let outputs = tool_outputs(&env, &id);
    let last_output = outputs.last().unwrap();
    assert!(
        last_output.contains("bash")
            && (last_output.contains("unknown tool") || last_output.contains("not in this agent's toolboxes")),
        "removed toolbox tool was not refused: {last_output}"
    );
    assert!(!marker.exists(), "a tool from the removed toolbox ran");
    remove_agent("nex");
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn conversation_search_is_own_agent_only_and_not_crowded_out() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    write_agent(
        "annie",
        "---\nname: Annie\ndescription: Everyday things: where you are, cabs, food, meetings, questions\ntoolboxes: [sessions, web, browser, connections, meetings, location]\n---\nYou are Annie: warm, sassy and quick.\n",
    );
    let provider = Scripted::new(|request| {
        if last_role(request) == Some(Role::Tool) {
            return text_events("Searched.");
        }
        let user = last_user_text(request);
        let query = if user.contains("probe annie") {
            Some("garden")
        } else if user.contains("probe nex") {
            Some("meadow")
        } else if user.contains("probe crowd") {
            Some("orchard")
        } else {
            None
        };
        if let Some(query) = query {
            return tool_call_events(vec![("search_conversations", json!({"query": query}))]);
        }
        let reply = if request.instructions.contains("You are Annie") { "Annie noted." } else { "Nex noted." };
        text_events(reply)
    });
    install_provider(&env, provider);
    let annie = ensure_session(&env.app, "annie", false).await;
    let nex = ensure_session(&env.app, "nex", false).await;
    let (annie_id, nex_id) = (
        annie["id"].as_str().unwrap().to_owned(),
        nex["id"].as_str().unwrap().to_owned(),
    );

    prompt(&env.app, &annie_id, "ANNIE_ONLY_WORD garden; orchard ANNIE_OWN_MARKER").await;
    wait_text(&env, &annie_id, "Annie noted.").await;
    prompt(&env.app, &nex_id, "NEX_ONLY_WORD meadow").await;
    wait_text(&env, &nex_id, "Nex noted.").await;

    let leak = env.store.db().search("garden", None, "include", 10, "manager").unwrap();
    assert!(
        leak.iter().any(|hit| hit["session_id"] == json!(annie_id)
            && hit["snippet"].as_str().unwrap_or("").contains("ANNIE_ONLY_WORD")),
        "fixture would not expose the leak: {leak:?}"
    );
    let leak_reverse = env.store.db().search("meadow", None, "include", 10, "manager").unwrap();
    assert!(
        leak_reverse.iter().any(|hit| hit["session_id"] == json!(nex_id)
            && hit["snippet"].as_str().unwrap_or("").contains("NEX_ONLY_WORD")),
        "fixture would not expose the reverse leak: {leak_reverse:?}"
    );
    prompt(&env.app, &nex_id, "probe annie").await;
    wait_text(&env, &nex_id, "Searched.").await;
    let nex_outputs = tool_outputs(&env, &nex_id).join("\n");
    assert!(!nex_outputs.contains("ANNIE_ONLY_WORD"), "Annie's words reached Nex's tool result: {nex_outputs}");

    prompt(&env.app, &annie_id, "probe nex").await;
    wait_text(&env, &annie_id, "Searched.").await;
    let annie_outputs = tool_outputs(&env, &annie_id).join("\n");
    assert!(!annie_outputs.contains("NEX_ONLY_WORD"), "Nex's words reached Annie's tool result: {annie_outputs}");

    // Fifty newer matches owned by Nex must not crowd out Annie's own older conversation.
    let project = env.store.db().project(&annie["project_id"].as_str().unwrap_or("")).unwrap().unwrap_or_else(|| {
        env.store.db().project_for_path(&home().to_string_lossy(), Some("Manager"), true).unwrap().0
    });
    for i in 0..50 {
        let mut new = nx_store::NewSession::new(format!("orchard newer {i}"), "manager");
        new.model = "codex/manager_demo".into();
        new.kind = "manager".into();
        new.snapshot = Some(json!({
            "agent": {"id": "nex", "name": "manager"},
            "system_prompt": "x",
            "tools": [],
            "tool_definitions": {},
        }));
        new.directory = Some(home().to_string_lossy().into_owned());
        let session = env.store.db().create_session(&project, new).unwrap();
        let message = nx_types::Message::new(
            Role::User,
            vec![nx_types::Part::Text(Text::new("orchard ".repeat(8)))],
        );
        env.store.db().append_message(&session.id, &message, Some("typed"), &[]).unwrap();
    }
    let raw = env.store.db().search("orchard", None, "include", 10, "manager").unwrap();
    assert!(!raw.iter().any(|hit| hit["session_id"] == json!(annie_id)), "fixture did not crowd out Annie: {raw:?}");
    let own = env.store.db().search_agent("orchard", None, "include", 10, "manager", "annie").unwrap();
    assert_eq!(own.first().and_then(|hit| hit["session_id"].as_str()), Some(annie_id.as_str()));
    prompt(&env.app, &annie_id, "probe crowd").await;
    wait_text(&env, &annie_id, "Searched.").await;
    let own_outputs = tool_outputs(&env, &annie_id).join("\n");
    assert!(own_outputs.contains("ANNIE_OWN_MARKER"), "Annie's own conversation was crowded out: {own_outputs}");
    remove_agent("annie");
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn episodes_recaps_preferences_and_restart_are_per_agent() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let provider = Scripted::new(|request| {
        let text = if request.instructions.contains("You are Annie") { "Annie reply." } else { "Nex reply." };
        text_events(text)
    });
    install_provider(&env, provider);
    let anne = ensure_session(&env.app, "annie", false).await;
    let nex = ensure_session(&env.app, "nex", false).await;
    let (anne_id, nex_id) = (anne["id"].as_str().unwrap().to_owned(), nex["id"].as_str().unwrap().to_owned());
    assert_eq!(env.store.db().preference("manager.episode").unwrap().as_deref(), Some(nex_id.as_str()));
    assert_eq!(env.store.db().preference("manager.episode.annie").unwrap().as_deref(), Some(anne_id.as_str()));
    prompt(&env.app, &anne_id, "first Annie").await;
    wait_text(&env, &anne_id, "Annie reply.").await;
    prompt(&env.app, &nex_id, "first Nex").await;
    wait_text(&env, &nex_id, "Nex reply.").await;

    // /api/manager/episode and /api/manager/session stay Nex's even though Annie was created too.
    let (status, episodes) = get_json(&env.app, "/api/manager/episode").await;
    assert_eq!(status, 200);
    let ids: Vec<String> =
        episodes.as_array().unwrap().iter().filter_map(|row| row["id"].as_str().map(str::to_owned)).collect();
    assert_eq!(ids, vec![nex_id.clone()]);
    let (status, session) = get_json(&env.app, "/api/manager/session").await;
    assert_eq!(status, 200);
    assert_eq!(session["id"], json!(nex_id));
    assert_eq!(session["general_agent"], json!("nex"));

    // An old Manager session without an agent id counts as Nex's.
    let project = env.store.db().project_for_path(&home().to_string_lossy(), Some("Manager"), true).unwrap().0;
    let mut old = nx_store::NewSession::new("Old episode", "manager");
    old.model = "codex/manager_demo".into();
    old.kind = "manager".into();
    old.snapshot = Some(json!({"agent": {"name": "manager"}, "system_prompt": "old", "tools": [], "tool_definitions": {}}));
    old.directory = Some(home().to_string_lossy().into_owned());
    let old_session = env.store.db().create_session(&project, old).unwrap();
    assert!(env.store.db().session(&old_session.id).unwrap().is_some());
    // The legacy session is now the newest Nex episode by creation time, so start a fresh Nex conversation.
    let nex_fresh = ensure_session(&env.app, "nex", true).await;
    let nex_id = nex_fresh["id"].as_str().unwrap().to_owned();
    assert_ne!(nex_id, old_session.id);

    // Archive Annie's episode: asking for her current conversation rolls over to a fresh one with a recap,
    // while Nex keeps his own episode.
    env.store.db().set_tree_archived(&anne_id, true).unwrap();
    let rolled = ensure_session(&env.app, "annie", false).await;
    let new_anne = rolled["id"].as_str().unwrap().to_owned();
    assert_ne!(new_anne, anne_id);
    assert_eq!(rolled["general_agent"], json!("annie"));
    assert_eq!(rolled["title"], json!("Annie"));
    let new_session = env.store.db().session(&new_anne).unwrap().unwrap();
    assert_eq!(new_session.continued_from.as_deref(), Some(anne_id.as_str()));
    prompt(&env.app, &new_anne, "after archive").await;
    wait_text(&env, &new_anne, "Annie reply.").await;
    let (_, agents) = get_json(&env.app, "/api/general/agents").await;
    let annie_now = agents["agents"].as_array().unwrap().iter().find(|a| a["id"] == "annie").unwrap();
    assert_eq!(annie_now["session_id"], json!(new_anne));
    let first_user = env
        .store
        .db()
        .messages(&new_anne)
        .unwrap()
        .into_iter()
        .find(|m| m.message.role == Role::User)
        .map(|m| message_text(&m.message))
        .unwrap();
    assert!(first_user.contains("<manager_recap>"), "{first_user}");
    assert!(first_user.contains("after archive"), "{first_user}");
    assert!(!first_user.contains("first Nex"), "{first_user}");
    let (_, nex_session) = get_json(&env.app, "/api/manager/session").await;
    assert_eq!(nex_session["id"], json!(nex_id));

    // After a restart the ownership and each agent's current episode come from the stored snapshots.
    env.app.shutdown().await;
    let db_path = env._dir.path().join("nexus.db");
    let store = Store::open(&db_path).unwrap();
    let bus = Bus::new(Some(store.clone()), 512);
    let runtime = Runtime::new(store.clone(), bus).unwrap();
    let app = build_app(runtime.clone(), TOKEN, URL);
    let (status, body) = get_json(&app, "/api/general/agents").await;
    assert_eq!(status, 200, "{body}");
    let agents = body["agents"].as_array().unwrap();
    assert_eq!(agents.iter().find(|a| a["id"] == "annie").unwrap()["session_id"], json!(new_anne));
    assert_eq!(agents.iter().find(|a| a["id"] == "nex").unwrap()["session_id"], json!(nex_id));
    let (status, old_json) = get_json(&app, &format!("/api/session/{}", old_session.id)).await;
    assert_eq!(status, 200);
    assert_eq!(old_json["general_agent"], json!("nex"));
    let _ = app.shutdown().await;
}

#[tokio::test]
async fn agent_files_add_change_break_and_remove_while_core_runs() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/app_model").await;
    let provider = Scripted::new(|request| {
        if request.instructions.contains("You are Qa") {
            return text_events("Qa reply.");
        }
        text_events("Annie reply.")
    });
    install_provider(&env, provider.clone());
    remove_agent("qa");
    write_agent(
        "qa",
        "---\nname: Qa\ndescription: Tests named agents\nmodel: codex/qa_model\neffort: low\ntoolboxes: [web]\n---\nYou are Qa version one.\n",
    );
    let (status, list) = get_json(&env.app, "/api/general/agents").await;
    assert_eq!(status, 200, "{list}");
    let qa = list["agents"].as_array().unwrap().iter().find(|a| a["id"] == "qa").expect("qa listed");
    assert_eq!(qa["running"], json!(false));
    assert_eq!(qa["session_id"], Value::Null);

    let qa_session = ensure_session(&env.app, "qa", false).await;
    let qa_id = qa_session["id"].as_str().unwrap().to_owned();
    assert_eq!(qa_session["title"], json!("Qa"));
    assert_eq!(qa_session["model"], json!("codex/qa_model"));
    assert_eq!(qa_session["effort"], json!("low"));
    prompt(&env.app, &qa_id, "hello").await;
    wait_text(&env, &qa_id, "Qa reply.").await;
    let first_request = provider.requests().into_iter().find(|r| r.instructions.contains("You are Qa")).unwrap();
    assert!(first_request.instructions.contains("You are Qa version one."));
    assert_eq!(first_request.model, "codex/qa_model");

    // Change the folder: listed at once, but the running conversation keeps its frozen character.
    write_agent(
        "qa",
        "---\nname: Qa Two\ndescription: Tests named agents\nmodel: codex/qa_model\neffort: low\ntoolboxes: [web]\n---\nYou are Qa version two.\n",
    );
    let (_, list) = get_json(&env.app, "/api/general/agents").await;
    let qa = list["agents"].as_array().unwrap().iter().find(|a| a["id"] == "qa").unwrap();
    assert_eq!(qa["name"], json!("Qa Two"));
    prompt(&env.app, &qa_id, "still old character").await;
    wait_text(&env, &qa_id, "Qa reply.").await;
    let requests = provider.requests();
    let last = requests.iter().rev().find(|r| r.instructions.contains("You are Qa")).unwrap();
    assert!(last.instructions.contains("version one"), "existing conversation changed character");
    // A fresh conversation gets the new character.
    let qa_new = ensure_session(&env.app, "qa", true).await;
    let qa_new_id = qa_new["id"].as_str().unwrap().to_owned();
    assert_ne!(qa_new_id, qa_id);
    prompt(&env.app, &qa_new_id, "hello again").await;
    wait_text(&env, &qa_new_id, "Qa reply.").await;
    let requests = provider.requests();
    let fresh = requests.iter().rev().find(|r| r.instructions.contains("Qa version two")).unwrap();
    assert!(fresh.instructions.contains("version two"), "{}", fresh.instructions);

    // Break the folder: no new messages, with the reason, but the conversation stays readable.
    write_agent("qa", "---\nname: Broken\ndescription: d\ntoolboxes: [teleport]\n---\nno\n");
    let (_, list) = get_json(&env.app, "/api/general/agents").await;
    assert!(list["agents"].as_array().unwrap().iter().all(|a| a["id"] != "qa"));
    assert!(list["problems"].as_array().unwrap().iter().any(|p| p["id"] == "qa" && p["error"].as_str().unwrap().contains("teleport")));
    let (status, broken) = send(&env.app, "POST", "/api/general/agents/qa/session", json!({"new": false})).await;
    assert_eq!(status, 409, "{broken}");
    assert!(broken["error"].as_str().unwrap().contains("teleport"), "{broken}");
    let (status, refused) = send(&env.app, "POST", &format!("/api/session/{qa_new_id}/prompt"), json!({"text": "hi"})).await;
    assert_eq!(status, 409, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("teleport"), "{refused}");
    let (status, readable) = get_json(&env.app, &format!("/api/session/{qa_new_id}")).await;
    assert_eq!(status, 200);
    assert_eq!(readable["general_agent"], json!("qa"));

    // Remove the folder: still no new messages and the conversation remains readable.
    remove_agent("qa");
    let (status, gone) = send(&env.app, "POST", "/api/general/agents/qa/session", json!({"new": false})).await;
    assert_eq!(status, 409, "{gone}");
    assert!(gone["error"].as_str().unwrap().contains("removed"), "{gone}");
    let (status, readable) = get_json(&env.app, &format!("/api/session/{qa_new_id}")).await;
    assert_eq!(status, 200);
    assert_eq!(readable["general_agent"], json!("qa"));
    // Unknown agents are 404.
    let (status, unknown) = send(&env.app, "POST", "/api/general/agents/nobody/session", json!({"new": false})).await;
    assert_eq!(status, 404, "{unknown}");
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn general_routes_and_manager_routes_keep_nex_separate() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let gate = Gate::new();
    let provider = Scripted::gated_when(
        gate.clone(),
        |request| {
            let is_annie = request.instructions.contains("You are Annie");
            if last_user_text(request).contains("slow question") || last_user_text(request).contains("release the gate") {
                return text_events(if is_annie { "slow Annie" } else { "slow Nex" });
            }
            text_events(if is_annie { "Annie reply." } else { "Nex reply." })
        },
        |request| {
            last_user_text(request).contains("slow question") || last_user_text(request).contains("release the gate")
        },
    );
    install_provider(&env, provider);

    // Unknown agents are 404 on every route.
    assert_eq!(send(&env.app, "POST", "/api/general/agents/nobody/session", json!({"new": false})).await.0, 404);
    assert_eq!(get_json(&env.app, "/api/general/agents/nobody/memory").await.0, 404);
    assert_eq!(get_json(&env.app, "/api/general/agents/nobody/character").await.0, 404);

    // Memory and character routes read and write with a revision, keeping frontmatter.
    let (status, memory) = get_json(&env.app, "/api/general/agents/annie/memory").await;
    assert_eq!(status, 200, "{memory}");
    let (status, saved) = send(
        &env.app,
        "PUT",
        "/api/general/agents/annie/memory",
        json!({"text": "Annie likes rain.", "revision": memory["revision"]}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["text"], json!("Annie likes rain."));
    assert_eq!(saved["limit"], json!(8000));
    let (status, conflict) = send(
        &env.app,
        "PUT",
        "/api/general/agents/annie/memory",
        json!({"text": "stale", "revision": memory["revision"]}),
    )
    .await;
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["error"], json!("conflict"));
    let (status, character) = get_json(&env.app, "/api/general/agents/annie/character").await;
    assert_eq!(status, 200, "{character}");
    assert!(character["text"].as_str().unwrap().contains("warm, sassy"));
    let (status, saved) = send(
        &env.app,
        "PUT",
        "/api/general/agents/annie/character",
        json!({"text": "Annie is brisk today.", "revision": character["revision"]}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    let raw = std::fs::read_to_string(home().join("general/annie/agent.md")).unwrap();
    assert!(raw.starts_with("---\nname: Annie\n"), "{raw}");
    assert!(raw.contains("Annie is brisk today."), "{raw}");
    let (status, bad_new) = send(&env.app, "POST", "/api/general/agents/annie/session", json!({"new": "yes"})).await;
    assert_eq!(status, 400, "{bad_new}");

    // Annie's conversation is newer than Nex's; the Manager routes still mean Nex.
    let anne = ensure_session(&env.app, "annie", false).await;
    let nex = ensure_session(&env.app, "nex", false).await;
    let (anne_id, nex_id) = (anne["id"].as_str().unwrap().to_owned(), nex["id"].as_str().unwrap().to_owned());
    prompt(&env.app, &anne_id, "hi Annie").await;
    wait_text(&env, &anne_id, "Annie reply.").await;
    let (_, session) = get_json(&env.app, "/api/manager/session").await;
    assert_eq!(session["id"], json!(nex_id));
    let (status, accepted) =
        send(&env.app, "POST", "/api/manager/message", json!({"origin": "whatsapp", "message_id": "m1", "text": "hi Nex"})).await;
    assert_eq!(status, 202, "{accepted}");
    let target = "/api/manager/message?origin=whatsapp&message_id=m1&wait=5";
    let (status, response) = get_json(&env.app, target).await;
    assert_eq!(status, 200);
    let result = response;
    assert_eq!(result["status"], json!("completed"), "{result}");
    assert_eq!(result["text"], json!("Nex reply."), "{result}");
    assert!(!all_text(&env, &anne_id).contains("Nex reply."));
    assert!(all_text(&env, &nex_id).contains("Nex reply."));

    // A fresh conversation is refused while a turn runs (409), and the agent reports running/session_id.
    let slow_anne = ensure_session(&env.app, "annie", true).await;
    let slow_id = slow_anne["id"].as_str().unwrap().to_owned();
    prompt(&env.app, &slow_id, "slow question").await;
    for _ in 0..1000 {
        let (_, list) = get_json(&env.app, "/api/general/agents").await;
        let running = list["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "annie")
            .and_then(|a| a["running"].as_bool())
            .unwrap_or(false);
        if running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_, list) = get_json(&env.app, "/api/general/agents").await;
    let annie_row = list["agents"].as_array().unwrap().iter().find(|a| a["id"] == "annie").unwrap();
    assert_eq!(annie_row["running"], json!(true));
    assert_eq!(annie_row["session_id"], json!(slow_id));
    let (status, busy) = send(&env.app, "POST", "/api/general/agents/annie/session", json!({"new": true})).await;
    assert_eq!(status, 409, "{busy}");
    assert_eq!(busy["code"], json!("agent_busy"));
    // The gate holds the model until a second stream arrives; calling new:true itself must not create a turn.
    let released = ensure_session(&env.app, "nex", true).await;
    let released_id = released["id"].as_str().unwrap().to_owned();
    prompt(&env.app, &released_id, "release the gate").await;
    wait_text(&env, &slow_id, "slow Annie").await;
    wait_text(&env, &released_id, "slow Nex").await;
    let _ = std::fs::remove_file(home().join("general/annie/memory.md"));
    let _ = std::fs::remove_file(home().join("general/annie/agent.md"));
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn a_toolbox_refuses_nested_code_tools_and_basics_stay_available() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    write_agent(
        "coder",
        "---\nname: Coder\ndescription: Only computer tools\nmodel: codex/app_model\neffort: low\ntoolboxes: [computer]\n---\nYou are Coder.\n",
    );
    let provider = Scripted::new(|request| {
        if last_role(request) == Some(Role::Tool) {
            return text_events("Coder done.");
        }
        let user = last_user_text(request);
        if user.contains("nested") {
            return tool_call_events(vec![("code", json!({"code": "await web_search(query='anything')"}))]);
        }
        if user.contains("soul") {
            return tool_call_events(vec![
                ("read_soul", json!({})),
                ("edit_soul", json!({"text": "You are Coder, edited by the agent."})),
            ]);
        }
        if user.contains("remember") {
            return tool_call_events(vec![("remember", json!({"text": "Coder remembers one thing"}))]);
        }
        text_events("Coder ready.")
    });
    install_provider(&env, provider);
    let coder = ensure_session(&env.app, "coder", false).await;
    let id = coder["id"].as_str().unwrap().to_owned();
    assert_eq!(coder["title"], json!("Coder"));
    assert_eq!(coder["model"], json!("codex/app_model"));

    prompt(&env.app, &id, "nested").await;
    wait_text(&env, &id, "Coder done.").await;
    let outputs = tool_outputs(&env, &id).join("\n");
    assert!(
        outputs.contains("web_search")
            && (outputs.contains("not in this agent's toolboxes") || outputs.contains("unknown tool 'web_search'")),
        "{outputs}"
    );
    let audit = env.store.db().audit(100, None).unwrap();
    assert!(
        audit.iter().all(|row| !(row["agent"] == "coder" && row["tool"] == "web_search" && row["ok"] == json!(true))),
        "{audit:?}"
    );

    prompt(&env.app, &id, "soul").await;
    wait_text(&env, &id, "Coder done.").await;
    let raw = std::fs::read_to_string(home().join("general/coder/agent.md")).unwrap();
    assert!(raw.starts_with("---\nname: Coder\n"), "{raw}");
    assert!(raw.contains("You are Coder, edited by the agent."), "{raw}");
    let outputs = tool_outputs(&env, &id).join("\n");
    assert!(outputs.contains("You are Coder."), "{outputs}");
    let rows = env.store.db().audit(100, None).unwrap();
    assert!(rows.iter().any(|r| r["agent"] == "coder" && r["tool"] == "edit_soul"), "{rows:?}");
    // An existing conversation keeps its frozen character even after edit_soul.
    prompt(&env.app, &id, "still old soul").await;
    wait_text(&env, &id, "Coder done.").await;
    let raw = std::fs::read_to_string(home().join("general/nex/agent.md")).unwrap_or_default();
    assert!(!raw.contains("Coder"), "edit_soul wrote Nex's file: {raw}");

    prompt(&env.app, &id, "remember").await;
    wait_text(&env, &id, "Coder done.").await;
    let memory = std::fs::read_to_string(home().join("general/coder/memory.md")).unwrap();
    assert!(memory.contains("Coder remembers one thing"), "{memory}");
    let _ = std::fs::remove_dir_all(home().join("general/coder"));
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn a_voice_call_with_nex_continues_while_annie_answers_typed() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let provider = Scripted::new(|request| {
        if request.instructions.contains("You are Annie") {
            text_events("Annie typed reply.")
        } else {
            text_events("Nex spoken reply.")
        }
    });
    install_provider(&env, provider);
    let nex = ensure_session(&env.app, "nex", false).await;
    let nex_id = nex["id"].as_str().unwrap().to_owned();
    let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
    let stream_id = stream.stream_id.clone();
    env.app.client_views.attach(&mut stream);
    let (status, started) = send(
        &env.app,
        "POST",
        "/api/manager/start",
        json!({"stream_id": stream_id, "client_id": "tui", "audio": false}),
    )
    .await;
    assert_eq!(status, 200, "{started}");
    let anne = ensure_session(&env.app, "annie", false).await;
    let anne_id = anne["id"].as_str().unwrap().to_owned();
    prompt(&env.app, &anne_id, "Annie typed").await;
    wait_text(&env, &anne_id, "Annie typed reply.").await;
    // The Nex call is still the holder's and can take a spoken/typed utterance.
    let (status, said) = send(
        &env.app,
        "POST",
        "/api/manager/say",
        json!({"stream_id": stream_id, "text": "Nex turn", "source": "typed"}),
    )
    .await;
    assert_eq!(status, 202, "{said}");
    wait_text(&env, &nex_id, "Nex spoken reply.").await;
    let (_, status) = get_json(&env.app, "/api/manager").await;
    assert_eq!(status["call"]["holder"], json!("tui"));
    assert_eq!(status["call"]["phase"], json!("idle"));
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn annie_turn_publishes_general_agent_events_and_no_manager_events_while_nex_call_is_open() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let provider = Scripted::new(|request| {
        if request.instructions.contains("You are Annie") {
            text_events("Annie reply.")
        } else {
            text_events("Nex reply.")
        }
    });
    install_provider(&env, provider);
    let nex = ensure_session(&env.app, "nex", false).await;
    let nex_id = nex["id"].as_str().unwrap().to_owned();
    let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
    let stream_id = stream.stream_id.clone();
    env.app.client_views.attach(&mut stream);
    let (status, started) = send(
        &env.app,
        "POST",
        "/api/manager/start",
        json!({"stream_id": stream_id, "client_id": "tui", "audio": false}),
    )
    .await;
    assert_eq!(status, 200, "{started}");
    let anne = ensure_session(&env.app, "annie", false).await;
    let anne_id = anne["id"].as_str().unwrap().to_owned();
    let after = env.store.db().log_head().unwrap();
    prompt(&env.app, &anne_id, "Annie typed").await;
    wait_text(&env, &anne_id, "Annie reply.").await;
    let mut events = Vec::new();
    for _ in 0..100 {
        events = events_after(&env, after);
        if events.iter().filter(|e| e["type"] == "general.agent").count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let manager_events: Vec<&Value> =
        events.iter().filter(|e| e["type"].as_str().is_some_and(|kind| kind.starts_with("manager."))).collect();
    assert!(manager_events.is_empty(), "Annie published Manager events: {manager_events:?}");
    let agent_events: Vec<Value> =
        events.iter().filter(|e| e["type"] == "general.agent").map(|e| e["data"].clone()).collect();
    assert_eq!(
        agent_events,
        vec![
            json!({"id": "annie", "running": true, "session_id": anne_id}),
            json!({"id": "annie", "running": false, "session_id": anne_id}),
        ],
        "{events:?}"
    );
    let (_, status) = get_json(&env.app, "/api/manager").await;
    assert_eq!(status["call"]["holder"], json!("tui"));
    // The Nex call is still open; Nex can still answer on its own conversation.
    let (status, said) = send(
        &env.app,
        "POST",
        "/api/manager/say",
        json!({"stream_id": stream_id, "text": "Nex turn", "source": "typed"}),
    )
    .await;
    assert_eq!(status, 202, "{said}");
    wait_text(&env, &nex_id, "Nex reply.").await;
    let _ = env.app.shutdown().await;
}

#[tokio::test]
async fn general_agent_and_agents_events_report_conversations_turns_and_file_changes() {
    let _lock = settings_lock().lock().await;
    let env = env();
    configure_agents(&env.app, "codex/manager_demo").await;
    let provider = Scripted::new(|_| text_events("Qa reply."));
    install_provider(&env, provider);

    write_agent(
        "qa",
        "---\nname: Qa\ndescription: Tests the API\ntoolboxes: [web]\n---\nYou are Qa.\n",
    );
    let after = env.store.db().log_head().unwrap();
    let (status, list) = get_json(&env.app, "/api/general/agents").await;
    assert_eq!(status, 200, "{list}");
    let added = events_after(&env, after);
    let added: Vec<Value> =
        added.iter().filter(|e| e["type"] == "general.agents").map(|e| e["data"].clone()).collect();
    assert_eq!(added, vec![json!({})], "adding an agent must publish general.agents");

    let after = env.store.db().log_head().unwrap();
    let qa = ensure_session(&env.app, "qa", false).await;
    let qa_id = qa["id"].as_str().unwrap().to_owned();
    let events = events_after(&env, after);
    let agent_events: Vec<Value> =
        events.iter().filter(|e| e["type"] == "general.agent").map(|e| e["data"].clone()).collect();
    assert_eq!(agent_events, vec![json!({"id": "qa", "running": false, "session_id": qa_id})], "{events:?}");

    let after = env.store.db().log_head().unwrap();
    write_agent(
        "qa",
        "---\nname: Qa Two\ndescription: Tests the API\ntoolboxes: [web]\n---\nYou are Qa two.\n",
    );
    let (_, list) = get_json(&env.app, "/api/general/agents").await;
    assert_eq!(list["agents"].as_array().unwrap().iter().find(|a| a["id"] == "qa").unwrap()["name"], json!("Qa Two"));
    let changed = events_after(&env, after);
    assert_eq!(
        changed.iter().filter(|e| e["type"] == "general.agents").map(|e| e["data"].clone()).collect::<Vec<_>>(),
        vec![json!({})]
    );

    let after = env.store.db().log_head().unwrap();
    prompt(&env.app, &qa_id, "hello").await;
    wait_text(&env, &qa_id, "Qa reply.").await;
    let mut events = Vec::new();
    for _ in 0..100 {
        events = events_after(&env, after);
        if events.iter().filter(|e| e["type"] == "general.agent").count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let agent_events: Vec<Value> =
        events.iter().filter(|e| e["type"] == "general.agent").map(|e| e["data"].clone()).collect();
    assert_eq!(
        agent_events,
        vec![
            json!({"id": "qa", "running": true, "session_id": qa_id}),
            json!({"id": "qa", "running": false, "session_id": qa_id}),
        ],
        "{events:?}"
    );

    let after = env.store.db().log_head().unwrap();
    let qa_new = ensure_session(&env.app, "qa", true).await;
    let qa_new_id = qa_new["id"].as_str().unwrap().to_owned();
    assert_ne!(qa_new_id, qa_id);
    let events = events_after(&env, after);
    let agent_events: Vec<Value> =
        events.iter().filter(|e| e["type"] == "general.agent").map(|e| e["data"].clone()).collect();
    assert_eq!(agent_events, vec![json!({"id": "qa", "running": false, "session_id": qa_new_id})], "{events:?}");

    let after = env.store.db().log_head().unwrap();
    remove_agent("qa");
    let (_, list) = get_json(&env.app, "/api/general/agents").await;
    assert!(list["agents"].as_array().unwrap().iter().all(|a| a["id"] != "qa"));
    let removed = events_after(&env, after);
    assert_eq!(
        removed.iter().filter(|e| e["type"] == "general.agents").map(|e| e["data"].clone()).collect::<Vec<_>>(),
        vec![json!({})]
    );
    let _ = env.app.shutdown().await;
}
