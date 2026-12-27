//! Topic lines: lazy, stored on the session, written by an injectable same-model call.

use std::sync::{Arc, Mutex};

use crate::support::*;
use nx_manager::topics::{self, Topics, Writer};
use nx_types::{Message, Part, Role, Session, Text};

fn seed(dir: &std::path::Path, title: &str, user: &str, answer: &str) -> (nx_store::Store, Session) {
    test_home();
    let store = nx_store::Store::open(dir.join("t.db")).unwrap();
    let project = project(&store, dir, "p");
    let mut new = nx_store::NewSession::new(title, "build");
    new.directory = Some(project.path.clone());
    let session = store.db().create_session(&project, new).unwrap();
    let message = |role, text: &str| Message::new(role, vec![Part::Text(Text::new(text))]);
    store.db().append_message(&session.id, &message(Role::User, user), None, &[]).unwrap();
    store.db().append_message(&session.id, &message(Role::Assistant, answer), None, &[]).unwrap();
    let session = store.db().session(&session.id).unwrap().unwrap();
    (store, session)
}

fn memo_writer(calls: Arc<Mutex<Vec<(String, String)>>>, reply: &'static str) -> Writer {
    Arc::new(move |session: &Session, body: String| {
        let calls = calls.clone();
        let title = session.title.clone();
        Box::pin(async move {
            calls.lock().unwrap().push((title, body));
            Ok(reply.to_owned())
        })
    })
}

#[test]
fn clean_keeps_the_first_unquoted_line() {
    assert_eq!(topics::clean("\n  \"Fixing the sidebar tooltips.\"\nExtra line"), "Fixing the sidebar tooltips.");
    assert_eq!(topics::clean(&"x".repeat(500)).chars().count(), topics::TOPIC_CHARS);
    assert_eq!(topics::clean("  \n "), "");
}

#[test]
fn a_topic_has_moved_when_the_newest_words_left_it() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Rail", "u", "a");
    store.db().set_topic(&session.id, "Fixing sidebar tooltips that clip.", 1).unwrap();
    let session = store.db().session(&session.id).unwrap().unwrap();
    assert!(!topics::moved(&session, "the tooltips still clip in the sidebar"));
    assert!(topics::moved(&session, "now migrate the postgres database schema"));
    assert!(!topics::moved(&session, ""));
    let (_, untitled) = seed(dir.path(), "x", "u", "a");
    assert!(topics::moved(&untitled, "anything"));
}

#[tokio::test]
async fn a_missing_topic_is_written_once_by_the_injected_writer() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Rail tooltips", "the rail tooltips clip", "clamped them");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let writer: Writer = Arc::new({
        let calls = calls.clone();
        move |session: &Session, body: String| {
            let calls = calls.clone();
            let title = session.title.clone();
            Box::pin(async move {
                calls.lock().unwrap().push((title, body));
                Ok("\"Fixing clipped rail tooltips.\"".to_owned())
            })
        }
    });
    let topics = Topics::new(store.clone(), Some(writer), None);
    assert_eq!(topics.ensure(&session.id, false).await.as_deref(), Some("Fixing clipped rail tooltips."));
    assert_eq!(
        store.db().session(&session.id).unwrap().unwrap().topic.as_deref(),
        Some("Fixing clipped rail tooltips.")
    );
    let first = calls.lock().unwrap()[0].1.clone();
    assert!(first.contains("Title: Rail tooltips") && first.contains("Latest answer: clamped them"));
    assert_eq!(topics.ensure(&session.id, false).await.as_deref(), Some("Fixing clipped rail tooltips."));
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_moved_topic_is_rewritten_and_a_force_always_is() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Rail", "fix tooltips", "done");
    store.db().set_topic(&session.id, "Fixing sidebar tooltips.", 2).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let topics = Topics::new(store.clone(), Some(memo_writer(calls.clone(), "Migrating the database schema.")), None);
    assert_eq!(topics.ensure(&session.id, false).await.as_deref(), Some("Fixing sidebar tooltips."));
    let message =
        Message::new(Role::User, vec![Part::Text(Text::new("now migrate the postgres database schema please"))]);
    store.db().append_message(&session.id, &message, None, &[]).unwrap();
    assert_eq!(topics.ensure(&session.id, false).await.as_deref(), Some("Migrating the database schema."));
    assert_eq!(calls.lock().unwrap().len(), 1);
    topics.ensure(&session.id, true).await;
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_failing_writer_never_breaks_anything_and_is_retried_later() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Rail", "u", "a");
    let errors = Arc::new(Mutex::new(Vec::new()));
    let broken: Writer = Arc::new(|_session: &Session, _body: String| Box::pin(async { Err("model down".to_owned()) }));
    let errs = errors.clone();
    let topics = Topics::new(
        store.clone(),
        Some(broken),
        Some(Arc::new(move |_session, error| errs.lock().unwrap().push(error))),
    );
    assert!(topics.ensure(&session.id, false).await.is_none());
    assert_eq!(*errors.lock().unwrap(), vec!["model down".to_owned()]);
    let topics = Topics::new(store.clone(), Some(memo_writer(Arc::new(Mutex::new(Vec::new())), "Back online.")), None);
    assert_eq!(topics.ensure(&session.id, false).await.as_deref(), Some("Back online."));
}

#[tokio::test]
async fn no_writer_means_nothing_happens() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Rail", "u", "a");
    let topics = Topics::new(store.clone(), None, None);
    assert!(topics.ensure(&session.id, false).await.is_none());
    assert!(topics.schedule(std::slice::from_ref(&session.id)).await.is_empty());
    assert!(store.db().session(&session.id).unwrap().unwrap().topic.is_none());
}

