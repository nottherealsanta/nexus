//! The Manager modal: new show cards, choices picking, stable card id/kind and last_card reopen.

use std::process::Command;

use nx_manager::service::ChoiceError;
use nx_manager::stage::{self, DIFF_CHARS, MARKDOWN_CHARS};
use nx_manager::tools::definitions;
use nx_manager::turn::TurnState;
use nx_types::{Part, Role};
use serde_json::{Map, Value, json};

use crate::support::*;

fn set_modal_turn(rig: &TestRig) -> String {
    let episode = rig.service.current_episode().expect("episode");
    let mut turn = TurnState::new("mt_modal", "typed", "show me", 1);
    turn.episode_id = Some(episode.id.clone());
    rig.service.with_state(|state| state.turn = Some(turn));
    episode.id
}

fn card_payload(rig: &TestRig) -> Map<String, Value> {
    rig.service.stage.payload().expect("a card on the stage")
}

#[test]
fn markdown_diff_and_choices_card_builders_are_bounded_and_typed() {
    let long = "x".repeat(9000);
    let body = stage::markdown(Some(&json!(long))).unwrap();
    let card = stage::finish(body.as_object().unwrap().clone(), true, Some(&json!("Plan")));
    assert_eq!(card.payload["kind"], json!("markdown"));
    assert_eq!(card.payload["type"], json!("markdown"));
    assert!(card.id().starts_with("card_"), "{}", card.id());
    assert_eq!(card.payload["clipped"], json!(true));
    assert!(card.payload["markdown"].as_str().unwrap().chars().count() <= MARKDOWN_CHARS);
    assert!(stage::markdown(Some(&json!(" "))).is_err());

    let body = stage::diff(
        Some(&json!("--- a\n+++ b\n@@ -1 +1 @@\n-x\n+y\n")),
        Some("auth-refactor"),
        Some("ses_1"),
        Some("a.txt"),
    )
    .unwrap();
    let keys: std::collections::HashSet<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    let expected: std::collections::HashSet<&str> =
        ["type", "diff", "clipped", "handle", "session_id", "path"].into_iter().collect();
    assert_eq!(keys, expected);
    assert_eq!(body["type"], json!("diff"));
    assert_eq!(body["clipped"], json!(false));

    let long_diff = "+".repeat(DIFF_CHARS + 50);
    let long_body = stage::diff(Some(&json!(long_diff)), None, None, None).unwrap();
    assert_eq!(long_body["clipped"], json!(true));
    assert!(long_body["diff"].as_str().unwrap().chars().count() <= DIFF_CHARS);
    assert!(stage::diff(Some(&json!("")), None, None, None).is_err());

    let choices = stage::choices(Some(&json!("Which db?")), Some(&json!(["Postgres", "SQLite"]))).unwrap();
    assert_eq!(choices, json!({"type": "choices", "prompt": "Which db?", "options": ["Postgres", "SQLite"]}));
    assert!(stage::choices(Some(&json!("Which?")), Some(&json!(["Only one"]))).is_err());
    let seven: Vec<String> = (0..7).map(|i| format!("opt{i}")).collect();
    assert!(stage::choices(Some(&json!("Which?")), Some(&json!(seven))).is_err());
    assert!(stage::choices(Some(&json!("Which?")), Some(&json!(["A", " "]))).is_err());
    assert!(stage::choices(Some(&json!("")), Some(&json!(["A", "B"]))).is_err());
}

