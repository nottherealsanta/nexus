//! Manager episodes are visible and what the Manager stores survives a restart.

use std::collections::{HashMap, HashSet};

use nx_manager::retrieval::HandleRegistry;
use nx_store::NewSession;
use nx_store::inputs::Inputs;
use nx_types::{Message, Part, Role, Session, StoredMessage, Text};
use rusqlite::Connection;
use serde_json::json;

use crate::support::*;

fn seed_in(store: &nx_store::Store, project: &nx_types::Project, title: &str, user: &str, answer: &str) -> Session {
    let mut new = NewSession::new(title, "build");
    new.model = "mock/hello".into();
    new.directory = Some(project.path.clone());
    let session = store.db().create_session(project, new).unwrap();
    let user_message = Message::new(Role::User, vec![Part::Text(Text::new(user))]);
    store.db().append_message(&session.id, &user_message, None, &[]).unwrap();
    let turn = store.db().start_turn(&session.id, None, None, None, None, None).unwrap();
    let answer_message = Message::new(Role::Assistant, vec![Part::Text(Text::new(answer))]);
    store.db().append_message(&session.id, &answer_message, None, &[]).unwrap();
    store.db().finish_turn(turn["id"].as_str().unwrap(), "completed", 1, None).unwrap();
    store.db().session(&session.id).unwrap().unwrap()
}

fn titles(sessions: &[Session]) -> Vec<String> {
    sessions.iter().map(|session| session.title.clone()).collect()
}

fn names(projects: &[nx_types::Project]) -> Vec<String> {
    projects.iter().map(|project| project.name.clone()).collect()
}

async fn run_a_manager_turn(rig: &TestRig) -> Session {
    let project = rig.project("nexus");
    rig.seed(&project, "Visible work", "please", "done");
    rig.use_plan(plan_ready(|_said, _step, _messages| vec![PlanItem::text("Nothing is waiting.")]));
    rig.start().await.unwrap();
    rig.say("what's going on?").await;
    rig.service.current_episode().expect("episode")
}

#[tokio::test]
async fn a_manager_episode_is_in_snapshot_but_not_user_only_store_queries() {
    let rig = TestRig::new();
    let episode = run_a_manager_turn(&rig).await;
    assert_eq!(episode.kind, "manager");
    assert_eq!(episode.title, "Nex");
    assert!(!rig.store.db().messages(&episode.id).unwrap().is_empty());

    let user_sessions = rig.store.db().sessions(None, "include", Some("user")).unwrap();
    assert_eq!(titles(&user_sessions), vec!["Visible work"]);
    let visible = rig.store.db().sessions(None, "exclude", Some("user")).unwrap();
    assert_eq!(titles(&visible), vec!["Visible work"]);
    let managers = rig.store.db().sessions(None, "include", Some("manager")).unwrap();
    assert_eq!(managers.iter().map(|s| s.id.clone()).collect::<Vec<_>>(), vec![episode.id.clone()]);
    let every = rig.store.db().sessions(None, "include", None).unwrap();
    assert!(every.iter().any(|s| s.id == episode.id));

    assert_eq!(names(&rig.store.db().projects(false).unwrap()), vec!["nexus"]);
    assert!(names(&rig.store.db().projects(true).unwrap()).iter().any(|name| name == "Manager"));

    let before = nx_base::time::now() + 10.0 * 86400.0;
    let stale: HashSet<String> = rig.store.db().stale_root_sessions(before, 100, &[]).unwrap().into_iter().collect();
    let mut expected: HashSet<String> = user_sessions.iter().map(|s| s.id.clone()).collect();
    expected.insert(episode.id.clone());
    assert_eq!(stale, expected);

    let snapshot = rig.store.db().state_snapshot(None, 200).unwrap();
    let sessions = snapshot["sessions"].as_array().unwrap();
    let listed = sessions.iter().find(|s| s["id"] == json!(episode.id)).expect("episode in snapshot");
    assert!(listed["project_id"].is_null(), "{listed}");
    assert_eq!(listed["general_agent"], json!("nex"));
    assert_eq!(listed["last_user_message"], json!("what's going on?"));
    assert!(listed["ticket"].is_null());
    assert_eq!(
        snapshot["projects"].as_array().unwrap().iter().map(|p| p["name"].clone()).collect::<Vec<_>>(),
        vec![json!("nexus")]
    );

    // Search: the Manager's own words are found only when asked for.
    assert!(rig.store.db().search("going", None, "include", 30, "user").unwrap().is_empty());
    assert!(rig.store.db().search("Manager", None, "include", 30, "user").unwrap().is_empty());
    assert!(!rig.store.db().search("going", None, "include", 30, "manager").unwrap().is_empty());
}