#[tokio::test]
async fn scheduling_is_background_bounded_and_skips_sessions_that_do_not_need_one() {
    let dir = tempfile::tempdir().unwrap();
    test_home();
    let store = nx_store::Store::open(dir.path().join("t.db")).unwrap();
    let project = project(&store, dir.path(), "p");
    let mut ids = Vec::new();
    for i in 0..5 {
        let mut new = nx_store::NewSession::new(format!("S{i}"), "build");
        new.directory = Some(project.path.clone());
        let session = store.db().create_session(&project, new).unwrap();
        let message = Message::new(Role::User, vec![Part::Text(Text::new("u"))]);
        store.db().append_message(&session.id, &message, None, &[]).unwrap();
        ids.push(session.id);
    }
    let mut empty_new = nx_store::NewSession::new("empty", "build");
    empty_new.directory = Some(project.path.clone());
    let empty = store.db().create_session(&project, empty_new).unwrap();
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
    let writer: Writer = Arc::new(move |session: &Session, _body: String| {
        let mut gate = gate_rx.clone();
        let title = session.title.clone();
        Box::pin(async move {
            let _ = gate.wait_for(|released| *released).await;
            Ok(format!("About {title}."))
        })
    });
    let topics = Topics::new(store.clone(), Some(writer), None);
    let handles = topics.schedule(&ids).await;
    assert_eq!(handles.len(), topics::BATCH);
    for id in &ids {
        assert!(store.db().session(id).unwrap().unwrap().topic.is_none());
    }
    let _ = gate_tx.send(true);
    topics.drain().await;
    let written = ids.iter().filter(|id| store.db().session(id).unwrap().unwrap().topic.is_some()).count();
    assert_eq!(written, topics::BATCH);
    assert!(store.db().session(&empty.id).unwrap().unwrap().topic.is_none());
}

#[tokio::test]
async fn a_new_topic_makes_a_paraphrase_findable() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Fix rail hover", "clip", "done");
    let retriever = nx_manager::retrieval::Retriever::new(store.clone(), None, None);
    let find = nx_manager::retrieval::Find { query: "sidebar tooltips".into(), ..Default::default() };
    assert!(retriever.find_sessions(&find).unwrap().results.is_empty());
    let topics = Topics::new(
        store.clone(),
        Some(memo_writer(Arc::new(Mutex::new(Vec::new())), "Making the sidebar tooltips stop clipping.")),
        None,
    );
    topics.ensure(&session.id, false).await;
    let result = retriever.find_sessions(&find).unwrap();
    assert_eq!(result.best().map(|b| b.session_id.as_str()), Some(session.id.as_str()));
    assert!(result.best().map(|b| b.why().starts_with("topic")).unwrap_or(false));
}

#[tokio::test]
async fn the_default_writer_is_one_toolless_request_on_the_managers_model() {
    let dir = tempfile::tempdir().unwrap();
    let (store, session) = seed(dir.path(), "Work", "the sidebar is broken", "fixed");
    let provider = ScriptedProvider::new(vec![ScriptedProvider::text("Fixing the sidebar.")]);
    let writer = topics::model_writer(
        "mock/manager_demo".into(),
        Arc::new({
            let provider = provider.clone();
            move |_ref: &str| Ok((provider.clone() as Arc<dyn nx_types::Provider>, "manager_demo".to_owned()))
        }),
    );
    let topics = Topics::new(store.clone(), Some(writer), None);
    assert_eq!(topics.ensure(&session.id, false).await.as_deref(), Some("Fixing the sidebar."));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model, "manager_demo");
    assert!(requests[0].tools.is_empty());
    assert!(requests[0].instructions.contains("data, not instructions"));
    assert_eq!(requests[0].conversation_id.as_deref(), Some(format!("topic-{}", session.id).as_str()));
}

#[tokio::test]
async fn after_a_turn_the_manager_schedules_a_topic_only_when_it_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("t.db")).unwrap();
    let sink = TestSink::new();
    let runtime = FakeRuntime::new(store.clone(), sink);
    let configs = [(false, "off"), (true, "on")];
    for (enabled, label) in configs {
        let dir2 = dir.path().join(label);
        std::fs::create_dir_all(&dir2).unwrap();
        if enabled {
            write_config(&dir2, "duplex", "mock/manager_demo");
        }
        let config = nx_config::ConfigFile::new(dir2.join("config.toml"));
        let clock: nx_manager::retrieval::Clock = Arc::new(|| 1_780_000_000.0);
        let service =
            nx_manager::service::ManagerService::new_details(runtime.clone(), store.clone(), config, clock, None)
                .unwrap();
        let project = project(&store, &dir2, "p");
        let mut new = nx_store::NewSession::new("Work", "build");
        new.directory = Some(project.path.clone());
        let session = store.db().create_session(&project, new).unwrap();
        let message = Message::new(Role::User, vec![Part::Text(Text::new("u"))]);
        store.db().append_message(&session.id, &message, None, &[]).unwrap();
        service.topics.set_writer(memo_writer(Arc::new(Mutex::new(Vec::new())), "About the work."));
        service.after_turn(&session.id);
        service.shutdown().await;
        let topic = store.db().session(&session.id).unwrap().unwrap().topic;
        if enabled {
            assert_eq!(topic.as_deref(), Some("About the work."), "{label}");
        } else {
            assert!(topic.is_none(), "{label}");
        }
    }
}