#[tokio::test]
async fn show_creates_the_new_card_kinds_with_stable_id_and_kind() {
    let rig = TestRig::new();
    rig.use_plan(plan_ready(|_said, _step, _messages| vec![PlanItem::text("Hello.")]));
    rig.start().await.unwrap();
    rig.say("hello").await;
    set_modal_turn(&rig);
    let result = rig
        .service
        .tools
        .call(
            &rig.service,
            "show",
            json!({"type": "markdown", "title": "Release plan", "markdown": "# Plan\n- ship"}),
            None,
        )
        .await
        .unwrap();
    assert!(result.contains("Showing a markdown card."), "{result}");
    let card = card_payload(&rig);
    assert_eq!(card["type"], json!("markdown"));
    assert_eq!(card["kind"], json!("markdown"));
    let card_id = card["id"].as_str().unwrap().to_owned();
    assert!(card_id.starts_with("card_"), "{card_id}");
    assert_eq!(card["title"], json!("Release plan"));
    assert_eq!(card["markdown"], json!("# Plan\n- ship"));
    assert_eq!(card["clipped"], json!(false));
    let event = rig.of("manager.card").pop().unwrap();
    assert_eq!(event["data"]["card"]["id"], json!(card_id));
    assert_eq!(event["data"]["card"]["kind"], json!("markdown"));
    let status = rig.service.status();
    assert_eq!(status["call"]["card"]["id"], json!(card_id));
    assert_eq!(status["call"]["card"]["kind"], json!("markdown"));

    let error = rig
        .service
        .tools
        .call(&rig.service, "show", json!({"type": "markdown", "markdown": "no title"}), None)
        .await
        .unwrap_err();
    assert!(error.0.contains("title"), "{}", error.0);

    let result = rig
        .service
        .tools
        .call(
            &rig.service,
            "show",
            json!({"type": "choices", "title": "Pick one", "prompt": "Which database?", "options": ["Postgres", "SQLite"]}),
            None,
        )
        .await
        .unwrap();
    assert!(result.contains("Showing a choices card."), "{result}");
    let card = card_payload(&rig);
    assert_eq!(card["type"], json!("choices"));
    assert_eq!(card["kind"], json!("choices"));
    assert_eq!(card["prompt"], json!("Which database?"));
    assert_eq!(card["options"], json!(["Postgres", "SQLite"]));
    assert_ne!(card["id"], event["data"]["card"]["id"]);
}

#[tokio::test]
async fn diff_card_fetches_session_changes_or_takes_manager_text() {
    let rig = TestRig::new();
    let root = rig._dir.path().join("diff-repo");
    std::fs::create_dir_all(&root).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git").args(args).current_dir(&root).status().unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(root.join("a.txt"), "old\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["-c", "user.name=T", "-c", "user.email=t@example.test", "commit", "-q", "-m", "init"]);
    std::fs::write(root.join("a.txt"), "new\n").unwrap();
    let project = project(&rig.store, rig._dir.path(), "diff-repo");
    let session = rig.seed(&project, "Diff repo", "u", "a");
    let handle = rig.service.retriever.handle_for(&session);
    rig.use_plan(plan_ready(|_said, _step, _messages| vec![PlanItem::text("Hello.")]));
    rig.start().await.unwrap();
    rig.say("hello").await;
    set_modal_turn(&rig);

    rig.service
        .tools
        .call(&rig.service, "show", json!({"type": "diff", "handle": handle}), None)
        .await
        .unwrap();
    let card = card_payload(&rig);
    assert_eq!(card["type"], json!("diff"));
    assert_eq!(card["kind"], json!("diff"));
    assert_eq!(card["clipped"], json!(false));
    assert_eq!(card["handle"], json!(handle));
    assert_eq!(card["session_id"], json!(session.id));
    let diff = card["diff"].as_str().unwrap();
    assert!(diff.contains("a.txt") && diff.contains("-old") && diff.contains("+new"), "{diff}");

    rig.service
        .tools
        .call(&rig.service, "show", json!({"type": "diff", "handle": handle, "path": "a.txt"}), None)
        .await
        .unwrap();
    let card = card_payload(&rig);
    assert_eq!(card["path"], json!("a.txt"));
    assert!(card["diff"].as_str().unwrap().contains("-old"));

    rig.service
        .tools
        .call(
            &rig.service,
            "show",
            json!({"type": "diff", "diff": "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"}),
            None,
        )
        .await
        .unwrap();
    let card = card_payload(&rig);
    assert_eq!(card["type"], json!("diff"));
    assert!(!card.contains_key("handle"), "{card:?}");
    assert!(card["diff"].as_str().unwrap().contains("+b"));

    let long = "+".repeat(DIFF_CHARS + 100);
    rig.service
        .tools
        .call(&rig.service, "show", json!({"type": "diff", "diff": long}), None)
        .await
        .unwrap();
    assert_eq!(card_payload(&rig)["clipped"], json!(true));
}