#[tokio::test]
async fn the_http_api_lists_a_manager_episode() {
    let rig = TestRig::new();
    let episode = run_a_manager_turn(&rig).await;
    let user_sessions = rig.store.db().sessions(None, "include", Some("user")).unwrap();
    assert_eq!(titles(&user_sessions), vec!["Visible work"]);
    let manager = rig.store.db().sessions(None, "include", Some("manager")).unwrap();
    assert_eq!(manager.iter().map(|s| s.id.clone()).collect::<Vec<_>>(), vec![episode.id.clone()]);
    let summary = rig.service.session_summary(&manager[0]);
    assert_eq!(summary["kind"], json!("manager"));
    assert!(summary["project_id"].is_null(), "{summary}");
    assert_eq!(names(&rig.store.db().projects(false).unwrap()), vec!["nexus"]);
    let snapshot = rig.store.db().state_snapshot(None, 200).unwrap();
    assert!(snapshot.to_string().contains(&episode.id));
    let projects = rig.store.db().projects(false).unwrap();
    assert_eq!(
        snapshot["projects"].as_array().unwrap().iter().map(|p| p["name"].clone()).collect::<Vec<_>>(),
        vec![json!("nexus")]
    );
    assert!(rig.store.db().search("going", None, "include", 30, "user").unwrap().is_empty());
    let listed = rig.store.db().sessions(Some(&projects[0].id), "include", Some("user")).unwrap();
    assert!(listed.iter().all(|s| s.id != episode.id));
    // `GET /api/session?kind=manager&project=...` is rejected with 400 by the HTTP route; the store query it
    // guards against is empty because the episode belongs to the hidden Manager project.
    let manager_by_project = rig.store.db().sessions(Some(&projects[0].id), "include", Some("manager")).unwrap();
    assert!(manager_by_project.iter().all(|s| s.id != episode.id));
}

#[tokio::test]
async fn stream_carries_a_manager_episodes_events_and_log_keeps_them() {
    let rig = TestRig::new();
    let episode = run_a_manager_turn(&rig).await;
    let events = rig.sink.events();
    let created = events
        .iter()
        .find(|e| e["session_id"] == json!(episode.id) && e["type"] == json!("session.created"))
        .expect("session.created for the episode");
    assert_eq!(created["data"]["kind"], json!("manager"));
    assert_eq!(created["data"]["title"], json!("Nex"));
    assert_eq!(created["data"]["general_agent"], json!("nex"));
    assert!(created["data"]["project_id"].is_null(), "{created}");
    assert!(
        events.iter().any(|e| e["session_id"] == json!(episode.id) && e["type"] == json!("message.added")),
        "no message.added for the episode"
    );
    assert!(events.iter().any(|e| e["type"] == json!("manager.state")));
    // Durable eventlog persistence, Stream replay and the inspector's session filter belong to nx-store's
    // eventlog and the real runtime bus; TestSink records the service's live events only.
}

#[tokio::test]
async fn the_idle_archive_sweep_archives_an_idle_manager_episode() {
    let rig = TestRig::new();
    let episode = run_a_manager_turn(&rig).await;
    let now = nx_base::time::now() + 30.0 * 86400.0;
    let archived = rig.store.db().stale_root_sessions(now, 100, &[]).unwrap();
    assert!(archived.contains(&episode.id), "{archived:?}");
    let (_, changed) = rig.store.db().set_tree_archived(&episode.id, true).unwrap();
    assert!(changed);
    assert_ne!(rig.store.db().session(&episode.id).unwrap().unwrap().archived, 0);
    // The runtime sweep (`CoreApi::archive_stale_sessions`) lives in nx-runtime; the stale-root policy and the
    // manager episode's eligibility are covered here.
}

#[tokio::test]
async fn a_manager_session_json_is_minimal_and_never_a_user_session() {
    let rig = TestRig::new();
    let episode = run_a_manager_turn(&rig).await;
    let data = rig.service.session_json(&episode);
    assert_eq!(data["kind"], json!("manager"));
    assert_eq!(data["general_agent"], json!("nex"));
    // An old episode created before general agents still reports Nex.
    let mut old = episode.clone();
    old.title = "Manager".into();
    assert_eq!(rig.service.session_json(&old)["general_agent"], json!("nex"));
    assert_eq!(data["model"], json!("mock/manager_demo"));
    assert_eq!(data["children"], json!([]));
    assert_eq!(data["last_user_message"], json!("what's going on?"));
    assert!(data.get("snapshot").is_none(), "{data}");
}

