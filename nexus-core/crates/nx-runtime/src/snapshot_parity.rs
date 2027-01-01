//! What a session freezes is byte-identical to what the Python Runtime freezes
//! (`tests/fixtures/snapshots.py`), and `session_json` has its keys in its order.

use std::path::Path;

use nx_store::{SessionUpdate, Store, bus::Bus, prepare_database};
use nx_types::NewSession;
use serde_json::Value;

use super::{Build, extras};
use crate::Runtime;

const FIXTURE: &str = include_str!("../tests/fixtures/snapshots.json");
const CHILD: &str = "NX_SNAPSHOT_PARITY_CHILD";

#[test]
fn snapshots_match_python() {
    if std::env::var_os(CHILD).is_some() {
        compare();
        return;
    }
    // A process of its own: the home directory comes from the environment, which tests share.
    let dir = tempfile::tempdir().expect("temp dir");
    let work = dir.path().canonicalize().expect("canonical temp dir");
    let name = format!("{}::snapshots_match_python", module_path!().split_once("::").expect("crate path").1);
    let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD, &work)
        .env("NEXUS10_HOME", work.join("home"))
        .env("HOME", work.join("user"))
        .output()
        .expect("run the comparison");
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("directories");
    std::fs::write(path, text).expect("write");
}

fn compare() {
    let work = std::path::PathBuf::from(std::env::var_os(CHILD).expect("work dir"));
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture");
    let database = work.join("home/nexus.db");
    std::fs::create_dir_all(work.join("home")).expect("home");
    prepare_database(&database).expect("prepare");
    let runtime = Runtime::new(Store::open(&database).expect("store"), Bus::default()).expect("runtime");
    let text = |key: &str| fixture[key].as_str().expect("fixture text");
    let mut mcp = Value::Null;
    let cases = fixture["cases"].as_array().expect("cases");
    let expected = |index: &Value| {
        let index = usize::try_from(index.as_u64().expect("index")).expect("index");
        fixture["pool"][index].as_str().expect("pool entry").to_owned()
    };
    for case in cases.iter().filter(|c| c["folder"] == "full") {
        mcp = serde_json::from_str(&expected(&case["mcp"])).expect("mcp");
    }
    for folder_name in ["bare", "full"] {
        let folder = work.join(folder_name);
        std::fs::create_dir_all(folder.join(".git")).expect("git dir");
        if folder_name == "full" {
            write(&folder.join("AGENTS.md"), text("agents_md"));
            write(&folder.join(".agents/skills/release-notes/SKILL.md"), text("skill"));
        }
        let project = runtime.open_project(&folder.to_string_lossy(), None, false).expect("project");
        let fields = NewSession { agent: Some("build".into()), ..Default::default() };
        let root = runtime.create_session(&project, &fields, None, None).expect("root session");
        let mut keys: Vec<String> =
            runtime.session_json(&root).expect("json").as_object().expect("object").keys().cloned().collect();
        // Nexus 0.10 adds `general_agent` to every session JSON; the Python reference has no general agents.
        keys.retain(|key| key != "general_agent");
        assert_eq!(Value::from(keys), fixture["session_json_keys"]);
        let first = runtime.snapshot_for(&root).expect("snapshot");
        let found = runtime.agents(Some(&project.path)).expect("agents");
        for case in cases.iter().filter(|c| c["folder"] == folder_name) {
            let child = case["child"].as_bool().expect("child");
            let name = case["agent"].as_str().expect("agent");
            let spec = found.get(name, Some(child)).expect("agent");
            let mut carry = extras(&first);
            if folder_name == "full" {
                carry.1 = mcp.clone();
            }
            let snapshot = runtime
                .build_snapshot(Build {
                    child,
                    carry: Some(carry),
                    depth: Some(usize::from(child)),
                    ..Build::new(&project, &project.path, spec, &found)
                })
                .expect("snapshot");
            let label = format!("{folder_name}/{name} child={child}");
            let core = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("nexus-core");
            // The prompt names the local date, as Python's does.
            let today = format!("Today: {}", nx_base::time::local_strftime("%Y-%m-%d", nx_base::time::now()));
            let shown = |value: &Value| {
                // `nx_config` names its built-in agent files through `crates/nx-config/../..`.
                serde_json::to_string(value)
                    .expect("json")
                    .replace(&*work.to_string_lossy(), "{WORK}")
                    .replace("crates/nx-config/../../", "")
                    .replace(&*core.to_string_lossy(), "{CORE}")
                    .replace(&today, "Today: {TODAY}")
            };
            for key in [
                "system_prompt",
                "tools",
                "tool_order",
                "granted_tools",
                "control",
                "child_agents",
                "skills",
                "workspace",
                "messaging",
            ] {
                assert_eq!(shown(&snapshot[key]), expected(&case[key]), "{label} {key}");
            }
            let definitions = snapshot["tool_definitions"].as_object().expect("definitions");
            let want = case["tool_definitions"].as_object().expect("definitions");
            assert_eq!(definitions.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>(), "{label}");
            for (tool, index) in want {
                assert_eq!(shown(&definitions[tool]), expected(index), "{label} {tool}");
            }
            let keys: Vec<&String> = snapshot.as_object().expect("object").keys().collect();
            // `create_session` adds nothing to these; `model_efforts` and the like are conditional.
            assert_eq!(shown(&serde_json::json!(keys)), expected(&case["keys"]), "{label} keys");
        }
    }
    tokio::runtime::Runtime::new().expect("tokio").block_on(lifecycle(&runtime, &work));
}

