//! Stand-ins: browser-use (the Python fixture in a real process), the machine, the runtime and CDP.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nx_browser::cdp::{Cdp, CdpError, Listeners};
use nx_browser::discovery::BrowserSettings;
use nx_browser::install::Dirs;
use nx_browser::launcher::{LaunchError, Launched, LaunchedSpec};
use nx_browser::mcp::{Connection, Connector, McpResult, ServerConfig, ServerPublish};
use nx_browser::process::{BrowserHost, Machine, Options};
use nx_browser::service::BrowserService;
use nx_browser::tools::{BrowserError, EXEC};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn python() -> String {
    let venv = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.venv/bin/python3");
    if venv.is_file() { venv.to_string_lossy().into_owned() } else { "python3".into() }
}

pub fn dirs(home: &Path) -> Dirs {
    Dirs { home: home.into(), engine_root: home.join("engine") }
}

// -- CDP ----------------------------------------------------------------------------------------------------------

type Answer = Box<dyn Fn(&str, &Value) -> Result<Value, CdpError> + Send + Sync>;

/// A CDP connection that records every command and answers with a closure.
pub struct FakeCdp {
    pub listeners: Listeners,
    pub calls: Mutex<Vec<(String, Value, Option<String>)>>,
    answer: Mutex<Answer>,
}

impl FakeCdp {
    pub fn new(answer: impl Fn(&str, &Value) -> Result<Value, CdpError> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            listeners: Listeners::default(),
            calls: Mutex::default(),
            answer: Mutex::new(Box::new(answer)),
        })
    }

    /// A headed window that accepts everything.
    pub fn window() -> Arc<Self> {
        Self::new(|method, _| {
            Ok(match method {
                "Browser.getWindowForTarget" => json!({"windowId": 1, "bounds": {"windowState": "normal"}}),
                "Target.attachToTarget" => json!({"sessionId": "S1"}),
                _ => json!({}),
            })
        })
    }

    pub fn answers(&self, answer: impl Fn(&str, &Value) -> Result<Value, CdpError> + Send + Sync + 'static) {
        *locked(&self.answer) = Box::new(answer);
    }

    pub fn methods(&self) -> Vec<String> {
        locked(&self.calls).iter().map(|c| c.0.clone()).collect()
    }

    pub fn sent(&self, method: &str) -> Vec<Value> {
        locked(&self.calls).iter().filter(|c| c.0 == method).map(|c| c.1.clone()).collect()
    }
}

#[async_trait]
impl Cdp for FakeCdp {
    async fn send_to(&self, m: &str, params: Value, session: Option<&str>, _: Duration) -> Result<Value, CdpError> {
        locked(&self.calls).push((m.into(), params.clone(), session.map(str::to_owned)));
        (locked(&self.answer))(m, &params)
    }
    fn listeners(&self) -> &Listeners {
        &self.listeners
    }
}

// -- browser-use ------------------------------------------------------------------------------------------------

type Pipes = (Child, ChildStdin, Lines<BufReader<ChildStdout>>);

pub struct PyConnection {
    pub config: ServerConfig,
    state: Mutex<&'static str>,
    pipes: tokio::sync::Mutex<Option<Pipes>>,
    next: AtomicU64,
    /// `(tool, arguments)` of every call.
    pub calls: Mutex<Vec<(String, Value)>>,
    pub retired: AtomicBool,
}

impl PyConnection {
    fn new(config: ServerConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            state: Mutex::new("idle"),
            pipes: tokio::sync::Mutex::new(None),
            next: AtomicU64::new(0),
            calls: Mutex::default(),
            retired: AtomicBool::new(false),
        })
    }

    pub fn env(&self, key: &str) -> Option<&str> {
        self.config.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn codes(&self) -> Vec<String> {
        locked(&self.calls).iter().filter_map(|c| c.1["code"].as_str().map(str::to_owned)).collect()
    }

    /// The process id while it runs.
    pub async fn pid(&self) -> Option<u32> {
        self.pipes.lock().await.as_ref().and_then(|p| p.0.id())
    }

    fn spawn(&self) -> std::io::Result<Pipes> {
        let mut command = Command::new(&self.config.command);
        command.args(&self.config.args).envs(self.config.env.iter().cloned());
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true);
        let mut child = command.spawn()?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other("no pipes"));
        };
        Ok((child, input, BufReader::new(output).lines()))
    }
}

#[async_trait]
impl Connection for PyConnection {
    fn state(&self) -> String {
        locked(&self.state).to_string()
    }

