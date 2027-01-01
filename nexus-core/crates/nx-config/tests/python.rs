//! Fixtures from the Python Core, and the behavior of its config, hook and agent tests.

use std::fs;
use std::path::Path;

use nx_config::config::{ConfigError, ConfigFile};
use nx_config::hooks::{HookRunner, parse_hooks};
use nx_config::permissions::{Action, Rule, decide, parse_rule, path_key};
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn list(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
}

#[test]
fn config_edits_match_python() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = ConfigFile::new(&path);
    let mut wrong = Vec::new();
    for case in fixture("config.json")["edits"].as_array().unwrap() {
        fs::write(&path, case["source"].as_str().unwrap()).unwrap();
        let op = &case["op"];
        let result = match op[0].as_str().unwrap() {
            "patch" => {
                let revision = config.read().unwrap()["revision"].as_str().unwrap().to_string();
                config.patch(&revision, op[1].as_object().unwrap(), &list(&op[2])).map(drop)
            }
            "edit" => config.edit_mcp_server(
                op[1].as_str().unwrap(),
                Some(&op[2]).filter(|v| !v.is_null()),
                op[3].as_bool().unwrap(),
            ),
            _ => config.set_lsp_server_enabled(op[1].as_str().unwrap(), true).map(drop),
        };
        let got = match result {
            Ok(()) => json!({"text": fs::read_to_string(&path).unwrap()}),
            Err(e) => json!({"error": e.to_string()}),
        };
        let want = match case.get("text") {
            Some(text) => json!({"text": text}),
            None => json!({"error": case["error"]}),
        };
        if got != want {
            wrong.push(format!("{}\n  want {want}\n  got  {got}", json!([case["source"], op])));
        }
    }
    let total = wrong.len();
    wrong.truncate(25);
    assert!(total == 0, "{total} differ:\n{}", wrong.join("\n"));
}

#[test]
fn config_reads_match_python() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for case in fixture("config.json")["reads"].as_array().unwrap() {
        fs::write(&path, case["source"].as_str().unwrap()).unwrap();
        let mut got = ConfigFile::new(&path).read().unwrap();
        got["values"]["lsp"]["max_memory_mb"] = 0.into();
        got["values"]["voice"]["stt_model"] = "".into();
        got["values"].as_object_mut().unwrap().shift_remove("tickets");
        let got = json!({"revision": got["revision"], "values": got["values"], "errors": got["errors"]});
        assert_eq!(got.to_string(), case["read"].to_string(), "{}", case["source"]);
    }
}

#[test]
fn a_stale_revision_conflicts_and_the_file_stays_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let config = ConfigFile::new(dir.path().join("sub/config.toml"));
    let revision = config.read().unwrap()["revision"].as_str().unwrap().to_string();
    let set = json!({"ui.detail": "low"});
    config.patch(&revision, set.as_object().unwrap(), &[]).unwrap();
    let again = config.patch(&revision, set.as_object().unwrap(), &[]);
    assert!(matches!(again, Err(ConfigError::Conflict)));
    assert_eq!(fs::metadata(&config.path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(dir.path().join("sub")).unwrap().count(), 1);
}

