//! The Core-owned phone PWA host (`pwa_host.py`). With `pwa.enabled` on, Core builds the Rune PWA bundle when
//! stale and supervises the `nexus-nsh` static host on loopback, reached from a phone through `tailscale serve`.
//! One task owns the children; turning the setting off cancels it, and it cleans up before the call returns.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use nx_types::{EventSink, Publish};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const DEFAULT_PORT: u16 = 4830;
const MAX_QUICK_RESTARTS: u32 = 3;
const STABLE_AFTER: Duration = Duration::from_secs(30);
const LOG_TAIL_BYTES: u64 = 4000;
const MISSING_BUNDLE: &str = "The PWA bundle isn't installed. Build it from a Nexus checkout with \
    `nexus pwa build`, or use a release that includes the Rune web client.";
const NO_NODE: &str = "Node.js 22 or newer is required for the phone PWA; install it from https://nodejs.org/.";

/// What the host runs; tests replace the programs.
#[derive(Clone, Default)]
pub struct Programs {
    /// The checkout with `nexus-rune` and `nexus-nsh`; found when unset.
    pub root: Option<PathBuf>,
    pub node: Option<PathBuf>,
    /// `Some(None)` means no Tailscale.
    pub tailscale: Option<Option<PathBuf>>,
    pub port: Option<u16>,
    pub build_command: Option<Vec<String>>,
}

#[derive(Clone, PartialEq)]
struct Status {
    state: &'static str,
    url: Option<String>,
    error: Option<String>,
    note: Option<String>,
}

struct Shared {
    status: Mutex<Status>,
    events: Arc<dyn EventSink>,
    programs: Programs,
    port: u16,
}

struct Running {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

pub struct PwaHost {
    shared: Arc<Shared>,
    running: tokio::sync::Mutex<Option<Running>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn tailscale_cli() -> Option<PathBuf> {
    if let Some(named) = std::env::var_os("NEXUS_TAILSCALE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(named)).filter(|p| executable(p));
    }
    let on_path = std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join("tailscale")).find(|p| executable(p)));
    on_path.or_else(|| {
        ["/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/Applications/Tailscale.app/Contents/MacOS/tailscale"]
            .map(PathBuf::from)
            .into_iter()
            .find(|p| executable(p))
    })
}

fn repo_root() -> Option<PathBuf> {
    let named = std::env::var("NEXUS_PWA_ROOT").ok().filter(|v| !v.is_empty());
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    named
        .map(|v| nx_base::paths::expand_user(&v))
        .into_iter()
        .chain(exe.iter().flat_map(|p| p.ancestors().map(Path::to_path_buf)))
        .chain(checkout.ancestors().map(Path::to_path_buf))
        .chain(std::env::current_dir().ok())
        .find(|c| c.join("nexus-nsh/scripts/serve.mjs").is_file() && c.join("nexus-rune").is_dir())
}

fn newest(path: &Path) -> SystemTime {
    let Ok(meta) = std::fs::metadata(path) else { return SystemTime::UNIX_EPOCH };
    if !meta.is_dir() {
        return meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    }
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| newest(&entry.path()))
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The same mtime check as `scripts/nexus`'s `rune_pwa_fresh`.
fn fresh(root: &Path) -> bool {
    let rune = root.join("nexus-rune");
    let index = rune.join("dist-pwa/index.html");
    if !index.is_file() || !rune.join("dist-pwa/sw.js").is_file() {
        return false;
    }
    let built = newest(&index);
    ["src", "icons", "scripts", "Cargo.toml", "Cargo.lock"]
        .iter()
        .map(|name| rune.join(name))
        .chain([root.join("interface/manifest.toml")])
        .all(|input| newest(&input) <= built)
}

fn log_file(name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    let logs = nx_base::paths::home().map_err(|e| std::io::Error::other(e.to_string()))?.join("logs");
    std::fs::create_dir_all(&logs)?;
    let path = logs.join(name);
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    Ok((path, file))
}

/// The last line of a log, for an error message.
fn last_line(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(LOG_TAIL_BYTES)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        Ok(tail)
    };
    let tail = read().unwrap_or_default();
    String::from_utf8_lossy(&tail).trim().lines().last().unwrap_or_default().to_owned()
}

/// A child in its own process group, logging to `log`.
fn spawn(command: &[String], cwd: &Path, log: std::fs::File) -> std::io::Result<Child> {
    let (program, args) = command.split_first().ok_or_else(|| std::io::Error::other("empty command"))?;
    Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
}