    async fn call(&self, tool: &str, arguments: Value) -> Result<McpResult, String> {
        locked(&self.calls).push((tool.into(), arguments.clone()));
        let mut pipes = self.pipes.lock().await;
        if pipes.is_none() {
            *pipes = Some(self.spawn().map_err(|e| e.to_string())?);
            *locked(&self.state) = "connected";
        }
        let Some((_, input, output)) = pipes.as_mut() else { return Err("not running".into()) };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let line = json!({"id": id, "tool": tool, "args": arguments}).to_string() + "\n";
        let exchange = async {
            input.write_all(line.as_bytes()).await?;
            while let Some(line) = output.next_line().await? {
                let reply: Value = serde_json::from_str(&line)?;
                // A call that was given up leaves its reply behind.
                if reply["id"] == id {
                    return Ok(reply);
                }
            }
            Err(std::io::Error::other("the process exited"))
        };
        match exchange.await {
            Ok(reply) => {
                Ok(McpResult { content: reply["content"].as_array().cloned().unwrap_or_default(), is_error: false })
            }
            Err(error) => {
                *locked(&self.state) = "failed";
                Err(format!("browser-use is unavailable: {error}"))
            }
        }
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::Relaxed);
    }

    async fn close(&self) {
        if let Some((mut child, input, _)) = self.pipes.lock().await.take() {
            drop(input);
            let _ = child.wait().await;
        }
        *locked(&self.state) = "idle";
    }
}

#[derive(Default)]
pub struct PyConnector {
    pub all: Mutex<Vec<Arc<PyConnection>>>,
    pub publish: Mutex<Vec<ServerPublish>>,
}

impl Connector for PyConnector {
    fn connection(&self, config: ServerConfig, publish: ServerPublish, _log: PathBuf) -> Arc<dyn Connection> {
        let connection = PyConnection::new(config);
        locked(&self.all).push(connection.clone());
        locked(&self.publish).push(publish);
        connection
    }
}

// -- the runtime ------------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct FakeHost {
    pub events: Mutex<Vec<(String, Value, Option<String>)>>,
    pub notices: Mutex<Vec<(String, String)>>,
    pub busy: Mutex<Vec<String>>,
    pub show_window: AtomicBool,
}

impl FakeHost {
    pub fn of(&self, kind: &str) -> Vec<Value> {
        locked(&self.events).iter().filter(|e| e.0 == kind).map(|e| e.1.clone()).collect()
    }
    pub fn clear(&self) {
        locked(&self.events).clear();
    }
}

impl BrowserHost for FakeHost {
    fn publish(&self, kind: &str, data: Value, session: Option<&str>) {
        locked(&self.events).push((kind.into(), data, session.map(str::to_owned)));
    }
    fn show_window(&self) -> bool {
        self.show_window.load(Ordering::Relaxed)
    }
    fn busy(&self, session: &str) -> bool {
        locked(&self.busy).iter().any(|s| s == session)
    }
    fn forward_notice(&self, session: &str, text: &str) {
        locked(&self.notices).push((session.into(), text.into()));
    }
    fn title_of(&self, session: &str) -> String {
        format!("title of {session}")
    }
    fn core_env(&self) -> (String, String) {
        ("http://test".into(), "t".into())
    }
}

// -- the machine ------------------------------------------------------------------------------------------------

/// What the next launch of the Nexus browser is.
#[derive(Clone)]
pub struct Window {
    pub cdp: Arc<FakeCdp>,
    pub headless: bool,
    pub engine: bool,
    pub extension: bool,
}

impl Default for Window {
    fn default() -> Self {
        Self { cdp: FakeCdp::window(), headless: false, engine: false, extension: false }
    }
}

/// `(browser, restore, extension config)`.
pub type Launch = (Arc<Launched>, bool, Option<Value>);

pub struct FakeMachine {
    pub dirs: Dirs,
    pub settings: Mutex<BrowserSettings>,
    pub display: AtomicBool,
    pub requirements: Mutex<Value>,
    pub window: Mutex<Window>,
    pub launched: Mutex<Vec<Launch>>,
    pub phones: Mutex<Vec<(Arc<Launched>, PathBuf)>>,
    pub chrome: Mutex<Result<(String, String), String>>,
    pub uvx: Mutex<Option<String>>,
    count: AtomicUsize,
}