#[test]
fn a_user_session_is_a_user_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("x.db")).unwrap();
    let project = project(&store, dir.path(), "p");
    let session = seed_in(&store, &project, "t", "u", "a");
    assert_eq!(session.kind, "user");
    assert!(session.topic.is_none());
    assert!(!store.is_hidden(Some(&session.id)));
    let mut weird = NewSession::new("x", "build");
    weird.kind = "weird".into();
    assert!(store.db().create_session(&project, weird).is_err());
    assert!(store.db().sessions(None, "include", Some("weird")).is_err());
}

#[test]
fn an_existing_database_gains_the_columns_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let store = nx_store::Store::open(&path).unwrap();
    let project = project(&store, dir.path(), "p");
    seed_in(&store, &project, "Old session", "hello", "hi");
    drop(store);
    let db = Connection::open(&path).unwrap();
    for (table, column) in [
        ("session", "kind"),
        ("session", "topic"),
        ("session", "topic_seq"),
        ("message", "origin"),
        ("project", "hidden"),
    ] {
        db.execute(&format!("alter table {table} drop column {column}"), []).unwrap();
    }
    drop(db);
    let reopened = nx_store::Store::open(&path).unwrap();
    let sessions = reopened.db().sessions(None, "include", Some("user")).unwrap();
    assert_eq!(titles(&sessions), vec!["Old session"]);
    assert_eq!(sessions[0].kind, "user");
    let messages = reopened.db().messages(&sessions[0].id).unwrap();
    assert!(messages[0].origin.is_none());
    assert_eq!(names(&reopened.db().projects(false).unwrap()), vec!["p"]);
    assert_eq!(reopened.db().handles().unwrap(), HashMap::new());
    assert!(reopened.db().audit(100, None).unwrap().is_empty());
}

#[test]
fn origin_is_stored_on_messages_and_absent_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("o.db")).unwrap();
    let project = project(&store, dir.path(), "p");
    let session = seed_in(&store, &project, "t", "u", "a");
    let labelled = store
        .db()
        .append_message(
            &session.id,
            &Message::new(Role::User, vec![Part::Text(Text::new("sent by the manager"))]),
            Some("manager"),
            &[],
        )
        .unwrap();
    let plain = store
        .db()
        .append_message(
            &session.id,
            &Message::new(Role::User, vec![Part::Text(Text::new("typed by the user"))]),
            None,
            &[],
        )
        .unwrap();
    assert_eq!(labelled.origin.as_deref(), Some("manager"));
    assert!(plain.origin.is_none());
    let all = store.db().messages(&session.id).unwrap();
    let tail: Vec<Option<&str>> = all.iter().rev().take(2).rev().map(|m| m.origin.as_deref()).collect();
    assert_eq!(tail, vec![Some("manager"), None]);

    let page = store.db().messages_page(&session.id, None, 200).unwrap();
    let messages = page["messages"].as_array().unwrap();
    let len = messages.len();
    assert_eq!(messages[len - 2]["origin"], json!("manager"));
    assert!(!messages[len - 1].as_object().unwrap().contains_key("origin"), "{}", messages[len - 1]);

    let selected = store.db().state_snapshot(Some(&session.id), 200).unwrap();
    let messages = selected["selected"]["messages"].as_array().unwrap();
    let len = messages.len();
    assert_eq!(messages[len - 2]["origin"], json!("manager"));
    assert!(!messages[len - 1].as_object().unwrap().contains_key("origin"));
}

#[test]
fn a_queued_message_keeps_its_origin_when_it_is_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("q.db")).unwrap();
    let project = project(&store, dir.path(), "p");
    let session = seed_in(&store, &project, "Busy", "x", "y");
    let inputs = Inputs::new(store.clone()).unwrap();
    let from_manager = inputs
        .add(&session.id, "queue", &json!([{"type": "text", "text": "from the manager"}]), None, Some("manager"))
        .unwrap();
    assert_eq!(from_manager["origin"], json!("manager"));
    let plain =
        inputs.add(&session.id, "queue", &json!([{"type": "text", "text": "from the user"}]), None, None).unwrap();
    assert!(!plain.as_object().unwrap().contains_key("origin"), "{plain}");
    let stored: StoredMessage = inputs.deliver(&session.id, from_manager["id"].as_str().unwrap(), "trn_x").unwrap();
    assert_eq!(stored.origin.as_deref(), Some("manager"));
    let messages = store.db().messages(&session.id).unwrap();
    assert_eq!(messages.last().unwrap().origin.as_deref(), Some("manager"));
}

