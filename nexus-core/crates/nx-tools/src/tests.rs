use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nx_base::json::{PyOptions, py_dumps};
use nx_types::{Message, Part, Role, ToolCall, ToolContext, ToolError, ToolOutput, ToolResult};
use serde_json::{Value, json};

use crate::bash_jobs::{Jobs, OnFinish, Start};
use crate::kernels::{Kernels, Run};
use crate::{DefaultSettings, bash, edit, extensions, glob, grep, patch, read, skills, write};

mod files;
mod kernels;
mod process;
mod web;

const SPECS: &str = include_str!("../tests/fixtures/specs.jsonl");
const MATCHING: &str = include_str!("../tests/fixtures/matching.jsonl");
const PURE: &str = include_str!("../tests/fixtures/pure.json");
const ARGUMENTS: &str = include_str!("../tests/fixtures/args.jsonl");
/// `code` prints `· 0.01 s ·`, `bash_output` prints `· 1.0s ·`.
const DURATION: &str = r"· \d+\.\d+ ?s ·";

fn temp() -> (tempfile::TempDir, ToolContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(dir.path().canonicalize().unwrap());
    (dir, ctx)
}

fn text(result: Result<ToolOutput, ToolError>) -> String {
    result.map_or_else(|e| format!("error: {e}"), |o| o.text)
}

async fn shell(args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
    bash::run(args, ctx.clone(), &DefaultSettings, None, None).await
}

#[test]
fn specs_are_byte_identical() {
    let mut names = vec!["read", "grep", "glob", "bash", "edit", "patch", "write", "web_search", "web_fetch"];
    names.extend(["firecrawl", "ask", "code", "bash_output", "bash_kill"]);
    let options = PyOptions { ensure_ascii: false, ..PyOptions::default() };
    let mut mine: Vec<String> = names
        .iter()
        .map(|name| {
            let spec = crate::spec(name).unwrap();
            let value = json!({"name": spec.name, "description": spec.description, "parameters": spec.parameters});
            py_dumps(&value, &options)
        })
        .collect();
    let index = json!({"demo": {"description": "Do the demo — café."}, "other": {"description": "Second."}});
    mine.push(py_dumps(&skills::definition(index.as_object().unwrap()), &options));
    mine.push(py_dumps(&skills::definition(&serde_json::Map::new()), &options));
    for (mine, python) in mine.iter().zip(SPECS.lines()) {
        assert_eq!(mine, python);
    }
    assert_eq!(mine.len(), SPECS.lines().count());
}

/// Settings whose search server is a closed port, as in `fixtures/args.py`.
struct ClosedSearch;

impl crate::Settings for ClosedSearch {
    fn web_fetch_timeout_s(&self) -> f64 {
        20.0
    }
    fn web_search_url(&self) -> String {
        "http://127.0.0.1:1/search".into()
    }
    fn cargo_env(&self, _: &Path) -> Vec<(String, String)> {
        Vec::new()
    }
}

fn argument_workspace(root: &Path) {
    let files = [
        ("a.txt", "alpha\nbeta\nalpha\n"),
        (".hidden/h.txt", "alpha\n"),
        ("sub/b.py", "x = 1\n"),
        ("skill/SKILL.md", "---\nname: skill\ndescription: d\n---\nBody\n"),
        ("skill/references/r.md", "ref\n"),
    ];
    let mtime = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut touched = vec![root.to_owned()];
    for (name, content) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        touched.extend(path.ancestors().take_while(|p| *p != root).map(Path::to_owned));
    }
    for path in touched {
        std::fs::File::open(path).unwrap().set_modified(mtime).unwrap();
    }
}

