//! The Manager reasoning effort is applied on each admission.

use std::sync::Arc;

use nx_config::ConfigFile;
use serde_json::{Map, json};

use crate::support::*;

#[tokio::test]
async fn manager_effort_is_applied_on_each_admission() {
    let rig = TestRig::new();
    let provider = ScriptedProvider::new(Vec::new());
    rig.service
        .set_provider_lookup(Arc::new(FixedLookup { provider, model: "manager_demo".into(), error: None }));
    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    assert_eq!(episode.effort.as_deref(), Some("medium"), "default effort");
    assert_eq!(
        rig.service.build_agent(&episode).unwrap().reasoning_effort.as_deref(),
        Some("medium")
    );

    let config = ConfigFile::new(rig._dir.path().join("config.toml"));
    let revision = config.read().unwrap()["revision"].as_str().unwrap().to_owned();
    let mut set = Map::new();
    set.insert("manager.effort".into(), json!("high"));
    config.patch(&revision, &set, &[]).unwrap();

    let (episode, _, _) = rig.service.admit(None).await.unwrap();
    assert_eq!(episode.effort.as_deref(), Some("high"));
    assert_eq!(
        rig.service.build_agent(&episode).unwrap().reasoning_effort.as_deref(),
        Some("high")
    );
}
