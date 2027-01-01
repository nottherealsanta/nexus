//! `test_kernels.py`, against the real sidecar.

use std::sync::atomic::{AtomicBool, Ordering};

use nx_types::{FnTool, Tool, ToolSpec};

use super::*;
use crate::kernels::{Approve, MAX_CALLS, MAX_KERNELS, MAX_SHARED_BYTES, MAX_WORKERS, Publish};

type Events = Arc<Mutex<Vec<(String, Value)>>>;
type Answer = Arc<dyn Fn() -> futures::future::BoxFuture<'static, String> + Send + Sync>;

struct Cell {
    session: String,
    tree: String,
    tree_created: f64,
    tools: Vec<Arc<dyn Tool>>,
    approve: Approve,
    events: Events,
    isolated: bool,
    ctx: ToolContext,
    args: Value,
}

impl Cell {
    fn new(ctx: &ToolContext, code: &str) -> Self {
        let mut ctx = ctx.clone();
        ctx.call_id = Some("outer".into());
        Self {
            session: "root".into(),
            tree: "root".into(),
            tree_created: nx_base::time::now(),
            tools: crate::default_tools(Arc::new(DefaultSettings)),
            approve: Arc::new(|_, _| Box::pin(async { Ok(true) })),
            events: Arc::default(),
            isolated: false,
            ctx,
            args: json!({"code": code}),
        }
    }

    fn tree(mut self, name: &str) -> Self {
        self.tree = name.into();
        self
    }

    fn created(mut self, created: f64) -> Self {
        self.tree_created = created;
        self
    }

    fn arg(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.args[key] = value.into();
        self
    }

    fn session(mut self, name: &str) -> Self {
        self.session = name.into();
        self
    }

    fn tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.tools = tools;
        self
    }

    async fn run(self, kernels: &Kernels) -> String {
        let events = self.events.clone();
        let publish: Publish = Arc::new(move |kind, data| events.lock().unwrap().push((kind.to_owned(), data)));
        let run = Run {
            root: self.session.clone(),
            caller: self.session,
            tree: self.tree,
            tree_created: self.tree_created,
            ctx: self.ctx,
            tools: self.tools,
            approve: self.approve,
            publish,
            isolated: self.isolated,
            kernel_tools: Vec::new(),
        };
        text(kernels.run(self.args, run).await)
    }
}

/// A tool that answers with what `answer` resolves to.
fn tool(name: &str, answer: Answer) -> Arc<dyn Tool> {
    let spec = ToolSpec { name: name.into(), description: "test".into(), parameters: json!({"type": "object"}) };
    let run = Box::new(move |_, _| {
        let answer = answer();
        Box::pin(async move { Ok(answer.await.into()) }) as futures::future::BoxFuture<'static, _>
    });
    Arc::new(FnTool { spec, run })
}

fn counting(name: &str) -> (Arc<dyn Tool>, Arc<Mutex<usize>>) {
    let calls = Arc::new(Mutex::new(0));
    let count = calls.clone();
    let answer: Answer = Arc::new(move || {
        *count.lock().unwrap() += 1;
        Box::pin(async { "1".to_owned() })
    });
    (tool(name, answer), calls)
}

