//! Behavior tests against the Python suite's scripted server (`nexus-core/tests/lsp_fake_server.py`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::*;

mod guard;

const CODE: &str = "class Greeter:\n    def hello(self):\n        return 1\n\n\nclass Other:\n    def hello(self):\n        return 2\n\n\ndef use():\n    Greeter().hello()\n";

fn fake() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/lsp_fake_server.py").to_string_lossy().into_owned()
}

fn client(dir: &Path, extra: &[(&str, &str)], options: ClientOptions) -> LspClient {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    LspClient::new(vec!["python3".into(), fake()], dir, Some(env), options)
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

const STOP: Duration = Duration::from_secs(5);

#[test]
fn positions_follow_the_encoding() {
    let text = "a😀é\nβ😀z\r\nend";
    assert_eq!(position_from_offset(text, 2, "utf-16"), json!({"line": 0, "character": 3}));
    assert_eq!(position_from_offset(text, 2, "utf-8"), json!({"line": 0, "character": 5}));
    assert_eq!(position_from_offset(text, 2, "utf-32"), json!({"line": 0, "character": 2}));
    assert_eq!(position_from_offset(text, 99, "utf-16"), json!({"line": 2, "character": 3}));
    for encoding in ["utf-16", "utf-8", "utf-32"] {
        for offset in [0, 1, 2, 3, 4, 5, 6, 12] {
            let position = position_from_offset(text, offset, encoding);
            assert_eq!(offset_from_position(text, &position, encoding), offset, "{encoding} {offset}");
        }
    }
    assert_eq!(offset_from_position(text, &json!({"line": 1, "character": 999}), "utf-16"), 7);
    assert_eq!(offset_from_position(text, &json!({"line": 99, "character": 0}), "utf-16"), text.chars().count());
    let path = Path::new("/nowhere/a b/é.py");
    assert_eq!(file_uri(path), "file:///nowhere/a%20b/%C3%A9.py");
    assert_eq!(uri_to_path(&file_uri(path)).unwrap(), path);
    assert!(uri_to_path("untitled:1").is_err());
}

#[test]
fn stderr_keeps_the_tail() {
    let mut log = BoundedLog::new(4);
    log.append(b"abc");
    log.append(b"def");
    assert_eq!((log.text().as_str(), log.dropped), ("cdef", 2));
    assert_eq!([1, 2, 3, 9].map(retry_delay), [0.0, 2.0, 4.0, 60.0]);
}

#[tokio::test]
async fn client_frames_documents_and_server_requests() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path(), &[], ClientOptions::default());
    client.start().await.unwrap();
    assert_eq!(client.request("test/split", Value::Null, None).await.unwrap(), json!({"split": true}));
    assert_eq!(client.request("test/ping", json!({"x": "é😀"}), None).await.unwrap(), json!({"pong": {"x": "é😀"}}));
    let result = client.initialize(Some(dir.path()), &[dir.path().into()], None, None).await.unwrap();
    assert_eq!(result["capabilities"], json!({}));
    assert!(client.initialize(None, &[], None, None).await.is_err());
    let path = dir.path().join("sample.py");
    let uri = client.open_document(&path, "x = '😀é'\n", "python", 1).await.unwrap();
    client.edit_document(&path, &[(5, 7, "AB".into())], None).await.unwrap();
    let records = client.request("test/documents", Value::Null, None).await.unwrap();
    assert_eq!(
        records[1]["params"]["contentChanges"][0]["range"],
        json!({"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 8}})
    );
    assert_eq!(client.document(&uri).unwrap().version, 2);
    client.close_document(&path).await.unwrap();
    assert!(!client.has_document(&uri));
    let pid = client.pid().unwrap();
    client.shutdown(STOP).await;
    assert!(!alive(pid));
    assert!(client.request("test/ping", Value::Null, None).await.is_err());
}

#[tokio::test]
async fn timeouts_and_dropped_requests_cancel_and_keep_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path(), &[], ClientOptions::default());
    client.start().await.unwrap();
    let error = client.request("test/slow", Value::Null, Some(Duration::from_millis(100))).await.unwrap_err();
    assert_eq!(error.to_string(), "test/slow timed out after 0.1s");
    tokio::select! {
        _ = client.request("test/slow", Value::Null, None) => panic!("slow request answered"),
        _ = client.request("test/ping", Value::Null, None) => {}
    }
    let ids = client.request("test/cancel_log", Value::Null, None).await.unwrap();
    assert!(!ids.as_array().unwrap().is_empty(), "{ids}");
    client.shutdown(STOP).await;
}

