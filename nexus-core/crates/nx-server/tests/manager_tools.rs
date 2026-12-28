//! Acceptance for the Manager's ordinary workspace tools, home-directory episodes and pull-only job notices.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nx_config::ConfigFile;
use nx_manager::service::{ExternalTools, ManagerService, ProviderLookup};
use nx_manager::turn::TurnState;
use nx_runtime::Runtime;
use nx_store::bus::Bus;
use nx_store::Store;
use nx_types::{
    CoreApi, EventSink, Part, Provider, Role, Tool, ToolContext, ToolError, ToolOutput,
};
use serde_json::{Map, Value, json};

#[derive(Default)]
struct CodeBarrier {
    entered: tokio::sync::Notify,
    proceed: tokio::sync::Notify,
}

struct TestTools {
    runtime: Arc<Runtime>,
    code_barrier: Mutex<Option<Arc<CodeBarrier>>>,
}

#[async_trait]
impl ExternalTools for TestTools {
    async fn web_search(&self, _args: Value) -> Result<ToolOutput, ToolError> {
        Err(ToolError::new("web_search is not used in this test"))
    }

    async fn web_fetch(&self, _args: Value) -> Result<ToolOutput, ToolError> {
        Err(ToolError::new("web_fetch is not used in this test"))
    }

    async fn workspace(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        self.runtime.manager_workspace_tool(session_id, tool, args, ctx).await
    }

    async fn code(
        &self,
        session_id: &str,
        args: Value,
        ctx: ToolContext,
        tools: Vec<Arc<dyn Tool>>,
    ) -> Result<ToolOutput, ToolError> {
        let barrier = self.code_barrier.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(barrier) = barrier {
            barrier.entered.notify_one();
            barrier.proceed.notified().await;
        }
        let spec = nx_tools::spec("code").expect("code spec");
        self.runtime.manager_code_tool(session_id, spec, tools).run(args, ctx).await
    }

    async fn browser(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        call_id: Option<&str>,
    ) -> Result<ToolOutput, ToolError> {
        CoreApi::browser_call(self.runtime.as_ref(), session_id, tool, args, call_id)
            .await
            .map_err(|e| ToolError::new(e.message().to_owned()))
    }

    async fn mcp_search(&self, session_id: &str, args: &Value) -> Result<ToolOutput, ToolError> {
        CoreApi::mcp_search(self.runtime.as_ref(), session_id, args)
            .await
            .map_err(|e| ToolError::new(e.message().to_owned()))
    }

    async fn mcp_call(&self, session_id: &str, args: &Value) -> Result<ToolOutput, ToolError> {
        CoreApi::mcp_call(self.runtime.as_ref(), session_id, args)
            .await
            .map_err(|e| ToolError::new(e.message().to_owned()))
    }
}

struct MockLookup;