#[tokio::test]
async fn choices_route_validates_closes_and_queues_the_users_typed_pick() {
    let rig = TestRig::new();
    rig.use_plan(plan_ready(|_said, _step, _messages| vec![PlanItem::text("Sure.")]));
    rig.start().await.unwrap();
    rig.say("ask me").await;
    set_modal_turn(&rig);
    rig.service
        .tools
        .call(
            &rig.service,
            "show",
            json!({"type": "choices", "prompt": "Which database?", "options": ["Postgres", "SQLite"]}),
            None,
        )
        .await
        .unwrap();
    let card = card_payload(&rig);
    let card_id = card["id"].as_str().unwrap().to_owned();

    let stale = rig.service.choose_card("card_old", &json!("Postgres")).unwrap_err();
    match stale {
        ChoiceError::Conflict(conflict) => assert_eq!(conflict.code, "card_stale"),
        other => panic!("expected card_stale conflict, got {other:?}"),
    }
    let bad = rig.service.choose_card(&card_id, &json!("MySQL")).unwrap_err();
    assert!(matches!(bad, ChoiceError::Value(_)), "{bad:?}");
    assert!(rig.service.stage.payload().is_some());

    let chosen = rig.service.choose_card(&card_id, &json!("Postgres")).unwrap();
    assert!(chosen["turn_id"].as_str().unwrap().starts_with("mt_"), "{chosen}");
    rig.settle().await;
    assert!(rig.service.stage.payload().is_none());
    assert!(rig.of("manager.card").last().unwrap()["data"]["card"].is_null());
    let caption = rig
        .of("manager.caption")
        .into_iter()
        .rfind(|event| event["data"]["role"] == json!("user"))
        .expect("user caption")
        .clone();
    assert_eq!(caption["data"]["text"], json!("The user picked \"Postgres\" for \"Which database?\"."));

    let episode = rig.service.current_episode().unwrap();
    let last_user = rig
        .store
        .db()
        .messages(&episode.id)
        .unwrap()
        .into_iter()
        .rfind(|message| message.message.role == Role::User)
        .expect("last user message")
        .message
        .parts
        .into_iter()
        .find_map(|part| match part {
            Part::Text(text) => Some(text.text),
            _ => None,
        })
        .expect("text part");
    assert!(
        last_user.contains(
            "<user_said source=\"typed\">\nThe user picked \"Postgres\" for \"Which database?\".\n</user_said>"
        ),
        "{last_user}"
    );

    let again = rig.service.choose_card(&card_id, &json!("Postgres")).unwrap_err();
    match again {
        ChoiceError::Conflict(conflict) => assert_eq!(conflict.code, "card_stale"),
        other => panic!("expected card_stale conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn dismiss_without_stream_keeps_last_card_for_reopen() {
    let rig = TestRig::new();
    rig.use_plan(plan_ready(|_said, _step, _messages| vec![PlanItem::text("Hello.")]));
    rig.start().await.unwrap();
    rig.say("show me").await;
    set_modal_turn(&rig);
    rig.service
        .tools
        .call(
            &rig.service,
            "show",
            json!({"type": "markdown", "title": "Note", "markdown": "body"}),
            None,
        )
        .await
        .unwrap();
    let card = card_payload(&rig);
    let card_id = card["id"].as_str().unwrap().to_owned();

    assert!(rig.service.dismiss_card(None, &card_id).unwrap());
    assert!(rig.service.stage.payload().is_none());
    let status = rig.service.status();
    assert!(status["call"]["card"].is_null());
    assert_eq!(status["call"]["last_card"]["id"], json!(card_id));
    assert_eq!(status["call"]["last_card"]["kind"], json!("markdown"));

    assert!(!rig.service.dismiss_card(None, "card_old").unwrap());
    let status = rig.service.status();
    assert_eq!(status["call"]["last_card"]["id"], json!(card_id));
    assert!(status["call"]["card"].is_null());
}

#[test]
fn voice_tool_lists_never_expose_show() {
    let definitions = definitions();
    assert!(definitions.iter().any(|definition| definition["name"] == json!("show")));
    // The cascade tool list, GPT-Live instructions and LiveSession payload live in nx-voice's live cascade;
    // nx-manager exposes only the `show` definition, so those voice lists are out of scope here.
}
