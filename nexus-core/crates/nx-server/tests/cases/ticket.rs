//! Ticket routes over HTTP (plans/102-tickets.md, docs/tickets.md). Python Core has no ticket routes, so this
//! covers them with Rust server tests rather than a parity scenario.

use super::*;
use nx_types::{Role, ToolCall};

fn body(value: Value) -> Vec<u8> {
    value.to_string().into_bytes()
}

async fn send(app: &Arc<App>, method: &str, target: &str, value: Value) -> (u16, Value) {
    let response = call(app, method, target, auth(), body(value)).await;
    let status = response.status;
    let json = response.body_bytes().and_then(|bytes| serde_json::from_slice(bytes).ok()).unwrap_or(Value::Null);
    (status, json)
}

fn ticket_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn quick_events(text: &str) -> Vec<Result<Event, ProviderError>> {
    vec![
        Ok(Event::TextDelta { text: text.to_owned() }),
        Ok(Event::PartDone(Part::Text(Text::new(text)))),
        Ok(Event::Usage(Usage { input_tokens: 1, output_tokens: 1, ..Usage::default() })),
        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
    ]
}

struct QuickProvider;

impl Provider for QuickProvider {
    fn name(&self) -> &str {
        "quick"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> ProviderEvents {
        Box::pin(futures::stream::iter(quick_events("done")))
    }
}

struct AskEachTurnProvider;

impl Provider for AskEachTurnProvider {
    fn name(&self) -> &str {
        "ask"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, request: Request) -> ProviderEvents {
        let prompt = request.messages.last().filter(|m| m.role == Role::User).map(|m| {
            m.parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        });
        let question = match prompt.as_deref() {
            Some(text) if text.starts_with("# ") => Some("Asked at start?".to_owned()),
            Some(text) if text.starts_with("Answer to ") => Some("Asked in answer?".to_owned()),
            _ => None,
        };
        if let Some(question) = question {
            let arguments = json!({"action": "ask", "kind": "decision", "question": question,
                                   "options": ["Yes", "No"]})
            .to_string();
            let events = vec![
                Ok(Event::ToolCallStarted { id: "ask1".into(), name: "ticket".into() }),
                Ok(Event::ToolArgsDelta { id: "ask1".into(), delta: arguments.clone() }),
                Ok(Event::PartDone(Part::ToolCall(ToolCall {
                    id: "ask1".into(),
                    name: "ticket".into(),
                    arguments,
                    ..ToolCall::default()
                }))),
                Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
            ];
            return Box::pin(futures::stream::iter(events));
        }
        Box::pin(futures::stream::iter(quick_events("done")))
    }
}

struct HoldProvider {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Provider for HoldProvider {
    fn name(&self) -> &str {
        "hold"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, _: Request) -> ProviderEvents {
        let (entered, release) = (self.entered.clone(), self.release.clone());
        let wait = async move {
            entered.notify_one();
            release.notified().await;
            futures::stream::iter(quick_events("done"))
        };
        Box::pin(futures::stream::once(wait).flatten())
    }
}

struct TurnEndProvider {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Provider for TurnEndProvider {
    fn name(&self) -> &str {
        "turn-end"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, request: Request) -> ProviderEvents {
        let prompt = request.messages.last().filter(|m| m.role == Role::User).map(|m| {
            m.parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        });
        let fail = prompt.as_deref().is_some_and(|text| text.contains("fail"));
        let expected = prompt.as_deref().is_some_and(|text| matches!(text, "complete" | "fail" | "interrupt"));
        if !expected {
            return Box::pin(futures::stream::iter(quick_events("done")));
        }
        let (entered, release) = (self.entered.clone(), self.release.clone());
        let wait = async move {
            entered.notify_one();
            release.notified().await;
            futures::stream::iter(if fail {
                vec![Err(ProviderError { status: Some(400), ..ProviderError::new("failed turn") })]
            } else {
                quick_events("done")
            })
        };
        Box::pin(futures::stream::once(wait).flatten())
    }
}

fn set_quick_provider(env: &Env) {
    let installed: Arc<dyn Provider> = Arc::new(QuickProvider);
    env.runtime.set_providers(Arc::new(move |_| Some((installed.clone(), "m".to_owned()))));
}

async fn wait_fetch(seen: &Arc<std::sync::Mutex<Vec<bool>>>, before: usize) -> bool {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(busy) = seen.lock().unwrap().get(before).copied() {
                return busy;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("a ticket.updated fetch after the turn (wanted {before}, have {:?})", seen.lock().unwrap()))
}

async fn wait_idle_fetch(seen: &Arc<std::sync::Mutex<Vec<bool>>>, after: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let idle = {
                let values = seen.lock().unwrap();
                values.len() > after && values.last() == Some(&false)
            };
            if idle {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no idle ticket.updated fetch after {after}, have {:?}", seen.lock().unwrap()));
}

fn message_texts(env: &Env, session: &str) -> Vec<String> {
    env.store
        .peek(|db| db.messages(session))
        .unwrap()
        .into_iter()
        .filter(|m| m.message.role == Role::User)
        .flat_map(|m| {
            m.message
                .parts
                .into_iter()
                .filter_map(|p| match p {
                    Part::Text(text) => Some(text.text),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn add_question(id: &str, question: &str) {
    let path = home().join("tickets").join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    let text = if text.contains("needs_you:") {
        text
    } else {
        text.replace("status: in_progress", "status: in_progress\nneeds_you: decision")
    };
    let text = text.replace("## Decisions\n", &format!("## Needs you\n{question}\n\n1. A\n2. B\n\n## Decisions\n"));
    std::fs::write(&path, text).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_routes_create_list_patch_comment_hand_edit_picture_and_delete() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let project_dir = env._dir.path().join("ticket-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();

    let (status, created) = send(
        app,
        "POST",
        "/api/ticket",
        json!({"title": "Faster session search", "goal": "Search faster.", "project": project_id,
               "done_when": [{"text": "Under 100 ms", "done": false}], "agent": "orchestrate"}),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("TIC-"), "{id}");
    assert_eq!(created["project_id"], project_id);
    assert_eq!(created["project_name"], "ticket-project");
    assert_eq!(created["goal"], "Search faster.");
    assert_eq!(created["checks"]["total"], 1);
    assert!(created["error"].is_null());

    let (status, all) = {
        let response = call(app, "GET", "/api/ticket", auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200);
    assert!(all["tickets"].as_array().unwrap().iter().any(|t| t["id"] == id.as_str()), "{all}");
    let (status, scoped) = {
        let response = call(app, "GET", &format!("/api/ticket?project={project_id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200);
    assert_eq!(scoped["tickets"].as_array().unwrap().len(), 1);
    let (status, global) = {
        let response = call(app, "GET", "/api/ticket?project=global", auth(), Vec::new()).await;
        (status, json_body(&response))
    };
    assert_eq!(status, 200);
    assert!(global["tickets"].as_array().unwrap().iter().all(|t| t["project_id"].is_null()));

    let revision = created["revision"].as_str().unwrap().to_owned();
    let (status, patched) =
        send(app, "PATCH", &format!("/api/ticket/{id}"), json!({"now": "Next step.", "revision": revision})).await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["now"], "Next step.");
    let (status, stale) =
        send(app, "PATCH", &format!("/api/ticket/{id}"), json!({"now": "No.", "revision": revision})).await;
    assert_eq!(status, 409, "{stale}");
    assert!(stale["error"].as_str().unwrap().contains("stale"));

    let (status, commented) =
        send(app, "POST", &format!("/api/ticket/{id}/comment"), json!({"text": "Looks good"})).await;
    assert_eq!(status, 200, "{commented}");
    assert_eq!(commented["log"].as_array().unwrap().last().unwrap()["by"], "user");
    assert_eq!(commented["log"].as_array().unwrap().last().unwrap()["text"], "Looks good");

    // Archived and taken back through the routes.
    let (status, archived) = send(app, "PATCH", &format!("/api/ticket/{id}"), json!({"archived": true})).await;
    assert_eq!(status, 200, "{archived}");
    assert!(archived["archived"].is_number() && archived["position"].is_null());
    let undo = json!({"revision": archived["revision"]});
    let (status, back) = send(app, "POST", &format!("/api/ticket/{id}/undo"), undo.clone()).await;
    assert_eq!(status, 200, "{back}");
    assert!(back["archived"].is_null() && back["position"].is_number());
    let (status, again) = send(app, "POST", &format!("/api/ticket/{id}/undo"), undo).await;
    assert_eq!(status, 409, "{again}");

    // A hand edit is noticed on the next listing without a restart.
    let path = home().join("tickets").join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("## Now\nNext step.\n", "## Now\nNext step.\nHand edited.\n")).unwrap();
    let (status, detail) = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200);
    assert_eq!(detail["now"], "Next step.\nHand edited.");

    // A picture in the ticket's folder is served; names outside the folder are refused.
    let folder = home().join("tickets").join("files").join(&id);
    std::fs::create_dir_all(&folder).unwrap();
    let png = b"\x89PNG\r\n\x1a\npicture-bytes";
    std::fs::write(folder.join("shot.png"), png).unwrap();
    let picture = call(app, "GET", &format!("/api/ticket/{id}/file/shot.png"), auth(), Vec::new()).await;
    assert_eq!(picture.status, 200);
    assert_eq!(header(&picture, "content-type"), Some("image/png"));
    assert_eq!(picture.body_bytes(), Some(&png[..]));
    let secret = home().join("tickets").join("secret.txt");
    std::fs::write(&secret, b"outside").unwrap();
    for target in [
        format!("/api/ticket/{id}/file/.."),
        format!("/api/ticket/{id}/file/..%2Fsecret.txt"),
        format!("/api/ticket/{id}/file/%2Fetc%2Fpasswd"),
    ] {
        let refused = call(app, "GET", &target, auth(), Vec::new()).await;
        assert!(refused.status >= 400, "{target}: {}", refused.status);
        assert_ne!(refused.body_bytes(), Some(&b"outside"[..]));
    }
    let missing = call(app, "GET", &format!("/api/ticket/{id}/file/nope.png"), auth(), Vec::new()).await;
    assert_eq!(missing.status, 404);

    let (status, deleted) = {
        let response = call(app, "DELETE", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!((status, deleted), (200, json!({"deleted": id})));
    assert!(!path.exists());
    let (status, _) = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_ticket_is_in_session_json_and_core_updates_worktree_branch_and_archive_log() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let project_dir = env._dir.path().join("facts-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let project_dir = project_dir.canonicalize().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&project_dir).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(project_dir.join("a.txt"), "one\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "first"]);
    let worktree = env._dir.path().join("facts-worktree");
    git(&["worktree", "add", "-q", worktree.to_string_lossy().as_ref(), "-b", "facts-branch"]);
    let worktree = worktree.canonicalize().unwrap();

    let project = env.runtime.open_project(&project_dir.to_string_lossy(), Some("facts"), false).unwrap();
    let fields = nx_types::NewSession { agent: Some("build".into()), ..Default::default() };
    let session = env.runtime.create_session(&project, &fields, None, None).unwrap();
    let sid = session.id.clone();
    let (status, created) =
        send(app, "POST", "/api/ticket", json!({"title": "Facts", "goal": "Keep facts", "project": project.id})).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let path = home().join("tickets").join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.replace("sessions: []", &format!("sessions: [{sid}]"));
    assert!(text.contains(&sid), "{text}");
    std::fs::write(&path, text).unwrap();
    let (status, detail) = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200, "{detail}");
    let json = env.runtime.session_json(&env.runtime.session(&sid).unwrap()).unwrap();
    assert_eq!(json["ticket"], json!({"id": id, "title": "Facts"}));

    env.runtime
        .change_directory(&sid, &json!(worktree.to_string_lossy().to_string()), "api")
        .await
        .expect("move into worktree");
    let detail = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        json_body(&response)
    };
    assert_eq!(detail["worktree"], json!(worktree.to_string_lossy().to_string()), "{detail}");
    assert_eq!(detail["branch"], "facts-branch", "{detail}");

    env.runtime
        .change_directory(&sid, &json!(project_dir.to_string_lossy().to_string()), "api")
        .await
        .expect("move back to checkout");
    let detail = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        json_body(&response)
    };
    assert!(detail["worktree"].is_null() && detail["branch"].is_null(), "{detail}");

    env.runtime.archive_session(&sid, true, false).expect("archive");
    let detail = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        json_body(&response)
    };
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Session archived")));
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_keeps_the_ticket_definition_and_a_ticket_call_is_refused_without_changes() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let project_dir = env._dir.path().join("fork-ticket-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let project = env.runtime.open_project(&project_dir.to_string_lossy(), None, false).unwrap();
    let fields = nx_types::NewSession {
        agent: Some("build".into()),
        model: Some("openai/gpt-6-test".into()),
        ..Default::default()
    };
    let root = env.runtime.create_session(&project, &fields, None, None).unwrap();
    let root_snapshot = env.runtime.snapshot_for(&root).unwrap();
    assert!(root_snapshot["tool_definitions"].get("ticket").is_some());
    let before = {
        let response = call(app, "GET", "/api/ticket", auth(), Vec::new()).await;
        json_body(&response)
    };

    for btw in [false, true] {
        let fork = env.runtime.fork(&root, "check", Some("check"), None, btw, 16).await.unwrap();
        let snapshot = env.runtime.snapshot_for(&fork).unwrap();
        assert_eq!(snapshot["tools"], root_snapshot["tools"], "btw={btw}");
        assert_eq!(snapshot["tool_order"], root_snapshot["tool_order"], "btw={btw}");
        assert_eq!(snapshot["tool_definitions"], root_snapshot["tool_definitions"], "btw={btw}");
        let call = nx_types::ToolCall { id: "call_1".into(), name: "ticket".into(), ..Default::default() };
        let args = json!({"action": "create", "title": "Fork ticket", "goal": "Should not exist", "scope": "global"});
        let error = env.runtime.approve(&fork.id, &call, &args, false).await.unwrap_err();
        assert!(error.0.contains("report back to the parent"), "{}", error.0);
    }
    let after = {
        let response = call(app, "GET", "/api/ticket", auth(), Vec::new()).await;
        json_body(&response)
    };
    assert_eq!(after, before, "a refused fork ticket call changed tickets");
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_start_continue_and_answer_over_http_with_a_new_session_after_archive() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    set_quick_provider(&env);
    let project_dir = env._dir.path().join("start-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, created) = send(
        app,
        "POST",
        "/api/ticket",
        json!({"title": "Search", "goal": "Go faster.", "project": project_id, "model": "claude/m"}),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();

    let (status, started) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({"text": "do it"})).await;
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["created"], true);
    let sid = started["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(started["ticket"]["status"], "in_progress");
    assert_eq!(started["ticket"]["worktree"], Value::Null);
    wait_no_turn(&env.runtime, &sid).await;
    let first = message_texts(&env, &sid);
    assert!(first[0].starts_with(&format!("# {id}: Search\n")), "{}", first[0]);
    assert!(first[0].contains("## Request\ndo it"), "{}", first[0]);
    assert!(first[0].contains("File: "), "{}", first[0]);
    assert!(first[0].contains("Rules:"), "{}", first[0]);

    let (status, continued) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({})).await;
    assert_eq!(status, 200, "{continued}");
    assert_eq!(continued["created"], false);
    assert_eq!(continued["session"]["id"], sid.as_str());
    wait_no_turn(&env.runtime, &sid).await;
    let texts = message_texts(&env, &sid);
    assert_eq!(texts.last().unwrap(), &format!("Continue with {id}."));
    let entry = continued["ticket"]["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Continued")));

    add_question(&id, "Which?");
    let (status, detail) = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["needs_you"]["kind"], "decision");
    let (status, answered) = send(
        app,
        "POST",
        &format!("/api/ticket/{id}/answer"),
        json!({"option": 1, "text": "with tests"}),
    )
    .await;
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["created"], false);
    assert_eq!(answered["session"]["id"], sid.as_str());
    assert!(answered["ticket"]["needs_you"].is_null());
    wait_no_turn(&env.runtime, &sid).await;
    let texts = message_texts(&env, &sid);
    assert_eq!(texts.last().unwrap(), &format!("Answer to {id}: 1. A\nwith tests"));
    let log = answered["ticket"]["log"].as_array().unwrap();
    let user = log.iter().rev().find(|e| e["by"] == "user").unwrap();
    assert!(user["text"].as_str().unwrap().starts_with("Answered: 1. A"), "{user}");
    let entry = log.last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Continued")));

    let response = call(app, "POST", &format!("/api/session/{sid}/archive"), auth(), body(json!({}))).await;
    assert_eq!(response.status, 200, "{}", json_body(&response));
    add_question(&id, "After archive?");
    let (status, detail) = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["session"]["archived"], true);
    let (status, answered) =
        send(app, "POST", &format!("/api/ticket/{id}/answer"), json!({"text": "after archive"})).await;
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["created"], true);
    let new_sid = answered["session"]["id"].as_str().unwrap().to_owned();
    assert_ne!(new_sid, sid);
    assert_eq!(
        env.runtime.session(&new_sid).unwrap().directory,
        project_dir.canonicalize().unwrap().to_string_lossy()
    );
    wait_no_turn(&env.runtime, &new_sid).await;
    let fresh = message_texts(&env, &new_sid);
    assert!(fresh[0].contains(&format!("Sessions: {sid}")), "{}", fresh[0]);
    assert!(!fresh[0].contains("Needs you (decision):"), "{}", fresh[0]);
    assert!(
        fresh[0].contains(&format!("## Answer\nAfter archive?\n1. A\n2. B\nAnswer to {id}:\nafter archive")),
        "{}",
        fresh[0]
    );
    let sessions: Vec<&str> = answered["ticket"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(sessions, vec![sid.as_str(), new_sid.as_str()]);
    let entry = answered["ticket"]["log"].as_array().unwrap().last().unwrap();
    assert_eq!(
        (entry["by"].as_str(), entry["text"].as_str()),
        (Some("nexus"), Some("Continued in a new session"))
    );

    std::fs::create_dir_all(env._dir.path().join("global-dir")).unwrap();
    let (status, created) = send(app, "POST", "/api/ticket", json!({"title": "Global"})).await;
    assert_eq!(status, 201, "{created}");
    let gid = created["id"].as_str().unwrap().to_owned();
    let (status, refused) = send(app, "POST", &format!("/api/ticket/{gid}/start"), json!({})).await;
    assert_eq!(status, 400, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("directory"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_start_worktree_first_start_recorded_worktree_and_gone_worktree() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    set_quick_provider(&env);
    let project_dir = env._dir.path().join("wt-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&project_dir).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(project_dir.join("a.txt"), "one\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "first"]);
    let worktree = env._dir.path().join("wt-task");
    git(&["worktree", "add", "-q", worktree.to_string_lossy().as_ref(), "-b", "task-branch"]);
    let worktree = worktree.canonicalize().unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, created) =
        send(app, "POST", "/api/ticket", json!({"title": "Worktree", "project": project_id, "model": "claude/m",
                                                 "run_in": "worktree"})).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let (status, started) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({})).await;
    assert_eq!(status, 200, "{started}");
    let first_sid = started["session"]["id"].as_str().unwrap().to_owned();
    let (status, session) = {
        let response = call(app, "GET", &format!("/api/session/{first_sid}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200, "{session}");
    assert!(!session["worktree_request"].is_null(), "{session}");
    wait_no_turn(&env.runtime, &first_sid).await;
    let response = call(app, "POST", &format!("/api/session/{first_sid}/archive"), auth(), body(json!({}))).await;
    assert_eq!(response.status, 200, "{}", json_body(&response));

    let path = home().join("tickets").join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.replace("sessions: [", &format!("worktree: {}\nbranch: task-branch\nsessions: [", worktree.display()));
    std::fs::write(&path, text).unwrap();
    let (status, in_worktree) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({})).await;
    assert_eq!(status, 200, "{in_worktree}");
    assert_eq!(in_worktree["created"], true);
    let wt_sid = in_worktree["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(env.runtime.session(&wt_sid).unwrap().directory, worktree.to_string_lossy());
    assert_eq!(in_worktree["ticket"]["worktree"], json!(worktree.to_string_lossy()));
    wait_no_turn(&env.runtime, &wt_sid).await;
    let response = call(app, "POST", &format!("/api/session/{wt_sid}/archive"), auth(), body(json!({}))).await;
    assert_eq!(response.status, 200, "{}", json_body(&response));

    std::fs::remove_dir_all(&worktree).unwrap();
    let (status, gone) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({})).await;
    assert_eq!(status, 200, "{gone}");
    assert_eq!(gone["created"], true);
    let gone_sid = gone["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        env.runtime.session(&gone_sid).unwrap().directory,
        project_dir.canonicalize().unwrap().to_string_lossy()
    );
    assert!(gone["ticket"]["worktree"].is_null() && gone["ticket"]["branch"].is_null(), "{gone}");
    wait_no_turn(&env.runtime, &gone_sid).await;
    let brief = message_texts(&env, &gone_sid)[0].clone();
    assert!(brief.contains("is gone"), "{brief}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_start_refused_prompt_leaves_the_ticket_unchanged_and_no_session() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let project_dir = env._dir.path().join("refused-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, created) =
        send(app, "POST", "/api/ticket", json!({"title": "Refused", "project": project_id})).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let revision = created["revision"].as_str().unwrap().to_owned();
    let (status, error) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({"text": "hello"})).await;
    assert_eq!(status, 400, "{error}");
    assert!(error["error"].as_str().unwrap().contains("no model"), "{error}");
    let detail = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        json_body(&response)
    };
    assert_eq!(detail["status"], "todo");
    assert_eq!(detail["sessions"], json!([]));
    assert_eq!(detail["log"], json!([]));
    assert_eq!(detail["revision"], revision);
    let (_, listed) = {
        let response = call(app, "GET", &format!("/api/session?project={project_id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(listed.as_array().map(Vec::len), Some(0), "{listed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_starts_make_one_session_and_a_busy_answer_is_queued() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let provider = Arc::new(HoldProvider { entered: Arc::new(Notify::new()), release: Arc::new(Notify::new()) });
    let installed: Arc<dyn Provider> = provider.clone();
    env.runtime.set_providers(Arc::new({
        let installed = installed.clone();
        move |_| Some((installed.clone(), "m".to_owned()))
    }));
    let project_dir = env._dir.path().join("race-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, created) =
        send(app, "POST", "/api/ticket", json!({"title": "Race", "project": project_id, "model": "claude/m"})).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let target = format!("/api/ticket/{id}/start");
    let one = call(app, "POST", &target, auth(), body(json!({"text": "one"})));
    let two = call(app, "POST", &target, auth(), body(json!({"text": "two"})));
    let (first, second) = tokio::join!(one, two);
    let mut statuses = vec![first.status, second.status];
    statuses.sort();
    assert_eq!(statuses, vec![200, 409], "{} {}", json_body(&first), json_body(&second));
    let ok = if first.status == 200 { &first } else { &second };
    let started = json_body(ok);
    assert_eq!(started["created"], true);
    let sid = started["session"]["id"].as_str().unwrap().to_owned();
    let (_, listed) = {
        let response = call(app, "GET", &format!("/api/session?project={project_id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(listed.as_array().unwrap().iter().filter(|s| s["parent_id"].is_null()).count(), 1, "{listed}");

    add_question(&id, "Busy?");
    let (status, detail) = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        (response.status, json_body(&response))
    };
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["session"]["busy"], true);
    let (status, answered) =
        send(app, "POST", &format!("/api/ticket/{id}/answer"), json!({"text": "queued answer"})).await;
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["created"], false);
    assert!(answered["ticket"]["needs_you"].is_null());
    let mut seen = false;
    for _ in 0..400 {
        provider.release.notify_one();
        if message_texts(&env, &sid).iter().any(|text| text.contains("queued answer")) {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen, "the queued answer ran after the busy turn");
    let texts = message_texts(&env, &sid);
    assert!(texts.iter().any(|text| text == &format!("Answer to {id}:\nqueued answer")), "{texts:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_calls_the_ticket_tool_at_once_finds_it_and_a_new_question_survives_its_answer() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let provider = Arc::new(AskEachTurnProvider);
    let installed: Arc<dyn Provider> = provider.clone();
    env.runtime.set_providers(Arc::new(move |_| Some((installed.clone(), "m".to_owned()))));
    let project_dir = env._dir.path().join("ask-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, created) =
        send(app, "POST", "/api/ticket", json!({"title": "Ask", "project": project_id, "model": "claude/m"})).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();

    let (status, started) = send(app, "POST", &format!("/api/ticket/{id}/start"), json!({})).await;
    assert_eq!(status, 200, "{started}");
    let sid = started["session"]["id"].as_str().unwrap().to_owned();
    wait_no_turn(&env.runtime, &sid).await;
    let detail = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        json_body(&response)
    };
    assert_eq!(detail["needs_you"]["question"], "Asked at start?", "{detail}");

    let (status, answered) = send(app, "POST", &format!("/api/ticket/{id}/answer"), json!({"option": 1})).await;
    assert_eq!(status, 200, "{answered}");
    wait_no_turn(&env.runtime, &sid).await;
    let detail = {
        let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
        json_body(&response)
    };
    assert_eq!(detail["needs_you"]["question"], "Asked in answer?", "{detail}");
    assert_eq!(detail["needs_you"]["kind"], "decision");
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_updated_at_turn_end_is_followed_by_an_idle_fetch_for_every_turn_outcome() {
    let _settings = settings_lock().lock().await;
    let _serial = ticket_test_lock().lock().await;
    let env = env();
    let app = &env.app;
    let project_dir = env._dir.path().join("turn-end-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (status, project) = send(app, "POST", "/api/project", json!({"path": project_dir.to_string_lossy()})).await;
    assert_eq!(status, 200, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, created) =
        send(app, "POST", "/api/ticket", json!({"title": "Turn end", "project": project_id})).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(TurnEndProvider { entered: entered.clone(), release: release.clone() });
    let installed: Arc<dyn Provider> = provider;
    env.runtime.set_providers(Arc::new(move |_| Some((installed.clone(), "m".to_owned()))));
    let project = env.runtime.project(&project_id).unwrap();
    let session = env
        .runtime
        .create_session(
            &project,
            &nx_types::NewSession {
                title: Some("Worker".into()),
                model: Some("claude/m".into()),
                ..nx_types::NewSession::default()
            },
            None,
            None,
        )
        .unwrap();
    let sid = session.id.clone();
    let path = home().join("tickets").join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("sessions: []", &format!("sessions: [{sid}]"))).unwrap();
    let response = call(app, "GET", &format!("/api/ticket/{id}"), auth(), Vec::new()).await;
    assert_eq!(response.status, 200);

    let fetched: Arc<std::sync::Mutex<Vec<bool>>> = Arc::new(std::sync::Mutex::default());
    let app_task = app.clone();
    let id_task = id.clone();
    let fetched_task = fetched.clone();
    let mut stream = env.runtime.bus.subscribe();
    let reader = tokio::spawn(async move {
        while let Some(event) = stream.next().await {
            let mine = event["type"] == "ticket.updated"
                && event["data"]["ids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(id_task.as_str())));
            if !mine {
                continue;
            }
            let response = call(&app_task, "GET", &format!("/api/ticket/{id_task}"), auth(), Vec::new()).await;
            let detail = json_body(&response);
            fetched_task.lock().unwrap().push(detail["session"]["busy"].as_bool().unwrap_or(true));
        }
    });

    let prompt = |text: &'static str| {
        let app = app.clone();
        let sid = sid.clone();
        async move {
            let response =
                call(&app, "POST", &format!("/api/session/{sid}/prompt"), auth(), body(json!({"text": text}))).await;
            assert_eq!(response.status, 202, "{}", json_body(&response));
        }
    };

    for text in ["complete", "fail"] {
        let start = fetched.lock().unwrap().len();
        prompt(text).await;
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.expect("the provider was entered");
        let (status, updated) =
            send(app, "PATCH", &format!("/api/session/{sid}"), json!({"title": format!("Worker {text}")})).await;
        assert_eq!(status, 200, "{updated}");
        assert!(wait_fetch(&fetched, start).await, "the running card is published");
        release.notify_one();
        wait_no_turn(&env.runtime, &sid).await;
        wait_idle_fetch(&fetched, start).await;
    }

    let start = fetched.lock().unwrap().len();
    prompt("interrupt").await;
    tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.expect("the provider was entered");
    let (status, updated) =
        send(app, "PATCH", &format!("/api/session/{sid}"), json!({"title": "Worker interrupt"})).await;
    assert_eq!(status, 200, "{updated}");
    assert!(wait_fetch(&fetched, start).await, "the running card is published");
    env.runtime.interrupt(&sid, None).await.unwrap();
    wait_no_turn(&env.runtime, &sid).await;
    wait_idle_fetch(&fetched, start).await;
    reader.abort();
}