impl ProviderLookup for MockLookup {
    fn provider_for(&self, reference: &str) -> Result<(Arc<dyn Provider>, String), String> {
        let model = reference.rsplit_once('/').map_or(reference, |(_, model)| model);
        Ok((Arc::new(nx_llm::mock::MockProvider::new(model)), model.to_owned()))
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git").args(args).current_dir(cwd).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_skill(root: &Path, name: &str, description: &str, body: &str) {
    let folder = root.join(".agents/skills").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
}

fn message_text(message: &nx_types::Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn audit_rows(store: &Store, tool: &str) -> Vec<Map<String, Value>> {
    store.db().audit(200, Some(tool)).unwrap()
}

fn turn(episode_id: &str, turn_id: &str, source: &str, heard: &str, index: i64) -> TurnState {
    let mut turn = TurnState::new(turn_id, source, heard, index);
    turn.episode_id = Some(episode_id.to_owned());
    turn
}

const MANAGER_TOOLS: [&str; 41] = [
    "overview",
    "project_brief",
    "find_sessions",
    "session_status",
    "read_session",
    "search_conversations",
    "current_view",
    "report_progress",
    "start_session",
    "send_to_session",
    "answer_question",
    "decide_approval",
    "interrupt_session",
    "archive_session",
    "unarchive_session",
    "navigate",
    "show",
    "clear_stage",
    "web_search",
    "web_fetch",
    "open_website",
    "start_recording",
    "open_project",
    "open_session",
    "remember",
    "forget",
    "read_soul",
    "edit_soul",
    "browser_exec",
    "browser_screenshot",
    "read",
    "grep",
    "glob",
    "bash",
    "bash_output",
    "bash_kill",
    "edit",
    "patch",
    "write",
    "code",
    "skill",
];

const WORKSPACE_TOOLS: [&str; 10] = [
    "read", "grep", "glob", "bash", "bash_output", "bash_kill", "edit", "patch", "write", "code",
];

#[tokio::test]
async fn manager_clones_files_codes_refuses_without_authority_and_keeps_jobs_pull_only() {
    let root = tempfile::tempdir().expect("tempdir").keep();
    let home = root.join("home");
    let nexus_home = root.join("nexus10");
    let projects = home.join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::create_dir_all(&nexus_home).unwrap();
    write_skill(&home, "demo-skill", "manager acceptance skill", "DEMO_SKILL_BODY");
    write_skill(
        &nexus_home.join("manager"),
        "hidden-skill",
        "must not appear in a Manager episode",
        "HIDDEN_BODY",
    );
    std::fs::write(home.join("AGENTS.md"), "HOME_AGENTS_MUST_NOT_LOAD").unwrap();
    // SAFETY: this integration-test binary has one test; set once before anything reads the environment.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("NEXUS10_HOME", &nexus_home);
        std::env::set_var("NEXUS10_DEV", "1");
    }

    let source = root.join("source");
    std::fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-q", "-b", "main"]);
    std::fs::write(source.join("README.md"), "# demo\n").unwrap();
    git(&source, &["add", "."]);
    git(
        &source,
        &["-c", "user.name=Manager Test", "-c", "user.email=manager@example.test", "commit", "-q", "-m", "initial"],
    );
    let bare = root.join("demo.git");
    git(&root, &["clone", "-q", "--bare", source.to_str().unwrap(), bare.to_str().unwrap()]);

    let dir = root.join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("nexus.db")).unwrap();
    let bus = Bus::new(Some(store.clone()), 512);
    let runtime = Runtime::new(store.clone(), bus).unwrap();
    let core: Arc<dyn CoreApi> = runtime.clone();
    let service = ManagerService::new_details(
        core,
        store.clone(),
        ConfigFile::new(dir.join("config.toml")),
        nx_services::system_clock(),
        None,
    )
    .unwrap();
    service.set_provider_lookup(Arc::new(MockLookup));
    service.set_external_tools(Arc::new(TestTools { runtime: runtime.clone(), code_barrier: Mutex::new(None) }));

    let episode = service.new_episode("mock/manager_demo", None).unwrap();
    assert_eq!(episode.kind, "manager");
    assert_eq!(episode.directory, home.to_string_lossy());
    let snapshot = store.db().snapshot(&episode.id).unwrap().unwrap();
    assert_eq!(snapshot["directory"], json!(home.to_string_lossy()));
    assert_eq!(snapshot["agent"]["steps"], json!(500));
    assert!(!snapshot["system_prompt"].as_str().unwrap().contains("HOME_AGENTS_MUST_NOT_LOAD"));
    assert!(snapshot.get("instruction_file").is_none_or(Value::is_null));
    let names: BTreeSet<String> =
        snapshot["tools"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::to_owned).collect();
    let expected: BTreeSet<String> = MANAGER_TOOLS.into_iter().map(str::to_owned).collect();
    assert_eq!(names, expected);
    for name in WORKSPACE_TOOLS {
        let spec = nx_tools::spec(name).unwrap();
        assert_eq!(snapshot["tool_definitions"][name]["description"], json!(spec.description));
        assert_eq!(snapshot["tool_definitions"][name]["parameters"], spec.parameters);
    }
    assert!(names.contains("skill"));
    assert!(!names.contains("ask") && !names.contains("session") && !names.contains("fork"));
    assert!(!names.contains("worktree") && !names.contains("change_session_directory"));
    let skill_description = snapshot["tool_definitions"]["skill"]["description"].as_str().unwrap();
    assert!(skill_description.contains("demo-skill"), "{skill_description}");
    assert!(!skill_description.contains("hidden-skill"), "{skill_description}");
    assert!(snapshot["skills"]["items"].get("demo-skill").is_some());
    assert!(snapshot["skills"]["items"].get("hidden-skill").is_none());

    let built = service.build_agent(&episode).unwrap();
    assert_eq!(built.max_steps, 500);
    assert_eq!(built.workspace, home);
    assert_eq!(built.instructions, snapshot["system_prompt"].as_str().unwrap());
    let built_names: BTreeSet<String> = built.tools.iter().map(|tool| tool.spec().name.clone()).collect();
    assert_eq!(built_names, expected);