#[tokio::test]
async fn wrong_and_missing_arguments_answer_as_python_does() {
    let tools = crate::default_tools(Arc::new(ClosedSearch));
    let kernels = Kernels::new(None);
    let jobs = Jobs::new();
    let fake = tempfile::tempdir().unwrap();
    let python = nx_base::sidecar::sidecar_python().unwrap();
    let binary = script(fake.path(), "firecrawl-local", &format!("#!{}\n{FAKE_FIRECRAWL}", python.display()));
    let server: &'static crate::firecrawl::Server =
        Box::leak(Box::new(crate::firecrawl::Server::with_binary(binary, fake.path().join("home"))));
    let job =
        jobs.archive("s", "s", Path::new("/"), "true", nx_base::time::now() - 1.0, "hello\n", 0, false, "").unwrap();
    let duration = regex::Regex::new(DURATION).unwrap();
    let ids = regex::Regex::new(r"\b(job|krn)_[0-9a-f]+").unwrap();
    let (mut failures, mut total) = (Vec::new(), 0);
    for line in ARGUMENTS.lines() {
        total += 1;
        let case: Value = serde_json::from_str(line).unwrap();
        let (dir, ctx) = temp();
        argument_workspace(&ctx.workspace);
        let root = ctx.workspace.display().to_string();
        let name = case["tool"].as_str().unwrap();
        let mut args = case["args"].clone();
        if args["version"] == "VERSION" {
            args["version"] = crate::read::file_version(b"alpha\nbeta\nalpha\n").into();
        }
        let result = match name {
            "bash_output" => bash::read_job(&job, args, &ctx, None, false).await,
            "firecrawl" => crate::firecrawl_tool::run_with(server, args).await,
            "skill" => {
                let skill = ctx.workspace.join("skill");
                let record = json!({"name": "skill", "path": skill.join("SKILL.md"), "sha256": "", "scope": "project",
                                    "directory": skill});
                skills::invoke(&record, args["resource"].as_str()).map(Into::into).map_err(ToolError)
            }
            "code" => {
                let run = Run {
                    root: "s".into(),
                    caller: "s".into(),
                    tree: "s".into(),
                    tree_created: nx_base::time::now(),
                    ctx: ctx.clone(),
                    tools: Vec::new(),
                    approve: Arc::new(|_, _| Box::pin(async { Ok(true) })),
                    publish: Arc::new(|_, _| {}),
                    isolated: false,
                    kernel_tools: Vec::new(),
                };
                kernels.run(args, run).await
            }
            _ => tools.iter().find(|t| t.spec().name == name).unwrap().run(args, ctx.clone()).await,
        };
        let (kind, text) = match result {
            Ok(o) => ("ok", o.text),
            Err(e) => ("err", e.0),
        };
        // Bash 5 names the line in its own errors; the recording's bash 3.2 does not.
        let normal = |s: &str| {
            let s = s.replace("/bin/bash: line 1: ", "/bin/bash: ");
            ids.replace_all(&duration.replace_all(&s, "· 1.0s ·"), "${1}_1").into_owned()
        };
        let text = normal(&text.replace(&root, "W"));
        let wanted = case[kind].as_str().map(normal);
        // What the unreachable search server's message says about containers depends on the machine.
        let same = wanted.as_deref() == Some(&text)
            || name == "web_search"
                && kind == "err"
                && text.starts_with("web_search: ")
                && wanted.is_some_and(|w| w.starts_with("web_search: "));
        if !same {
            failures.push(format!(
                "{name} {}\n  python {}\n  rust   {kind}: {text}",
                case["args"],
                case.get("ok").map_or_else(|| format!("err: {}", case["err"]), |o| format!("ok: {o}"))
            ));
        }
        drop(dir);
    }
    server.close().await;
    kernels.shutdown().await;
    assert!(total > 1500);
    let shown: Vec<String> = failures.iter().map(|f| f.chars().take(500).collect()).collect();
    assert!(failures.is_empty(), "{} of {total} differ:\n{}", failures.len(), shown.join("\n"));
}

#[test]
fn recorded_durations_do_not_depend_on_timing() {
    let duration = regex::Regex::new(DURATION).unwrap();
    let normal = |s: &str| duration.replace_all(s, "· 1.0s ·").into_owned();
    let recorded = "kernel krn_1a2b02c7662f0dfe61f · In [4] · 0.00 s · 0 calls\nOut [4]: 10";
    let ran = "kernel krn_1 · In [4] · 0.07 s · 0 calls\nOut [4]: 10";
    assert_eq!(normal(recorded).replace("krn_1a2b02c7662f0dfe61f", "krn_1"), normal(ran));
    assert_eq!(normal("job_1 · done · 1.0s · 6 chars"), normal("job_1 · done · 1.3s · 6 chars"));
}