#[tokio::test]
async fn crashes_and_malformed_output_fail_requests() {
    let dir = tempfile::tempdir().unwrap();
    for method in ["test/crash", "test/malformed_json", "test/bad_header"] {
        let client = client(dir.path(), &[], ClientOptions::default());
        client.start().await.unwrap();
        let pid = client.pid().unwrap();
        let error = client.request(method, Value::Null, None).await.unwrap_err();
        match method {
            "test/crash" => {
                assert!(matches!(error, LspError::Process(_)), "{error}");
                assert_eq!(client.wait_exit().await, Some(3));
            }
            _ => {
                assert!(matches!(error, LspError::Protocol(_)), "{error}");
                client.wait_exit().await;
                assert!(!alive(pid));
            }
        }
        client.shutdown(STOP).await;
    }
}

struct Config {
    values: Value,
    servers: Mutex<Map<String, Value>>,
}

impl LspConfig for Config {
    fn lsp_values(&self) -> Result<Value, String> {
        Ok(self.values.clone())
    }
    fn lsp_servers(&self) -> Map<String, Value> {
        self.servers.lock().unwrap().clone()
    }
}

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    manager: LspManager,
    clock: Arc<Mutex<f64>>,
}

fn project(files: &[(&str, &str)], env: &[(&str, &str)], enabled: bool) -> Project {
    let dir = tempfile::tempdir().unwrap();
    let root = resolve(dir.path()).join("ws");
    std::fs::create_dir_all(&root).unwrap();
    for (name, text) in [("pyproject.toml", ""), ("a.py", CODE)].iter().chain(files) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut environment: Map<String, Value> = [("FAKE_LOOKUP".to_owned(), json!("1"))].into_iter().collect();
    environment.extend(env.iter().map(|(k, v)| (k.to_string(), json!(v))));
    let python = json!({"command": ["python3", fake()], "env": environment});
    let config = Config {
        values: json!({"enabled": enabled, "idle_minutes": 10, "max_servers": 6, "max_memory_mb": 4096}),
        servers: Mutex::new([("python".to_owned(), python)].into_iter().collect()),
    };
    let clock = Arc::new(Mutex::new(1000.0));
    let now = clock.clone();
    let mut options = ManagerOptions::new(Arc::new(config));
    options.clock = Arc::new(move || *now.lock().unwrap());
    options.tick = Duration::from_secs(1000);
    Project { _dir: dir, root, manager: LspManager::new(options), clock }
}

#[tokio::test]
async fn manager_shares_restarts_and_stops_servers() {
    let p = project(&[], &[], true);
    let file = p.root.join("a.py");
    let first = p.manager.acquire(&file, None, None).await;
    assert_eq!((first.status, first.language.as_deref()), ("ok", Some("python")), "{:?}", first.reason);
    let client = first.client.clone().unwrap();
    let second = p.manager.acquire(&file, None, None).await;
    assert_eq!(second.client.as_ref().unwrap().pid(), client.pid());
    let row = p.manager.status().await.remove(0);
    assert_eq!(row["state"], "running");
    assert_eq!(row["pid"], json!(client.pid()));
    drop((first, second));
    assert!(p.manager.sweep_idle().await.is_empty());
    *p.clock.lock().unwrap() += 601.0;
    assert_eq!(p.manager.sweep_idle().await, [format!("python@{}", p.root.display())]);
    assert!(!alive(client.pid().unwrap()));

    // Two crashes pause the restart; `stop` clears the record.
    for _ in 0..2 {
        let result = p.manager.acquire(&file, None, None).await;
        let client = result.client.clone().unwrap();
        client.kill_process_group(libc::SIGKILL);
        client.wait_exit().await;
        while !p.manager.running().is_empty() {
            tokio::task::yield_now().await;
        }
    }
    let paused = p.manager.acquire(&file, None, None).await;
    assert_eq!(paused.status, "unavailable");
    assert!(paused.reason.as_ref().unwrap().starts_with("restart paused for 2.0s after 2 failures: python"));
    p.manager.stop(None, None).await;
    let again = p.manager.acquire(&file, None, None).await;
    assert_eq!(again.status, "ok", "{:?}", again.reason);
    let pid = again.client.as_ref().unwrap().pid().unwrap();
    p.manager.close().await;
    assert!(!alive(pid));
    assert_eq!(p.manager.acquire(&file, None, None).await.reason.as_deref(), Some("the LSP manager is closed"));
}

#[tokio::test]
async fn disabled_manager_starts_nothing() {
    let p = project(&[], &[], false);
    let result = p.manager.acquire(&p.root.join("a.py"), None, None).await;
    assert_eq!(result.reason.as_deref(), Some("LSP is disabled ([lsp] enabled = false)"));
    assert!(p.manager.running().is_empty());
}