    // An existing episode keeps its old frozen catalog: the new tools do not silently enter it.
    let original = snapshot.clone();
    let mut old = snapshot.clone();
    for name in WORKSPACE_TOOLS.into_iter().chain(["skill"]) {
        old["tool_definitions"].as_object_mut().unwrap().remove(name);
        old["tools"] = Value::Array(
            old["tools"].as_array().unwrap().iter().filter(|v| v.as_str() != Some(name)).cloned().collect(),
        );
    }
    store.db().set_snapshot(&episode.id, &old).unwrap();
    let old_built = service.build_agent(&episode).unwrap();
    let old_names: BTreeSet<String> = old_built.tools.iter().map(|tool| tool.spec().name.clone()).collect();
    assert!(!old_names.contains("bash") && !old_names.contains("code") && !old_names.contains("skill"));
    store.db().set_snapshot(&episode.id, &original).unwrap();

    // A wake turn (no user words) refuses every mutating workspace tool, leaves `acted` false and audits it.
    let wake_heard = "a session finished";
    service.with_state(|state| {
        state.turn = Some(turn(&episode.id, "mt_wake", "wake", wake_heard, 2));
    });
    let nested_forbidden = home.join("projects/demo/nested-forbidden.txt");
    let wake_file = home.join("wake-forbidden.txt");
    let edit_target = home.join("wake-edit.txt");
    fs::write(&edit_target, "# demo").unwrap();
    let wake_cases = [
        ("bash", json!({"command": format!("printf bad > '{}'", wake_file.display())})),
        ("bash_kill", json!({"job_id": "job_missing"})),
        ("edit", json!({"path": "~/wake-edit.txt", "old_string": "# demo", "new_string": "# bad"})),
        ("patch", json!({"patch": "*** Begin Patch\n*** Add File: ~/wake-patch.txt\n+bad\n*** End Patch"})),
        ("write", json!({"path": "~/wake-write.txt", "content": "bad"})),
        ("code", json!({"code": "print('must not run')"})),
    ];
    for (name, args) in wake_cases {
        let error = service.tools.call(&service, name, args, None).await.unwrap_err();
        assert!(error.0.contains("needs the user's own words"), "{name}: {}", error.0);
    }
    assert!(!wake_file.exists());
    assert_eq!(fs::read_to_string(&edit_target).unwrap(), "# demo");
    assert!(!home.join("wake-patch.txt").exists());
    assert!(!home.join("wake-write.txt").exists());
    assert!(!service.with_state(|state| state.turn.as_ref().unwrap().acted));
    for tool in ["bash", "bash_kill", "edit", "patch", "write", "code"] {
        let row = audit_rows(&store, tool)
            .into_iter()
            .find(|row| row.get("ok") == Some(&json!(false)) && row.get("heard") == Some(&json!(wake_heard)))
            .unwrap_or_else(|| panic!("no refused audit row for {tool}"));
        assert!(
            row.get("result").and_then(Value::as_str).unwrap().contains("needs the user's own words"),
            "{row:?}"
        );
    }

    // The user's own words authorize a turn: clone a local bare repository with bash into the home folder.
    let heard = "clone the demo repository and open it";
    service.with_state(|state| {
        state.turn = Some(turn(&episode.id, "mt_user", "typed", heard, 3));
    });
    let cloned = service
        .tools
        .call(&service, "bash", json!({"command": format!("mkdir -p ~/projects && git clone -q '{}' ~/projects/demo", bare.display())}), None)
        .await
        .unwrap();
    assert!(!cloned.contains("error"), "{cloned}");
    assert!(home.join("projects/demo/README.md").is_file());
    assert!(service.with_state(|state| state.turn.as_ref().unwrap().acted));
    let bash_row = audit_rows(&store, "bash")
        .into_iter()
        .find(|row| row.get("ok") == Some(&json!(true)) && row.get("heard") == Some(&json!(heard)))
        .unwrap();
    assert!(bash_row.get("target").and_then(Value::as_str).unwrap().contains("git clone"));
    // Bash starts in the user's home folder.
    let cwd = service
        .tools
        .call(&service, "bash", json!({"command": "test -d projects/demo && printf cwd-home"}), None)
        .await
        .unwrap();
    assert!(cwd.contains("cwd-home"), "{cwd}");

    // open_project(path) registers the folder through Runtime::open_project; no client screen, so it says so.
    let opened = service.tools.call(&service, "open_project", json!({"path": "~/projects/demo"}), None).await.unwrap();
    assert!(opened.contains("Registered project demo"), "{opened}");
    assert!(opened.contains("screen did not move"), "{opened}");
    let demo_project = store
        .db()
        .projects(false)
        .unwrap()
        .into_iter()
        .find(|project| project.name == "demo")
        .expect("the cloned folder is registered as a project");
    assert!(Path::new(&demo_project.path).ends_with("projects/demo"), "{}", demo_project.path);
    let open_row = audit_rows(&store, "open_project")
        .into_iter()
        .find(|row| row.get("ok") == Some(&json!(true)) && row.get("heard") == Some(&json!(heard)))
        .unwrap();
    assert_eq!(open_row.get("target"), Some(&Value::Null));