fn signal_group(pid: Option<u32>, signal: i32) {
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: signals the process group this host created; a missing group is an error it ignores.
        unsafe { libc::killpg(pid, signal) };
    }
}

async fn terminate(mut child: Child) {
    let pid = child.id();
    signal_group(pid, libc::SIGTERM);
    if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
        signal_group(pid, libc::SIGKILL);
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    }
}

async fn output(cli: &Path, args: &[&str], seconds: u64) -> Option<Vec<u8>> {
    let run = Command::new(cli).args(args).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(seconds), run).await.ok()?.ok()?;
    out.status.success().then_some(out.stdout)
}

impl Shared {
    fn row(&self) -> Value {
        let status = locked(&self.status).clone();
        json!({"id": "pwa", "label": "Phone app (PWA)", "state": status.state, "url": status.url,
               "error": status.error, "note": status.note})
    }

    fn set(&self, state: &'static str, url: Option<&str>, error: Option<String>, note: Option<&str>) {
        let status = Status { state, url: url.map(str::to_owned), error, note: note.map(str::to_owned) };
        {
            let mut current = locked(&self.status);
            if *current == status {
                return;
            }
            *current = status;
        }
        let live = Publish { durable: false, ..Publish::default() };
        if let Err(error) = self.events.publish("pwa.changed", self.row(), live) {
            tracing::warn!("publishing pwa.changed failed: {}", error.message());
        }
    }

    fn fail(&self, error: impl Into<String>) {
        self.set("failed", None, Some(error.into()), None);
    }

    /// Build when stale, then keep the static host running until cancelled or it keeps stopping.
    async fn run(&self, cancel: CancellationToken, ready: oneshot::Sender<()>) {
        let mut ready = Some(ready);
        let mut tailnet = None;
        self.supervise(&cancel, &mut ready, &mut tailnet).await;
        if let Some((cli, _)) = tailnet {
            output(&cli, &["serve", "--https=8443", "off"], 20).await;
        }
    }

