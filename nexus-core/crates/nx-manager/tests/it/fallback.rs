//! The Manager's fallback setting: status, consent, and the refreshed `model_fallbacks` snapshot record.

use nx_config::ConfigFile;
use serde_json::{Map, json};

use crate::support::*;

fn private_home() {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(test_home(), std::fs::Permissions::from_mode(0o700));
}

fn set_manager(rig: &TestRig, pairs: &[(&str, &str)]) {
    let config = ConfigFile::new(rig._dir.path().join("config.toml"));
    let revision = config.read().unwrap()["revision"].as_str().unwrap().to_owned();
    let mut set = Map::new();
    for (key, value) in pairs {
        set.insert((*key).into(), json!(value));
    }
    config.patch(&revision, &set, &[]).unwrap();
}

#[tokio::test]
async fn the_default_fallback_is_reported_and_skipped_until_its_consent_and_account_are_ready() {
    private_home();
    let rig = TestRig::new();
    let status = rig.service.status();
    assert_eq!(status["fallback"]["model"], json!("codex/gpt-6-luna"));
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("privacy notice"), "{status}");
    assert_eq!(status["fallback"]["consent"]["provider"], json!("codex"));
    assert_eq!(status["fallback"]["consent"]["required"], json!(true));
    assert_eq!(status["fallback"]["consent"]["version"], status["consent"]["version"]);

    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    let snapshot = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(snapshot["model_fallbacks"]["models"], json!([]));
    assert_eq!(snapshot["model_fallbacks"]["skipped"], json!(["codex/gpt-6-luna"]));

    rig.service.consent.set("codex/gpt-6-luna", true).unwrap();
    let status = rig.service.status();
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("not signed in"), "{status}");
    assert_eq!(status["fallback"]["consent"]["required"], json!(false));
    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    let snapshot = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(snapshot["model_fallbacks"]["models"], json!([]));
    assert_eq!(snapshot["model_fallbacks"]["skipped"], json!(["codex/gpt-6-luna"]));
}

#[tokio::test]
async fn a_usable_fallback_is_in_the_snapshot_and_its_consent_is_asked_separately() {
    private_home();
    let rig = TestRig::new();
    set_manager(&rig, &[("manager.fallback_model", "mock/other")]);
    let status = rig.service.status();
    assert_eq!(status["fallback"]["model"], json!("mock/other"));
    assert_eq!(status["fallback"]["usable"], json!(true), "{status}");
    assert_eq!(status["fallback"]["reason"], json!(""));
    assert_eq!(status["fallback"]["consent"]["required"], json!(false));
    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    let snapshot = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(
        snapshot["model_fallbacks"],
        json!({"primary": "mock/manager_demo", "models": ["mock/other"], "skipped": []})
    );

    // A fallback on another provider is skipped without consent, and missing consent does not block a call.
    set_manager(&rig, &[("manager.fallback_model", "copilot/gpt-6-luna")]);
    let status = rig.service.status();
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("privacy notice"), "{status}");
    assert_eq!(status["fallback"]["consent"]["provider"], json!("copilot"));
    assert_eq!(status["fallback"]["consent"]["required"], json!(true));
    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    let snapshot = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(snapshot["model_fallbacks"]["models"], json!([]));
    assert_eq!(snapshot["model_fallbacks"]["skipped"], json!(["copilot/gpt-6-luna"]));
    rig.start().await.unwrap();
    assert!(rig.service.current_call().is_some());

    rig.service.consent.set("copilot/gpt-6-luna", true).unwrap();
    let status = rig.service.status();
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("not signed in"), "{status}");
    assert_eq!(status["fallback"]["consent"]["required"], json!(false));
}

#[tokio::test]
async fn an_open_episode_refreshes_fallbacks_without_touching_its_prompt_or_tools() {
    private_home();
    let rig = TestRig::new();
    set_manager(&rig, &[("manager.fallback_model", "mock/other")]);
    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    let before = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(before["model_fallbacks"]["models"], json!(["mock/other"]));

    set_manager(&rig, &[("manager.fallback_model", "")]);
    let status = rig.service.status();
    assert_eq!(status["fallback"]["model"], json!(""));
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["consent"].is_null());
    let (again, _, _) = rig.service.admit(None).await.unwrap();
    assert_eq!(again.id, episode.id);
    let empty = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert!(empty.get("model_fallbacks").is_none());
    assert_eq!(empty["system_prompt"], before["system_prompt"]);
    assert_eq!(empty["tool_definitions"], before["tool_definitions"]);
    assert_eq!(empty["tools"], before["tools"]);

    set_manager(&rig, &[("manager.fallback_model", "mock/manager_demo")]);
    let status = rig.service.status();
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("same as the primary"), "{status}");
    let (again, _, _) = rig.service.admit(None).await.unwrap();
    assert_eq!(again.id, episode.id);
    let equal = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(equal["model_fallbacks"]["models"], json!([]));
    assert_eq!(equal["model_fallbacks"]["skipped"], json!([]));
    assert_eq!(equal["system_prompt"], before["system_prompt"]);
    assert_eq!(equal["tool_definitions"], before["tool_definitions"]);
}
