//! The built-in offline scenarios (`mock/scenarios/`), in Python's catalog order.

use regex::Regex;
use serde_json::{Value, json};

use super::dsl::*;

const SHOWCASE: &str = "# Streaming showcase\n\n## Lists and emphasis\n1. **bold**, *italic*, ~~struck~~, `inline code`\n\n> A block quote\n\n| tool | mutates |\n|---|---|\n| read | no |\n| write | yes |\n\n```python\ndef fib(n): return n if n < 2 else fib(n-1)+fib(n-2)\n```\n\n日本語 · Ελληνικά · مرحبا · 🚀🔥✅\n";

fn scenario(name: &'static str, summary: &'static str, prompt: &'static str, main: Vec<Step>) -> Scenario {
    Scenario { name, summary, actors: vec![("main", main)], prompt, slow: false }
}

fn bash(command: &str) -> Call {
    call("bash", json!({"command": command}))
}

fn read(path: &str) -> Call {
    call("read", json!({"path": path}))
}

fn one(item: Call, text: &str) -> Step {
    calls(vec![item], text)
}

fn hello() -> Scenario {
    let intro = "# Hello from the mock provider\n\nThis reply was **scripted**. No model was called.\n\n\
        - streamed in small chunks\n- rendered as markdown";
    let steps = vec![verdict("hello", vec![no_unexpected_errors(0)], intro)];
    scenario("hello", "Streamed markdown smoke test", "Say hello.", steps)
}

fn tool_marathon() -> Scenario {
    let edit = json!({"path": "mock-output.md", "old_string": "hello", "new_string": "hello from"});
    let mut steps = vec![
        one(call("write", json!({"path": "mock-output.md", "content": "hello mock\n"})), "Creating a file."),
        one(read("mock-output.md"), ""),
        one(call("edit", edit), ""),
        one(read("mock-output.md"), ""),
        one(bash("printf 'mock-shell-ok\\n'"), ""),
    ];
    steps.extend((1..31).map(|i| one(read("mock-output.md"), &format!("Marathon step {i}."))));
    let checks = vec![
        tool_called("read", None, Some(30)),
        tool_called("write", Some(1), None),
        tool_called("edit", Some(1), None),
        tool_called("bash", Some(1), None),
        no_unexpected_errors(0),
    ];
    let intro = "Marathon complete: every step above ran for real in the selected workspace.";
    steps.push(verdict("tool-marathon", checks, intro));
    scenario("tool_marathon", "Thirty six sequential real tool calls", "Run the tool marathon.", steps)
}

