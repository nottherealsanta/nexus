//! The once-per-provider privacy notice (docs/manager.md section 9, "Privacy").

use nx_manager::consent::{Consent, NOTICE_VERSION};
use nx_manager::service::{SayError, StartError};
use serde_json::{Value, json};

use crate::support::*;

fn reference_rig() -> TestRig {
    TestRig::with_config("duplex", "copilot/gpt-6-luna", true)
}

#[tokio::test]
async fn a_real_provider_needs_the_notice_and_the_mock_does_not() {
    let rig = reference_rig();
    let status = rig.service.status();
    let consent = &status["consent"];
    assert_eq!(consent["provider"], json!("copilot"));
    assert_eq!(consent["required"], json!(true));
    assert!(consent["accepted_at"].is_null(), "{consent}");
    assert!(consent["notice"].as_str().unwrap().contains("GitHub Copilot"), "{consent}");
    assert_eq!(consent["version"], json!(NOTICE_VERSION));

    write_config(rig._dir.path(), "duplex", "mock/manager_demo");
    let mock = rig.service.status();
    assert_eq!(mock["consent"]["required"], json!(false));
    assert_eq!(mock["consent"]["notice"], json!(""));
}

#[tokio::test]
async fn starting_and_saying_are_refused_until_it_is_acknowledged() {
    let rig = reference_rig();
    let reference = "copilot/gpt-6-luna";
    let refused = rig.start().await.unwrap_err();
    let StartError::Conflict(conflict) = refused else { panic!("expected a consent conflict, got {refused:?}") };
    assert_eq!(conflict.code, "consent_required");
    assert_eq!(conflict.extra.as_ref().map(|(key, _)| *key), Some("consent"));
    let payload = &conflict.extra.unwrap().1;
    assert_eq!(payload["required"], json!(true));
    assert!(payload["notice"].as_str().unwrap().contains("GitHub Copilot"));
    assert!(rig.service.current_call().is_none());

    // The HTTP route rejects a wrong version or a non-boolean `accept` with 400 before `Consent::set` is called;
    // `Consent::set` has no version or type parameter, so that route validation is not expressible here.

    let ok = rig.service.consent.set(reference, true).unwrap();
    assert_eq!(ok["required"], json!(false));
    assert!(ok["accepted_at"].as_f64().is_some(), "{ok}");
    rig.start().await.unwrap();
    assert!(rig.service.current_call().is_some());

    let revoked = rig.service.consent.set(reference, false).unwrap();
    assert_eq!(revoked["required"], json!(true));
    let said = rig.say_async("hi", "typed").unwrap_err();
    match said {
        SayError::Conflict(conflict) => assert_eq!(conflict.code, "consent_required"),
        other => panic!("expected a consent conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn switching_provider_or_bumping_the_notice_asks_again() {
    let rig = reference_rig();
    rig.service.consent.set("copilot/gpt-6-luna", true).unwrap();
    assert_eq!(rig.service.status()["consent"]["required"], json!(false));

    write_config(rig._dir.path(), "duplex", "codex/gpt-6-luna");
    let other = rig.service.status();
    assert_eq!(other["consent"]["provider"], json!("codex"));
    assert_eq!(other["consent"]["required"], json!(true));
    assert!(other["consent"]["notice"].as_str().unwrap().contains("OpenAI"), "{other}");

    write_config(rig._dir.path(), "duplex", "copilot/gpt-6-luna");
    assert_eq!(rig.service.status()["consent"]["required"], json!(false));

    // A notice bump makes the stored acknowledgement an older version; NOTICE_VERSION is a constant here, so
    // age the stored record directly to the same state the bump produces.
    let old = json!({"version": NOTICE_VERSION - 1, "accepted_at": 1_780_000_000.0});
    rig.store
        .db()
        .set_preference("manager.consent.copilot", Some(&old.to_string()))
        .unwrap();
    assert_eq!(rig.service.status()["consent"]["required"], json!(true));
}

#[tokio::test]
async fn the_acknowledgement_is_stored_and_survives_a_restart() {
    let rig = reference_rig();
    rig.service.consent.set("copilot/gpt-6-luna", true).unwrap();
    let clock: nx_manager::retrieval::Clock = std::sync::Arc::new(|| 1_780_000_000.0);
    let again = Consent::new(rig.store.clone(), clock);
    let status = again.status("copilot/x").unwrap();
    assert_eq!(status["required"], Value::Bool(false));
    assert!(status["accepted_at"].as_f64().is_some());
}