#[async_trait]
impl Machine for FakeMachine {
    fn dirs(&self) -> &Dirs {
        &self.dirs
    }
    fn settings(&self) -> BrowserSettings {
        locked(&self.settings).clone()
    }
    fn has_display(&self) -> bool {
        self.display.load(Ordering::Relaxed)
    }
    fn find_uvx(&self) -> Option<String> {
        locked(&self.uvx).clone()
    }
    async fn launch(&self, restore: bool, config: Option<Value>) -> Result<Arc<Launched>, LaunchError> {
        let window = locked(&self.window).clone();
        let mut spec = LaunchedSpec::new(window.cdp);
        spec.headless = window.headless;
        spec.window = if window.headless { "headless" } else { "minimized" }.into();
        spec.is_engine = window.engine;
        spec.extension = window.extension;
        spec.target = "startup".into();
        spec.port = 1;
        if window.engine {
            spec.control_socket = Some(self.dirs.home.join("run/b.sock"));
            spec.viewer_token = Some("vt".into());
            spec.engine_version = Some("0.2.0".into());
        }
        let launched = Launched::new(spec);
        locked(&self.launched).push((launched.clone(), restore, config));
        Ok(launched)
    }
    async fn launch_phone(&self) -> Result<(Arc<Launched>, PathBuf), LaunchError> {
        let profile = self.dirs.home.join(format!("phone-{}", self.count.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&profile).map_err(|e| LaunchError(e.to_string()))?;
        let mut spec = LaunchedSpec::new(FakeCdp::window());
        spec.port = 9;
        let launched = Launched::new(spec);
        locked(&self.phones).push((launched.clone(), profile.clone()));
        Ok((launched, profile))
    }
    async fn requirements(&self) -> Value {
        locked(&self.requirements).clone()
    }
    async fn user_browser_endpoint(&self) -> Result<(String, String), String> {
        locked(&self.chrome).clone()
    }
}

// -- the service ------------------------------------------------------------------------------------------------

pub struct Env {
    pub service: Arc<BrowserService>,
    pub host: Arc<FakeHost>,
    pub machine: Arc<FakeMachine>,
    pub connector: Arc<PyConnector>,
    pub clock: Arc<Mutex<f64>>,
    pub home: tempfile::TempDir,
}

pub fn env() -> Env {
    let home = tempfile::tempdir().unwrap();
    let host = Arc::new(FakeHost::default());
    let machine = Arc::new(FakeMachine {
        dirs: dirs(home.path()),
        settings: Mutex::default(),
        display: AtomicBool::new(false),
        requirements: Mutex::new(json!({"ok": true, "uvx": "/bin/uvx", "problems": []})),
        window: Mutex::default(),
        launched: Mutex::default(),
        phones: Mutex::default(),
        chrome: Mutex::new(Ok(("Google Chrome".into(), "ws://127.0.0.1:9/x".into()))),
        uvx: Mutex::default(),
        count: AtomicUsize::new(0),
    });
    let connector = Arc::new(PyConnector::default());
    let clock = Arc::new(Mutex::new(1000.0));
    let time = clock.clone();
    let harness = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/fake_browser_use.py");
    let service = BrowserService::new(host.clone(), machine.clone(), connector.clone(), move |_| {
        let time = time.clone();
        Options {
            command: vec![python(), harness.to_string_lossy().into_owned()],
            clock: Arc::new(move || *locked(&time)),
            ..Options::default()
        }
    });
    Env { service, host, machine, connector, clock, home }
}

pub fn text(result: &McpResult) -> String {
    result.content.iter().filter_map(|b| b["text"].as_str()).collect()
}

impl Env {
    /// Core starts the browser itself, as with the real browser-use command.
    pub fn launching(&self) {
        for process in [&self.service.nexus, &self.service.chrome] {
            process.options().check = Some(true);
        }
    }

    pub async fn call(
        &self,
        session: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<(McpResult, Option<String>), BrowserError> {
        self.service.call(session, tool, arguments, |_| false).await
    }

    /// Run code in the session's Nexus browser and return what the model reads (notice first).
    pub async fn go(&self, session: &str, code: &str) -> String {
        let (result, notice) = self.call(session, EXEC, json!({"code": code})).await.unwrap();
        notice.into_iter().chain([text(&result)]).collect::<Vec<_>>().join("\n")
    }

    pub async fn user(&self, session: &str, code: &str) -> Result<(McpResult, Option<String>), BrowserError> {
        self.call(session, EXEC, json!({"code": code, "browser": "user", "reason": "r"})).await
    }

    /// The ids of the tabs the session owns, as the resources view lists them.
    pub async fn owned(&self, session: &str) -> Vec<String> {
        let tabs = self.service.tabs().await;
        tabs.iter().filter(|t| t["session"] == session).filter_map(|t| t["id"].as_str().map(str::to_owned)).collect()
    }

    /// Open a page and return the newest owned tab.
    pub async fn open(&self, session: &str, url: &str) -> String {
        let before = self.owned(session).await;
        self.go(session, &format!("new_tab('{url}')")).await;
        self.owned(session).await.into_iter().find(|t| !before.contains(t)).unwrap()
    }

    pub fn connection(&self, at: usize) -> Arc<PyConnection> {
        locked(&self.connector.all)[at].clone()
    }

    pub fn connections(&self) -> usize {
        locked(&self.connector.all).len()
    }

    pub fn advance(&self, seconds: f64) {
        *locked(&self.clock) += seconds;
    }

    pub fn window(&self) -> Arc<FakeCdp> {
        locked(&self.machine.window).cdp.clone()
    }
}