/// Three projects under one folder, with limits and a memory size per server.
fn limited(max_servers: u64, max_memory: u64, size: u64, env: &[(&str, &str)]) -> (Project, [PathBuf; 3]) {
    let mut p = project(
        &[
            ("p0/pyproject.toml", ""),
            ("p0/a.py", CODE),
            ("p1/pyproject.toml", ""),
            ("p1/a.py", CODE),
            ("p2/pyproject.toml", ""),
            ("p2/a.py", CODE),
        ],
        env,
        true,
    );
    let mut environment: Map<String, Value> = env.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    environment.insert("FAKE_LOOKUP".into(), json!("1"));
    let config = Config {
        values: json!({"enabled": true, "idle_minutes": 10, "max_servers": max_servers, "max_memory_mb": max_memory}),
        servers: Mutex::new(
            [("python".to_owned(), json!({"command": ["python3", fake()], "env": environment}))].into_iter().collect(),
        ),
    };
    let clock = p.clock.clone();
    let mut options = ManagerOptions::new(Arc::new(config));
    options.clock = Arc::new(move || *clock.lock().unwrap());
    options.tick = Duration::from_secs(1000);
    options.memory_probe = Arc::new(move |_| size * 1024 * 1024);
    p.manager = LspManager::new(options);
    let files = ["p0/a.py", "p1/a.py", "p2/a.py"].map(|f| p.root.join(f));
    (p, files)
}

async fn gone(pid: i32) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while alive(pid) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("process {pid} survived"));
}

fn pid_of(result: &AcquireResult) -> i32 {
    result.client.as_ref().unwrap().pid().unwrap()
}

#[tokio::test]
async fn server_and_memory_limits_evict_the_least_recently_used_idle_server() {
    for (max_servers, max_memory, size) in [(2, 4096, 1), (10, 1000, 600)] {
        let (p, files) = limited(max_servers, max_memory, size, &[]);
        let tick = || *p.clock.lock().unwrap() += 1.0;
        let mut first = p.manager.acquire(&files[0], None, None).await;
        tick();
        let mut second = p.manager.acquire(&files[1], None, None).await;
        tick();
        let (a, b) = (pid_of(&first), pid_of(&second));
        if max_servers == 2 {
            let refused = p.manager.acquire(&files[2], None, None).await;
            assert_eq!(refused.status, "unavailable");
            assert!(refused.reason.as_ref().unwrap().contains("busy"), "{:?}", refused.reason);
            first.release();
        } else {
            first.release();
            second.release();
        }
        tick();
        let third = p.manager.acquire(&files[2], None, None).await;
        assert_eq!(third.status, "ok", "{:?}", third.reason);
        gone(a).await;
        assert!(alive(b));
        assert_eq!(p.manager.running().len(), 2);
        p.manager.close().await;
        assert!(!alive(b));
    }
}

#[tokio::test]
async fn caller_waits_are_bounded_and_a_stopped_start_is_unavailable() {
    let (p, files) = limited(6, 4096, 1, &[("FAKE_INIT_DELAY", "1.0")]);
    let started = std::time::Instant::now();
    let early = p.manager.acquire(&files[0], None, Some(Duration::from_millis(200))).await;
    assert_eq!(early.status, "indexing", "{:?}", early.reason);
    assert!(started.elapsed() < Duration::from_millis(900), "{:?}", started.elapsed());
    drop(early);
    // The shared start goes on and the next caller gets that server.
    let ready = p.manager.acquire(&files[0], None, Some(Duration::from_secs(10))).await;
    assert_eq!(ready.status, "ok", "{:?}", ready.reason);
    let client = ready.client.clone().unwrap();
    assert_eq!(client.request("test/initialize_count", Value::Null, None).await.unwrap(), json!(1));
    let waiting = p.manager.acquire(&files[1], None, Some(Duration::from_secs(10)));
    let stop = async {
        while p.manager.running().len() < 2 {
            tokio::task::yield_now().await;
        }
        p.manager.stop(None, None).await
    };
    let (waiter, stopped) = tokio::join!(waiting, stop);
    assert_eq!(stopped, 2);
    assert_eq!((waiter.status, waiter.reason.as_deref()), ("unavailable", Some("the language server was stopped")));
    p.manager.close().await;
}

#[tokio::test]
async fn crashed_starts_back_off_and_the_failure_window_resets() {
    let (p, files) = limited(6, 4096, 1, &[("FAKE_CRASH_INIT", "1")]);
    let attempt = || async {
        let result = p.manager.acquire(&files[0], None, None).await;
        assert_eq!(result.status, "unavailable");
        result.reason.clone().unwrap()
    };
    let paused = |reason: &str| reason.starts_with("restart paused");
    assert!(!paused(&attempt().await));
    assert!(!paused(&attempt().await), "the first failure allows an immediate retry");
    assert!(attempt().await.starts_with("restart paused for 2.0s after 2 failures"));
    *p.clock.lock().unwrap() += 2.1;
    assert!(!paused(&attempt().await));
    assert!(attempt().await.starts_with("restart paused for 4.0s after 3 failures"));
    *p.clock.lock().unwrap() += 61.0;
    assert!(!paused(&attempt().await));
    assert!(!paused(&attempt().await), "the count started over");
    p.manager.close().await;
    assert!(p.manager.running().is_empty());
}