    async fn supervise(
        &self,
        cancel: &CancellationToken,
        ready: &mut Option<oneshot::Sender<()>>,
        tailnet: &mut Option<(PathBuf, String)>,
    ) {
        let root = self.programs.root.clone().or_else(repo_root);
        let Some(root) = root.filter(|root| root.join("nexus-nsh/scripts/serve.mjs").is_file()) else {
            return self.fail(MISSING_BUNDLE);
        };
        if !fresh(&root) {
            let command = self.programs.build_command.clone().unwrap_or_else(|| {
                let script = root.join("scripts/nexus").to_string_lossy().into_owned();
                vec![script, "pwa".into(), "build".into()]
            });
            if !command.first().is_some_and(|program| Path::new(program).exists()) {
                return self.fail(MISSING_BUNDLE);
            }
            self.set("building", None, None, Some("Building the PWA bundle…"));
            let spawned = log_file("pwa-build.log").and_then(|(path, log)| Ok((spawn(&command, &root, log)?, path)));
            let (mut child, log) = match spawned {
                Ok(spawned) => spawned,
                Err(error) => return self.fail(format!("The PWA bundle could not be built: {error}")),
            };
            // The build outlives the request that turned the setting on.
            let _ = ready.take().map(|ready| ready.send(()));
            let status = tokio::select! {
                status = child.wait() => status,
                () = cancel.cancelled() => return terminate(child).await,
            };
            let code = status.ok().and_then(|status| status.code()).unwrap_or(-1);
            if code != 0 {
                let mut detail = format!("The PWA bundle could not be built (exit {code}); see {}", log.display());
                let tail = last_line(&log);
                if !tail.is_empty() {
                    detail = format!("{detail}: {}", tail.chars().take(300).collect::<String>());
                }
                return self.fail(detail);
            }
            if !fresh(&root) {
                return self.fail("The PWA build finished but the bundle is incomplete.");
            }
        }
        let node = |programs: &Programs| programs.node.clone();
        let found = match node(&self.programs) {
            Some(node) => Some(node),
            None => tokio::task::spawn_blocking(crate::web::node_path).await.ok().flatten(),
        };
        let Some(node) = found else { return self.fail(NO_NODE) };

        let mut url = format!("http://127.0.0.1:{}", self.port);
        let mut note = None;
        match self.programs.tailscale.clone().unwrap_or_else(tailscale_cli) {
            None => note = Some("Tailscale isn't available; serving on loopback only."),
            Some(cli) => {
                let name = output(&cli, &["status", "--json"], 10)
                    .await
                    .and_then(|out| serde_json::from_slice::<Value>(&out).ok())
                    .and_then(|status| status["Self"]["DNSName"].as_str().map(|n| n.trim_end_matches('.').to_owned()))
                    .filter(|name| !name.is_empty());
                match name {
                    None => note = Some("Tailscale is installed but not signed in; serving on loopback only."),
                    Some(name) => {
                        let target = url.clone();
                        if output(&cli, &["serve", "--bg", "--https=8443", &target], 20).await.is_some() {
                            url = format!("https://{name}:8443");
                            *tailnet = Some((cli, name));
                        } else {
                            note = Some("Tailscale serve failed; serving on loopback only.");
                        }
                    }
                }
            }
        }

        let path = |p: PathBuf| p.to_string_lossy().into_owned();
        let mut command = vec![
            path(node),
            path(root.join("nexus-nsh/scripts/serve.mjs")),
            "--pwa".into(),
            "--port".into(),
            self.port.to_string(),
            "--static".into(),
            path(root.join("nexus-rune/dist-pwa")),
        ];
        if let Some((_, name)) = tailnet.as_ref() {
            for host in [name.clone(), format!("{name}:8443")] {
                command.extend(["--allow-host".to_owned(), host]);
            }
        }
        self.set("starting", Some(&url), None, note);
        let mut quick_restarts = 0;
        loop {
            let spawned =
                log_file("pwa.log").and_then(|(log, file)| Ok((spawn(&command, &root.join("nexus-nsh"), file)?, log)));
            let (mut child, log) = match spawned {
                Ok(spawned) => spawned,
                Err(error) => return self.fail(format!("The PWA host could not start: {error}")),
            };
            self.set("running", Some(&url), None, note);
            let _ = ready.take().map(|ready| ready.send(()));
            let started = Instant::now();
            let status = tokio::select! {
                status = child.wait() => status,
                () = cancel.cancelled() => return terminate(child).await,
            };
            if started.elapsed() >= STABLE_AFTER {
                quick_restarts = 0;
            }
            let code = status.ok().and_then(|status| status.code()).unwrap_or(-1);
            if quick_restarts >= MAX_QUICK_RESTARTS {
                let detail = format!("The PWA host stopped repeatedly (exit {code}). {}", last_line(&log));
                return self.fail(detail.trim());
            }
            quick_restarts += 1;
            self.set("starting", Some(&url), None, Some("The PWA host stopped; restarting."));
            let delay = Duration::from_millis(200 * (1 << (quick_restarts - 1))).min(Duration::from_secs(2));
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = cancel.cancelled() => return,
            }
        }
    }
}

impl PwaHost {
    pub fn new(events: Arc<dyn EventSink>, programs: Programs) -> Self {
        let named = ["NEXUS_PWA_PORT", "NEXUS_RUNE_PWA_PORT"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()));
        let port = programs.port.or_else(|| named.and_then(|v| v.parse().ok())).unwrap_or(DEFAULT_PORT);
        let status = Mutex::new(Status { state: "off", url: None, error: None, note: None });
        Self { shared: Arc::new(Shared { status, events, programs, port }), running: Default::default() }
    }

    /// The `GET /api/services` row and the `pwa.changed` data.
    pub fn service_row(&self) -> Value {
        self.shared.row()
    }

    /// Follow the setting. Returns once the host is running, building or has failed.
    pub async fn apply(&self, enabled: bool) {
        let mut running = self.running.lock().await;
        if !enabled {
            if let Some(Running { cancel, task }) = running.take() {
                cancel.cancel();
                let _ = task.await;
            }
            self.shared.set("off", None, None, None);
            return;
        }
        if running.as_ref().is_some_and(|running| !running.task.is_finished()) {
            return;
        }
        let cancel = CancellationToken::new();
        let (ready, started) = oneshot::channel();
        let (shared, stop) = (self.shared.clone(), cancel.clone());
        let task = tokio::spawn(async move { shared.run(stop, ready).await });
        *running = Some(Running { cancel, task });
        // An error means the task ended first, having reported why.
        let _ = started.await;
    }

    pub async fn shutdown(&self) {
        self.apply(false).await;
    }
}
