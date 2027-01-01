//! `test_bash_jobs.py`, `test_bash_output.py` and the bash cases of `test_tools.py`.

use super::*;
use crate::bash::Archive;
use crate::bash_jobs::Job;

fn start(command: &str, directory: &Path, timeout: Option<f64>) -> Start {
    Start {
        session_id: "s".into(),
        root: "r".into(),
        command: command.into(),
        directory: directory.to_owned(),
        env: Vec::new(),
        timeout,
        turn_id: Some("turn_1".into()),
        tool_call_id: Some("call_1".into()),
    }
}

fn quiet() -> OnFinish {
    Arc::new(|_| Box::pin(async {}))
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn done(job: &Arc<Job>) {
    until(&job.command, || job.finished().is_some()).await;
}

#[tokio::test]
async fn foreground_arguments_status_and_hidden_failures() {
    let (dir, ctx) = temp();
    let run = async |args: Value| text(shell(args, &ctx).await);
    assert!(run(json!({"command": "printf hi"})).await.starts_with("[exit code 0]\nhi"));
    for bad in [json!(0), json!(-1), json!(true), json!("2"), json!(601)] {
        let out = run(json!({"command": "true", "timeout": bad})).await;
        assert!(out.starts_with("error:") && out.contains("timeout"), "{out}");
    }
    assert!(run(json!({"command": "true", "background": true})).await.contains("requires the daemon"));
    assert!(run(json!({"command": "true", "background": "false"})).await.contains("boolean"));
    for (command, head) in [
        ("printf 'x\\n' | grep zzz | cat", "[exit code 0 · pipeline exit codes 0 1 0, no output]"),
        (
            "nexus-no-such-cmd --check 2>&1 | tail -3",
            "[exit code 0 · pipeline exit codes 127 0 · command not found: nexus-no-such-cmd]",
        ),
        ("nexus-no-such-cmd 2>&1 | head -1; echo done", "[exit code 0 · command not found: nexus-no-such-cmd]"),
        ("yes | head -1", "[exit code 0]\ny"),
        ("false", "[exit code 1, no output]"),
        ("false | true; exit 3", "[exit code 3, no output]"),
    ] {
        let out = run(json!({"command": command})).await;
        assert!(out.starts_with(head), "{command}: {out}");
    }
    // The status trap leaves bash's own line numbers alone and nothing in the workspace.
    let lines = "echo a\necho b\nnexus-no-such-cmd";
    let plain = std::process::Command::new("/bin/bash").args(["-c", lines]).output().unwrap().stderr;
    let out = run(json!({"command": lines})).await;
    assert!(out.ends_with(&String::from_utf8(plain).unwrap()), "{out}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn job_states_pages_and_scope() {
    let (_dir, ctx) = temp();
    let at = &ctx.workspace;
    let jobs = Jobs::new();
    let finished = Arc::new(Mutex::new(Vec::new()));
    let seen = finished.clone();
    let notify: OnFinish = Arc::new(move |job| {
        seen.lock().unwrap().push(job.id.clone());
        Box::pin(async {})
    });
    let job = jobs.start(start("printf hello; printf world", at, None), notify.clone()).unwrap();
    done(&job).await;
    until("notice", || !finished.lock().unwrap().is_empty()).await;
    assert_eq!((job.status(), job.output().as_str()), ("done", "helloworld"));
    assert_eq!(*finished.lock().unwrap(), std::slice::from_ref(&job.id));
    let data = job.json(false);
    assert_eq!((data["turn_id"].as_str(), data["tool_call_id"].as_str()), (Some("turn_1"), Some("call_1")));
    assert!(data.get("hidden_failures").is_none() && data.get("terminal_id").is_none(), "{data}");
    assert!(jobs.get(&job.id, Some("another-tree")).err().unwrap().0.contains("no bash job"));
    let first = bash::report(&job, 0, 5, false).text;
    assert!(first.contains("showing 0–5 of 10") && first.contains("5 more characters"), "{first}");
    assert!(bash::report(&job, 5, 5, false).text.contains("world"));
    for bad in [json!({"limit": 0}), json!({"limit": 30_001}), json!({"offset": -1}), json!({"offset": true})] {
        assert!(bash::read_job(&job, bad, &ctx, None, false).await.is_err());
    }
    // Two reads with one reader's cursor never see the same page.
    let page = json!({"limit": 5});
    let one = bash::read_job(&job, page.clone(), &ctx, Some("me"), false).await.unwrap().text;
    let two = bash::read_job(&job, page, &ctx, Some("me"), false).await.unwrap().text;
    assert!(one.contains("hello") && two.contains("world"), "{one}\n{two}");

    let hidden = jobs.start(start("printf 'x\\n' | grep zzz | cat", at, None), quiet()).unwrap();
    done(&hidden).await;
    assert!(bash::report(&hidden, 0, 100, false).text.contains("exit code 0 · pipeline exit codes 0 1 0"));
    assert_eq!(hidden.json(false)["hidden_failures"], "pipeline exit codes 0 1 0");
    let ordered = "printf ready; read value || printf eof; echo err >&2";
    let piped = jobs.start(start(ordered, at, Some(3.0)), quiet()).unwrap();
    done(&piped).await;
    assert_eq!(piped.output(), "readyeoferr\n");
    // A character split across two reads arrives whole.
    let split = jobs.start(start("printf '\\342'; sleep 0.05; printf '\\202\\254'", at, None), quiet()).unwrap();
    done(&split).await;
    assert_eq!(split.output(), "€");
    jobs.shutdown().await;
}

#[tokio::test]
async fn jobs_time_out_are_killed_and_respect_the_caps() {
    let (dir, ctx) = temp();
    let at = &ctx.workspace;
    let jobs = Arc::new(Jobs::new());
    // The shell exits at once; its background child is still in the group the timeout kills.
    let pid = dir.path().join("pid");
    let orphan = format!("sleep 30 & echo $! > {}", pid.display());
    let slow = jobs.start(start(&orphan, at, Some(0.2)), quiet()).unwrap();
    done(&slow).await;
    assert_eq!(slow.status(), "timeout");
    gone(&pid).await;

    let before = jobs.start(start("printf before; sleep 30 | cat", at, Some(0.3)), quiet()).unwrap();
    done(&before).await;
    assert_eq!(
        (before.status(), before.output().as_str(), before.json(false)["hidden_failures"].clone()),
        ("timeout", "before", Value::Null)
    );

    let finished = Arc::new(Mutex::new(Vec::new()));
    let seen = finished.clone();
    let notify: OnFinish = Arc::new(move |job| {
        seen.lock().unwrap().push(job.id.clone());
        Box::pin(async {})
    });
    let in_session = |session: &str| Start { session_id: session.into(), ..start("sleep 30", at, None) };
    let mine = jobs.start(in_session("child"), notify.clone()).unwrap();
    let sibling = jobs.start(in_session("sibling"), notify).unwrap();
    jobs.cancel_for(&["child".to_owned()].into(), true).await;
    assert_eq!((mine.status(), sibling.status()), ("killed", "running"));

    let mut live = 1;
    let refused = loop {
        match jobs.start(start("sleep 30", at, None), quiet()) {
            Ok(_) => live += 1,
            Err(e) => break e.0,
        }
        assert!(live <= crate::bash_jobs::MAX_LIVE);
    };
    assert_eq!(live, crate::bash_jobs::MAX_LIVE, "{refused}");
    jobs.shutdown().await;
    assert_eq!(sibling.status(), "killed");
    // A deleted session and a shutdown are silent.
    assert!(finished.lock().unwrap().is_empty());

    let flood = Jobs::new();
    let big = flood.start(start("yes | head -c 1100000", at, None), quiet()).unwrap();
    done(&big).await;
    assert_eq!((big.size(), big.dropped()), (crate::bash_jobs::MAX_OUTPUT, 100_000));
    assert!(bash::report(&big, 0, 10, false).text.contains("100000 chars dropped"));
}

async fn archived(args: Value, ctx: &ToolContext, jobs: &Arc<Jobs>) -> ToolOutput {
    let archive = Archive { jobs: jobs.clone(), session_id: "s".into(), root: "r".into() };
    bash::run(args, ctx.clone(), &DefaultSettings, Some(archive), None).await.unwrap()
}

#[tokio::test]
async fn long_output_is_clipped_stored_and_archived() {
    let (dir, mut ctx) = temp();
    let jobs = Arc::new(Jobs::new());
    let kernels = Kernels::new(None);
    let store = kernels.clone();
    ctx.call_id = Some("call_17".into());
    ctx.store_output = Some(Arc::new(move |key, text| {
        let kernels = store.clone();
        Box::pin(async move { Ok(kernels.store_output("root", &key, &text, None).await) })
    }));
    let flood = json!({"command": "printf '%041000d\\n' 0"});
    let out = archived(flood, &ctx, &jobs).await.text;
    let job = jobs.list(Some("r"))[0].clone();
    assert!(out.chars().count() < 8_300, "{}", out.len());
    assert!(out.contains("[clipped 41,001 → 8,000 chars; full output in code as outputs[\"bash:call_17\"]"), "{out}");
    assert!(out.trim_end().ends_with(&format!("(also bash_output job={} offset=0)]", job.id)));
    assert_eq!(job.size(), 41_001);
    let (publish, _) = collect();
    let check = "print(len(outputs['bash:call_17']), outputs['bash:last'] == outputs['bash:call_17'])";
    let res = cell(&kernels, json!({"code": check}), &ctx, &publish).await;
    assert!(res.contains("41001 True"), "{res}");
    assert!(!archived(json!({"command": "echo hi"}), &ctx, &jobs).await.text.contains("clipped"));

    // Either side of the limit: 9,000 characters are clipped and kept whole, 7,900 are untouched.
    let out = archived(json!({"command": "printf '%08999d\\n' 0"}), &ctx, &jobs).await.text;
    assert!(out.contains("[clipped 9,000 → 8,000 chars; full output in code as "), "{out}");
    let whole = format!("{}\n", "0".repeat(8999));
    assert!(jobs.list(Some("r")).iter().any(|j| j.output() == whole));
    let res = cell(&kernels, json!({"code": "print(len(outputs['bash:last']))"}), &ctx, &publish).await;
    assert!(res.contains("9000"), "{res}");
    let out = archived(json!({"command": "printf '%07899d\\n' 0"}), &ctx, &jobs).await.text;
    assert_eq!(out, format!("[exit code 0]\n{}\n", "0".repeat(7899)));

    // A failing build is filtered for the model and kept raw.
    let noise: String = (0..300).map(|i| format!("test tests::case_{i} ... ok\n")).collect();
    let raw = format!(
        "{noise}---- tests::broken stdout ----\nthread 'tests::broken' panicked at src/lib.rs:42:5:\nassertion failed\n\
         {noise}test result: FAILED. 300 passed; 1 failed\n"
    );
    std::fs::write(dir.path().join("log.txt"), &raw).unwrap();
    script(dir.path(), "cargo", "#!/bin/sh\ncat log.txt\nexit 101\n");
    let out = archived(json!({"command": "./cargo test"}), &ctx, &jobs).await.text;
    assert!(out.contains("src/lib.rs:42") && out.contains("[filtered ") && out.len() < raw.len(), "{out}");
    assert!(jobs.list(Some("r")).iter().any(|j| j.output() == raw));

    // Without the code tool the notice names the job; without an archive, nothing.
    ctx.store_output = None;
    let long = json!({"command": "printf '%020000d\\n' 0"});
    let out = archived(long.clone(), &ctx, &jobs).await.text;
    assert!(out.contains("[clipped 20,001 → 8,000 chars; full output: bash_output(job_id=\"job_"), "{out}");
    let out = shell(long.clone(), &ctx).await.unwrap().text;
    assert!(out.ends_with("[clipped 20,001 → 8,000 chars]"), "{out}");
    let dropped = archived(json!({"command": "yes | head -c 1100000"}), &ctx, &jobs).await.text;
    assert!(dropped.ends_with("offset=0; retained prefix, 100,000 characters dropped)]"), "{dropped}");

    // Inside code the output stays raw, and nothing is stored or waited for.
    ctx.model_visible = false;
    ctx.store_output = Some(Arc::new(|_, _| Box::pin(async { panic!("a cell's output must not be stored") })));
    let captured = json!({"command": "printf '%020000d\\n' 0", "capture": true});
    assert_eq!(archived(captured, &ctx, &jobs).await.text.len(), 20_001);
    assert!(archived(long, &ctx, &jobs).await.text.contains("[clipped 20,001 → 8,000 chars"));
    jobs.shutdown().await;
    kernels.shutdown().await;
}

#[tokio::test]
async fn bash_output_waits_until_exit_and_until_text() {
    let (_dir, ctx) = temp();
    let at = &ctx.workspace;
    let jobs = Jobs::new();

    // until=exit: a job that prints every 50 ms returns only after it ended, with its exit status.
    let job =
        jobs.start(start("for i in 1 2 3 4; do echo line$i; sleep 0.05; done; exit 7", at, None), quiet()).unwrap();
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until": "exit", "wait": 5}), &ctx, None, false).await.unwrap().text;
    assert!(job.finished().is_some() && job.status() == "done", "{out}");
    assert!(out.contains("exit code 7"), "{out}");
    assert!(began.elapsed() >= Duration::from_millis(150), "{out}");

    // until_text: returns when the text appears while the job keeps running.
    let job =
        jobs.start(start("printf 'start\\n'; sleep 0.15; printf 'READY\\n'; sleep 30", at, None), quiet()).unwrap();
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until_text": "READY", "wait": 5}), &ctx, None, false).await.unwrap().text;
    assert_eq!(job.status(), "running", "{out}");
    assert!(out.contains("found \"READY\" at offset 6"), "{out}");
    assert!(began.elapsed() >= Duration::from_millis(100), "{out}");

    // Text split across two writes is found.
    let job = jobs.start(start("printf 'abcDE'; sleep 0.15; printf 'FGH xyz'; sleep 30", at, None), quiet()).unwrap();
    let out = bash::read_job(&job, json!({"until_text": "DEFGH", "wait": 5}), &ctx, None, false).await.unwrap().text;
    assert_eq!(job.status(), "running", "{out}");
    assert!(out.contains("found \"DEFGH\" at offset 3"), "{out}");

    // Text already present returns at once; the scan starts at offset.
    let job = jobs.start(start("printf 'already here'; sleep 30", at, None), quiet()).unwrap();
    until("output", || job.size() > 0).await;
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until_text": "already", "wait": 5}), &ctx, None, false).await.unwrap().text;
    assert!(began.elapsed() < Duration::from_secs(1), "{out}");
    assert!(out.contains("found \"already\" at offset 0"), "{out}");
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until_text": "already", "offset": 1, "wait": 0.2}), &ctx, None, false)
        .await
        .unwrap()
        .text;
    assert!(began.elapsed() < Duration::from_secs(1), "{out}");
    assert!(out.contains("not found \"already\": timeout"), "{out}");
    let out = bash::read_job(&job, json!({"until_text": "here", "offset": 1, "wait": 5}), &ctx, None, false)
        .await
        .unwrap()
        .text;
    assert!(out.contains("found \"here\" at offset 8"), "{out}");
    jobs.shutdown().await;

    // capture=True inside code accepts the same arguments.
    let mut inside = ctx.clone();
    inside.model_visible = false;
    let jobs = Jobs::new();
    let job = jobs.start(start("printf 'start'; sleep 0.15; printf 'READY'; sleep 30", at, None), quiet()).unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        bash::read_job(&job, json!({"until_text": "READY", "wait": 5, "capture": true}), &inside, None, false),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.text, "startREADY");
    assert_eq!(result.shell.unwrap()["until_text"], "found \"READY\" at offset 5");
    let job2 = jobs.start(start("printf 'one'; sleep 0.15; printf 'two'", at, None), quiet()).unwrap();
    let result = bash::read_job(&job2, json!({"until": "exit", "wait": 5, "capture": true}), &inside, None, false)
        .await
        .unwrap();
    assert_eq!(result.text, "onetwo");
    assert!(result.shell.unwrap()["status"] == "done");
    jobs.shutdown().await;
}

#[tokio::test]
async fn bash_output_until_text_not_found_timeout_and_steering() {
    let (_dir, ctx) = temp();
    let at = &ctx.workspace;
    let jobs = Jobs::new();

    // Text never printed: returns at job end and says not found.
    let job = jobs.start(start("printf 'hello'; sleep 0.1; printf 'bye'; exit 3", at, None), quiet()).unwrap();
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until_text": "MISSING", "wait": 5}), &ctx, None, false).await.unwrap().text;
    assert_eq!(job.status(), "done", "{out}");
    assert!(out.contains("not found \"MISSING\": job finished"), "{out}");
    assert!(out.contains("exit code 3"), "{out}");
    assert!(began.elapsed() >= Duration::from_millis(80), "{out}");

    // Timeout is honoured for both forms.
    let job = jobs.start(start("printf 'hi'; sleep 30", at, None), quiet()).unwrap();
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until_text": "NEVER", "wait": 0.2}), &ctx, None, false).await.unwrap().text;
    assert!(out.contains("not found \"NEVER\": timeout"), "{out}");
    assert!(began.elapsed() >= Duration::from_millis(150) && began.elapsed() < Duration::from_secs(2), "{out}");
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until": "exit", "wait": 0.2}), &ctx, None, false).await.unwrap().text;
    assert_eq!(job.status(), "running", "{out}");
    assert!(began.elapsed() >= Duration::from_millis(150) && began.elapsed() < Duration::from_secs(2), "{out}");

    // A steering wake releases both forms at once.
    let job = jobs.start(start("printf 'hi'; sleep 30", at, None), quiet()).unwrap();
    let (ctx1, ctx2) = (ctx.clone(), ctx.clone());
    let (j1, j2) = (job.clone(), job.clone());
    let waiting_exit = tokio::spawn(async move {
        bash::read_job(&j1, json!({"until": "exit", "wait": 60}), &ctx1, None, false).await.unwrap()
    });
    let waiting_text = tokio::spawn(async move {
        bash::read_job(&j2, json!({"until_text": "NEVER", "wait": 60}), &ctx2, None, false).await.unwrap()
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    let woke = std::time::Instant::now();
    job.wake();
    let exit_out =
        tokio::time::timeout(Duration::from_secs(2), waiting_exit).await.expect("exit wait not released").unwrap();
    let text_out =
        tokio::time::timeout(Duration::from_secs(2), waiting_text).await.expect("text wait not released").unwrap();
    assert!(woke.elapsed() < Duration::from_secs(1));
    assert_eq!(job.status(), "running");
    assert!(!exit_out.text.contains("timeout"));
    assert!(text_out.text.contains("not found \"NEVER\": message arrived"), "{}", text_out.text);

    // The default wait still wakes on any output.
    let job = jobs.start(start("sleep 0.15; printf 'tick'; sleep 30", at, None), quiet()).unwrap();
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"wait": 5}), &ctx, None, false).await.unwrap().text;
    assert_eq!(job.status(), "running", "{out}");
    assert!(out.contains("tick"), "{out}");
    assert!(began.elapsed() >= Duration::from_millis(100) && began.elapsed() < Duration::from_secs(2), "{out}");
    jobs.shutdown().await;
}