#[test]
fn manager_fallback_model_validates_like_the_manager_model_and_allows_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = ConfigFile::new(dir.path().join("config.toml"));
    let read = config.read().unwrap();
    assert_eq!(read["values"]["manager"]["fallback_model"], json!("codex/gpt-6-luna"));
    let revision = read["revision"].as_str().unwrap().to_owned();
    config.patch(&revision, json!({"manager.fallback_model": ""}).as_object().unwrap(), &[]).unwrap();
    let revision = config.read().unwrap()["revision"].as_str().unwrap().to_owned();
    config.patch(&revision, json!({"manager.fallback_model": "openai/gpt-6-luna"}).as_object().unwrap(), &[]).unwrap();
    for bad in ["openai", "openai/", " claude/x", "claude-code/x"] {
        let revision = config.read().unwrap()["revision"].as_str().unwrap().to_owned();
        assert!(
            config.patch(&revision, json!({"manager.fallback_model": bad}).as_object().unwrap(), &[]).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn permission_decisions_match_python() {
    let data = fixture("permissions.json");
    let workspace = Path::new(data["workspace"].as_str().unwrap());
    let mut wrong = Vec::new();
    for case in data["cases"].as_array().unwrap() {
        let rules: Vec<Rule> = case[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                let (tool, pattern) = parse_rule(pair[0].as_str().unwrap()).unwrap();
                Rule { tool, pattern, action: Action::parse(pair[1].as_str().unwrap()).unwrap() }
            })
            .collect();
        let none = Vec::new();
        let (config, agent) = if case[3] == true { (&none, &rules) } else { (&rules, &none) };
        let got = decide(case[1].as_str().unwrap(), &case[2], workspace, config, agent)
            .map_or(Value::Null, |v| json!([v.action.as_str(), v.rule, v.source]));
        if got != case[4] {
            wrong.push(format!("{case} got {got}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
}

#[test]
fn path_keys_resolve_traversal_and_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(ws.join("src"), ws.join("link")).unwrap();
    std::os::unix::fs::symlink("../outside", ws.join("out")).unwrap();
    assert_eq!(path_key(&ws, "./src/../src/a"), "src/a");
    assert_eq!(path_key(&ws, "link/a"), "src/a");
    assert_eq!(path_key(&ws, "."), ".");
    let real = fs::canonicalize(&outside).unwrap();
    assert_eq!(path_key(&ws, "out/passwd"), real.join("passwd").to_str().unwrap());
    let deny = [Rule { tool: "read".into(), pattern: Some("*".into()), action: Action::Deny }];
    let verdict = decide("read", &json!({"path": "a\u{0}b"}), &ws, &[], &deny).unwrap();
    assert_eq!(verdict.action, Action::Deny);
}

#[test]
fn agents_parse_like_python() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.md");
    for case in fixture("agents.json").as_array().unwrap() {
        fs::write(&path, case["text"].as_str().unwrap()).unwrap();
        match nx_config::agents::parse(&path, "project") {
            Ok(a) => assert_eq!(
                json!([
                    a.description,
                    a.prompt,
                    a.mode,
                    a.model,
                    a.effort,
                    a.tools,
                    a.control,
                    a.steps,
                    a.permission,
                    a.color,
                    a.delegates
                ]),
                case["agent"],
                "{}",
                case["text"]
            ),
            Err(e) => assert_eq!(Value::from(e), case["error"], "{}", case["text"]),
        }
    }
}

#[test]
fn agents_load_in_precedence_order() {
    let project = tempfile::tempdir().unwrap();
    let folder = project.path().join(".agents/agents");
    fs::create_dir_all(&folder).unwrap();
    let write = |name: &str, front: &str| fs::write(folder.join(name), format!("---\n{front}\n---\nBody")).unwrap();
    write("quick.md", "description: mine");
    write("lead.md", "description: l\nmode: primary\ncontrol: [session]");
    write("broken.md", "description: d\ndelegates: [ghost]");
    write("fork.md", "description: f");
    // Built-ins and the project only; the global folder is whatever home the test process has.
    let set = nx_config::agents::load(project.path().to_str()).unwrap();
    assert_eq!(set.get("quick", Some(true)).unwrap().description, "mine");
    assert!(set.find("build").is_some() && set.find("broken").is_none());
    assert_eq!(set.problems.len(), 2);
    let lead = set.get("lead", Some(false)).unwrap();
    assert!(set.get("lead", Some(true)).unwrap_err().to_string().contains("cannot run as a sub agent"));
    assert!(set.delegates(lead).contains(&"scout".to_string()));
    assert!(set.launchable(lead).contains(&"build".to_string()));
    let prompt = nx_config::agents::render_prompt(lead, &[], project.path());
    assert!(prompt.contains("No tools are available") && prompt.contains("# Environment\nWorkspace: "));
}

#[tokio::test]
async fn hooks_run_decide_and_are_limited() {
    let dir = tempfile::tempdir().unwrap();
    let shell = |script: &str| json!({"shell": true, "command": script});
    let (hooks, problems) = parse_hooks(&json!({"PreToolUse": [
        {"name": "m", "shell": true, "command":
            r#"read x; printf '{"decision":"modify","tool_input":{"command":"%s"}}' "$NEXUS_TOOL_NAME""#},
        shell("cat"),
        {"command": ["false"], "name": "f"},
        {"command": ["/no/such/thing"], "on_nonzero": "ignore"},
        {"shell": true, "command": "sleep 30", "timeout_s": 0.2, "on_nonzero": "block"},
        shell("echo never"),
        {"command": []},
    ]}));
    assert_eq!(problems, ["hooks.PreToolUse[6]: command must be a non-empty list of strings (argv, no shell)"]);
    let runner = HookRunner::new(hooks, dir.path(), Some("ses".into()));
    let out = runner.fire("PreToolUse", Some("bash"), Some(&json!({"command": "ls"})), None, Default::default()).await;
    let got: Vec<(&str, &str)> = out.iter().map(|o| (o.decision.as_str(), o.error.as_str())).collect();
    assert_eq!(out[0].tool_input, Some(json!({"command": "bash"})));
    assert_eq!(got[0], ("modify", ""));
    // `cat` echoes the payload: valid JSON without a decision allows.
    assert_eq!(got[1], ("allow", ""));
    assert_eq!(got[2], ("warn", "exited with status 1"));
    assert!(got[3].0 == "ignored" && got[3].1.starts_with("could not start: "));
    assert_eq!(got[4], ("block", "timed out after 0.2s"));
    assert_eq!(got.len(), 5);

    let (hooks, _) = parse_hooks(&json!({"TurnEnd": [shell("yes | head -c 200000"), shell("echo hi"),
        shell(r#"echo '{"decision":"modify"}'"#)]}));
    let runner = HookRunner::new(hooks, dir.path(), None);
    let out = runner.fire("TurnEnd", None, None, None, Default::default()).await;
    assert_eq!(out[0].error, "output over 65536 bytes");
    assert_eq!(out[1].error, "output was not JSON");
    assert_eq!(out[2].error, "bad modify");
}