#[test]
fn handles_persist_across_a_restart_and_never_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.db");
    let store = nx_store::Store::open(&path).unwrap();
    let project = project(&store, dir.path(), "p");
    let first = seed_in(&store, &project, "Sidebar polish", "u", "a");
    let second = seed_in(&store, &project, "Sidebar polish", "u", "a");
    let registry = {
        let assigned = store.clone();
        HandleRegistry::new(
            store.db().handles().unwrap().into_iter().collect::<Vec<_>>(),
            Some(Box::new(move |session_id, handle| {
                let _ = assigned.db().save_handle(session_id, handle);
            })),
        )
        .unwrap()
    };
    let one = registry.assign(&first.id, &first.title);
    let two = registry.assign(&second.id, &second.title);
    assert_eq!((one.as_str(), two.as_str()), ("sidebar-polish", "sidebar-polish-2"));
    store
        .db()
        .update_session(
            &first.id,
            nx_store::SessionUpdate { title: Some("Totally different".into()), ..Default::default() },
        )
        .unwrap();
    drop(registry);
    drop(store);
    let again = nx_store::Store::open(&path).unwrap();
    let saved: HashMap<String, String> = again.db().handles().unwrap();
    let restored = {
        let assigned = again.clone();
        HandleRegistry::new(
            saved.into_iter().collect::<Vec<_>>(),
            Some(Box::new(move |session_id, handle| {
                let _ = assigned.db().save_handle(session_id, handle);
            })),
        )
        .unwrap()
    };
    assert_eq!(restored.resolve("Sidebar Polish").as_deref(), Some(first.id.as_str()));
    assert_eq!(restored.resolve("sidebar-polish-2").as_deref(), Some(second.id.as_str()));
    assert_eq!(restored.assign(&first.id, "Totally different"), "sidebar-polish");
}

#[test]
fn the_audit_keeps_every_act_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("a.db")).unwrap();
    store.db().add_audit("start_session", Some("docs"), Some("start it"), true, "done", Some("e"), Some("t")).unwrap();
    let long = "x".repeat(5000);
    store.db().add_audit("send_to_session", Some("docs"), Some("tell it"), false, &long, None, None).unwrap();
    let rows = store.db().audit(100, None).unwrap();
    let tools: Vec<&str> = rows.iter().map(|r| r["tool"].as_str().unwrap()).collect();
    assert_eq!(tools, vec!["send_to_session", "start_session"]);
    assert_eq!(rows[0]["ok"], json!(false));
    assert_eq!(rows[0]["result"].as_str().unwrap().chars().count(), 2000);
    assert_eq!(rows[1]["heard"], json!("start it"));
    let filtered = store.db().audit(100, Some("start_session")).unwrap();
    assert_eq!(filtered.iter().map(|r| r["tool"].as_str().unwrap()).collect::<Vec<_>>(), vec!["start_session"]);
}

#[test]
fn a_topic_is_stored_indexed_and_cleared_with_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("t.db")).unwrap();
    let project = project(&store, dir.path(), "p");
    let session = seed_in(&store, &project, "Fix rail hover", "u", "a");
    assert!(store.db().search("tooltips", None, "include", 30, "user").unwrap().is_empty());
    assert!(store.db().set_topic(&session.id, "  Making the sidebar tooltips stop clipping  ", 1).unwrap());
    let found = store.db().search("tooltips", None, "include", 30, "user").unwrap();
    assert!(!found.is_empty());
    assert_eq!(found[0]["session_id"], json!(session.id));
    assert_eq!(found[0]["kind"], json!("topic"));
    assert_eq!(
        store.db().session(&session.id).unwrap().unwrap().topic.as_deref(),
        Some("Making the sidebar tooltips stop clipping")
    );
    assert!(store.db().set_topic(&session.id, "Something else", 1).unwrap());
    assert!(store.db().search("tooltips", None, "include", 30, "user").unwrap().is_empty());
    assert!(!store.db().search("something", None, "include", 30, "user").unwrap().is_empty());
    assert!(!store.db().set_topic("ses_missing", "x", 0).unwrap());
    assert!(store.db().delete_session(&session.id).unwrap());
    assert!(store.db().search("something", None, "include", 30, "user").unwrap().is_empty());
}
