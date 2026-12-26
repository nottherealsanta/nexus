//! The soul the voice speaks with, and what a call hands to the Manager (`test_manager_voice_context.py`).

use nx_manager::files::soul;
use nx_manager::turn::TurnState;
use serde_json::{Value, json};

use crate::support::*;

fn turn(id: &str, source: &str, heard: &str, index: i64, episode: &str) -> TurnState {
    let mut turn = TurnState::new(id, source, heard, index);
    turn.episode_id = Some(episode.to_owned());
    turn
}

async fn call(rig: &TestRig, name: &str, args: Value) -> Result<String, String> {
    let tools = rig.service.tools.clone();
    tools.call_output(&rig.service, name, args, None).await.map(|out| out.text).map_err(|error| error.0)
}

#[tokio::test]
async fn the_soul_is_edited_by_the_user_only_and_goes_to_the_voice_not_the_manager() {
    let _home = lock_home().await;
    clear_home_files();
    let rig = TestRig::new();
    rig.use_plan(plan_ready(|_said, _step, _messages| vec![PlanItem::text("Hello.")]));
    rig.start().await.unwrap();
    rig.say("hi").await;
    let episode = rig.service.current_episode().unwrap();
    let context = rig.service.voice_context();
    assert!(context["soul"].as_str().unwrap().contains("sassy"));

    rig.service.with_state(|state| state.turn = Some(turn("mt_1", "typed", "change your personality", 1, &episode.id)));
    assert!(call(&rig, "read_soul", json!({})).await.unwrap().contains("sassy"));
    let edited = call(&rig, "edit_soul", json!({"text": "Fresh soul."})).await.unwrap();
    assert!(edited.contains("from") && edited.contains("to 11 characters"), "{edited}");
    let saved = || soul::read_soul(&home_soul_path(), false);
    assert_eq!(saved(), "Fresh soul.");
    assert_eq!(rig.service.voice_context()["soul"], "Fresh soul.");
    let snapshot = rig.store.peek(|db| db.snapshot(&episode.id)).unwrap().unwrap();
    let prompt = snapshot["system_prompt"].as_str().unwrap();
    assert!(!prompt.contains("sassy") && !prompt.contains("Fresh soul."));

    // A notification is not the user.
    rig.service.with_state(|state| state.turn = Some(turn("mt_2", "wake", "system note", 2, &episode.id)));
    let refused = call(&rig, "edit_soul", json!({"text": "Should not apply."})).await.unwrap_err();
    assert!(refused.contains("notification"), "{refused}");
    assert_eq!(saved(), "Fresh soul.");
    clear_home_files();
}