#[tokio::test]
async fn edit_and_patch_agree_with_python() {
    let (dir, ctx) = temp();
    let path = dir.path().join("f.txt");
    let shown = path.canonicalize().unwrap_or_else(|_| ctx.workspace.join("f.txt")).display().to_string();
    let mut failures = Vec::new();
    let mut total = 0;
    for (index, line) in MATCHING.lines().enumerate() {
        total += 1;
        let case: Value = serde_json::from_str(line).unwrap();
        std::fs::write(&path, case["source"].as_str().unwrap()).unwrap();
        let args = case["args"].clone();
        let result = match case["tool"].as_str().unwrap() {
            "edit" => edit::run(args, ctx.clone()).await,
            _ => patch::run(args, ctx.clone()).await,
        };
        let after = String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
        let (ok, err, diff) = match result {
            Ok(o) => (Some(o.text.replace(&shown, "f.txt")), None, o.diff.map(|d| d.replace(&shown, "f.txt"))),
            Err(e) => (None, Some(e.0.replace(&shown, "f.txt")), None),
        };
        let same = case["ok"].as_str() == ok.as_deref()
            && case["err"].as_str() == err.as_deref()
            && case["diff"].as_str() == diff.as_deref()
            && case["after"].as_str().is_none_or(|a| a == after);
        if !same {
            failures.push(format!("#{index} {case}\n  rust ok={ok:?} err={err:?} diff={diff:?} after={after:?}"));
        }
    }
    assert!(total >= 500);
    assert!(
        failures.is_empty(),
        "{} of {total} differ:\n{}",
        failures.len(),
        failures[..failures.len().min(5)].join("\n")
    );
}

#[test]
fn output_filter_and_markdown_agree_with_python() {
    let pure: Value = serde_json::from_str(PURE).unwrap();
    for case in pure["filter"].as_array().unwrap() {
        let out = crate::output_filter::filter_build_output(
            case["command"].as_str().unwrap(),
            case["text"].as_str().unwrap(),
        );
        assert_eq!(out.as_deref(), case["out"].as_str(), "{}", case["command"]);
    }
    for case in pure["html"].as_array().unwrap() {
        let (markdown, title) =
            crate::html_markdown::html_to_markdown(case["html"].as_str().unwrap(), "https://example.com/a/b");
        assert_eq!(json!([markdown, title]), case["out"], "{}", case["html"]);
    }
}

#[tokio::test]
async fn read_write_and_search() {
    let (dir, ctx) = temp();
    let written = text(write::run(json!({"path": "sub/a.txt", "content": "alpha\nbeta\n"}), ctx.clone()).await);
    assert!(!written.starts_with("error"), "{written}");
    let page = text(read::run(json!({"path": "sub/a.txt", "limit": 1}), ctx.clone()).await);
    assert!(page.contains("     1\talpha") && page.contains("continue at offset=2"), "{page}");
    let listing = text(read::run(json!({"path": "sub"}), ctx.clone()).await);
    assert!(listing.contains("a.txt"), "{listing}");
    std::fs::write(dir.path().join("bin"), [0u8, 1, 2]).unwrap();
    assert!(text(read::run(json!({"path": "bin"}), ctx.clone()).await).contains("looks binary"));
    assert!(text(read::run(json!({"path": "sub/b.txt"}), ctx.clone()).await).contains("does not exist"));
    std::fs::write(dir.path().join("long"), "x".repeat(5000)).unwrap();
    assert!(text(read::run(json!({"path": "long"}), ctx.clone()).await).contains("line clipped at 2000 of 5000"));

    let found = text(glob::run(json!({"pattern": "**/*.txt"}), ctx.clone()).await);
    assert!(found.contains("sub/a.txt"), "{found}");
    for rg in [nx_base::executables::find("rg"), None] {
        let hits = text(grep::run_with(json!({"pattern": "bet."}), ctx.clone(), rg.clone()).await);
        assert!(hits.contains("sub/a.txt") && hits.contains("2:beta"), "{rg:?} {hits}");
        let files = text(
            grep::run_with(json!({"pattern": "ALPHA", "case_insensitive": true, "output": "files"}), ctx.clone(), rg)
                .await,
        );
        assert!(files.contains("sub/a.txt"), "{files}");
    }
}

