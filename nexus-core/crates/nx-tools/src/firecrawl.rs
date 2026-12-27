//! Firecrawl Local behind the `firecrawl` tool: install, start and talk to the one binary.
//!
//! `firecrawl-local` (AGPL-3.0) scrapes, crawls and maps from this machine; search and Firecrawl's cloud are never
//! used. It runs as a separate process (never linked). The daemon starts `firecrawl-local serve` by the first
//! `firecrawl` call and stops it when the daemon stops. The server listens on a free loopback port, answers only
//! requests with its random bearer token, refuses private targets and runs with `FIRECRAWL_CLOUD=off`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use nx_types::ToolError;
use serde_json::{Value, json};
use tokio::process::{Child, Command};

pub const CRATE: &str = "firecrawl-local";
pub const VERSION: &str = "0.1.1";
pub const COMMAND: &str = "nexus firecrawl init";
const START_WAIT: Duration = Duration::from_secs(15);
const MAX_RESPONSE_BYTES: usize = 20_000_000;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(1800);

fn root() -> Result<PathBuf, ToolError> {
    Ok(crate::home()?.join("firecrawl"))
}

pub fn log_path() -> Result<PathBuf, ToolError> {
    Ok(crate::home()?.join("logs").join("firecrawl.log"))
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The `firecrawl-local` to run: one `nexus firecrawl init` built, else the one `install.sh` put in
/// `$PREFIX/bin` (default `~/.local/bin`, which a daemon started from a GUI may not have on PATH), else PATH.
pub fn binary() -> Option<PathBuf> {
    let prefix = std::env::var_os("PREFIX")
        .filter(|p| !p.is_empty())
        .map_or_else(|| nx_base::paths::user_home().join(".local"), PathBuf::from);
    installed(root().ok().as_deref(), &prefix).or_else(|| nx_base::executables::find(CRATE))
}

pub(crate) fn installed(root: Option<&Path>, prefix: &Path) -> Option<PathBuf> {
    let own = root.map(|r| r.join("bin").join(CRATE));
    own.into_iter().chain([prefix.join("bin").join(CRATE)]).find(|p| executable(p))
}

/// The whole `--version` line. Blocks, up to ten seconds.
pub fn version(path: &Path) -> Option<String> {
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if !child.try_wait().ok().flatten().is_some_and(|s| s.success()) {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    Some(output.trim().to_owned()).filter(|o| !o.is_empty())
}

/// `state`: ready, broken, or missing (not installed). Never starts the server. Blocks.
pub fn status() -> Value {
    status_of(binary())
}

pub(crate) fn status_of(binary: Option<PathBuf>) -> Value {
    let Some(path) = binary else {
        return json!({"state": "missing", "path": null, "version": null,
                      "detail": format!("not installed; run `{COMMAND}`")});
    };
    let shown = path.display().to_string();
    let Some(found) = version(&path) else {
        return json!({"state": "broken", "path": shown, "version": null, "detail": format!("{shown} does not run")});
    };
    let detail =
        (!found.ends_with(VERSION)).then(|| format!("Nexus pins {VERSION}; this is {found}. It is used as it is."));
    json!({"state": "ready", "path": shown, "version": found, "detail": detail})
}

/// `nexus firecrawl init`: build and install the pinned release (a few minutes; needs Rust and a C compiler).
pub async fn init() -> i32 {
    let cargo = nx_base::executables::find("cargo")
        .or_else(|| Some(nx_base::paths::user_home().join(".cargo/bin/cargo")).filter(|p| p.is_file()));
    let Some(cargo) = cargo else {
        eprintln!(
            "cargo was not found: install Rust from https://rustup.rs (and a C compiler: `xcode-select --install` on \
             macOS, build-essential on Debian or Ubuntu), then run this again."
        );
        return 1;
    };
    let root = match root() {
        Ok(root) => root,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!("› Building {CRATE} {VERSION} from crates.io into {} (a few minutes)...", root.display());
    let mut command = Command::new(cargo);
    command.args(["install", CRATE, "--version", VERSION, "--locked", "--root"]).arg(&root).kill_on_drop(true);
    let code = match tokio::time::timeout(INSTALL_TIMEOUT, command.status()).await {
        Ok(Ok(status)) => status.code().unwrap_or(1),
        _ => 1,
    };
    if code != 0 {
        eprintln!("Installing {CRATE} failed (exit {code}); see the error above.");
        return code;
    }
    let path = binary();
    let found = path.as_deref().and_then(version).unwrap_or_else(|| "?".into());
    let shown = path.map(|p| p.display().to_string()).unwrap_or_else(|| "None".into());
    println!("\n{CRATE} {found} installed at {shown}.");
    println!(
        "It starts with the first `firecrawl` tool call. Pages that need JavaScript use the Chrome or Chromium on \
         this machine; without one, static pages and PDFs still work."
    );
    0
}

fn not_installed() -> ToolError {
    ToolError(format!(
        "firecrawl: {CRATE} is not installed, so firecrawl will keep failing until the user installs it. Do not \
         install it yourself or retry; use web_fetch on a URL you know, or tell the user. (The user can run \
         `{COMMAND}`.)"
    ))
}

struct Running {
    process: Child,
    client: reqwest::Client,
    base: String,
    token: String,
}

/// The one `firecrawl-local serve` process of this daemon.
#[derive(Default)]
pub struct Server {
    running: tokio::sync::Mutex<Option<Running>>,
    /// Tests: this binary and state folder instead of the installed ones.
    fixed: Option<(PathBuf, PathBuf)>,
    /// Tests: how often a crawl is polled and when it is given up.
    pub(crate) crawl: Option<(Duration, Duration)>,
}

static SERVER: LazyLock<Server> = LazyLock::new(Server::default);

pub fn server() -> &'static Server {
    &SERVER
}

impl Server {
    pub fn with_binary(binary: PathBuf, folder: PathBuf) -> Self {
        Self { fixed: Some((binary, folder)), ..Self::default() }
    }

    async fn ensure(&self) -> Result<(reqwest::Client, String, String), ToolError> {
        let mut running = self.running.lock().await;
        if let Some(current) = running.as_mut()
            && matches!(current.process.try_wait(), Ok(None))
        {
            return Ok((current.client.clone(), current.base.clone(), current.token.clone()));
        }
        Self::stop(running.take()).await;
        let (path, state, log) = match &self.fixed {
            Some((binary, folder)) => (binary.clone(), folder.join("state"), folder.join("firecrawl.log")),
            None => (binary().ok_or_else(not_installed)?, root()?.join("state"), log_path()?),
        };
        let io = |e: std::io::Error| ToolError(format!("firecrawl: {CRATE} could not start: {e}"));
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map_err(io)?.port();
        let token = nx_base::ids::token_hex(32);
        for folder in log.parent().into_iter().chain([state.as_path()]) {
            std::fs::create_dir_all(folder).map_err(io)?;
        }
        let sink = std::fs::OpenOptions::new().append(true).create(true).open(&log).map_err(io)?;
        let mut command = Command::new(&path);
        command
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .env_clear()
            .envs(["PATH", "HOME", "LANG", "TMPDIR", "USER"].iter().filter_map(|k| Some((*k, std::env::var_os(k)?))))
            .env("FIRECRAWL_CLOUD", "off")
            .env("FIRECRAWL_LOCAL_HOME", &state)
            .env("FIRECRAWL_LOCAL_TOKEN", &token)
            .stdin(std::process::Stdio::null())
            .stdout(sink.try_clone().map_err(io)?)
            .stderr(sink)
            .kill_on_drop(true);
        let process = command.spawn().map_err(io)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ToolError(format!("firecrawl: {e}")))?;
        let base = format!("http://127.0.0.1:{port}");
        let mut started = Running { process, client, base, token };
        // Wait until the server answers its health check.
        let deadline = tokio::time::Instant::now() + START_WAIT;
        let mut probe = "no health response".to_owned();
        while tokio::time::Instant::now() < deadline {
            if !matches!(started.process.try_wait(), Ok(None)) {
                break;
            }
            let response = started
                .client
                .get(format!("{}/health", started.base))
                .bearer_auth(&started.token)
                .timeout(Duration::from_secs(2))
                .send()
                .await;
            match response {
                Ok(r) if r.status() == 200 => {
                    let ready = (started.client.clone(), started.base.clone(), started.token.clone());
                    *running = Some(started);
                    return Ok(ready);
                }
                Ok(r) => probe = format!("health returned HTTP {}", r.status().as_u16()),
                Err(e) => {
                    probe = format!("health probe: {}", if e.is_timeout() { "ReadTimeout" } else { "ConnectError" })
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let pid = started.process.id().unwrap_or_default();
        let detail = match started.process.try_wait() {
            Ok(Some(status)) => format!("pid {pid} exited with code {}", crate::bash::return_code(status)),
            _ => format!("pid {pid}, {probe}"),
        };
        Self::stop(Some(started)).await;
        Err(ToolError(format!(
            "firecrawl: {CRATE} did not start ({detail}; see {}); the next call tries again",
            log.display()
        )))
    }

    /// `(HTTP status, JSON object)`.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), ToolError> {
        let (client, base, token) = self.ensure().await?;
        let method = method.parse().map_err(|_| ToolError::new("firecrawl: bad method"))?;
        let mut request = client.request(method, format!("{base}{path}")).bearer_auth(token).timeout(timeout);
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").body(nx_base::json::dumps(body));
        }
        let fail = |e: reqwest::Error| {
            ToolError(if e.is_timeout() {
                "firecrawl: the request timed out".into()
            } else {
                format!("firecrawl: {CRATE} did not answer; the next call starts it again")
            })
        };
        let mut response = request.send().await.map_err(fail)?;
        let status = response.status().as_u16();
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(fail)? {
            data.extend_from_slice(&chunk);
            if data.len() > MAX_RESPONSE_BYTES {
                return Err(ToolError::new("firecrawl: the result was too large"));
            }
        }
        let payload: Value = serde_json::from_slice(&data).map_err(|_| {
            ToolError(format!("firecrawl: {CRATE} returned something that is not JSON (HTTP {status})"))
        })?;
        if !payload.is_object() {
            return Err(ToolError(format!("firecrawl: {CRATE} returned an unexpected result (HTTP {status})")));
        }
        Ok((status, payload))
    }

    async fn stop(running: Option<Running>) {
        let Some(mut running) = running else { return };
        if let Some(pid) = running.process.id().and_then(|p| i32::try_from(p).ok()) {
            // SAFETY: kill only sends a signal, to our own child that has not been reaped.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        if tokio::time::timeout(Duration::from_secs(5), running.process.wait()).await.is_err() {
            let _ = running.process.kill().await;
        }
    }

    /// Stop the server (daemon shutdown). Safe when it never started.
    pub async fn close(&self) {
        let running = self.running.lock().await.take();
        Self::stop(running).await;
    }
}
