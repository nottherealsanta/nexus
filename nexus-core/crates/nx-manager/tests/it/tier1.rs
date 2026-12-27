//! Tier 1 end to end: the deterministic matcher picks an action, the Manager tool runs it, or Luna gets the turn.

use std::sync::Arc;

use nx_manager::menu::Binding;
use nx_manager::service::{ManagerService, VoiceFront};
use nx_manager::tools::fingerprint;
use nx_store::NewSession;
use nx_types::{Project, Role, Session};
use serde_json::{Value, json};

use crate::support::*;

struct Rig {
    _dir: tempfile::TempDir,
    h: ServiceRig,
    qid: String,
    question: Value,
    approval: Value,
    approval_id: String,
    auth: Session,
    docs: Session,
    login: Session,
    wake: Session,
    voice: Arc<FakeVoice>,
}

struct ServiceRig {
    store: nx_store::Store,
    runtime: Arc<FakeRuntime>,
    service: Arc<ManagerService>,
    stream: String,
}

fn seed(h: &ServiceRig, project: &Project, title: &str) -> Session {
    let mut new = NewSession::new(title, "build");
    new.directory = Some(project.path.clone());
    let session = h.store.db().create_session(project, new).unwrap();
    let msg = nx_types::Message::new(Role::User, vec![nx_types::Part::Text(nx_types::Text::new("hi"))]);
    h.store.db().append_message(&session.id, &msg, None, &[]).unwrap();
    let answer = nx_types::Message::new(Role::Assistant, vec![nx_types::Part::Text(nx_types::Text::new("ok"))]);
    let turn = h.store.db().start_turn(&session.id, None, None, None, None, None).unwrap();
    h.store.db().append_message(&session.id, &answer, None, &[]).unwrap();
    h.store.db().finish_turn(turn["id"].as_str().unwrap(), "completed", 1, None).unwrap();
    h.store.db().session(&session.id).unwrap().unwrap()
}

impl Rig {
    async fn new(present_world: bool) -> Self {
        test_home();
        let dir = tempfile::tempdir().unwrap();
        let store = nx_store::Store::open(dir.path().join("nexus.db")).unwrap();
        write_config(dir.path(), "duplex", "mock/manager_demo");
        let sink = TestSink::new();
        let runtime = FakeRuntime::new(store.clone(), sink.clone());
        let views = FakeViews::new();
        views.attach("stream_t1");
        let service = make_service(runtime.clone(), store.clone(), dir.path(), Some(views.clone()));
        let h = ServiceRig { store, runtime: runtime.clone(), service, stream: "stream_t1".into() };
        h.service.start(&h.stream, "tui", true).await.unwrap();
        let voice = FakeVoice::new(true);
        h.service.with_state(|state| state.live = Some(voice.clone() as Arc<dyn VoiceFront>));
        let project = project(&h.store, dir.path(), "nexus");
        let auth = seed(&h, &project, "auth-refactor");
        let docs = seed(&h, &project, "docs-pass");
        let wake = seed(&h, &project, "wake-word");
        let login = seed(&h, &project, "login-bug");
        let _terraform = seed(&h, &project, "terraform-migration");
        let qid = "qst_auth".to_owned();
        let question = json!({
            "id": qid,
            "session_id": auth.id,
            "questions": [{
                "id": "db",
                "question": "Which database should the migration target?",
                "options": [{"id": "pg", "label": "Postgres"}, {"id": "lite", "label": "SQLite"}]
            }]
        });
        let approval_id = "per_docs".to_owned();
        let approval = json!({
            "id": approval_id,
            "session_id": docs.id,
            "tool": "bash",
            "call_id": "c1",
            "args": {"command": "rm -rf build/"},
            "grant": "bash: rm -rf build/"
        });
        if present_world {
            h.runtime.state().questions.push(question.clone());
            h.runtime.state().approvals.push(nx_types::Approval {
                id: approval_id.clone(),
                session_id: docs.id.clone(),
                request: approval.clone(),
            });
            h.runtime.state().running.insert(wake.id.clone(), tokio::spawn(async {}));
            present(&h.service, &qid, &question);
            present(&h.service, &approval_id, &approval);
        }
        Self { _dir: dir, h, qid, question, approval, approval_id, auth, docs, login, wake, voice }
    }

    fn live_utterance(&self, heard: &str) {
        let call = self.h.service.current_call().expect("active call");
        self.h.service.live_utterance(&call, heard, Some("7"));
    }
}

