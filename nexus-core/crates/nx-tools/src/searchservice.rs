//! The local SearXNG behind `web_search`: its status, and starting it.
//!
//! When Core runs, [`Service::startup`] starts the local service in the background (unless `[web] search_url` is
//! not local). The user can also start it from Settings or onboarding: [`Service::start_async`] returns at once
//! with state `starting`, while [`Service::start`] waits until it answers. Apple `container` is preferred, then
//! Docker. The settings are compiled in and copied into `<home>/search/`; the secret is generated once into a 0600
//! file beside them. The image is pinned, and its published port is loopback only.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::process::Command;

use crate::web_fetch::split_url;

pub const SERVICE_ID: &str = "search";
pub const LABEL: &str = "Web search";
/// The default home's container; see [`container_name`].
const CONTAINER_NAME: &str = "nexus-search";
const DEFAULT_IMAGE: &str =
    "docker.io/searxng/searxng@sha256:eb2a404db174d33a04cd9f2e519bcae2ca722a58923510652cc1314be94e8e63";
const CONTAINER_PORT: u16 = 8080;
const START_WAIT: Duration = Duration::from_secs(90);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const PULL_TIMEOUT: Duration = Duration::from_secs(1800);
const SETTINGS: &str = include_str!("../assets/searxng-settings.yml");
/// The runtime and container probes spawn `container`/`docker` and clients poll status: answers are reused this
/// long, and concurrent pollers share one probe. Starting clears them.
const PROBE_TTL: Duration = Duration::from_secs(5);

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(timeout).build()
}

fn host_port(url: &str) -> (String, Option<u16>) {
    let netloc = split_url(url).1.rsplit('@').next().unwrap_or("").to_owned();
    let (host, port) = match netloc.strip_prefix('[').and_then(|n| n.split_once(']')) {
        Some((host, rest)) => (host.to_owned(), rest.strip_prefix(':').and_then(|p| p.parse().ok())),
        None => match netloc.split_once(':') {
            Some((host, port)) => (host.to_owned(), port.parse().ok()),
            None => (netloc.clone(), None),
        },
    };
    (host.to_lowercase(), port)
}

pub fn is_local(url: &str) -> bool {
    matches!(host_port(url).0.as_str(), "127.0.0.1" | "localhost" | "::1")
}

/// The URL answers a JSON search: a 200 alone could be an error page or another service.
async fn get_probe(url: &str) -> Option<(u16, Vec<u8>)> {
    let connect = Duration::from_millis(if is_local(url) { 400 } else { 3000 });
    let client = reqwest::Client::builder().connect_timeout(connect).timeout(Duration::from_secs(3)).build().ok()?;
    let mut parsed = reqwest::Url::parse(url).ok()?;
    parsed.query_pairs_mut().clear().append_pair("q", "nexus").append_pair("format", "json");
    let response = client.get(parsed).send().await.ok()?;
    let status = response.status().as_u16();
    Some((status, response.bytes().await.ok()?.to_vec()))
}

async fn answers(url: &str) -> bool {
    matches!(get_probe(url).await, Some((200, body))
        if serde_json::from_slice::<Value>(&body).is_ok_and(|p| p["results"].is_array()))
}

struct Step {
    ok: bool,
    code: i32,
    stdout: String,
    stderr: String,
}

#[derive(Default)]
struct Life {
    starting: bool,
    step: Option<String>,
    error: Option<String>,
}

pub struct Service {
    /// `[web] search_url`.
    url: Box<dyn Fn() -> String + Send + Sync>,
    life: Mutex<Life>,
    probes: tokio::sync::Mutex<HashMap<String, (Instant, Value)>>,
    /// One launch at a time.
    start: tokio::sync::Mutex<()>,
    /// One background start at a time.
    dispatch: tokio::sync::Mutex<()>,
    /// Where to look for `container` and `docker`, and the service folder.
    path: Option<std::ffi::OsString>,
    folder: Option<PathBuf>,
}

static SERVICE: LazyLock<Mutex<Option<Arc<Service>>>> = LazyLock::new(Mutex::default);

/// The process's service (`[web] search_url` defaults until [`configure`]).
pub fn service() -> Arc<Service> {
    locked(&SERVICE).get_or_insert_with(|| Arc::new(Service::new(|| "http://127.0.0.1:18765/search".into()))).clone()
}

/// The daemon's service, reading the configured URL.
pub fn configure(url: impl Fn() -> String + Send + Sync + 'static) -> Arc<Service> {
    let service = Arc::new(Service::new(url));
    *locked(&SERVICE) = Some(service.clone());
    service
}