#[tokio::test]
async fn bash_output_argument_errors_and_full_output_for_until_text() {
    let (_dir, ctx) = temp();
    let at = &ctx.workspace;
    let jobs = Jobs::new();
    let job = jobs.start(start("printf hi; sleep 30", at, None), quiet()).unwrap();
    for bad in [
        json!({"until": "exit", "until_text": "x"}),
        json!({"until_text": ""}),
        json!({"until": "done"}),
        json!({"until": true}),
        json!({"until_text": 1}),
    ] {
        let err = bash::read_job(&job, bad.clone(), &ctx, None, false).await.unwrap_err().0;
        assert!(err.contains("until"), "{bad}: {err}");
    }
    let err = bash::read_job(&job, json!({"until": "exit", "until_text": "x"}), &ctx, None, false).await.unwrap_err().0;
    assert!(err.contains("only one"), "{err}");
    let err = bash::read_job(&job, json!({"until_text": ""}), &ctx, None, false).await.unwrap_err().0;
    assert!(err.contains("non-empty"), "{err}");
    let err = bash::read_job(&job, json!({"until": "done"}), &ctx, None, false).await.unwrap_err().0;
    assert!(err.contains("exit"), "{err}");
    jobs.shutdown().await;

    // When retained output is full the text can no longer appear: return at once and say so.
    let jobs = Jobs::new();
    let job = jobs.start(start("yes | head -c 1000000; sleep 30", at, None), quiet()).unwrap();
    until("full retained output", || job.size() >= crate::bash_jobs::MAX_OUTPUT).await;
    let began = std::time::Instant::now();
    let out = bash::read_job(&job, json!({"until_text": "NEVER", "wait": 60}), &ctx, None, false).await.unwrap().text;
    assert!(began.elapsed() < Duration::from_secs(2), "{out}");
    assert!(out.contains("not found \"NEVER\": output limit reached"), "{out}");
    assert_eq!(job.status(), "running");
    jobs.shutdown().await;
}