    // File tools work with absolute, ~ and relative (home cwd) paths; each mutating call is audited and marks acted.
    let opened_abs = home.join("projects/demo/absolute.txt");
    service.tools.call(&service, "write", json!({"path": "projects/demo/relative.txt", "content": "alpha\nbeta\n"}), None).await.unwrap();
    service.tools.call(&service, "write", json!({"path": "~/projects/demo/tilde.txt", "content": "tilde content"}), None).await.unwrap();
    service.tools.call(&service, "write", json!({"path": opened_abs, "content": "absolute content"}), None).await.unwrap();
    assert_eq!(fs::read_to_string(home.join("projects/demo/relative.txt")).unwrap(), "alpha\nbeta\n");
    assert_eq!(fs::read_to_string(home.join("projects/demo/tilde.txt")).unwrap(), "tilde content");
    assert_eq!(fs::read_to_string(&opened_abs).unwrap(), "absolute content");

    let read_abs = service.tools.call(&service, "read", json!({"path": opened_abs}), None).await.unwrap();
    assert!(read_abs.contains("absolute content"), "{read_abs}");
    let read_tilde = service
        .tools
        .call(&service, "read", json!({"path": "~/projects/demo/relative.txt"}), None)
        .await
        .unwrap();
    assert!(read_tilde.contains("alpha"), "{read_tilde}");

    let edited = service
        .tools
        .call(&service, "edit", json!({"path": opened_abs, "old_string": "absolute content", "new_string": "edited content"}), None)
        .await
        .unwrap();
    assert!(edited.contains("edited"), "{edited}");
    assert_eq!(fs::read_to_string(&opened_abs).unwrap(), "edited content");

    let patched = service
        .tools
        .call(
            &service,
            "patch",
            json!({"patch": "*** Begin Patch\n*** Add File: ~/projects/demo/patched.txt\n+patched line\n*** End Patch"}),
            None,
        )
        .await
        .unwrap();
    assert!(patched.contains("patched"), "{patched}");
    assert!(fs::read_to_string(home.join("projects/demo/patched.txt")).unwrap().contains("patched line"));

    let grepped = service
        .tools
        .call(&service, "grep", json!({"pattern": "patched line", "path": "~/projects/demo"}), None)
        .await
        .unwrap();
    assert!(grepped.contains("patched"), "{grepped}");
    let globbed = service
        .tools
        .call(&service, "glob", json!({"pattern": "*.txt", "path": opened_abs.parent().unwrap()}), None)
        .await
        .unwrap_or_else(|e| panic!("glob failed: {}", e.0));
    assert!(globbed.contains("patched.txt") && globbed.contains("relative.txt"), "{globbed}");
    for tool in ["write", "edit", "patch"] {
        let rows = audit_rows(&store, tool);
        assert!(
            rows.iter().any(|row| row.get("ok") == Some(&json!(true)) && row.get("heard") == Some(&json!(heard))),
            "no successful audit row for {tool}"
        );
    }
    assert!(service.with_state(|state| state.turn.as_ref().unwrap().acted));

    // Global skills only.
    let skill = service.tools.call(&service, "skill", json!({"name": "demo-skill"}), None).await.unwrap();
    assert!(skill.contains("DEMO_SKILL_BODY"), "{skill}");
    let hidden = service.tools.call(&service, "skill", json!({"name": "hidden-skill"}), None).await.unwrap_err();
    assert!(hidden.0.contains("no skill named"), "{}", hidden.0);
    assert!(
        audit_rows(&store, "skill")
            .iter()
            .any(|row| row.get("ok") == Some(&json!(true)) && row.get("heard") == Some(&json!(heard)))
    );

    // code runs the ordinary kernel and nested calls pass through the same Manager path and audit.
    let code_result = service
        .tools
        .call(
            &service,
            "code",
            json!({"code": "r = await write(path='~/projects/demo/from-code.txt', content='from code')\nprint(r)"}),
            None,
        )
        .await
        .unwrap();
    assert!(!code_result.contains("ToolError"), "{code_result}");
    assert_eq!(fs::read_to_string(home.join("projects/demo/from-code.txt")).unwrap(), "from code");
    assert!(
        audit_rows(&store, "code")
            .iter()
            .any(|row| row.get("ok") == Some(&json!(true)) && row.get("heard") == Some(&json!(heard)))
    );
    assert!(
        audit_rows(&store, "write")
            .iter()
            .any(|row| row.get("ok") == Some(&json!(true)) && row.get("heard") == Some(&json!(heard)))
    );