/// Containers are shared by the whole machine, so each Nexus home has its own: a scratch Core must not replace the
/// one the user's Core started.
pub(crate) fn container_name(folder: &Path) -> String {
    use sha2::Digest;
    if folder == nx_base::paths::default_home().join("search") {
        return CONTAINER_NAME.to_owned();
    }
    let digest = sha2::Sha256::digest(folder.as_os_str().as_encoded_bytes());
    let id: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{CONTAINER_NAME}-{id}")
}

fn which(name: &str, path: Option<&std::ffi::OsString>) -> Option<PathBuf> {
    match path {
        Some(path) => std::env::split_paths(path).map(|d| d.join(name)).find(|p| p.is_file()),
        None => {
            std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(name)).find(|p| p.is_file()))
        }
    }
}

impl Service {
    pub fn new(url: impl Fn() -> String + Send + Sync + 'static) -> Self {
        Self {
            url: Box::new(url),
            life: Mutex::default(),
            probes: Default::default(),
            start: Default::default(),
            dispatch: Default::default(),
            path: None,
            folder: None,
        }
    }

    /// Tests: a private `PATH` and folder.
    pub fn isolated(mut self, path: impl Into<std::ffi::OsString>, folder: PathBuf) -> Self {
        self.path = Some(path.into());
        self.folder = Some(folder);
        self
    }

    /// Core's own folder for the service, inside Nexus's home (never the checkout).
    fn directory(&self) -> Result<PathBuf, String> {
        match &self.folder {
            Some(folder) => Ok(folder.clone()),
            None => Ok(crate::home().map_err(|e| e.0)?.join("search")),
        }
    }