fn present(service: &Arc<ManagerService>, item_id: &str, request: &Value) {
    let print = fingerprint(request);
    service.with_state(|state| {
        state.presented.insert(item_id.to_owned(), (print, 0));
    });
}

async fn settle(service: &Arc<ManagerService>) {
    until(
        || {
            !service.is_working()
                && service.queue_len() == 0
                && service.current_call().is_some_and(|c| c.phase == "idle")
        },
        "the Manager to settle",
    )
    .await;
}

fn outcome(binding: Option<Binding>) -> String {
    match binding {
        None => "luna".into(),
        Some(b) => match b.action.as_str() {
            "answer" => format!("answer:{}", b.label),
            "decide" => if b.allow == Some(true) { "allow" } else { "deny" }.into(),
            other => format!("{other}:{}", b.handle),
        },
    }
}

async fn delegate(rig: &Rig, heard: &str) {
    rig.live_utterance(heard);
    settle(&rig.h.service).await;
}

#[tokio::test]
async fn matcher_rules_match_python() {
    let rig = Rig::new(true).await;
    let cases = [
        ("Tell author refactor to use posters.", "answer:Postgres"),
        ("For the author factor, option 2.", "answer:SQLite"),
        ("Go with SQ light.", "answer:SQLite"),
        ("Postgres", "answer:Postgres"),
        ("Postgres please", "answer:Postgres"),
        ("Option one", "answer:Postgres"),
        ("The second one", "answer:SQLite"),
        ("two", "answer:SQLite"),
        ("auth refactor, go with posters", "answer:Postgres"),
        ("use Postgres for the docs pass", "luna"),
        ("use SQLite or Postgres", "luna"),
        ("option three", "luna"),
        ("Postgres, and ask wake word to stop", "luna"),
        ("Yes", "allow"),
        ("no", "deny"),
        ("yes please", "allow"),
        ("don't do it", "deny"),
        ("yes, docs pass", "allow"),
        ("yes and no", "luna"),
        ("yes to the login bug", "luna"),
        ("approve everything", "luna"),
        ("Allow it", "allow"),
        ("Ask the docks passive it's sure, yes.", "luna"),
        ("ok what is it deleting", "luna"),
        ("Yes, let the docs pass run that.", "allow"),
        ("No, deny the doxpass command.", "deny"),
        ("Ask wake word how it is going", "relay:wake-word"),
        ("Can you please tell the login bug to rebase", "relay:login-bug"),
        ("Say to terraform migration that tests are due", "relay:terraform-migration"),
        ("What did the login bug change", "luna"),
        ("Tell wake word and login bug to stop", "luna"),
        ("Ask docs pass yes or no", "luna"),
        ("Ask the weather", "luna"),
        ("Tell author factor to use postcards.", "luna"),
        ("Tell me about the auth refactor", "luna"),
        ("Ask docs pass what it's deleting", "relay:docs-pass"),
        ("Can you ask wake word to run the tests", "relay:wake-word"),
        ("Start a new session in Nexus to add dark mode to settings", "luna"),
        ("What's up?", "luna"),
        ("Summarize what the docs pass changed", "luna"),
        ("Use Postgres for the docs pass", "luna"),
        ("Ask everything", "luna"),
    ];
    for (heard, expected) in cases {
        assert_eq!(outcome(rig.h.service.match_heard(heard)), expected, "{heard:?}");
    }
}

#[tokio::test]
async fn answer_runs_locally_and_records_the_exchange() {
    let rig = Rig::new(true).await;
    delegate(&rig, "Tell author refactor to use posters.").await;
    {
        let state = rig.h.runtime.state();
        assert!(state.prompts.is_empty(), "no Luna prompt when the tool succeeded");
        assert_eq!(state.question_replies.len(), 1);
        let (session_id, request_id, answers, via, heard) = &state.question_replies[0];
        assert_eq!(session_id, &rig.auth.id);
        assert_eq!(request_id, &rig.qid);
        assert_eq!(answers, &json!([{"question_id": "db", "selected": ["pg"], "text": null}]));
        assert_eq!(via.as_deref(), Some("manager"));
        assert!(heard.as_deref().unwrap().starts_with("Tell author refactor"));
    }
    assert!(rig.h.runtime.state().questions.is_empty());
    let spoken = rig.voice.spoken.lock().unwrap().clone();
    assert_eq!(spoken, vec![("Answered auth-refactor: Postgres.".to_owned(), Some("7".to_owned()))]);
    let episode = rig.h.service.debug_session().await;
    let messages = rig.h.store.db().messages(episode["id"].as_str().unwrap()).unwrap();
    let last_two: Vec<&nx_types::StoredMessage> = messages.iter().rev().take(2).collect();
    assert_eq!(last_two[1].message.role, Role::User);
    assert!(
        matches!(&last_two[1].message.parts[0], nx_types::Part::Text(t) if t.text.contains("Tell author refactor to use posters."))
    );
    assert_eq!(last_two[0].message.role, Role::Assistant);
    assert!(
        matches!(&last_two[0].message.parts[0], nx_types::Part::Text(t) if t.text == "Answered auth-refactor: Postgres.")
    );
}