fn named(events: &Events, kind: &str) -> Vec<Value> {
    events.lock().unwrap().iter().filter(|e| e.0 == kind).map(|e| e.1.clone()).collect()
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

#[tokio::test]
async fn values_persist_across_the_tree_and_calls_are_events() {
    let (dir, ctx) = temp();
    std::fs::write(dir.path().join("input"), "evidence").unwrap();
    let kernels = Kernels::new(None);
    let cell = Cell::new(&ctx, "p = await bash(command='printf input; exit 9', capture=True)\nprint(p['exit_code'])");
    let events = cell.events.clone();
    assert!(cell.run(&kernels).await.contains('9'));
    let call = named(&events, "code.call")[0].clone();
    assert_eq!((call["output"].as_str(), call["shell"]["exit_code"].as_i64()), (Some("input"), Some(9)), "{call}");
    assert_eq!(call["parent_call_id"], "outer");
    let run = |code: &str| Cell::new(&ctx, code).run(&kernels);
    assert!(run("print(await read(path=p['output']))").await.contains("evidence"));
    let failed = run("await bash(command='exit 13', capture=True)\n1 / 0").await;
    assert!(failed.starts_with("error:") && failed.contains("last_outputs"), "{failed}");
    assert!(run("last_outputs[1]['exit_code']").await.contains("Out [4]: 13"));

    assert!(run("x = 41\nprint('hello')\nx").await.contains("hello"));
    let child = Cell::new(&ctx, "x * 2").session("child");
    let root = kernels.main("root").unwrap();
    kernels.set_main("child", Some(root.clone()));
    assert!(child.run(&kernels).await.contains("Out [6]: 82"));
    let data = kernels.get(&root).unwrap().json(false);
    assert_eq!(data["users"], json!(["child", "root"]));
    assert!((data["last_used_at"].as_f64().unwrap() - nx_base::time::now()).abs() < 5.0);
    let x = data["variables"].as_array().unwrap().iter().find(|v| v["name"] == "x").unwrap();
    assert_eq!(x["repr"], "41");
    kernels.delete(&root).await.unwrap();
    assert!(kernels.list().is_empty() && kernels.main("root").is_none());
    assert!(Cell::new(&ctx, "x").arg("kernel_id", root).run(&kernels).await.contains("no kernel"));
    for code in ["open('/etc/hosts').read()", "import os\nos.listdir('/')", "import subprocess"] {
        assert!(run(code).await.starts_with("error:"), "{code}");
    }
    for (code, hint) in [
        ("x = 1\ny = ]", "line 2, column 5: y = ]"),
        ("x = 1; if x: print(x)", "put for/if on a new line"),
        ("const result = 1", "this is Python, not JavaScript or shell"),
    ] {
        let out = run(code).await;
        assert!(out.starts_with("error:") && out.contains(hint), "{out}");
    }
    for timeout in [json!(0), json!(-1), json!(true), json!(601)] {
        assert!(Cell::new(&ctx, "1").arg("timeout_s", timeout).run(&kernels).await.contains("timeout_s"));
    }
    kernels.shutdown().await;
}

#[tokio::test]
async fn gather_approvals_and_kept_outputs() {
    let (dir, ctx) = temp();
    std::fs::write(dir.path().join("a"), "alpha").unwrap();
    std::fs::write(dir.path().join("b"), "beta").unwrap();
    let kernels = Kernels::new(None);
    let approvals = Arc::new(Mutex::new(Vec::new()));
    let seen = approvals.clone();
    let mut cell = Cell::new(
        &ctx,
        "import asyncio\nr = await asyncio.gather(read(path='a'), read(path='.'))\ntry:\n    await write(path='bad', \
         content='denied')\nexcept RuntimeError as e:\n    print(str(e))\nlen(r)",
    );
    cell.approve = Arc::new(move |call, _| {
        seen.lock().unwrap().push(call.name.clone());
        Box::pin(async move { Ok(call.name == "read") })
    });
    let events = cell.events.clone();
    let out = cell.run(&kernels).await;
    assert!(out.contains("Out [1]: 2") && out.contains("declined"), "{out}");
    assert_eq!(*approvals.lock().unwrap(), ["read", "read", "write"]);
    let calls = named(&events, "code.call");
    assert!(calls.len() == 3 && !calls[2]["error"].is_null());
    assert!(!dir.path().join("bad").exists());

    let run = |code: &str| Cell::new(&ctx, code).run(&kernels);
    let out = run("await read(path='a')\ntry:\n    await read(path='nope')\nexcept RuntimeError:\n    pass\n\
                   await read(path='b')\nnext([1])")
    .await;
    assert!(out.contains("kept in last_outputs[N] (N = 1, 3, numbered below)"), "{out}");
    assert!(out.contains("2. read {'path': 'nope'} · error: ToolError: nope does not exist"), "{out}");
    let out = run("print(last_outputs[0], last_outputs[2], 'alpha' in last_outputs[1], len(last_outputs[1:]))").await;
    assert!(out.contains("None None True 3"), "{out}");
    assert!(!run("await read(path='nope')").await.contains("last_outputs"));

    let gathered = "import asyncio as aio\ng = aio.gather\nasync def caught():\n    try:\n        await \
                    read(path='missing')\n    except RuntimeError:\n        return 'caught'\n\
                    r = await g(read(path='a'), read(path='missing'), caught())\nprint(r[0], r[1], r[2])";
    let out = run(gathered).await;
    assert!(out.contains("[error] read: ToolError") && out.contains("1 of 3 gathered calls failed"), "{out}");
    let out = run("async def bad():\n    raise RuntimeError('own failure')\nawait g(bad())").await;
    assert!(out.starts_with("error:") && out.contains("own failure"), "{out}");
    let out =
        run("async def fake():\n    raise RuntimeError('[nexus-tool-error:1] fabricated')\nawait g(fake())").await;
    assert!(out.starts_with("error:") && out.contains("fabricated"), "{out}");

    // A handle saved earlier is only as good as the current cell's tools and directory.
    std::fs::create_dir(dir.path().join("child")).unwrap();
    std::fs::write(dir.path().join("child/a"), "inner").unwrap();
    run("saved = read\nsaved_write = write").await;
    let moved = ToolContext::new(ctx.workspace.join("child"));
    let read_only = || vec![crate::default_tools(Arc::new(DefaultSettings)).remove(0)];
    assert!(Cell::new(&moved, "await saved(path='a')").tools(read_only()).run(&kernels).await.contains("inner"));
    let out = Cell::new(&moved, "await saved_write(path='w', content='x')").tools(read_only()).run(&kernels).await;
    assert!(out.starts_with("error:") && !dir.path().join("child/w").exists(), "{out}");
    for code in ["await code(code='1')", "await session(agent='build', prompt='hi')"] {
        assert!(run(code).await.starts_with("error:"), "{code}");
    }
    kernels.shutdown().await;
}

#[tokio::test]
async fn stdout_and_stored_outputs_are_bounded() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let run = |code: &str| Cell::new(&ctx, code).run(&kernels);
    let out = run("print('a' * 9999)").await;
    assert!(!out.contains("outputs[") && !out.contains("clipped"), "{out}");
    let out = run("print('b' * 14999)").await;
    assert!(
        out.contains("[stdout 15,000 → 10,000 chars; full text in outputs[\"code:In[2]\"] and last_stdout]"),
        "{out}"
    );
    let out = run("print(len(outputs['code:In[2]']), outputs['code:last'] == last_stdout, len(last_stdout))").await;
    assert!(out.contains("15000 True 15000"), "{out}");
    let cell = Cell::new(&ctx, "print('HEAD' + 'x' * 310000 + 'TAIL')");
    let events = cell.events.clone();
    let out = cell.run(&kernels).await;
    assert!(out.contains("HEAD") && out.contains("TAIL") && out.contains("exceeded the retention budget"));
    assert!(named(&events, "code.cell")[0]["stdout"].as_str().unwrap().len() < 20_000);

    let stored = kernels.store_output("s", "bash:call_1", "alpha\nbeta", None).await.unwrap();
    assert_eq!(stored.expr, "outputs[\"bash:call_1\"]");
    kernels.store_output("s", "bash:call_2", "gamma", None).await.unwrap();
    let cell = Cell::new(&ctx, "print(outputs['bash:call_1'].splitlines()[1], outputs['bash:last'])").session("s");
    assert!(cell.run(&kernels).await.contains("beta gamma"));
    kernels.store_output("big", "bash:a", &"a".repeat(1_500_000), None).await.unwrap();
    for key in ["bash:b", "bash:c", "bash:d"] {
        kernels.store_output("big", key, &"x".repeat(1_000_000), None).await.unwrap();
    }
    let code = "print('bash:a' in outputs, len(outputs['bash:b']), sum(len(v) for k, v in outputs.items() if 'last' not in k))";
    let out = Cell::new(&ctx, code).session("big").run(&kernels).await;
    assert!(out.contains("False 1000000 3000000"), "{out}");

    // A session on a borrowed kernel keeps its stored output in its own; one that shares by design does not.
    let parent = kernels.main("s").unwrap();
    Cell::new(&ctx, "y = 2").session("child").arg("kernel_id", parent.clone()).run(&kernels).await;
    kernels.store_output("child", "bash:c1", "child text", Some("child")).await.unwrap();
    assert_ne!(kernels.main("child").unwrap(), parent);
    let missing = Cell::new(&ctx, "outputs['bash:c1']").session("s").run(&kernels).await;
    assert!(missing.contains("KeyError"), "{missing}");
    kernels.set_main("shared", Some(parent.clone()));
    let count = kernels.list().len();
    kernels.store_output("shared", "bash:s1", "shared text", Some("shared")).await.unwrap();
    assert_eq!(kernels.list().len(), count);
    let out = Cell::new(&ctx, "print(outputs['bash:s1'])").session("s").run(&kernels).await;
    assert!(out.contains("shared text"), "{out}");

    let fork = Cell { isolated: true, ..Cell::new(&ctx, "y = 3").session("fork").arg("kernel_id", parent) };
    assert!(fork.run(&kernels).await.contains("cannot borrow"));
    kernels.shutdown().await;
}

