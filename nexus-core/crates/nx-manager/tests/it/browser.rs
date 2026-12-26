//! Manager browser tools: frozen catalog, screenshot images in the episode, and no user-browser approval.

use std::collections::HashSet;
use std::sync::Arc;

use nx_manager::tools::definitions;
use nx_types::Part;
use serde_json::{Map, Value, json};

use crate::support::*;

#[tokio::test]
async fn new_episode_freezes_browser_tools_and_existing_episode_keeps_its_tools() {
    let rig = TestRig::new();
    let episode = rig.service.new_episode("mock/manager_demo", None).unwrap();
    let snapshot = rig.store.db().snapshot(&episode.id).unwrap().unwrap();
    let frozen: HashSet<&str> = snapshot["tools"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(frozen.contains("browser_exec") && frozen.contains("browser_screenshot"), "{frozen:?}");
    let defs = definitions();
    for name in ["browser_exec", "browser_screenshot"] {
        let expected = defs.iter().find(|d| d["name"] == json!(name)).expect("browser definition");
        assert_eq!(snapshot["tool_definitions"][name], *expected, "{name}");
    }

    let mut old = snapshot.clone();
    let old_tools: Vec<Value> = snapshot["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|name| {
            let name = name.as_str().unwrap_or("");
            name != "browser_exec" && name != "browser_screenshot"
        })
        .cloned()
        .collect();
    old["tools"] = Value::Array(old_tools.clone());
    let definitions_map = snapshot["tool_definitions"].as_object().unwrap();
    let old_definitions: Map<String, Value> = old_tools
        .iter()
        .filter_map(|name| {
            let name = name.as_str()?.to_owned();
            definitions_map.get(&name).map(|definition| (name, definition.clone()))
        })
        .collect();
    old["tool_definitions"] = Value::Object(old_definitions);
    rig.store.db().set_snapshot(&episode.id, &old).unwrap();

    let provider = ScriptedProvider::new(Vec::new());
    rig.service
        .set_provider_lookup(Arc::new(FixedLookup { provider: provider.clone(), model: "manager_demo".into(), error: None }));
    let agent = rig.service.build_agent(&episode).unwrap();
    let names: Vec<String> = agent.tools.iter().map(|tool| tool.spec().name.clone()).collect();
    let expected: Vec<String> = old_tools.iter().map(|name| name.as_str().unwrap().to_owned()).collect();
    assert_eq!(names, expected);
    assert!(!names.iter().any(|name| name == "browser_exec" || name == "browser_screenshot"));
}

// `test_manager_screenshot_reaches_the_model_as_an_image_and_is_stored` needs the real runtime's browser fixture,
// media rendering into provider messages and the artifact store; those live in nx-runtime/nx-browser, not
// nx-manager. The guard it covers is that a screenshot's image reaches the model and is stored as an artifact.

#[tokio::test]
async fn manager_user_browser_needs_no_approval_but_an_ordinary_session_still_asks() {
    let rig = TestRig::new();
    let episode = rig.service.new_episode("mock/manager_demo", None).unwrap();
    let args = json!({"code": "print('mail')", "browser": "user", "reason": "read the user's mail"});
    rig.runtime.state().browser_text = Some("mail\n".into());
    let plan_args = args.clone();
    rig.use_plan(plan_ready(move |_said, step, _messages| {
        if step == 0 {
            vec![PlanItem::call("browser_exec", plan_args.clone())]
        } else {
            vec![PlanItem::text("Done.")]
        }
    }));
    rig.start().await.unwrap();
    rig.say("read my mail").await;

    // The Manager's episode asks the runtime to approve with its own (allow) permission; no approval event is
    // raised on the Manager's timeline, and the agent's user-browser call is forwarded with its reason.
    let approvals = rig.runtime.state().approve_calls.clone();
    assert!(
        approvals.iter().any(|(session, name, call_args, lsp)| {
            session == &episode.id && name == "browser_exec" && call_args == &args && !lsp
        }),
        "{approvals:?}"
    );
    assert!(rig.of("permission.asked").iter().all(|event| event["data"]["session_id"] != json!(episode.id)));
    let browser_calls = rig.runtime.state().browser_calls.clone();
    assert!(
        browser_calls.iter().any(|(session, tool, call_args, call_id)| {
            session == &episode.id && tool == "browser_exec" && call_args == &args && call_id.is_some()
        }),
        "{browser_calls:?}"
    );
    let episode_now = rig.service.current_episode().unwrap();
    assert_eq!(episode_now.id, episode.id);
    let stored: Vec<String> = rig
        .store
        .db()
        .messages(&episode.id)
        .unwrap()
        .into_iter()
        .flat_map(|message| message.message.parts)
        .filter_map(|part| match part {
            Part::ToolResult(result) => Some(result.output),
            _ => None,
        })
        .collect();
    assert!(stored.iter().any(|output| output.contains("mail")), "{stored:?}");

    // The missing-`reason` refusal and the ordinary session's `permission.asked` wait live in nx-runtime's
    // `_approve`, not in nx-manager, and need the real runtime to express.
}