fn bash_wait() -> Scenario {
    let wait = dynamic(|ctx| {
        let job = Regex::new(r#"(?i)job[_ ]?id["'=: ]+\s*(job_[A-Za-z0-9_-]+)"#).ok();
        let found = ctx.last_results().iter().find_map(|r| Some(job.as_ref()?.captures(r.text)?.get(1)?.as_str()));
        match found {
            None => say("The command finished inside the yield window; no wait was needed."),
            Some(id) => one(call("bash_output", json!({"job_id": id})), "Collecting the background command."),
        }
    });
    let start = json!({"command": "sleep 0.2; printf BUILD-OK", "background": true});
    let steps = vec![
        one(call("bash", start), "Starting a short background build."),
        wait,
        verdict("bash-wait", Vec::new(), "The background job scenario is complete."),
    ];
    let prompt = "Run the slow build and tell me when it is done.";
    scenario("bash_wait", "Runs a background command and collects it", prompt, steps)
}

fn parallel_tools() -> Scenario {
    let checks = vec![tool_called("read", Some(8), None), no_unexpected_errors(0)];
    let steps = vec![
        one(call("write", json!({"path": "parallel-seed.txt", "content": "read me\n"})), ""),
        calls((0..8).map(|_| read("parallel-seed.txt")).collect(), "Reading in parallel."),
        verdict("parallel-tools", checks, ""),
    ];
    scenario("parallel_tools", "Runs concurrent reads", "Exercise parallel tool calls.", steps)
}

fn question() -> Scenario {
    let questions = json!({"questions": [{
        "id": "theme",
        "question": "Which colour should the theme use?",
        "options": [{"id": "blue", "label": "Blue"}, {"id": "red", "label": "Red"}, {"id": "green", "label": "Green"}],
    }]});
    let steps = vec![one(call("ask", questions), "")];
    scenario("question", "Asks a question and waits for an answer", "Ask me what you need.", steps)
}

fn provider_failure() -> Scenario {
    let then = verdict("provider-failure", Vec::new(), "Recovered after a retry.");
    let steps = vec![Step::Fail {
        message: "mock: scripted temporary provider failure".into(),
        recover_at_user_turn: Some(2),
        then: Some(Box::new(then)),
    }];
    let prompt = "Try something that will fail once.";
    scenario("provider_failure", "First request fails; retry succeeds", prompt, steps)
}

fn parallel_subagents() -> Scenario {
    let launch = |agent: &str| {
        call("session", json!({"agent": agent, "prompt": "Read the project README and report its purpose."}))
    };
    let checks = vec![tool_called("session", Some(2), None), no_unexpected_errors(0)];
    let steps = vec![
        calls(vec![launch("scout"), launch("quick")], "Asking two child agents to inspect the README."),
        verdict("parallel-subagents", checks, "Both sub agents were launched."),
    ];
    let prompt = "Exercise parallel sub agents.";
    let mut out = scenario("parallel_subagents", "Launches two sub agents in parallel", prompt, steps);
    out.actors.push(("child", vec![say("The README describes this project; inspection completed.")]));
    out
}

fn fork_subagent() -> Scenario {
    let fork = |prompt: &str, title: &str| call("fork", json!({"prompt": prompt, "title": title, "wait": true}));
    let forks = vec![
        fork("List the files you saw and say which one to read first.", "Pick a file"),
        fork("Say in one sentence what this workspace is for.", "Workspace purpose"),
    ];
    let checks = vec![tool_called("fork", Some(2), None), no_unexpected_errors(0)];
    let steps = vec![
        one(read("."), "Looking at the workspace before splitting the work."),
        calls(forks, "Forking twice from here; both forks already know what I have seen."),
        verdict("fork-subagent", checks, "Both forks reported back."),
    ];
    let summary = "Builds context, then launches two forks that share it";
    let mut out = scenario("fork_subagent", summary, "Exercise fork sub agents.", steps);
    out.actors.push((
        "fork",
        vec![
            one(call("glob", json!({"pattern": "*"})), "Checking the workspace once more from the fork."),
            say("Fork report: I reused the parent's listing and checked it again; nothing else was needed."),
        ],
    ));
    out
}

fn tool_echo() -> Scenario {
    let step = dynamic(|ctx| {
        if ctx.messages.last().is_some_and(|m| m.role != nx_types::Role::User) {
            let lines: Vec<String> = ctx
                .last_results()
                .iter()
                .map(|r| format!("{}{}: {}", r.name, if r.is_error { " (error)" } else { "" }, r.text))
                .collect();
            let text = lines.join("\n");
            return say(if text.is_empty() { "done".into() } else { text });
        }
        let text = ctx.last_user_text();
        let Some(command) = nx_base::compat::py_strip(&text).strip_prefix('!') else {
            return say("Send `!<tool> <json input>` to run a tool.");
        };
        let (name, raw) = command.split_once(' ').unwrap_or((command, ""));
        let args =
            if nx_base::compat::py_strip(raw).is_empty() { Ok(json!({})) } else { serde_json::from_str::<Value>(raw) };
        match args {
            Err(error) => say(format!("Bad JSON input: {error}")),
            Ok(args) if !args.is_object() => say("The input must be a JSON object."),
            Ok(args) => one(call(nx_base::compat::py_strip(name), args), ""),
        }
    });
    let summary = "Runs the tool call typed as `!<tool> <json>`, for live end-to-end checks.";
    scenario("tool_echo", summary, "", vec![step; 2000])
}

fn evals() -> [Scenario; 4] {
    let cargo = scenario(
        "eval_cargo_test_fail",
        "Runs a noisy failing cargo test, reads the failing file, then finishes",
        "Run the test suite, read the failing file, and summarize what failed.",
        vec![
            one(bash("cargo test"), "Running the test suite."),
            one(read("src/failing.rs"), "Reading the failing test file."),
            say("The failing test is in src/failing.rs. EVAL_OUTCOME_OK: cargo-test-fail"),
        ],
    );
    let pytest = scenario(
        "eval_pytest_long_log",
        "Runs ~300 pytest tests with two long failures, reads the test file, then finishes",
        "Run the test suite, inspect the failing test, and summarize the two failures.",
        vec![
            one(bash("python -m pytest -q"), "Running the test suite."),
            one(read("tests/test_pricing.py"), "Reading the failing test file."),
            say("Two cases fail in tests/test_pricing.py. EVAL_OUTCOME_OK: pytest-long-log"),
        ],
    );
    let repeat = scenario(
        "eval_repeat_read",
        "Reads one 400-line file three times with small steps in between",
        "Inspect src/service.py, check the directory, and re-read the file to confirm your findings.",
        vec![
            one(read("src/service.py"), "Reading the service module."),
            one(bash("ls"), "Checking the workspace files."),
            one(read("src/service.py"), "Re-reading the service module to confirm."),
            one(read("README.md"), "Checking the README."),
            one(read("src/service.py"), "Re-reading once more for the summary."),
            say("The service module is clear. EVAL_OUTCOME_OK: repeat-read"),
        ],
    );
    let dump = json!({"prompt": "Inspect the log dump (seq 1 4000) and report the row count in one sentence.",
                      "title": "Explore log dump", "wait": true});
    let mut explore = scenario(
        "eval_fork_explore",
        "Forks an exploration that dumps a long log and reports back briefly",
        "Fork an exploration of the log dump and summarize what you found.",
        vec![
            one(call("fork", dump), "Forking an exploration so the log stays out of my context."),
            say("Fork exploration complete. EVAL_OUTCOME_OK: fork-explore"),
        ],
    );
    explore.actors.push((
        "fork",
        vec![
            one(bash("seq 1 4000"), "Dumping the log rows."),
            one(read("README.md"), "Checking what the fixture is."),
            say("Fork report: the log dump has rows 1 through 4000."),
        ],
    ));
    [cargo, pytest, repeat, explore]
}

pub(super) fn all() -> Vec<Scenario> {
    let cancel = scenario(
        "cancel",
        "Streams then waits for cancellation",
        "Start the cancellable mock turn.",
        vec![Step::Hang("Streaming until you cancel this turn.".into())],
    );
    let sample = format!("Context sample: {}", "visible context item. ".repeat(1200));
    let mut context_pressure = scenario(
        "context_pressure",
        "Streams a substantial context sample",
        "Show a large context sample.",
        vec![verdict("context-pressure", Vec::new(), sample)],
    );
    context_pressure.slow = true;
    let lines: Vec<String> = (0..500).map(|n| format!("Line {n}: streamed offline content.")).collect();
    let mut stress = scenario(
        "stress",
        "Streams a long generated response",
        "Stream a long response.",
        vec![verdict("stress", Vec::new(), lines.join("\n"))],
    );
    stress.slow = true;
    let streaming = scenario(
        "streaming_rich",
        "Markdown, code, tables and Unicode",
        "Show me everything the renderer can do.",
        vec![verdict("streaming-rich", Vec::new(), SHOWCASE)],
    );
    let manager = scenario(
        "manager_demo",
        "A scripted Manager that drives real Manager tools from plain phrases (see this module's docstring)",
        "what's going on?",
        vec![dynamic(super::manager_demo::decide); 400],
    );
    let [cargo, pytest, repeat, explore] = evals();
    vec![
        hello(),
        tool_marathon(),
        bash_wait(),
        cancel,
        parallel_tools(),
        question(),
        streaming,
        stress,
        provider_failure(),
        parallel_subagents(),
        fork_subagent(),
        context_pressure,
        manager,
        tool_echo(),
        cargo,
        pytest,
        repeat,
        explore,
    ]
}
