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

#[tokio::test(flavor = "multi_thread")]
async fn ticket_routes_create_list_patch_comment_hand_edit_picture_and_delete() {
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