#[tokio::test]
async fn deny_runs_locally_and_records_the_reply() {
    let rig = Rig::new(true).await;
    delegate(&rig, "No, deny the doxpass command.").await;
    let state = rig.h.runtime.state();
    assert!(state.prompts.is_empty());
    assert!(state.approvals.is_empty());
    assert_eq!(state.replies.len(), 1);
    assert_eq!(state.replies[0].1, rig.approval_id);
    assert!(!state.replies[0].2);
    assert_eq!(state.replies[0].3.via.as_deref(), Some("manager"));
    drop(state);
    let spoken = rig.voice.spoken.lock().unwrap().clone();
    assert_eq!(spoken, vec![("Denied docs-pass to run: rm -rf build/.".to_owned(), Some("7".to_owned()))]);
}

#[tokio::test]
async fn relay_sends_the_heard_words_verbatim() {
    let rig = Rig::new(true).await;
    delegate(&rig, "Tell the login bug session to also update the change log.").await;
    let episode = rig.h.service.debug_session().await;
    let state = rig.h.runtime.state();
    let calls: Vec<&(String, String, nx_types::PromptOptions)> =
        state.prompt_calls.iter().filter(|(session_id, _, _)| session_id == &rig.login.id).collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "Tell the login bug session to also update the change log.");
    assert_eq!(calls[0].2.via.as_deref(), Some("manager"));
    assert!(state.prompts.iter().all(|(session, _)| session != episode["id"].as_str().unwrap()));
    drop(state);
    let spoken = rig.voice.spoken.lock().unwrap().clone();
    assert_eq!(spoken, vec![("Sent your words to login-bug.".to_owned(), Some("7".to_owned()))]);
}

#[tokio::test]
async fn unmatched_words_are_a_luna_turn() {
    let rig = Rig::new(true).await;
    rig.h.runtime.push_script(silent_script());
    delegate(&rig, "Summarize what the docs pass changed").await;
    let state = rig.h.runtime.state();
    assert_eq!(state.prompts.len(), 1);
    assert!(state.questions.iter().any(|q| q["id"] == rig.qid.as_str()));
    assert!(state.approvals.iter().any(|a| a.id == rig.approval_id));
    assert!(state.running.contains_key(&rig.wake.id));
}

#[tokio::test]
async fn refused_tool_falls_back_to_luna() {
    let rig = Rig::new(false).await;
    rig.h.runtime.state().questions.push(rig.question.clone());
    rig.h.runtime.push_script(silent_script());
    delegate(&rig, "Postgres").await;
    let state = rig.h.runtime.state();
    assert_eq!(state.prompts.len(), 1);
    assert!(state.questions.iter().any(|q| q["id"] == rig.qid.as_str()));
    assert!(state.question_replies.is_empty());
}

#[tokio::test]
async fn only_the_lfm_path_runs_locally() {
    let rig = Rig::new(true).await;
    let voice = FakeVoice::new(false);
    rig.h.service.with_state(|state| state.live = Some(voice as Arc<dyn VoiceFront>));
    rig.h.runtime.push_script(silent_script());
    delegate(&rig, "Postgres").await;
    let state = rig.h.runtime.state();
    assert_eq!(state.prompts.len(), 1);
    assert!(state.questions.iter().any(|q| q["id"] == rig.qid.as_str()));
}

#[tokio::test]
async fn pending_count_is_the_presented_items() {
    let rig = Rig::new(false).await;
    rig.h.runtime.state().approvals.push(nx_types::Approval {
        id: rig.approval_id.clone(),
        session_id: rig.docs.id.clone(),
        request: rig.approval.clone(),
    });
    assert_eq!(rig.h.service.menu_pending_count(), 0);
    present(&rig.h.service, &rig.approval_id, &rig.approval);
    assert_eq!(rig.h.service.menu_pending_count(), 1);
    rig.h.runtime.state().questions.push(rig.question.clone());
    present(&rig.h.service, &rig.qid, &rig.question);
    assert_eq!(rig.h.service.menu_pending_count(), 2);
}