#[tokio::test]
async fn close_kills_a_stubborn_server_and_its_children() {
    let (p, files) = limited(6, 4096, 1, &[]);
    let result = p.manager.acquire(&files[0], None, None).await;
    let client = result.client.clone().unwrap();
    let child = client.request("test/spawn_child", Value::Null, None).await.unwrap()["pid"].as_i64().unwrap() as i32;
    client.request("test/ignore_exit", Value::Null, None).await.unwrap();
    let server = client.pid().unwrap();
    p.manager.close().await;
    gone(server).await;
    gone(child).await;
}

#[test]
fn a_runtime_that_ends_without_close_leaves_no_server() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (server, child) = runtime.block_on(async {
        let (p, files) = limited(6, 4096, 1, &[]);
        let result = p.manager.acquire(&files[0], None, None).await;
        let client = result.client.clone().unwrap();
        let child =
            client.request("test/spawn_child", Value::Null, None).await.unwrap()["pid"].as_i64().unwrap() as i32;
        (client.pid().unwrap(), child)
    });
    drop(runtime);
    // Nothing reaps the server any more, so wait on it here; the grandchild is reaped by the system.
    let started = std::time::Instant::now();
    let mut status = 0;
    // SAFETY: reaps only the server this test started.
    while unsafe { libc::waitpid(server, &mut status, libc::WNOHANG) } == 0 || alive(child) {
        assert!(started.elapsed() < Duration::from_secs(10), "server or child survived");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn rules(rules: &[(&str, &str)]) -> ReadAction {
    let rules: Vec<(String, String)> = rules.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    Arc::new(move |path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        rules.iter().find(|r| r.0 == name).map_or_else(|| "allow".into(), |r| r.1.clone())
    })
}

async fn ask(p: &Project, args: Value) -> Value {
    lookup(&p.manager, &p.root, &args, rules(&[("secret.py", "deny"), ("careful.py", "ask")])).await.unwrap()
}

#[tokio::test]
async fn lookups() {
    let p = project(&[("secret.py", "def twin():\n    pass\n"), ("careful.py", "def twin():\n    pass\n")], &[], true);
    let outline = ask(&p, json!({"action": "symbols", "path": "a.py", "query": "Greeter.hello"})).await;
    assert_eq!(
        outline,
        json!({"status": "ok", "server": "fake-lsp", "total": 1, "note": "",
               "items": [{"path": "a.py", "line": 2, "end_line": 3, "name": "hello", "kind": "method",
                          "text": "def hello(self):"}]}),
    );
    let definition = ask(&p, json!({"action": "definition", "path": "a.py", "symbol": "Greeter", "line": 12})).await;
    assert_eq!(definition["items"][0]["line"], 1, "{definition}");
    let ambiguous = ask(&p, json!({"action": "definition", "path": "a.py", "symbol": "hello"})).await;
    assert_eq!((ambiguous["status"].as_str(), ambiguous["total"].as_i64()), (Some("ambiguous"), Some(2)));
    let twins = ask(&p, json!({"action": "definition", "symbol": "twin"})).await;
    assert_eq!(twins["total"], 1, "{twins}");
    assert_eq!(twins["items"][0]["path"], "careful.py");
    assert!(twins["items"][0].get("text").is_none());
    assert!(twins["note"].as_str().unwrap().contains("1 result(s) hidden by the read permission rules."));
    let missing = ask(&p, json!({"action": "definition", "path": "nope.py", "symbol": "x"})).await;
    assert_eq!(missing["status"], "not_found");
    let error = lookup(
        &p.manager,
        &p.root,
        &json!({"action": "hover", "symbol": "x", "path": "secret.py"}),
        rules(&[("secret.py", "deny")]),
    )
    .await
    .unwrap_err();
    assert_eq!(error.0, "lsp: reading this path is denied by the permission rules");
    for (args, message) in [
        (
            json!({"action": "nope"}),
            "lsp: action must be one of symbols, definition, references, implementations, hover, diagnostics",
        ),
        (json!({"action": "symbols"}), "lsp: symbols needs path or query"),
        (json!({"action": "hover", "symbol": "x", "limit": 501}), "lsp: limit must be between 1 and 500"),
        (json!({"action": "hover", "symbol": "x", "line": 1.5}), "lsp: line must be an integer"),
        (json!({"z": 1}), "lsp: unknown argument(s): z"),
    ] {
        assert_eq!(lookup(&p.manager, &p.root, &args, rules(&[])).await.unwrap_err().0, message);
    }
    p.manager.close().await;
}