/// The session, project, archive and idempotency behaviour of `test_context_sessions` and `test_workspace`.
async fn lifecycle(runtime: &std::sync::Arc<Runtime>, work: &Path) {
    let folder = work.join("life");
    std::fs::create_dir_all(folder.join(".git")).expect("git dir");
    let project = runtime.open_project(&folder.to_string_lossy(), None, false).expect("project");
    let fields = NewSession { agent: Some("build".into()), ..Default::default() };
    let root = runtime.create_session_ready(&project, fields.clone(), None, false).await.expect("root");
    let child_fields = NewSession { agent: Some("quick".into()), parent: Some(root.clone()), ..Default::default() };
    let child = runtime.create_session(&project, &child_fields, None, None).expect("child");

    // The ticket tool is frozen for new root sessions (automation runs included), never for children or
    // reconstructed old sessions; old snapshots keep their tool list.
    let root_snapshot = runtime.snapshot_for(&root).expect("root snapshot");
    assert_eq!(root_snapshot["ticket"], true);
    assert!(root_snapshot["tools"].as_array().unwrap().contains(&serde_json::json!("ticket")));
    assert!(root_snapshot["tool_definitions"].get("ticket").is_some());
    let child_snapshot = runtime.snapshot_for(&child).expect("child snapshot");
    assert!(child_snapshot.get("ticket").is_none());
    assert!(!child_snapshot["tools"].as_array().unwrap().contains(&serde_json::json!("ticket")));
    let automation = runtime
        .create_session(
            &project,
            &NewSession { agent: Some("build".into()), launched_by: Some("automation".into()), ..Default::default() },
            None,
            None,
        )
        .expect("automation root");
    assert_eq!(runtime.snapshot_for(&automation).expect("automation snapshot")["ticket"], true);
    runtime.delete_session(&automation.id, false).await.expect("delete automation root");
    let old = runtime.store.db().create_session(&project, nx_store::NewSession::new("old", "build")).unwrap();
    let old_snapshot = runtime.snapshot_for(&old).expect("old snapshot");
    assert!(old_snapshot.get("ticket").is_none());
    assert!(!old_snapshot["tools"].as_array().unwrap().contains(&serde_json::json!("ticket")));
    assert!(runtime.session_json(&old).expect("old json")["ticket"].is_null());
    runtime.delete_session(&old.id, false).await.expect("delete old");
    assert!(runtime.session_json(&root).expect("root json")["ticket"].is_null());

    // A switched-off tool leaves the stored definitions; switching it on restores the same bytes.
    let before = runtime.snapshot_for(&root).expect("snapshot");
    let update = |disabled: &[&str]| SessionUpdate {
        disabled_tools: Some(disabled.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    };
    let off = runtime.update_session(&root.id, update(&["grep"])).expect("switch off");
    assert!(runtime.snapshot_for(&off).expect("snapshot")["tool_definitions"].get("grep").is_none());
    let on = runtime.update_session(&root.id, update(&[])).expect("switch on");
    let after = runtime.snapshot_for(&on).expect("snapshot");
    assert_eq!(after["tool_definitions"]["grep"], before["tool_definitions"]["grep"]);
    assert_eq!(after["system_prompt"], before["system_prompt"]);
    let notices = runtime.store.db().messages(&root.id).expect("messages");
    assert_eq!(notices.len(), 2, "one notice per switch");
    let stale = SessionUpdate { title: Some("x".into()), expected_revision: Some(1), ..Default::default() };
    assert_eq!(runtime.update_session(&root.id, stale).expect_err("stale").status(), 409);

    // Idempotency: the same key replays, another request with it is refused.
    let lock = runtime.mutation_lock("k").await;
    assert!(runtime.replay_mutation("k", "a").expect("new key").is_none());
    runtime.begin_external_mutation("k", "a", "op", "target", None).expect("begin");
    let pending = runtime.replay_mutation("k", "a").expect_err("pending");
    assert_eq!(pending.envelope()["code"], "mutation_outcome_unknown");
    runtime.finish_external_mutation("k", 200, &serde_json::json!({"ok": true}), None).expect("finish");
    assert!(runtime.replay_mutation("k", "a").expect("replay").is_some());
    let reused = runtime.replay_mutation("k", "b").expect_err("reused");
    assert_eq!(reused.envelope()["code"], "idempotency_key_reused");
    drop(lock);
    assert!(runtime.state().mutation_locks.is_empty());

    // Archive takes the whole tree, from its root only.
    assert_eq!(runtime.archive_session(&child.id, true, false).expect_err("child").status(), 400);
    runtime.archive_session(&root.id, true, false).expect("archive");
    assert_eq!(runtime.session(&child.id).expect("child").archived, 1);
    let refused = runtime.create_session(&project, &child_fields, None, None).expect_err("archived parent");
    assert_eq!(refused.status(), 409);
    runtime.archive_session(&root.id, false, false).expect("unarchive");

    // Deleting a root takes its sub agents; files stay.
    runtime.delete_session(&root.id, false).await.expect("delete");
    assert!(runtime.session(&child.id).is_err());
    assert!(folder.join(".git").is_dir());
    assert!(runtime.state().closing_sessions.is_empty());

    // Removing keeps the sessions for the next open; deleting does not.
    let kept = runtime.create_session(&project, &fields, None, None).expect("session");
    assert_eq!(runtime.remove_project(&project.id).expect("remove"), vec![kept.id.clone()]);
    let again = runtime.open_project(&folder.to_string_lossy(), None, false).expect("reopen");
    assert!(runtime.session(&kept.id).is_ok());
    runtime.delete_project(&again.id).await.expect("delete project");
    assert!(runtime.session(&kept.id).is_err() && runtime.project(&again.id).is_err());
    assert!(folder.is_dir());
}

#[test]
fn ticket_tool_setting_controls_new_sessions() {
    const SETTING_CHILD: &str = "NX_TICKETS_TOOL_SETTING_CHILD";
    if std::env::var_os(SETTING_CHILD).is_some() {
        check_ticket_tool_setting();
        return;
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let work = dir.path().canonicalize().expect("canonical temp dir");
    let name = format!(
        "{}::ticket_tool_setting_controls_new_sessions",
        module_path!().split_once("::").expect("crate path").1
    );
    let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", &name, "--nocapture"])
        .env(SETTING_CHILD, &work)
        .env("NEXUS10_HOME", work.join("home"))
        .env("HOME", work.join("user"))
        .output()
        .expect("run the setting check");
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

fn check_ticket_tool_setting() {
    let work = std::path::PathBuf::from(std::env::var_os("NX_TICKETS_TOOL_SETTING_CHILD").expect("work dir"));
    let home = work.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let config = home.join("config.toml");
    let database = work.join("setting.db");
    prepare_database(&database).expect("prepare");
    let runtime = Runtime::new(Store::open(&database).expect("store"), Bus::default()).expect("runtime");
    let folder = work.join("project");
    std::fs::create_dir_all(folder.join(".git")).expect("git dir");
    let project = runtime.open_project(&folder.to_string_lossy(), None, false).expect("project");
    let fields = NewSession { agent: Some("build".into()), ..Default::default() };

    write(&config, "[tickets]\ntool = false\n");
    let off = runtime.create_session(&project, &fields, None, None).expect("off session");
    let snapshot = runtime.snapshot_for(&off).expect("off snapshot");
    assert!(snapshot.get("ticket").is_none());
    assert!(!snapshot["tools"].as_array().unwrap().contains(&serde_json::json!("ticket")));
    assert!(snapshot["tool_definitions"].get("ticket").is_none());

    write(&config, "[tickets]\ntool = true\n");
    let on = runtime.create_session(&project, &fields, None, None).expect("on session");
    let snapshot = runtime.snapshot_for(&on).expect("on snapshot");
    assert_eq!(snapshot["ticket"], true);
    assert!(snapshot["tools"].as_array().unwrap().contains(&serde_json::json!("ticket")));
    assert_eq!(
        snapshot["tool_definitions"]["ticket"],
        nx_types::snapshot::tool_record(&nx_services::tickets::tool::definition())
    );
}