#[tokio::test]
async fn timeout_and_cancellation_stop_nested_work_and_discard_the_kernel() {
    let (dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let run = |code: &str| Cell::new(&ctx, code).run(&kernels);
    run("x = 41").await;
    assert!(run("1 / 0").await.contains("ZeroDivisionError"));
    assert!(run("x").await.contains("Out [3]: 41"), "ordinary errors keep state");

    let pid = dir.path().join("pid");
    let slow = format!("await bash(command='sleep 30 & echo $! > {}; wait')", pid.display());
    let cell = Cell::new(&ctx, &slow).arg("timeout_s", 0.3);
    let events = cell.events.clone();
    assert!(cell.run(&kernels).await.contains("timed out"));
    gone(&pid).await;
    let kinds: Vec<String> = events.lock().unwrap().iter().map(|e| e.0.clone()).collect();
    assert_eq!(kinds, ["code.call", "code.cell", "kernel.deleted"]);
    assert!(!named(&events, "code.call")[0]["error"].is_null());
    assert!(kernels.list().is_empty());

    // The caller goes away mid-call.
    std::fs::remove_file(&pid).unwrap();
    let cell = Cell::new(&ctx, &slow);
    let events = cell.events.clone();
    let task = tokio::spawn({
        let kernels = kernels.clone();
        async move { cell.run(&kernels).await }
    });
    until("the command", || std::fs::read_to_string(&pid).is_ok_and(|p| p.ends_with('\n'))).await;
    task.abort();
    gone(&pid).await;
    until("the kernel to go", || kernels.list().is_empty()).await;
    assert_eq!(named(&events, "code.cell").len(), 1);
    assert!(run("42").await.contains("42"));

    // While an approval is pending: a late answer runs nothing.
    let answered = Arc::new(tokio::sync::Notify::new());
    let (sentinel, calls) = counting("sentinel");
    let mut cell = Cell::new(&ctx, "await sentinel()").tools(vec![sentinel]).arg("timeout_s", 0.2);
    let wait = answered.clone();
    cell.approve = Arc::new(move |_, _| {
        let wait = wait.clone();
        Box::pin(async move {
            wait.notified().await;
            Ok(true)
        })
    });
    let events = cell.events.clone();
    assert!(cell.run(&kernels).await.contains("timed out"));
    assert_eq!(named(&events, "code.call")[0]["error"], "interrupted or timed out");
    answered.notify_waiters();
    tokio::task::yield_now().await;
    assert_eq!(*calls.lock().unwrap(), 0);

    // A waiter that gives up leaves the running cell and its kernel alone.
    let release = Arc::new(tokio::sync::Notify::new());
    let entered = Arc::new(Mutex::new(false));
    let (gate, flag) = (release.clone(), entered.clone());
    let hold: Answer = Arc::new(move || {
        let gate = gate.clone();
        *flag.lock().unwrap() = true;
        Box::pin(async move {
            gate.notified().await;
            "released".to_owned()
        })
    });
    let active = Cell::new(&ctx, "x = 7\nawait hold()").tools(vec![tool("hold", hold)]);
    let task = tokio::spawn({
        let kernels = kernels.clone();
        async move { active.run(&kernels).await }
    });
    until("the cell", || *entered.lock().unwrap()).await;
    let id = kernels.main("root").unwrap();
    assert!(kernels.delete(&id).await.unwrap_err().0.contains("is busy"));
    assert!(kernels.release_tree("root", &["root".to_owned()].into()).is_err());
    assert!(Cell::new(&ctx, "x = 99").arg("timeout_s", 0.05).run(&kernels).await.contains("timed out"));
    // An output is not stored into a busy kernel.
    assert!(kernels.store_output("root", "bash:x", "text", None).await.is_none());
    release.notify_waiters();
    assert!(task.await.unwrap().contains("released"));
    assert!(run("x").await.contains(": 7"));
    assert_eq!(kernels.release_tree("root", &["root".to_owned()].into()).unwrap(), [id]);
    assert!(kernels.list().is_empty());

    // Shutdown ends a busy cell and its command.
    std::fs::remove_file(&pid).unwrap();
    let cell = Cell::new(&ctx, &slow);
    let task = tokio::spawn({
        let kernels = kernels.clone();
        async move { cell.run(&kernels).await }
    });
    until("the command", || std::fs::read_to_string(&pid).is_ok_and(|p| p.ends_with('\n'))).await;
    kernels.shutdown().await;
    gone(&pid).await;
    assert!(task.await.unwrap().starts_with("error:"));
    assert!(kernels.list().is_empty() && kernels.main("root").is_none());
}

#[tokio::test]
async fn call_caps_memory_and_a_lost_sidecar() {
    let (dir, ctx) = temp();
    let real = nx_base::sidecar::sidecar_python().unwrap();
    let pid = dir.path().join("sidecar.pid");
    let wrapper = format!("#!/bin/sh\necho $$ > '{}'\nexec '{}' \"$@\"\n", pid.display(), real.display());
    let kernels = Kernels::with_python(None, Some(script(dir.path(), "python", &wrapper)));

    let (ping, calls) = counting("ping");
    let run = |code: &str| Cell::new(&ctx, code).tools(vec![ping.clone()]).run(&kernels);
    let gather =
        format!("import asyncio\nvalues = await asyncio.gather(*(ping() for _ in range({MAX_CALLS})))\nlen(values)");
    // Well past the sandbox's own suspension allowance, without replaying a call.
    for _ in 0..(1100 / MAX_CALLS) {
        assert!(run(&gather).await.contains(&format!("{MAX_CALLS} calls")));
    }
    assert_eq!(*calls.lock().unwrap(), 1100 / MAX_CALLS * MAX_CALLS);
    let out = run(&format!("for _ in range({}):\n await ping()", MAX_CALLS + 1)).await;
    assert!(out.contains("nested call limit"), "{out}");
    assert!(run("await ping()").await.contains("1 call"));

    // The process dies under a cell: the call is not replayed, the kernel is gone and the next one works.
    let file = pid.clone();
    let count = Arc::new(Mutex::new(0));
    let effects = count.clone();
    let kill: Answer = Arc::new(move || {
        *effects.lock().unwrap() += 1;
        let pid = std::fs::read_to_string(&file).unwrap();
        std::process::Command::new("kill").args(["-9", pid.trim()]).status().unwrap();
        Box::pin(async { "done".to_owned() })
    });
    let cell = Cell::new(&ctx, "await effect()").tools(vec![tool("effect", kill)]);
    let events = cell.events.clone();
    let out = cell.run(&kernels).await;
    assert!(out.starts_with("error:") && out.contains("do not replay"), "{out}");
    assert_eq!(*count.lock().unwrap(), 1);
    assert_eq!(named(&events, "kernel.deleted").len(), 1);
    assert!(run("1 + 1").await.contains(": 2"));

    let out = run("x = 'a' * 100000000").await;
    assert!(out.starts_with("error:") && out.to_lowercase().contains("memory"), "{out}");
    assert!(kernels.list().is_empty());
    kernels.shutdown().await;
}

#[tokio::test]
async fn the_registry_evicts_the_least_recently_used_idle_kernel() {
    let (_dir, ctx) = temp();
    let active = Arc::new(Mutex::new(HashSet::from(["s0".to_owned()])));
    let running = active.clone();
    let kernels = Kernels::new(Some(Arc::new(move |sid: &str| running.lock().unwrap().contains(sid))));
    let select = |sid: String| kernels.select(&sid, &sid, None);
    let ids: Vec<String> = (0..MAX_KERNELS).map(|i| select(format!("s{i}")).unwrap().id.clone()).collect();
    select("s1".into()).unwrap();
    select("one-more".into()).unwrap();
    // s0 is running a turn and s1 was just used, so s2 goes.
    assert!(kernels.get(&ids[0]).is_ok() && kernels.get(&ids[1]).is_ok() && kernels.get(&ids[2]).is_err());
    let out = Cell::new(&ctx, "1").arg("kernel_id", ids[2].clone()).run(&kernels).await;
    assert!(
        out.contains(&format!("kernel {} was reclaimed (idle, limit reached); its variables are gone", ids[2])),
        "{out}"
    );
    let out = Cell::new(&ctx, "1").session("s2").run(&kernels).await;
    assert!(out.contains(&format!("previous kernel {} was reclaimed", ids[2])) && out.contains("In [1]"), "{out}");
    assert!(!Cell::new(&ctx, "1").session("s2").run(&kernels).await.contains("reclaimed"));
    assert!(Cell::new(&ctx, "1").arg("kernel_id", "krn_nope").run(&kernels).await.contains("no kernel krn_nope"));
    active.lock().unwrap().extend((0..MAX_KERNELS).map(|i| format!("s{i}")).chain(["one-more".to_owned()]));
    let error = kernels.select("full", "full", None).err().unwrap();
    assert!(error.0.contains("every kernel is busy"), "{error}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn cells_past_the_worker_cap_wait_for_a_slot() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let entered = Arc::new(Mutex::new(0));
    let (held, count) = (gate.clone(), entered.clone());
    let hold: Answer = Arc::new(move || {
        let gate = held.clone();
        *count.lock().unwrap() += 1;
        Box::pin(async move {
            gate.acquire().await.unwrap().forget();
            "7".to_owned()
        })
    });
    let hold = tool("hold", hold);
    let tasks: Vec<_> = (0..=MAX_WORKERS)
        .map(|i| {
            let cell = Cell::new(&ctx, "int(await hold())").session(&format!("w{i}")).tools(vec![hold.clone()]);
            let kernels = kernels.clone();
            tokio::spawn(async move { cell.run(&kernels).await })
        })
        .collect();
    until("every slot", || *entered.lock().unwrap() == MAX_WORKERS).await;
    // The last cell has no worker; it cannot reach the tool until one is released.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(*entered.lock().unwrap(), MAX_WORKERS);
    gate.add_permits(MAX_WORKERS + 1);
    for task in tasks {
        assert!(task.await.unwrap().contains("Out [1]: 7"));
    }
    kernels.shutdown().await;
}

#[tokio::test]
async fn child_copy_sees_parent_heap_and_stays_independent() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let out = Cell::new(&ctx, "x = 41\nx").run(&kernels).await;
    assert!(out.contains("Out [1]: 41"), "{out}");
    kernels.store_output("root", "bash:a", "alpha", None).await.unwrap();
    let parent = kernels.main("root").unwrap();
    kernels.copy_to_child(&parent, "child").await;

    let child = Cell::new(&ctx, "print('x', x, 'out', outputs['bash:a'])\ny = 5\nx = 99")
        .session("child")
        .tree("root")
        .run(&kernels)
        .await;
    assert!(child.contains("x 41 out alpha"), "{child}");
    assert!(kernels.main("child").is_some());
    let parent_out = Cell::new(&ctx, "x").run(&kernels).await;
    assert!(parent_out.contains("Out [2]: 41"), "{parent_out}");
    let missing_y = Cell::new(&ctx, "y").run(&kernels).await;
    assert!(missing_y.contains("NameError"), "{missing_y}");
    let later = Cell::new(&ctx, "print(x)\nz = 7").run(&kernels).await;
    assert!(later.contains("41"), "{later}");
    let child_after = Cell::new(&ctx, "z").session("child").tree("root").run(&kernels).await;
    assert!(child_after.contains("NameError"), "{child_after}");
    let child_x = Cell::new(&ctx, "x").session("child").tree("root").run(&kernels).await;
    assert!(child_x.contains("Out [3]: 99"), "{child_x}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn launch_copy_does_not_wait_for_a_busy_parent_and_uses_state_before_the_cell() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    assert!(Cell::new(&ctx, "x = 10\nx").run(&kernels).await.contains("Out [1]: 10"));
    let release = Arc::new(tokio::sync::Notify::new());
    let entered = Arc::new(Mutex::new(false));
    let (gate, flag) = (release.clone(), entered.clone());
    let hold: Answer = Arc::new(move || {
        let gate = gate.clone();
        *flag.lock().unwrap() = true;
        Box::pin(async move {
            gate.notified().await;
            "released".to_owned()
        })
    });
    let task = tokio::spawn({
        let kernels = kernels.clone();
        let cell = Cell::new(&ctx, "x = 1\nawait hold()").tools(vec![tool("hold", hold)]);
        async move { cell.run(&kernels).await }
    });
    until("the parent cell", || *entered.lock().unwrap()).await;
    let parent = kernels.main("root").unwrap();
    tokio::time::timeout(Duration::from_millis(500), kernels.copy_to_child(&parent, "child"))
        .await
        .expect("launch waited for the busy parent");
    let child = Cell::new(&ctx, "x").session("child").tree("root").run(&kernels).await;
    assert!(child.contains("Out [1]: 10"), "{child}");
    release.notify_waiters();
    let finished = task.await.unwrap();
    assert!(finished.contains("released"), "{finished}");
    let parent_x = Cell::new(&ctx, "x").run(&kernels).await;
    assert!(parent_x.contains("Out [3]: 1"), "{parent_x}");
    let child_again = Cell::new(&ctx, "x").session("child").tree("root").run(&kernels).await;
    assert!(child_again.contains("Out [2]: 10"), "{child_again}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn parallel_children_share_values_and_mutations_do_not_reach_the_store() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let first = Arc::new(tokio::sync::Barrier::new(2));
    let second = Arc::new(tokio::sync::Barrier::new(2));
    let sync = |name: &str, barrier: Arc<tokio::sync::Barrier>| {
        let answer: Answer = Arc::new(move || {
            let barrier = barrier.clone();
            Box::pin(async move {
                barrier.wait().await;
                "ok".to_owned()
            })
        });
        tool(name, answer)
    };
    let (sync1, sync2) = (sync("sync1", first), sync("sync2", second));
    let code1 = "data = [1, 2]\nawait sync1()\nshare('c1', data)\ndata.append(3)\nawait sync2()\n\
                 got = shared('c2')\ngot.append(99)\nprint('c1', shared('c1'), shared('c2'))";
    let code2 = "await sync1()\nshare('c2', [5])\nawait sync2()\nprint('c2', shared('c1'), shared('c2'))";
    let task1 = tokio::spawn({
        let kernels = kernels.clone();
        let cell = Cell::new(&ctx, code1).session("c1").tree("root").tools(vec![sync1.clone(), sync2.clone()]);
        async move { cell.run(&kernels).await }
    });
    let task2 = tokio::spawn({
        let kernels = kernels.clone();
        let cell = Cell::new(&ctx, code2).session("c2").tree("root").tools(vec![sync1, sync2]);
        async move { cell.run(&kernels).await }
    });
    let (out1, out2) = (task1.await.unwrap(), task2.await.unwrap());
    assert!(out1.contains("c1 [1, 2] [5]"), "{out1}");
    assert!(out2.contains("c2 [1, 2] [5]"), "{out2}");
    let root = Cell::new(&ctx, "print(shared('c1'), shared('c2'))").run(&kernels).await;
    assert!(root.contains("[1, 2] [5]"), "{root}");
    let payload = kernels.shared_payload("root").await;
    let writers: Vec<&str> =
        payload["entries"].as_array().unwrap().iter().filter_map(|entry| entry["writer"].as_str()).collect();
    assert!(writers.contains(&"c1") && writers.contains(&"c2"), "{payload}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn shared_store_limits_validation_errors_and_restart_wording() {
    let (dir, ctx) = temp();
    let real = nx_base::sidecar::sidecar_python().unwrap();
    let pid = dir.path().join("sidecar.pid");
    let wrapper = format!("#!/bin/sh\necho $$ > '{}'\nexec '{}' \"$@\"\n", pid.display(), real.display());
    let kernels = Kernels::with_python(None, Some(script(dir.path(), "python", &wrapper)));
    let out = Cell::new(&ctx, "share('ok', 'a' * 100)\nprint(shared())").run(&kernels).await;
    assert!(
        out.contains("'name': 'ok'")
            && out.contains("'type': 'str'")
            && out.contains("'size': 100")
            && out.contains("'writer': 'root'"),
        "{out}"
    );
    let before = kernels.shared_payload("root").await;
    let current = before["bytes"].as_u64().unwrap();
    let out =
        Cell::new(&ctx, "try:\n    share('big', 'a' * (16 * 1024 * 1024 + 1))\nexcept ValueError as e:\n    print(e)")
            .run(&kernels)
            .await;
    assert!(
        out.contains(&format!("{} bytes", MAX_SHARED_BYTES + 1))
            && out.contains(&format!("currently holds {current} bytes"))
            && out.contains(&format!("cap is {MAX_SHARED_BYTES} bytes")),
        "{out}"
    );
    let after = kernels.shared_payload("root").await;
    assert_eq!(after, before, "failed write changed the store");
    for (code, needle, hint) in [
        ("share('t', (1, 2))", "tuple", "use a list or str instead"),
        ("share('t', {1, 2})", "set", "use a list or str instead"),
        ("share('t', b'x')", "bytes", "use a list or str instead"),
        ("share('t', {(1, 2): 2})", "tuple key", "use a str key instead"),
        (
            "class C:\n    def __init__(self):\n        self.x = 1\nshare('t', C())",
            "MontyClassProxy",
            "use a list or str instead",
        ),
    ] {
        let out = Cell::new(&ctx, code).run(&kernels).await;
        assert!(out.contains("TypeError") && out.contains(needle) && out.contains(hint), "{code}: {out}");
    }
    let missing = Cell::new(&ctx, "shared('nope')").run(&kernels).await;
    assert!(
        missing.contains("KeyError") && missing.contains("'ok'") && !missing.contains("kept in memory only"),
        "{missing}"
    );
    let out = Cell::new(&ctx, "for i in range(25):\n    share('n' + str(i), i)").run(&kernels).await;
    assert!(!out.starts_with("error:"), "{out}");
    let listed = Cell::new(&ctx, "shared('absent')").run(&kernels).await;
    assert!(listed.contains("and 6 more"), "{listed}");
    let old_root = Cell::new(&ctx, "shared('absent')").session("old").tree("old").created(0.0).run(&kernels).await;
    assert!(
        old_root.contains("values shared before the restart are lost because they are kept in memory only"),
        "{old_root}"
    );

    let pid_text = std::fs::read_to_string(&pid).unwrap();
    let _ = std::process::Command::new("kill").args(["-9", pid_text.trim()]).status();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let lost = Cell::new(&ctx, "1").run(&kernels).await;
    assert!(lost.contains("sidecar stopped") && lost.contains("variables were lost"), "{lost}");
    let restarted = Cell::new(&ctx, "shared('ok')").run(&kernels).await;
    assert!(
        restarted.contains("KeyError")
            && restarted.contains("values shared before the restart are lost because they are kept in memory only"),
        "{restarted}"
    );
    let again = Cell::new(&ctx, "shared('ok')").run(&kernels).await;
    assert!(
        again.contains("KeyError")
            && again.contains("values shared before the restart are lost because they are kept in memory only"),
        "{again}"
    );
    kernels.shutdown().await;
}

#[tokio::test]
async fn another_session_tree_cannot_see_values_even_through_a_borrowed_kernel() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let a = Cell::new(&ctx, "x = 1\nshare('secret', {'v': 42})").session("a").tree("treeA").run(&kernels).await;
    assert!(!a.starts_with("error:"), "{a}");
    let a_kernel = kernels.main("a").unwrap();
    let b = Cell::new(&ctx, "shared('secret')").session("b").tree("treeB").run(&kernels).await;
    assert!(b.contains("KeyError") && b.contains("no names are shared"), "{b}");
    let borrowed = Cell::new(
        &ctx,
        "print(shared())\nshare('from_b', 1)\ntry:\n    shared('secret')\nexcept KeyError as e:\n    print('missing', e)",
    )
    .session("borrower")
    .tree("treeB")
    .arg("kernel_id", a_kernel)
    .run(&kernels)
    .await;
    assert!(borrowed.contains("[]") && borrowed.contains("missing"), "{borrowed}");
    assert!(!borrowed.contains("{'v': 42}"), "{borrowed}");
    let again = Cell::new(&ctx, "shared('secret')['v']").session("a").tree("treeA").run(&kernels).await;
    assert!(again.contains("Out [3]: 42"), "{again}");
    let from_b = Cell::new(&ctx, "shared('from_b')").session("b").tree("treeB").run(&kernels).await;
    assert!(from_b.contains("Out [2]: 1"), "{from_b}");
    let not_in_a = Cell::new(&ctx, "shared('from_b')").session("a").tree("treeA").run(&kernels).await;
    assert!(not_in_a.contains("KeyError"), "{not_in_a}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn launch_copies_racing_parent_checkpoints_match_heap_and_metadata() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let parent = kernels.select("root", "root", None).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let parent_task = tokio::spawn({
        let kernels = kernels.clone();
        let ctx = ctx.clone();
        let stop = stop.clone();
        async move {
            for n in 1..=200u64 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let code = format!("i = {n}\nprint('{n}:' + 'x' * 120000)");
                let out = Cell::new(&ctx, &code).run(&kernels).await;
                assert!(!out.starts_with("error:"), "{out}");
            }
        }
    });
    until("the first parent checkpoint", || {
        kernels.get(&parent.id).ok().is_some_and(|kernel| kernel.json(false)["cell_count"].as_u64() >= Some(2))
    })
    .await;
    let mut children = Vec::new();
    for c in 0..40u64 {
        let child = format!("race{c}");
        tokio::time::sleep(Duration::from_millis(5)).await;
        kernels.copy_to_child(&parent.id, &child).await;
        children.push(child);
    }
    stop.store(true, Ordering::Relaxed);
    parent_task.await.unwrap();
    for child in children {
        let kernel = kernels.select(&child, &child, None).unwrap();
        let meta = kernels.get(&kernel.id).unwrap().json(false);
        let meta_i = meta["variables"]
            .as_array()
            .and_then(|vars| vars.iter().find(|v| v["name"] == "i"))
            .and_then(|v| v["repr"].as_str())
            .and_then(|s| s.parse::<u64>().ok());
        let code = "print('i', i)\nprint('has', ('code:In[' + str(i) + ']') in outputs)\nprint('y' * 12000)";
        let out = Cell::new(&ctx, code).session(&child).tree("root").run(&kernels).await;
        assert!(!out.starts_with("error:"), "{child}: {out}");
        assert!(out.contains("has True"), "{child}: {out}");
        let actual = out
            .lines()
            .find_map(|line| line.strip_prefix("i "))
            .and_then(|value| value.trim().parse::<u64>().ok());
        assert!(meta_i.is_some() && meta_i == actual, "{child}: metadata {meta_i:?}, heap {actual:?}, {out}");
    }
    kernels.shutdown().await;
}

#[tokio::test]
async fn unused_child_copy_is_dropped_from_the_sidecar_with_its_tree() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    assert!(Cell::new(&ctx, "x = 1\nx").run(&kernels).await.contains("Out [1]: 1"));
    let parent = kernels.main("root").unwrap();
    kernels.copy_to_child(&parent, "child").await;
    let stats = kernels.pending_copy_stats().await;
    assert_eq!(stats["entries"], json!(1), "{stats}");
    assert!(stats["bytes"].as_u64().unwrap() > 0, "{stats}");
    kernels.drop_tree("root", &HashSet::from(["root".to_owned(), "child".to_owned()]));
    let stats = kernels.pending_copy_stats().await;
    assert_eq!(stats["entries"], json!(0), "{stats}");
    assert_eq!(stats["bytes"], json!(0), "{stats}");
    let out = Cell::new(&ctx, "x").session("child").tree("root").run(&kernels).await;
    assert!(out.contains("NameError"), "{out}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn launch_copy_byte_cap_drops_the_oldest_copy_and_its_metadata() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    let first = Cell::new(&ctx, "x = 1\nprint('y' * 20000)").run(&kernels).await;
    assert!(first.contains("In [1]"), "{first}");
    let parent = kernels.main("root").unwrap();
    kernels.copy_to_child(&parent, "first").await;
    let one = kernels.pending_copy_stats().await;
    let size = one["bytes"].as_u64().unwrap();
    assert!(size > 0 && one["entries"] == json!(1), "{one}");
    kernels.copy_to_child(&parent, "sibling").await;
    let shared = kernels.pending_copy_stats().await;
    assert_eq!(shared["entries"], json!(2), "{shared}");
    assert_eq!(shared["bytes"].as_u64().unwrap(), size, "siblings should share one snapshot object");
    kernels.drop_tree("root", &HashSet::from(["sibling".to_owned()]));

    assert!(Cell::new(&ctx, "x = 2\nx").run(&kernels).await.contains("Out [2]: 2"));
    kernels.copy_to_child(&parent, "second").await;
    let two = kernels.pending_copy_stats().await;
    let both = two["bytes"].as_u64().unwrap();
    assert!(both > size, "a new checkpoint should be a new snapshot object: {two}");
    let cap = both + both / 4;
    kernels.set_pending_copy_bytes_limit(cap as usize);
    assert!(Cell::new(&ctx, "x = 3\nx").run(&kernels).await.contains("Out [3]: 3"));
    kernels.copy_to_child(&parent, "third").await;
    let stats = kernels.pending_copy_stats().await;
    assert_eq!(stats["entries"], json!(2), "{stats}");
    assert!(stats["bytes"].as_u64().unwrap() <= cap, "{stats}");
    let oldest = Cell::new(&ctx, "x").session("first").tree("root").run(&kernels).await;
    assert!(oldest.contains("NameError"), "{oldest}");
    let second = Cell::new(&ctx, "x").session("second").tree("root").run(&kernels).await;
    assert!(second.contains("Out [1]: 2"), "{second}");
    let newest = Cell::new(&ctx, "x").session("third").tree("root").run(&kernels).await;
    assert!(newest.contains("Out [1]: 3"), "{newest}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn launch_copy_after_sidecar_restart_starts_empty_without_error() {
    let (dir, ctx) = temp();
    let real = nx_base::sidecar::sidecar_python().unwrap();
    let pid = dir.path().join("sidecar.pid");
    let wrapper = format!("#!/bin/sh\necho $$ > '{}'\nexec '{}' \"$@\"\n", pid.display(), real.display());
    let kernels = Kernels::with_python(None, Some(script(dir.path(), "python", &wrapper)));
    assert!(Cell::new(&ctx, "x = 41\nx").run(&kernels).await.contains("Out [1]: 41"));
    let parent = kernels.main("root").unwrap();
    kernels.copy_to_child(&parent, "child").await;
    let pid_text = std::fs::read_to_string(&pid).unwrap();
    let _ = std::process::Command::new("kill").args(["-9", pid_text.trim()]).status();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let code = "print('ok')\ntry:\n    print(x)\nexcept NameError:\n    print('empty')";
    let out = Cell::new(&ctx, code).session("child").tree("root").run(&kernels).await;
    assert!(!out.starts_with("error:") && out.contains("ok") && out.contains("empty"), "{out}");
    let again = Cell::new(&ctx, "print('again')").session("child").tree("root").run(&kernels).await;
    assert!(!again.starts_with("error:") && again.contains("again"), "{again}");
    kernels.shutdown().await;
}

#[tokio::test]
async fn unused_child_copies_are_lazy_bounded_and_hold_no_worker() {
    let (_dir, ctx) = temp();
    let kernels = Kernels::new(None);
    assert!(Cell::new(&ctx, "x = 1\nx").run(&kernels).await.contains("Out [1]: 1"));
    let parent = kernels.main("root").unwrap();
    for i in 0..257 {
        kernels.copy_to_child(&parent, &format!("c{i}")).await;
    }
    assert_eq!(kernels.list().len(), 1, "a pending copy was listed");
    assert!(kernels.main("c0").is_none() && kernels.main("c256").is_none());
    // At most 256 are kept: the oldest is dropped.
    let oldest = Cell::new(&ctx, "x").session("c0").tree("root").run(&kernels).await;
    assert!(oldest.contains("NameError"), "{oldest}");
    let newest = Cell::new(&ctx, "x").session("c256").tree("root").run(&kernels).await;
    assert!(newest.contains("Out [1]: 1"), "{newest}");
    // A pending copy takes no worker slot: every worker is still available.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let entered = Arc::new(Mutex::new(0));
    let (held, count) = (gate.clone(), entered.clone());
    let hold: Answer = Arc::new(move || {
        let gate = held.clone();
        *count.lock().unwrap() += 1;
        Box::pin(async move {
            gate.acquire().await.unwrap().forget();
            "7".to_owned()
        })
    });
    let hold = tool("hold", hold);
    let tasks: Vec<_> = (0..MAX_WORKERS)
        .map(|i| {
            let cell = Cell::new(&ctx, "int(await hold())").session(&format!("w{i}")).tools(vec![hold.clone()]);
            let kernels = kernels.clone();
            tokio::spawn(async move { cell.run(&kernels).await })
        })
        .collect();
    until("every worker slot", || *entered.lock().unwrap() == MAX_WORKERS).await;
    gate.add_permits(MAX_WORKERS);
    for task in tasks {
        assert!(task.await.unwrap().contains("Out [1]: 7"));
    }
    kernels.shutdown().await;
}