#[tokio::test]
async fn bash_limits_and_process_groups() {
    let (dir, ctx) = temp();
    assert!(text(shell(json!({"command": "echo hi; exit 3"}), &ctx).await).contains("hi"));
    assert!(text(shell(json!({"command": "false | true"}), &ctx).await).contains('1'));
    let long = text(shell(json!({"command": "yes abcdefgh | head -c 100000"}), &ctx).await);
    assert!(long.len() < 40_000 && long.contains("clipped"), "{}", long.len());

    let pid = dir.path().join("pid");
    let slow = format!("sleep 30 & echo $! > {}; wait", pid.display());
    let timed = text(shell(json!({"command": slow, "timeout": 0.2}), &ctx).await);
    assert!(timed.contains("killed after 0.2s timeout"), "{timed}");
    gone(&pid).await;
    // Dropping the call kills the group too.
    std::fs::remove_file(&pid).unwrap();
    let cancelled = tokio::time::timeout(Duration::from_millis(300), shell(json!({"command": slow}), &ctx)).await;
    assert!(cancelled.is_err());
    gone(&pid).await;
}

/// Wait for the background child a command left behind to die with its process group.
async fn gone(file: &Path) {
    let pid = std::fs::read_to_string(file).unwrap();
    for _ in 0..300 {
        let alive = std::process::Command::new("kill").args(["-0", pid.trim()]).output().unwrap();
        if !alive.status.success() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("a child outlived its process group");
}

#[tokio::test]
async fn background_jobs() {
    let (_dir, ctx) = temp();
    let jobs = Arc::new(Jobs::new());
    let notices = Arc::new(Mutex::new(Vec::new()));
    let seen = notices.clone();
    let on_finish: OnFinish = Arc::new(move |job| {
        seen.lock().unwrap().push(job.id.clone());
        Box::pin(async {})
    });
    let start = |command: &str| Start {
        session_id: "s".into(),
        root: "s".into(),
        command: command.into(),
        directory: ctx.workspace.clone(),
        env: Vec::new(),
        timeout: None,
        turn_id: None,
        tool_call_id: None,
    };
    let quick = jobs.start(start("echo done"), on_finish.clone()).unwrap();
    let long = jobs.start(start("echo up; sleep 30"), on_finish).unwrap();
    for _ in 0..500 {
        if quick.finished().is_some() && !long.output().is_empty() && !notices.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(quick.output(), "done\n");
    assert_eq!(*notices.lock().unwrap(), vec![quick.id.clone()]);
    assert!(bash::report(&long, 0, 1000, false).text.contains("up"));
    assert_eq!(jobs.list(Some("s")).len(), 2);
    assert!(jobs.get(&long.id, Some("other")).is_err());
    let killed = jobs.kill(&long.id, Some("s"), false).await.unwrap();
    assert!(killed.finished().is_some());
    jobs.shutdown().await;
    assert!(jobs.start(start("true"), Arc::new(|_| Box::pin(async {}))).is_err());
}

fn skill(root: &Path, name: &str, body: &str) {
    let folder = root.join(".agents/skills").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("SKILL.md"), body).unwrap();
}

#[tokio::test]
async fn skills_discovery_and_install() {
    let (dir, ctx) = temp();
    let project = ctx.workspace.display().to_string();
    skill(dir.path(), "demo", "---\nname: demo\ndescription: Does things.\n---\nBody.\n");
    skill(dir.path(), "broken", "no frontmatter");
    let found = skills::discover_in(&dir.path().join("no-global"), Some(&project));
    assert_eq!(found.get("demo").unwrap().description, "Does things.");
    assert_eq!(found.problems.len(), 1);
    assert_eq!(skills::records(&found, &["skill:demo".into()]).len(), 0);

    let source = skills::install::parse(&format!("{project}/.agents/skills")).unwrap();
    let dest = dir.path().join("installed");
    let result = skills::install::learn(source, dest.clone(), false).await.unwrap();
    assert!(dest.join("demo/SKILL.md").is_file(), "{result}");
}

fn collect() -> (crate::kernels::Publish, Arc<Mutex<Vec<String>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    (Arc::new(move |kind: &str, _| seen.lock().unwrap().push(kind.to_owned())), events)
}

async fn cell(kernels: &Kernels, args: Value, ctx: &ToolContext, publish: &crate::kernels::Publish) -> String {
    let run = Run {
        root: "root".into(),
        caller: "root".into(),
        tree: "root".into(),
        tree_created: nx_base::time::now(),
        ctx: ctx.clone(),
        tools: crate::default_tools(Arc::new(DefaultSettings)),
        approve: Arc::new(|_, _| Box::pin(async { Ok(true) })),
        publish: publish.clone(),
        isolated: false,
        kernel_tools: Vec::new(),
    };
    text(kernels.run(args, run).await)
}

#[tokio::test]
async fn kernels_on_the_real_sidecar() {
    let (dir, ctx) = temp();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    let kernels = Kernels::new(None);
    let (publish, events) = collect();
    let first = cell(&kernels, json!({"code": "x = 41\nprint('out')\nx + 1"}), &ctx, &publish).await;
    assert!(first.contains("out") && first.contains("42"), "{first}");
    let tools = "import asyncio\nr = await asyncio.gather(read(path='a.txt'), read(path='nope'))\nprint(x, r)";
    let second = cell(&kernels, json!({"code": tools}), &ctx, &publish).await;
    assert!(second.contains("41") && second.contains("needle") && second.contains("does not exist"), "{second}");
    let syntax = cell(&kernels, json!({"code": "def ("}), &ctx, &publish).await;
    assert!(syntax.starts_with("error"), "{syntax}");
    let timed = cell(&kernels, json!({"code": "while True:\n    pass", "timeout_s": 0.3}), &ctx, &publish).await;
    assert!(timed.starts_with("error") && timed.contains("timed out"), "{timed}");
    let events = events.lock().unwrap().clone();
    for kind in ["code.cell", "code.call"] {
        assert!(events.iter().any(|e| e == kind), "{events:?}");
    }
    kernels.shutdown().await;
    assert!(cell(&kernels, json!({"code": "1"}), &ctx, &publish).await.contains("shutting down"));
}

#[tokio::test]
async fn a_crashed_sidecar_is_reported_and_restarted() {
    let (dir, ctx) = temp();
    let broken = script(dir.path(), "python", "#!/bin/sh\nexit 1\n");
    let kernels = Kernels::with_python(None, Some(broken));
    let (publish, _) = collect();
    let out = cell(&kernels, json!({"code": "1"}), &ctx, &publish).await;
    assert!(out.contains("sidecar"), "{out}");

    let host = crate::sidecar::Host::new(None);
    let first = host.generation().unwrap();
    host.stop();
    assert!(host.generation().unwrap() > first);

    // It exits when its stdin closes, so it cannot outlive Core.
    let mut child = tokio::process::Command::new(nx_base::sidecar::sidecar_python().unwrap())
        .args(["-I", "-m", "nexus_sidecar.kernel"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    drop(child.stdin.take());
    assert!(tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_ok());
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn user_tools_run_in_the_sidecar() {
    let (dir, ctx) = temp();
    let tools = dir.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let marker = dir.path().join("ran");
    let hello = format!(
        "DESCRIPTION = 'Greets.'\nopen({:?}, 'w').write('x')\ndef run(args):\n    print('noise')\n    return 'hi ' + args['who']\n",
        marker.display().to_string()
    );
    std::fs::write(tools.join("hello.py"), hello).unwrap();
    std::fs::write(tools.join("read.py"), "DESCRIPTION = 'x'\ndef run(args):\n    return ''\n").unwrap();
    std::fs::write(tools.join("bad.py"), "def (\n").unwrap();
    let python = nx_base::sidecar::sidecar_python();
    let reserved: HashSet<String> = ["read".to_owned()].into();
    let dirs = [("global", tools.clone())];
    let found = tokio::task::spawn_blocking(move || extensions::discover_in(&dirs, &reserved, python)).await.unwrap();
    assert_eq!(found.tools.keys().collect::<Vec<_>>(), ["hello"], "{:?}", found.problems);
    assert_eq!(found.problems.len(), 2);
    assert!(!marker.exists(), "discovery ran the file");
    let record = found.tools["hello"].record(true);
    let out = extensions::call(&record, &json!({"who": "you"}), &ctx.workspace).await.unwrap();
    assert!(out.starts_with("hi you"), "{out}");
    assert_eq!(extensions::changed_note(&record), "");
    let error = extensions::call(&record, &json!({}), &ctx.workspace).await.unwrap_err();
    assert!(error.0.contains("KeyError"), "{error}");
}

#[test]
fn discovery_starts_a_process_only_for_new_content() {
    let dir = tempfile::tempdir().unwrap();
    let dirs = [("global", dir.path().join("tools"))];
    let broken = || Ok(PathBuf::from("/nonexistent/python"));
    let measure = |python: Result<PathBuf, String>| {
        let start = std::time::Instant::now();
        let found = extensions::discover_in(&dirs, &HashSet::new(), python);
        (found, start.elapsed())
    };
    // No tool files: the interpreter is never touched, with or without the folder.
    let (found, absent) = measure(broken());
    assert!(found.problems.is_empty());
    std::fs::create_dir(&dirs[0].1).unwrap();
    let (found, empty) = measure(broken());
    assert!(found.problems.is_empty());
    for n in 0..5 {
        let source = format!("DESCRIPTION = 'Tool {n}.'\ndef run(args):\n    return ''\n");
        std::fs::write(dirs[0].1.join(format!("t{n}.py")), source).unwrap();
    }
    let (found, cold) = measure(nx_base::sidecar::sidecar_python());
    assert_eq!(found.tools.len(), 5, "{:?}", found.problems);
    let (again, warm) = measure(broken());
    assert_eq!(again.tools, found.tools);
    eprintln!("discovery: no folder {absent:?}, empty {empty:?}, 5 new files {cold:?}, 5 unchanged {warm:?}");
    std::fs::write(dirs[0].1.join("t0.py"), "DESCRIPTION = 'Changed.'\ndef run(args):\n    return ''\n").unwrap();
    let (changed, _) = measure(broken());
    assert_eq!((changed.tools.len(), changed.problems.len()), (4, 1), "{:?}", changed.problems);
}

#[tokio::test]
async fn user_tools_can_import_what_they_could_in_python_core() {
    let (dir, ctx) = temp();
    let source = "DESCRIPTION = 'Libs.'\ndef run(args):\n    import anyio, httpx, orjson, PIL, tomlkit, websockets, yaml\n    return yaml.safe_load('a: 1') | {'url': str(httpx.URL('https://example.com/x'))}\n";
    std::fs::write(dir.path().join("libs.py"), source).unwrap();
    let dirs = [("global", dir.path().to_owned())];
    let python = nx_base::sidecar::sidecar_python();
    let found = extensions::discover_in(&dirs, &HashSet::new(), python);
    let record = found.tools["libs"].record(true);
    let out = extensions::call(&record, &json!({}), &ctx.workspace).await.unwrap();
    assert!(out.contains("\"a\": 1") && out.contains("https://example.com/x"), "{out}");
}

#[test]
fn attachments() {
    let parts = crate::pastes::paste_parts("see [P] now", &json!([{"marker": "[P]", "text": "one\ntwo"}])).unwrap();
    assert_eq!(
        parts.iter().map(|p| (p.text.as_str(), p.collapsed)).collect::<Vec<_>>(),
        [("see ", false), ("one\ntwo", true), (" now", false)]
    );
    assert!(crate::pastes::paste_parts("none", &json!([{"marker": "[P]", "text": "x"}])).is_err());
    assert!(crate::images::image_parts(&Value::Null).unwrap().is_empty());
    assert!(crate::images::image_parts(&json!("x")).is_err());
}

#[tokio::test]
async fn a_repeated_read_is_one_line() {
    let (dir, mut ctx) = temp();
    std::fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
    let args = json!({"path": "a.txt"});
    let first = read::run(args.clone(), ctx.clone()).await.unwrap().text;
    let messages = vec![Message::new(
        Role::Assistant,
        vec![
            Part::ToolCall(ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: args.to_string(),
                origin: None,
                raw: None,
            }),
            Part::ToolResult(ToolResult { call_id: "c1".into(), output: first, ..ToolResult::default() }),
        ],
    )];
    let tool = crate::default_tools(Arc::new(DefaultSettings)).remove(0);
    let guarded = crate::read_repeat::guard(tool, move || messages.clone());
    ctx.call_id = Some("c2".into());
    let again = guarded.run(args.clone(), ctx.clone()).await.unwrap().text;
    assert!(again.contains("unchanged since your read at call c1"), "{again}");
    std::fs::write(dir.path().join("a.txt"), "beta\n").unwrap();
    assert!(guarded.run(args, ctx).await.unwrap().text.contains("beta"));
}

/// A one-request-per-connection HTTP server.
async fn serve(content_type: &'static str, body: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/page", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    url
}

#[tokio::test]
async fn web_fetch_fences_untrusted_pages() {
    let url = serve("text/html", "<title>T</title><h1>Head</h1><p>Body</p>").await;
    let options = nx_base::net::Options { allow_non_public: true, ..Default::default() };
    let page = text(crate::web_fetch::run_with(json!({"url": url}), &DefaultSettings, options).await);
    assert!(page.contains(crate::web_fetch::BEGIN) && page.contains("# Head") && page.contains("Body"), "{page}");
    let refused = text(crate::web_fetch::run(json!({"url": url}), &DefaultSettings).await);
    assert!(refused.starts_with("error: web_fetch:"), "{refused}");
}

const FAKE_FIRECRAWL: &str = r##"
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from socketserver import TCPServer

class Server(HTTPServer):
    def server_bind(self):
        TCPServer.server_bind(self)  # HTTPServer also looks the host name up, which takes seconds on GitHub's Macs
        self.server_name, self.server_port = self.server_address

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, value):
        ok = self.headers["Authorization"] == "Bearer " + os.environ["FIRECRAWL_LOCAL_TOKEN"]
        data = json.dumps(value).encode()
        self.send_response(200 if ok else 401)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.reply({})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.reply({"success": True, "data": {"markdown": "# Fake " + body["url"], "metadata": {"statusCode": 200}}})

Server(("127.0.0.1", int(sys.argv[sys.argv.index("--port") + 1])), Handler).serve_forever()
"##;

#[tokio::test]
async fn firecrawl_starts_its_server_and_scrapes() {
    let dir = tempfile::tempdir().unwrap();
    let python = nx_base::sidecar::sidecar_python().unwrap();
    let binary = script(dir.path(), "firecrawl-local", &format!("#!{}\n{FAKE_FIRECRAWL}", python.display()));
    let server: &'static crate::firecrawl::Server =
        Box::leak(Box::new(crate::firecrawl::Server::with_binary(binary, dir.path().join("home"))));
    let args = json!({"action": "scrape", "url": "https://example.com/"});
    let page = text(crate::firecrawl_tool::run_with(server, args).await);
    server.close().await;
    assert!(page.contains("# Fake https://example.com/"), "{page}");
}

#[test]
fn packaged_search_settings_match_nexus_search() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../nexus-search/searxng/settings.yml");
    assert_eq!(include_str!("../assets/searxng-settings.yml"), std::fs::read_to_string(source).unwrap());
}

#[tokio::test]
async fn search_service_status() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let url = "http://127.0.0.1:9/search";
    let none = crate::searchservice::Service::new(move || url.into()).isolated(&empty, dir.path().join("state"));
    let status = none.status(url).await;
    assert_eq!((status["state"].as_str(), status["runtime"].as_str()), (Some("unavailable"), None), "{status}");
    script(dir.path(), "docker", "#!/bin/sh\n[ \"$1\" = info ] && exit 0\nexit 1\n");
    let docker = crate::searchservice::Service::new(move || url.into()).isolated(dir.path(), dir.path().join("state"));
    let status = docker.status(url).await;
    assert_eq!(status["runtime"], "docker", "{status}");
    assert_ne!(status["state"], "running", "{status}");
    let remote = docker.status("http://example.invalid:9/search").await;
    assert_eq!(remote["state"], "unavailable", "{remote}");
}