    fn runtime(&self) -> Option<&'static str> {
        ["container", "docker"].into_iter().find(|n| which(n, self.path.as_ref()).is_some())
    }

    async fn run(&self, args: &[&str], timeout: Duration) -> Result<Step, String> {
        let [program, rest @ ..] = args else { return Err("no command".into()) };
        let program = which(program, self.path.as_ref()).unwrap_or_else(|| PathBuf::from(program));
        let mut command = Command::new(program);
        command.args(rest).stdin(std::process::Stdio::null()).kill_on_drop(true);
        let output = tokio::time::timeout(timeout, command.output())
            .await
            .map_err(|_| format!("Command '{}' timed out after {} seconds", args.join(" "), timeout.as_secs()))?
            .map_err(|e| e.to_string())?;
        Ok(Step {
            ok: output.status.success(),
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// `kind` is Apple container, Docker or null; `state` is ready, stopped or missing.
    pub async fn runtime_status(&self) -> Value {
        let Some(kind) = self.runtime() else {
            return json!({"kind": null, "state": "missing", "detail": "neither Apple container nor Docker is installed"});
        };
        let row = |state: &str, detail: String| json!({"kind": kind, "state": state, "detail": detail});
        let (args, name, stopped): (&[&str], &str, &str) = if kind == "container" {
            (
                &["container", "system", "status"],
                "Apple container",
                "Apple container is installed but its service is not running; Nexus starts it when the service starts",
            )
        } else {
            (
                &["docker", "info"],
                "Docker",
                "Docker is installed but its daemon is not running; start Docker Desktop (or the Docker service) and try again",
            )
        };
        match self.run(args, Duration::from_secs(15)).await {
            Err(e) => row("stopped", format!("{name} is not usable: {e}")),
            Ok(step) if step.ok => row("ready", name.to_owned()),
            Ok(_) => row("stopped", stopped.to_owned()),
        }
    }

    pub async fn forget_probes(&self) {
        self.probes.lock().await.clear();
    }

    async fn probed(&self, key: &str, probe: impl Future<Output = Value>) -> Value {
        let mut probes = self.probes.lock().await;
        if let Some((at, value)) = probes.get(key)
            && at.elapsed() < PROBE_TTL
        {
            return value.clone();
        }
        let value = probe.await;
        probes.insert(key.to_owned(), (Instant::now(), value.clone()));
        value
    }

    async fn exists(&self, kind: &str) -> bool {
        let timeout = Duration::from_secs(30);
        let Ok(name) = self.directory().map(|folder| container_name(&folder)) else { return false };
        if kind == "container" {
            let step = self.run(&["container", "inspect", &name], timeout).await;
            return step.is_ok_and(|s| !matches!(s.stdout.trim(), "" | "[]"));
        }
        self.run(&["docker", "container", "inspect", &name], timeout).await.is_ok_and(|s| s.ok)
    }

    /// `state`: running, starting, stopped (set up, not answering), absent (never set up), or unavailable.
    /// `detail` explains an unavailable service or a failed start. This never starts or launches anything.
    pub async fn status(&self, url: &str) -> Value {
        let kind = self.runtime();
        let local = is_local(url);
        let port = host_port(url).1;
        let mut info = None;
        let mut exists = false;
        if let Some(kind) = kind
            && local
            && port.is_some()
        {
            let found = self.probed("runtime", self.runtime_status()).await;
            if kind != "docker" || found["state"] == "ready" {
                let answer = self.probed(&format!("exists:{kind}"), async { json!(self.exists(kind).await) }).await;
                exists = answer == true;
            }
            info = Some(found);
        }
        let row = |state: &str, kind: Option<&str>, detail: Value| json!({"state": state, "url": url, "runtime": kind, "detail": detail});
        if self.probed(&format!("answers:{url}"), async { json!(answers(url).await) }).await == true {
            *locked(&self.life) = Life::default();
            return row("running", None, Value::Null);
        }
        if !local {
            return row(
                "unavailable",
                None,
                json!("[web] search_url is not a local address; Nexus can only start the local service"),
            );
        }
        if port.is_none() {
            return row(
                "unavailable",
                None,
                json!("[web] search_url needs an explicit loopback port (for example http://127.0.0.1:18765/search)"),
            );
        }
        let Some(kind) = kind else {
            return row("unavailable", None, json!("neither Apple container nor Docker is installed"));
        };
        let info = match info {
            Some(info) => info,
            None => self.probed("runtime", self.runtime_status()).await,
        };
        if kind == "docker" && info["state"] != "ready" {
            return row("unavailable", Some(kind), info["detail"].clone());
        }
        let mut found = row(if exists { "stopped" } else { "absent" }, Some(kind), Value::Null);
        let life = locked(&self.life);
        if life.starting {
            found["state"] = json!("starting");
            found["detail"] = json!(life.step.clone().unwrap_or_else(|| "starting".into()));
        } else if let Some(error) = &life.error {
            found["detail"] = json!(error);
        }
        found
    }

    pub async fn current(&self) -> Value {
        self.status(&(self.url)()).await
    }

    /// The contract the clients read: the shared runtime and one row per managed service (search only).
    pub async fn services(&self) -> Value {
        let info = self.probed("runtime", self.runtime_status()).await;
        let row = self.service_row(None).await;
        json!({"runtime": info, "services": [row]})
    }

    pub async fn service_row(&self, found: Option<Value>) -> Value {
        let found = match found {
            Some(found) => found,
            None => self.current().await,
        };
        json!({"id": SERVICE_ID, "label": LABEL, "state": found["state"], "url": found["url"], "detail": found["detail"]})
    }

    async fn clear_start(&self, error: Option<String>) {
        self.forget_probes().await; // a start changed the runtime or the container
        *locked(&self.life) = Life { starting: false, step: None, error };
    }

    async fn set_starting(&self, step: &str) {
        self.forget_probes().await;
        *locked(&self.life) = Life { starting: true, step: Some(step.into()), error: None };
    }

    fn set_step(&self, step: &str) {
        locked(&self.life).step = Some(step.into());
    }

    /// Start the local service in the background when Core runs; return at once. A non-local `[web] search_url` is
    /// the user's own server, so nothing is launched.
    pub fn startup(self: &Arc<Self>) {
        if !is_local(&(self.url)()) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.start_async().await {
                tracing::warn!("web search could not be started: {e}");
            }
        });
    }

    /// Begin starting the service and return at once with state `starting` (or the current state). Fails when the
    /// service cannot be started here at all.
    pub async fn start_async(self: &Arc<Self>) -> Result<Value, String> {
        let _one = self.dispatch.lock().await;
        self.forget_probes().await; // decide on fresh probes, not a poll's
        let mut current = self.current().await;
        match current["state"].as_str() {
            Some("running" | "starting") => return Ok(current),
            Some("unavailable") => return Err(current["detail"].as_str().unwrap_or_default().to_owned()),
            _ => {}
        }
        self.set_starting("starting").await;
        let this = self.clone();
        tokio::spawn(async move {
            let _one = this.start.lock().await;
            let latest = this.current().await;
            let result = match latest["state"].as_str() {
                Some("running") => Ok(()),
                Some("unavailable") => Err(latest["detail"].as_str().unwrap_or_default().to_owned()),
                _ => this.run_start(&latest).await,
            };
            match result {
                Ok(()) => this.clear_start(None).await,
                Err(message) => {
                    let message: String = message.chars().take(300).collect();
                    tracing::warn!("web search could not be started: {message}");
                    this.clear_start(Some(message)).await;
                }
            }
        });
        current["state"] = json!("starting");
        current["detail"] = json!("starting");
        Ok(current)
    }

    /// Start the service and wait for it to answer (the blocking call).
    pub async fn start(&self) -> Result<Value, String> {
        let deadline = Instant::now() + 2 * START_WAIT;
        while Instant::now() < deadline {
            {
                let _one = self.start.lock().await;
                self.forget_probes().await;
                let current = self.current().await;
                match current["state"].as_str() {
                    Some("running") => return Ok(current),
                    Some("unavailable") => return Err(current["detail"].as_str().unwrap_or_default().to_owned()),
                    Some("starting") => {}
                    _ => {
                        self.set_starting("starting").await;
                        return match self.run_start(&current).await {
                            Ok(()) => {
                                self.clear_start(None).await;
                                Ok(self.current().await)
                            }
                            Err(message) => {
                                self.clear_start(Some(message.chars().take(300).collect())).await;
                                Err(message)
                            }
                        };
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(locked(&self.life)
            .error
            .clone()
            .unwrap_or_else(|| "the search service is still starting; check `nexus search status`".into()))
    }

    async fn run_start(&self, current: &Value) -> Result<(), String> {
        let url = current["url"].as_str().unwrap_or_default();
        if get_probe(url).await.is_some_and(|p| p.0 == 403) {
            return Err(format!(
                "A service at {url} returned HTTP 403 for a JSON search. An existing SearXNG may have JSON disabled \
                 or a limiter enabled. Enable json in its search.formats and check its limiter, then restart that \
                 service; or stop it before starting Nexus search. Nexus will not replace it."
            ));
        }
        self.launch(current["runtime"].as_str().unwrap_or_default()).await?;
        let deadline = Instant::now() + START_WAIT;
        while Instant::now() < deadline {
            if answers(url).await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let detail = self.last_log().await.map(|d| format!(" (last log line: {d})")).unwrap_or_default();
        Err(format!("started, but nothing answers yet; SearXNG can take a few more seconds{detail}"))
    }

    async fn last_log(&self) -> Option<String> {
        let name = container_name(&self.directory().ok()?);
        let args: &[&str] = match self.runtime()? {
            "container" => &["container", "logs", &name],
            _ => &["docker", "logs", "--tail", "20", &name],
        };
        let step = self.run(args, Duration::from_secs(10)).await.ok()?;
        let text = step.stdout + &step.stderr;
        Some(text.trim().lines().last()?.chars().take(200).collect())
    }

    /// Create the service folder and write the packaged settings on first use; keep later user edits.
    fn ensure_config(&self) -> Result<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;
        let folder = self.directory()?;
        let searxng = folder.join("searxng");
        std::fs::create_dir_all(&searxng).map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700));
        let target = searxng.join("settings.yml");
        if !target.exists() {
            std::fs::write(&target, SETTINGS).map_err(|e| e.to_string())?;
        }
        Ok(folder)
    }

    fn env_value(env: &str, key: &str) -> Option<String> {
        env.lines().filter_map(|l| l.strip_prefix(key)).map(str::trim).find(|v| !v.is_empty()).map(str::to_owned)
    }

    fn secret(folder: &Path) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let env = folder.join(".env");
        let previous =
            if env.exists() { std::fs::read_to_string(&env).map_err(|e| e.to_string())? } else { String::new() };
        if Self::env_value(&previous, "SEARXNG_SECRET=").is_none() {
            let newline = if previous.is_empty() || previous.ends_with('\n') { "" } else { "\n" };
            let text = format!("{previous}{newline}SEARXNG_SECRET={}\n", nx_base::ids::token_hex(32));
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&env)
                .map_err(|e| e.to_string())?;
            file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600));
        Ok(())
    }

    /// A container keeps the mount path and published port it was created with; either may have changed since.
    async fn stale(&self, kind: &str, folder: &Path, port: u16) -> bool {
        let name = container_name(folder);
        let args: &[&str] = match kind {
            "container" => &["container", "inspect", &name],
            _ => &["docker", "container", "inspect", &name],
        };
        let Ok(step) = self.run(args, Duration::from_secs(30)).await else { return false };
        let Ok(data) = serde_json::from_str::<Value>(&step.stdout) else { return false };
        let data = &data[0];
        let (mounts, source, ok_port) = if kind == "container" {
            let configuration = &data["configuration"];
            let ok = configuration["publishedPorts"].as_array().is_none_or(|ports| {
                ports.iter().any(|p| p["hostPort"] == port && p["containerPort"] == CONTAINER_PORT)
            });
            (&configuration["mounts"], "source", ok)
        } else {
            let bindings = &data["HostConfig"]["PortBindings"];
            let ok = bindings.is_null()
                || bindings[format!("{CONTAINER_PORT}/tcp")]
                    .as_array()
                    .is_some_and(|b| b.iter().any(|b| b["HostPort"].as_str() == Some(port.to_string().as_str())));
            (&data["Mounts"], "Source", ok)
        };
        if data.is_null() || (kind == "container" && !mounts.is_array()) {
            return false;
        }
        let wanted = folder.join("searxng").display().to_string();
        let mounted = mounts.as_array().is_some_and(|m| m.iter().any(|m| m[source] == wanted.as_str()));
        !mounted || !ok_port
    }

    async fn launch(&self, kind: &str) -> Result<(), String> {
        let folder = self.ensure_config()?;
        let name = container_name(&folder);
        Self::secret(&folder)?;
        let env = std::fs::read_to_string(folder.join(".env")).map_err(|e| e.to_string())?;
        let image = Self::env_value(&env, "SEARXNG_IMAGE=").unwrap_or_else(|| DEFAULT_IMAGE.into());
        let port =
            host_port(&(self.url)()).1.ok_or_else(|| "[web] search_url needs an explicit loopback port".to_owned())?;
        let fail = |step: &Step| {
            let text = if step.stderr.is_empty() { &step.stdout } else { &step.stderr };
            let last = text.trim().lines().last().map(str::to_owned);
            last.unwrap_or_else(|| format!("exit {}", step.code)).chars().take(300).collect::<String>()
        };
        let check = |step: Step| if step.ok { Ok(()) } else { Err(fail(&step)) };
        let short = Duration::from_secs(15);
        let medium = Duration::from_secs(60);
        if kind == "container" {
            if !self.run(&["container", "system", "status"], short).await?.ok {
                self.set_step("starting Apple container");
                check(self.run(&["container", "system", "start", "--enable-kernel-install"], COMMAND_TIMEOUT).await?)?;
            }
        } else if !self.run(&["docker", "info"], short).await?.ok {
            return Err("Docker is installed but its daemon is not running; start Docker Desktop (or the Docker \
                        service) and try again"
                .into());
        }
        // Inspection can fail while the container system is stopped. Check again once it is running.
        let mut exists = self.exists(kind).await;
        if exists && self.stale(kind, &folder, port).await {
            self.set_step("replacing the container (its configuration moved)");
            let args: &[&str] = match kind {
                "container" => &["container", "delete", "--force", &name],
                _ => &["docker", "rm", "--force", &name],
            };
            check(self.run(args, medium).await?)?;
            exists = false;
        }
        if exists {
            self.set_step("starting the container");
            return check(self.run(&[kind, "start", &name], COMMAND_TIMEOUT).await?);
        }
        let present = self.run(&[kind, "image", "inspect", &image], Duration::from_secs(30)).await.is_ok_and(|s| s.ok);
        if !present {
            self.set_step("downloading the SearXNG image (first start)");
            let pull: &[&str] = match kind {
                "container" => &["container", "image", "pull", &image],
                _ => &["docker", "pull", &image],
            };
            check(self.run(pull, PULL_TIMEOUT).await?)?;
        }
        self.set_step("starting the container");
        let publish = format!("127.0.0.1:{port}:{CONTAINER_PORT}");
        let env_file = folder.join(".env").display().to_string();
        let base = format!("SEARXNG_BASE_URL=http://127.0.0.1:{port}/");
        let volume = format!("{}:/etc/searxng", folder.join("searxng").display());
        let mut args = vec![kind, "run", "--detach", "--name", &name, "--publish", &publish];
        args.extend(["--env-file", &env_file, "--env", &base, "--volume", &volume]);
        if kind == "docker" {
            args.extend(["--restart", "unless-stopped"]);
        }
        args.push(&image);
        check(self.run(&args, COMMAND_TIMEOUT).await?)
    }
}