    // A background job finishing appends one notice for the next user turn: no turn starts and nothing speaks.
    let observed: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let record = observed.clone();
    runtime.bus.observe(Arc::new(move |kind, data| record.lock().unwrap().push((kind.to_owned(), data.clone()))));
    observed.lock().unwrap().clear();
    let bg_heard = "run the check in the background";
    service.with_state(|state| {
        state.turn = Some(turn(&episode.id, "mt_bg", "typed", bg_heard, 4));
    });
    let started = service
        .tools
        .call(&service, "bash", json!({"command": "sleep 0.3; printf 'bg finished\\n'", "background": true}), None)
        .await
        .unwrap();
    let job_id = started.split_whitespace().find(|word| word.starts_with("job_")).expect("job id").to_owned();
    service.with_state(|state| state.turn = None);
    assert!(observed.lock().unwrap().iter().any(|(kind, data)| kind == "bash.started" && data["id"] == json!(job_id)));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let messages = store.db().messages(&episode.id).unwrap();
        if messages.iter().any(|stored| message_text(&stored.message).contains("Background Shell Done")) {
            break;
        }
        assert!(Instant::now() < deadline, "the background job notice never arrived");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    runtime.bus.flush_observers();
    assert!(!runtime.has_turn(&episode.id));
    assert!(!service.is_working());
    let events = observed.lock().unwrap().clone();
    assert!(!events.iter().any(|(kind, data)| kind == "session.status" && data["status"] == json!("busy")));
    assert!(!events.iter().any(|(kind, _)| kind == "turn.summary" || kind == "manager.speech"));
    let messages = store.db().messages(&episode.id).unwrap();
    let notice = messages
        .iter()
        .find(|stored| message_text(&stored.message).contains("Background Shell Done"))
        .expect("notice message");
    assert_eq!(notice.message.role, Role::User);
    let next_turn = service.build_agent(&episode).unwrap();
    assert!(next_turn.messages.iter().any(|message| message_text(message).contains("Background Shell Done")));

    // A risky/mutating nested call inside code is stopped by the same authority check if the turn loses authority.
    let barrier = Arc::new(CodeBarrier::default());
    service.set_external_tools(Arc::new(TestTools {
        runtime: runtime.clone(),
        code_barrier: Mutex::new(Some(barrier.clone())),
    }));
    let nested_heard = "a notification arrived while the code cell ran";
    let code_heard = "run a small code cell";
    service.with_state(|state| {
        state.turn = Some(turn(&episode.id, "mt_code", "typed", code_heard, 5));
    });
    let nested_arg = "~/projects/demo/nested-forbidden.txt";
    let nested_code = format!(
        "try:\n    await write(path={nested_arg:?}, content='nested bad')\n    print('write succeeded')\nexcept Exception as exc:\n    print('refused', exc)"
    );
    let call = {
        let service = service.clone();
        tokio::spawn(async move {
            service.tools.call_output(&service, "code", json!({"code": nested_code}), None).await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), barrier.entered.notified()).await.expect("code cell entered");
    service.with_state(|state| {
        state.turn = Some(turn(&episode.id, "mt_nested_wake", "wake", nested_heard, 6));
    });
    barrier.proceed.notify_one();
    let output = tokio::time::timeout(Duration::from_secs(30), call)
        .await
        .expect("code cell timeout")
        .expect("join")
        .expect("code output");
    assert!(output.text.contains("needs the user's own words"), "{}", output.text);
    assert!(!nested_forbidden.exists());
    let nested_row = audit_rows(&store, "write")
        .into_iter()
        .find(|row| row.get("target").and_then(Value::as_str) == Some(nested_arg))
        .expect("nested write audit row");
    assert_eq!(nested_row.get("ok"), Some(&json!(false)));
    assert_eq!(nested_row.get("heard"), Some(&json!(nested_heard)));
    assert!(
        nested_row.get("result").and_then(Value::as_str).unwrap().contains("needs the user's own words"),
        "{nested_row:?}"
    );
    service.with_state(|state| state.turn = None);
    service.set_external_tools(Arc::new(TestTools { runtime: runtime.clone(), code_barrier: Mutex::new(None) }));
}
