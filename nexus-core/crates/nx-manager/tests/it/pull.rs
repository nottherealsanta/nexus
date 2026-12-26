//! The Manager pulls: it never speaks or raises a card unprompted, reports pending items on request, and every
//! turn reflects the current pending state (resolved items said as resolved).

use nx_manager::prompt::PROMPT;
use nx_manager::turn::TurnState;
use nx_types::{Part, Role, Session};
use serde_json::json;

use crate::support::*;

fn session(rig: &TestRig, title: &str) -> Session {
    let project = rig.project("nexus");
    rig.seed(&project, title, "u", "a")
}

fn user_texts(rig: &TestRig) -> Vec<String> {
    let episode = rig.service.current_episode().expect("episode");
    rig.store
        .db()
        .messages(&episode.id)
        .unwrap()
        .into_iter()
        .filter(|message| message.message.role == Role::User)
        .map(|message| {
            message
                .message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect()
}

fn set_turn(rig: &TestRig, heard: &str, index: i64) {
    let turn = TurnState::new(format!("mt_{index}"), "typed", heard, index);
    rig.service.with_state(|state| state.turn = Some(turn));
}

#[tokio::test]
async fn a_question_or_approval_during_a_call_produces_no_speech_or_card() {
    let rig = TestRig::new();
    let s = session(&rig, "Auth refactor");
    let aid = rig.pending_approval(&s, "alembic upgrade head");
    rig.start().await.unwrap();
    let qid = rig.pending_question(&s, "Which database should the test use?");
    rig.sink
        .publish_now(
            "session.error",
            json!({"kind": "provider", "message": "boom"}),
            nx_types::Publish::session(s.id.clone()),
        )
        .unwrap();
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(rig.of("manager.speech").is_empty(), "{:?}", rig.spoken());
    assert!(rig.of("manager.card").is_empty());
    assert!(rig.service.stage.payload().is_none());
    assert!(rig.service.status()["call"]["card"].is_null());
    let state = rig.runtime.state();
    assert!(state.questions.iter().any(|q| q["id"] == json!(qid)), "question vanished");
    assert!(state.approvals.iter().any(|a| a.id == aid), "approval vanished");
}

#[tokio::test]
async fn a_resolved_pending_item_is_stated_as_resolved_in_the_next_turn() {
    let rig = TestRig::new();
    let s = session(&rig, "Auth refactor");
    let qid = rig.pending_question(&s, "Which database should the test use?");
    rig.start().await.unwrap();
    rig.say("what's waiting?").await;
    let first = user_texts(&rig).pop().unwrap();
    assert!(first.contains("needs answer"), "{first}");

    rig.runtime.state().questions.retain(|q| q["id"] != json!(qid));
    rig.say("what's new?").await;
    let second = user_texts(&rig).pop().unwrap();
    assert!(
        second.contains("Question in auth-refactor was answered in the session; no longer pending"),
        "{second}"
    );
}

#[tokio::test]
async fn overview_lists_every_needs_you_session_and_all_pending_requests() {
    let rig = TestRig::new();
    let sessions: Vec<Session> = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta"]
        .into_iter()
        .map(|name| session(&rig, &format!("Task {name}")))
        .collect();
    for (n, s) in sessions.iter().enumerate() {
        let questions = json!([{
            "id": "db",
            "question": format!("Which option for task {n}?"),
            "options": [],
            "multiple": false,
            "allow_free_text": true,
        }]);
        rig.add_question(s, questions);
    }
    set_turn(&rig, "what's waiting", 1);
    let out = rig
        .service
        .tools
        .call(&rig.service, "overview", json!({}), None)
        .await
        .unwrap();
    assert!(out.contains("Needs the user: 7"), "{out}");
    assert!(!out.contains("more not listed"), "{out}");
    for (n, s) in sessions.iter().enumerate() {
        let handle = rig.service.retriever.handle_for(s);
        assert!(out.contains(&handle), "missing {handle}:\n{out}");
        assert!(out.contains(&format!("Which option for task {n}?")), "missing task {n}:\n{out}");
    }
}

#[tokio::test]
async fn answer_question_works_after_overview_reported_it() {
    let rig = TestRig::new();
    let s = session(&rig, "Auth refactor");
    let qid = rig.pending_question(&s, "Which database should the test use?");
    let handle = rig.service.retriever.handle_for(&s);
    set_turn(&rig, "what's waiting?", 1);
    let out = rig
        .service
        .tools
        .call(&rig.service, "overview", json!({}), None)
        .await
        .unwrap();
    assert!(out.contains(&qid), "{out}");
    assert!(out.contains("Which database should the test use?"), "{out}");
    set_turn(&rig, "Postgres please", 2);
    let result = rig
        .service
        .tools
        .call(
            &rig.service,
            "answer_question",
            json!({"handle": handle, "question": qid, "answers": [{"question_id": "db", "selected": ["Postgres"]}]}),
            None,
        )
        .await
        .unwrap();
    assert!(result.contains("Answered"), "{result}");
    let state = rig.runtime.state();
    assert!(state.questions.iter().all(|q| q["id"] != json!(qid)));
    assert_eq!(state.question_replies.len(), 1);
    let answers = &state.question_replies[0].2;
    assert_eq!(answers[0]["selected"], json!(["pg"]), "{answers}");
}

#[test]
fn the_system_prompt_asks_for_pull_and_trusts_the_state_block() {
    assert!(PROMPT.contains("Do not bring up pending approvals"));
    assert!(PROMPT.contains("check with overview"));
    assert!(PROMPT.contains("trust it over earlier"));
}
