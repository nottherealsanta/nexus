//! Ticket routes over HTTP (plans/102-tickets.md, docs/tickets.md). Python Core has no ticket routes, so this
//! covers them with Rust server tests rather than a parity scenario.

use super::*;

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

#[tokio::test(flavor = "multi_thread")]
async fn ticket_routes_create_list_patch_comment_hand_edit_picture_and_delete() {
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
