//! Launch the browser Core drives: Nexus Browser, or an installed system browser as a fallback
//! (`browser_launcher.py`).
//!
//! Chrome for Testing still honours `--load-extension`; branded Chrome may not, so only a Nexus Browser reports
//! the extension as loaded. On a display host the browser is headed and its first window is created with
//! `Target.createTarget {background: true}` and then minimised, so launching it does not steal focus. On a
//! displayless host it runs `--headless=new` instead. Core reads `DevToolsActivePort`, enables focus emulation
//! for every page (CDP drops clicks and keys in a minimised window without it), and hands `BU_CDP_URL` to
//! browser-use, which then drives the browser over CDP.
//!
//! Display detection is deliberately simple: macOS has a display unless this is an SSH session; Linux needs
//! `DISPLAY` or `WAYLAND_DISPLAY`; Windows always has one.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::{Child, Command};

use crate::cdp::{self, Cdp, CdpClient, CdpError, lock};
use crate::engines::{self, Located};
use crate::install::{self, Dirs};
use crate::page::{AnimationPause, HitTest, Picker};
use crate::util::{token_hex, token_urlsafe};

pub const DEVTOOLS_TIMEOUT: Duration = Duration::from_secs(30);
pub const START_URL: &str = "about:blank";
pub const ENGINE_ENV: &str = "NEXUS_BROWSER_ENGINE";
pub const RUNE_BIN_ENV: &str = "NEXUS_RUNE_BIN";
pub const RUNE_PROBE: &str = "nexus-rune browser-window";
const RUNE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub const GATEWAY_PORT_FILE: &str = "NexusGatewayPort";
pub const ENGINE_PROFILE_LOCKED_EXIT: i32 = 101;

/// The browser could not be launched or attached.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchError(pub String);

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchError {}

fn env_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

pub fn has_display() -> bool {
    has_display_for(install::platform_name(), env_set)
}

/// The display rule for a platform, with `set` saying whether an environment variable is non-empty.
pub fn has_display_for(platform: &str, set: impl Fn(&str) -> bool) -> bool {
    match platform {
        "darwin" => !set("SSH_CONNECTION"),
        "win32" => true,
        _ => set("DISPLAY") || set("WAYLAND_DISPLAY"),
    }
}

pub fn headless() -> bool {
    !has_display()
}

/// The flags from the 62.1 spike; the binary itself is the command and added by the caller.
pub fn launch_args(profile: &Path, extension: Option<&Path>, headless: bool, theme: Option<&Path>) -> Vec<String> {
    let mut args = vec![format!("--user-data-dir={}", profile.display()), "--remote-debugging-port=0".to_owned()];
    args.extend(
        [
            "--no-first-run",
            "--no-default-browser-check",
            "--no-startup-window",
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--use-mock-keychain",
        ]
        .map(str::to_owned),
    );
    if let Some(extension) = extension {
        let loaded = match theme {
            Some(theme) => format!("{},{}", extension.display(), theme.display()),
            None => extension.display().to_string(),
        };
        args.push(format!("--load-extension={loaded}"));
        args.push(format!("--disable-extensions-except={loaded}"));
    }
    if install::platform_name() == "linux" && theme.is_some() {
        args.push("--class=NexusBrowser".into());
    }
    if headless {
        args.push("--headless=new".into());
        args.push("--window-size=1440,900".into());
    }
    args
}

pub fn extension_id(extension: &Path) -> Result<String, String> {
    let text = fs::read_to_string(extension.join("manifest.json")).map_err(|e| e.to_string())?;
    let manifest: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let identity = match manifest.get("key").and_then(Value::as_str).filter(|k| !k.is_empty()) {
        Some(key) => base64::engine::general_purpose::STANDARD.decode(key).map_err(|e| e.to_string())?,
        None => nx_types::resolve_path(extension).as_os_str().as_encoded_bytes().to_vec(),
    };
    Ok(Sha256::digest(identity)
        .iter()
        .take(16)
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|nibble| char::from(b'a' + nibble))
        .collect())
}

fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is writable for the length passed.
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

/// Merge the extension's mic grant before Chrome opens the profile. Blocking.
pub fn allow_extension_microphone(profile: &Path, extension: &Path) -> Result<(), LaunchError> {
    let lock_path = profile.join("SingletonLock");
    if fs::symlink_metadata(&lock_path).is_ok() {
        let unverified =
            || LaunchError("the browser profile lock cannot be verified; close the browser before launching".into());
        let target = fs::read_link(&lock_path).map_err(|_| unverified())?;
        let target = target.to_string_lossy();
        let (host, pid) = target.rsplit_once('-').ok_or_else(unverified)?;
        let pid: i32 = pid.parse().ok().filter(|p| *p > 0).ok_or_else(unverified)?;
        if host != host_name() {
            return Err(unverified());
        }
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return Err(LaunchError("the browser profile is locked; close the browser before launching".into()));
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            return Err(unverified());
        }
    }
    let merge = || -> Result<(), String> {
        let path = profile.join("Default/Preferences");
        let parent = path.parent().ok_or("no parent")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut preferences: Value = if path.exists() {
            serde_json::from_str(&fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?
        } else {
            json!({})
        };
        let mut at = &mut preferences;
        for key in ["profile", "content_settings", "exceptions", "media_stream_mic"] {
            at = at.as_object_mut().ok_or("preferences are not an object")?.entry(key).or_insert_with(|| json!({}));
        }
        let grant = format!("chrome-extension://{},*", extension_id(extension)?);
        at.as_object_mut().ok_or("preferences are not an object")?.insert(grant, json!({"setting": 1}));
        let text = nx_base::json::py_dumps(&preferences, &Default::default());
        nx_base::files::write_atomic(&path, text.as_bytes(), 0o600).map_err(|e| e.to_string())
    };
    merge().map_err(|e| LaunchError(format!("could not configure extension microphone permission: {e}")))
}

/// The CEF engine executable from `NEXUS_BROWSER_ENGINE`, else the installed release under `$PREFIX`.
pub fn engine_binary(dirs: &Dirs, raw: Option<&str>) -> Result<Option<PathBuf>, LaunchError> {
    let raw = raw.map(str::trim).unwrap_or_default();
    if raw.is_empty() {
        return Ok(dirs.installed_engine_binary(install::ENGINE_VERSION));
    }
    let path = nx_base::paths::expand_user(raw);
    if path.is_dir() && path.extension().is_some_and(|e| e == "app") {
        let macos = path.join("Contents/MacOS");
        if let Ok(info) = plist::Value::from_file(path.join("Contents/Info.plist"))
            && let Some(exe) =
                info.as_dictionary().and_then(|d| d.get("CFBundleExecutable")).and_then(plist::Value::as_string)
            && !exe.is_empty()
            && macos.join(exe).is_file()
        {
            return Ok(Some(macos.join(exe)));
        }
        let candidate = macos.join("nexus-browser-engine");
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
        return Err(LaunchError(format!("{ENGINE_ENV} app bundle has no engine executable in {}", macos.display())));
    }
    if path.is_file() {
        return Ok(Some(path));
    }
    Err(LaunchError(format!("{ENGINE_ENV} does not point to an existing engine binary or .app: {}", path.display())))
}

fn locate(dirs: &Dirs, engine: &'static str) -> Result<Option<Located>, LaunchError> {
    let nexus = |binary| Located { engine, name: "Nexus Browser".into(), binary, is_nexus: true };
    Ok(match engine {
        engines::CEF => engine_binary(dirs, std::env::var(ENGINE_ENV).ok().as_deref())?.map(nexus),
        engines::CHROME_FOR_TESTING => dirs.launch_binary(install::VERSION, None).map(nexus),
        _ => crate::discovery::find_browser(false).map(|(name, path)| Located {
            engine,
            name,
            binary: path,
            is_nexus: false,
        }),
    })
}

/// Say which explicit engine is missing and how to get it, without suggesting a fallback.
fn missing_engine(engine: &str) -> &'static str {
    match engine {
        engines::CEF => {
            "browser.engine is 'cef', but no Nexus Browser Engine (CEF) is installed; run \
             `nexus browser init --engine cef`, or set browser.engine = auto"
        }
        engines::CHROME_FOR_TESTING => {
            "browser.engine is 'chrome-for-testing', but Chrome for Testing is not installed; run \
             `nexus browser init --engine chrome-for-testing`, or set browser.engine = auto"
        }
        _ => {
            "browser.engine is 'system', but no Chrome, Chromium or Edge was found; install one from your OS, or set \
             browser.engine = auto"
        }
    }
}

/// `auto` when the `browser.engine` setting is unset or not a choice.
pub fn selected_engine(configured: &str) -> &'static str {
    engines::CHOICES.into_iter().find(|c| *c == configured).unwrap_or(engines::DEFAULT)
}

/// Find the selected engine, or name an explicit engine that is not installed. Blocking.
pub fn resolve_engine(dirs: &Dirs, configured: &str) -> Result<Located, LaunchError> {
    resolve_engine_with(configured, |engine| locate(dirs, engine))
}

/// The selection rule of [`resolve_engine`], with `find` saying which engines are installed.
pub fn resolve_engine_with(
    configured: &str,
    mut find: impl FnMut(&'static str) -> Result<Option<Located>, LaunchError>,
) -> Result<Located, LaunchError> {
    let selection = selected_engine(configured);
    let order: Vec<&'static str> =
        if selection == engines::AUTO { engines::AUTO_ORDER.to_vec() } else { vec![selection] };
    for engine in order {
        if let Some(found) = find(engine)? {
            return Ok(found);
        }
    }
    Err(LaunchError(if selection == engines::AUTO {
        "Nexus Browser is not installed and no system browser was found; run `nexus browser init` or open Settings > \
         Browser"
            .into()
    } else {
        missing_engine(selection).into()
    }))
}

/// The selected and resolved engines and whether the live viewer is available, for status surfaces.
pub fn engine_status(dirs: &Dirs, configured: &str) -> Value {
    let selected = selected_engine(configured);
    let label = if selected == engines::AUTO { engines::label(engines::CEF) } else { engines::label(selected) };
    // Python's `ENGINES.get(selected, ENGINES[CEF])`: `auto` has no entry of its own.
    let mut result = json!({"selected": selected, "resolved": null, "name": null, "label": label,
                            "live_viewer": false, "binary": null, "error": null});
    match resolve_engine(dirs, selected) {
        Err(error) => result["error"] = error.0.into(),
        Ok(found) => {
            result["resolved"] = found.engine.into();
            result["name"] = found.name.into();
            result["label"] = engines::label(found.engine).into();
            result["live_viewer"] = engines::live_viewer(found.engine).into();
            result["binary"] = found.binary.to_string_lossy().into_owned().into();
        }
    }
    result
}

pub fn log_path(dirs: &Dirs) -> PathBuf {
    dirs.home.join("logs/browser/chromium.log")
}

/// A process Core started: the only kind it ever signals. Dropping it kills the process.
pub struct Proc {
    pid: Option<u32>,
    child: Mutex<Child>,
}

impl Proc {
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        command.stdin(Stdio::null()).kill_on_drop(true);
        // Its own session: a terminal signal aimed at Core does not reach it.
        // SAFETY: `setsid` is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok(Self { pid: child.id(), child: Mutex::new(child) })
    }

    pub fn pid(&self) -> u32 {
        self.pid.unwrap_or(0)
    }

    /// Python's `returncode`: `None` while running, minus the signal number when killed.
    pub fn returncode(&self) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        match lock(&self.child).try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(status.code().unwrap_or_else(|| -status.signal().unwrap_or(0))),
            Err(_) => Some(-1),
        }
    }

    pub async fn wait(&self, timeout: Duration) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        loop {
            let code = self.returncode();
            if code.is_some() || Instant::now() >= deadline {
                return code;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Terminate, then kill after five seconds.
    pub async fn stop(&self) {
        if self.returncode().is_some() {
            return;
        }
        if let Some(pid) = self.pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 0) {
            // SAFETY: the child has not been reaped (checked above), so the pid is still ours.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        if self.wait(Duration::from_secs(5)).await.is_none() {
            let _ = lock(&self.child).start_kill(); // fails only when it has already exited
            self.wait(Duration::from_secs(5)).await;
        }
    }
}

/// What a [`Launched`] browser is made of.
pub struct LaunchedSpec {
    /// `None` only for a stand-in (tests).
    pub process: Option<Proc>,
    pub cdp: Arc<dyn Cdp>,
    pub port: u16,
    pub target: String,
    pub binary: PathBuf,
    pub name: String,
    pub extension: bool,
    pub window: String,
    pub headless: bool,
    pub cdp_token: Option<String>,
    pub is_engine: bool,
    pub control_socket: Option<PathBuf>,
    pub viewer_token: Option<String>,
    pub engine_version: Option<String>,
    /// Kept current by [`watch_viewers`]; without one the browser is watched from here on.
    pub viewers: Option<Arc<AtomicI64>>,
}

impl LaunchedSpec {
    pub fn new(cdp: Arc<dyn Cdp>) -> Self {
        Self {
            process: None,
            cdp,
            port: 0,
            target: String::new(),
            binary: PathBuf::new(),
            name: "Nexus Browser".into(),
            extension: false,
            window: "headless".into(),
            headless: true,
            cdp_token: None,
            is_engine: false,
            control_socket: None,
            viewer_token: None,
            engine_version: None,
            viewers: None,
        }
    }
}

/// No count is known yet.
const UNKNOWN_VIEWERS: i64 = -1;

/// The engine's viewer count from its events. Watch before asking for the count: an event may follow the answer
/// before the caller has read it.
fn watch_viewers(cdp: &dyn Cdp) -> Arc<AtomicI64> {
    let viewers = Arc::new(AtomicI64::new(UNKNOWN_VIEWERS));
    let count = viewers.clone();
    cdp.listeners().add(Arc::new(move |message| {
        if message["method"] == "NexusEngine.viewersChanged"
            && let Some(n) = message["params"]["count"].as_i64()
        {
            count.store(n, Ordering::Relaxed);
        }
    }));
    viewers
}

/// The Chromium process and the CDP connection Core keeps for window management.
pub struct Launched {
    process: Option<Proc>,
    closed: AtomicBool,
    pub cdp: Arc<dyn Cdp>,
    pub port: u16,
    target: Mutex<String>,
    pub binary: PathBuf,
    pub name: String,
    pub extension: bool,
    window: Mutex<String>,
    pub headless: bool,
    pub cdp_token: Option<String>,
    pub is_engine: bool,
    pub control_socket: Option<PathBuf>,
    pub viewer_token: Option<String>,
    pub engine_version: Option<String>,
    viewers: Arc<AtomicI64>,
    pub picker: OnceLock<Arc<Picker>>,
    pub(crate) hittest: OnceLock<Arc<HitTest>>,
    pub(crate) pauser: OnceLock<Arc<AnimationPause>>,
}

impl Launched {
    pub fn new(spec: LaunchedSpec) -> Arc<Self> {
        let viewers = spec.viewers.unwrap_or_else(|| watch_viewers(&*spec.cdp));
        Arc::new(Self {
            process: spec.process,
            closed: AtomicBool::new(false),
            cdp: spec.cdp,
            port: spec.port,
            target: Mutex::new(spec.target),
            binary: spec.binary,
            name: spec.name,
            extension: spec.extension,
            window: Mutex::new(spec.window),
            headless: spec.headless,
            cdp_token: spec.cdp_token,
            is_engine: spec.is_engine,
            control_socket: spec.control_socket,
            viewer_token: spec.viewer_token,
            engine_version: spec.engine_version,
            viewers,
            picker: OnceLock::new(),
            hittest: OnceLock::new(),
            pauser: OnceLock::new(),
        })
    }

    pub fn target(&self) -> String {
        lock(&self.target).clone()
    }
    pub fn set_target(&self, target: &str) {
        *lock(&self.target) = target.into();
    }
    pub fn window(&self) -> String {
        lock(&self.window).clone()
    }
    pub fn viewers(&self) -> i64 {
        self.viewers.load(Ordering::Relaxed).max(0)
    }
    pub fn set_viewers(&self, count: i64) {
        self.viewers.store(count, Ordering::Relaxed);
    }

    pub fn cdp_url(&self) -> String {
        match &self.cdp_token {
            Some(token) => format!("http://127.0.0.1:{}/devtools/{token}", self.port),
            None => format!("http://127.0.0.1:{}", self.port),
        }
    }

    pub fn alive(&self) -> bool {
        !self.closed.load(Ordering::Relaxed) && self.process.as_ref().is_none_or(|p| p.returncode().is_none())
    }

    async fn send(&self, method: &str, params: Value, millis: u64) -> Result<Value, CdpError> {
        self.cdp.send_to(method, params, None, Duration::from_millis(millis)).await
    }

    /// Set the window state. Chrome answers `Browser.setWindowBounds` for a state change only once the window
    /// reports it, which can take seconds (or longer when the app is in the background), so a late answer is
    /// checked against the window's real state instead of being an error.
    async fn bounds(&self, target: &str, state: &str) -> Result<(), CdpError> {
        let window = self.send("Browser.getWindowForTarget", json!({"targetId": target}), 6000).await?;
        let id = window["windowId"].clone();
        let params = json!({"windowId": id, "bounds": {"windowState": state}});
        match self.send("Browser.setWindowBounds", params, 2500).await {
            Ok(_) => return Ok(()),
            Err(CdpError::Timeout) => {}
            Err(error) => return Err(error),
        }
        for _ in 0..8 {
            let bounds = self.send("Browser.getWindowBounds", json!({"windowId": id}), 2000).await?;
            if bounds["bounds"]["windowState"] == state {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(CdpError::Failed(format!("the window did not become {state}")))
    }

    /// Restore and focus the window and bring `tab` (default: the startup page) forward.
    pub async fn show(&self, tab: Option<&str>) -> Result<(), CdpError> {
        if self.headless {
            return Ok(());
        }
        let mut target = tab.filter(|t| !t.is_empty()).map_or_else(|| self.target(), str::to_owned);
        match self.bounds(&target, "normal").await {
            Ok(()) => {}
            Err(CdpError::Failed(message)) => {
                // The page this show named (or the startup page) closed. Restore on any page still open.
                match self.live_page().await {
                    Some(fallback) if fallback != target => target = fallback,
                    _ => return Err(CdpError::Failed(message)),
                }
                self.bounds(&target, "normal").await?;
            }
            Err(error) => return Err(error),
        }
        // The window is restored; a late answer changes nothing.
        let _ = self.send("Target.activateTarget", json!({"targetId": target}), 4000).await;
        *lock(&self.window) = "normal".into();
        Ok(())
    }

    /// The first open page target, or `None` if the browser did not answer.
    async fn live_page(&self) -> Option<String> {
        let targets = self.send("Target.getTargets", json!({}), 3000).await.ok()?;
        targets["targetInfos"]
            .as_array()?
            .iter()
            .find(|i| i["type"] == "page")
            .and_then(|i| i["targetId"].as_str().map(str::to_owned))
    }

    /// Minimise the window.
    pub async fn hide(&self) -> Result<(), CdpError> {
        if self.headless {
            return Ok(());
        }
        self.bounds(&self.target(), "minimized").await?;
        *lock(&self.window) = "minimized".into();
        Ok(())
    }

    /// Evaluate `expression` in each page on Core's own connection (the agent overlay's hide/show; nothing of
    /// the agent's: no browser-use call, no focus change).
    pub async fn overlay(&self, targets: &[String], expression: &str) -> Result<(), CdpError> {
        let two = Duration::from_secs(2);
        for target in targets {
            let params = json!({"targetId": target, "flatten": true});
            let Ok(attached) = self.send("Target.attachToTarget", params, 2000).await else {
                continue; // the page is gone
            };
            let Some(session) = attached["sessionId"].as_str() else { continue };
            let params = json!({"expression": expression});
            let result = self.cdp.send_to("Runtime.evaluate", params, Some(session), two).await;
            let _ = self.send("Target.detachFromTarget", json!({"sessionId": session}), 2000).await;
            result?;
        }
        Ok(())
    }

    pub async fn close(&self) {
        if let Some(picker) = self.picker.get() {
            picker.close();
        }
        // Each step is best effort: the browser may already be gone.
        let _ = self.send("Browser.close", json!({}), 5000).await;
        // Let Chrome exit on its own so it flushes the profile (localStorage and friends).
        if let Some(process) = &self.process {
            process.wait(Duration::from_secs(10)).await;
        }
        self.cdp.close().await;
        if let Some(process) = &self.process {
            process.stop().await;
        }
        self.closed.store(true, Ordering::Relaxed);
        if let Some(socket) = &self.control_socket {
            let _ = fs::remove_file(socket);
        }
    }
}

/// Whether this `nexus-rune` really has `--browser-window` (an older build would open the full app).
pub async fn supports_browser_window(binary: &Path) -> bool {
    let mut command = Command::new(binary);
    command.args(["--browser-window", "--probe"]).stdin(Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(RUNE_PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output.status.success() && String::from_utf8_lossy(&output.stdout).contains(RUNE_PROBE),
        _ => false,
    }
}

/// Where `nexus-rune` may be: `NEXUS_RUNE_BIN`, the install prefix, then a checkout build.
pub fn rune_candidates() -> Vec<PathBuf> {
    let value = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."); // a checkout build
    rune_candidates_in(value(RUNE_BIN_ENV).as_deref(), value("PREFIX").as_deref(), &root)
}

/// [`rune_candidates`] for a given override, prefix and checkout root.
pub fn rune_candidates_in(explicit: Option<&str>, prefix: Option<&str>, root: &Path) -> Vec<PathBuf> {
    if let Some(path) = explicit {
        return vec![nx_base::paths::expand_user(path)];
    }
    let base = prefix.map_or_else(|| nx_base::paths::user_home().join(".local"), nx_base::paths::expand_user);
    vec![
        base.join("bin/nexus-rune"),
        root.join("nexus-rune/target/release/nexus-rune"),
        root.join("nexus-rune/target/debug/nexus-rune"),
    ]
}

/// Locate a `nexus-rune` that supports `--browser-window`; an explicit override is not replaced by another.
pub async fn find_rune_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    for path in candidates {
        if path.is_file() && supports_browser_window(path).await {
            return Some(path.clone());
        }
    }
    None
}

#[derive(Default)]
struct Window {
    process: Option<Arc<Proc>>,
    closed_by_user: bool,
}

/// Core-owned `nexus-rune --browser-window` process for TUI-only users (plan 67 §4.4).
#[derive(Default)]
pub struct BrowserWindow {
    state: Arc<Mutex<Window>>,
    /// Where to look for `nexus-rune` instead of [`rune_candidates`] (tests).
    pub candidates: OnceLock<Vec<PathBuf>>,
    /// Whether there is a display, instead of [`has_display`] (tests).
    pub display: OnceLock<bool>,
}

impl BrowserWindow {
    pub fn alive(&self) -> bool {
        lock(&self.state).process.as_ref().is_some_and(|p| p.returncode().is_none())
    }

    pub fn closed_by_user(&self) -> bool {
        lock(&self.state).closed_by_user
    }

    pub fn set_closed_by_user(&self, value: bool) {
        lock(&self.state).closed_by_user = value;
    }

    /// Start `nexus-rune --browser-window` if not already running and the binary is present.
    pub async fn open(&self, core_url: Option<&str>, core_token: Option<&str>, tab: Option<&str>) -> io::Result<bool> {
        if self.alive() {
            self.set_closed_by_user(false);
            return Ok(true);
        }
        if !self.display.get().copied().unwrap_or_else(has_display) {
            return Ok(false);
        }
        let candidates = self.candidates.get().cloned().unwrap_or_else(rune_candidates);
        let Some(binary) = find_rune_binary(&candidates).await else {
            tracing::debug!("a nexus-rune with --browser-window was not found; skipping browser window launch");
            return Ok(false);
        };
        self.set_closed_by_user(false);
        let mut command = Command::new(binary);
        command.arg("--browser-window").stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(url) = core_url.filter(|u| !u.is_empty()) {
            command.env("NEXUS_URL", url);
        }
        if let Some(token) = core_token.filter(|t| !t.is_empty()) {
            command.env("NEXUS_TOKEN", token);
        }
        command.env_remove("NEXUS_BROWSER_TAB");
        if let Some(tab) = tab.filter(|t| !t.is_empty()) {
            command.env("NEXUS_BROWSER_TAB", tab);
        }
        let process = Arc::new(Proc::spawn(command)?);
        lock(&self.state).process = Some(process.clone());
        self.watch(process);
        Ok(true)
    }

    /// A window that exits cleanly was closed by the user.
    fn watch(&self, process: Arc<Proc>) {
        let state = self.state.clone();
        tokio::spawn(async move {
            loop {
                let code = process.returncode();
                {
                    let mut window = lock(&state);
                    if !window.process.as_ref().is_some_and(|p| Arc::ptr_eq(p, &process)) {
                        return; // Core closed it
                    }
                    if let Some(code) = code {
                        window.process = None;
                        if code == 0 {
                            window.closed_by_user = true;
                        }
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }

    pub async fn close(&self, user_closed: bool) {
        let process = {
            let mut window = lock(&self.state);
            if user_closed {
                window.closed_by_user = true;
            }
            window.process.take()
        };
        if let Some(process) = process {
            process.stop().await;
        }
    }
}

async fn wait_devtools(profile: &Path, process: &Proc) -> Result<(u16, String), LaunchError> {
    let active = profile.join("DevToolsActivePort");
    let deadline = Instant::now() + DEVTOOLS_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(code) = process.returncode() {
            return Err(LaunchError(format!("the browser exited with code {code} before it was ready")));
        }
        let text = tokio::fs::read_to_string(&active).await.unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        if let [port, path, ..] = lines[..]
            && let Ok(port) = port.trim().parse::<u16>()
        {
            return Ok((port, format!("ws://127.0.0.1:{port}{}", path.trim())));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(LaunchError(format!("the browser did not open its debugging port within {}s", DEVTOOLS_TIMEOUT.as_secs())))
}

/// Parse `<profile>/NexusGatewayPort` -> `(port, ws_url)`, or `None` if not ready.
pub fn parse_gateway_port(path: &Path) -> Option<(u16, String)> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok().filter(|p| *p > 0)?;
    let ws = lines.next()?.trim();
    ws.starts_with('/').then(|| (port, format!("ws://127.0.0.1:{port}{ws}")))
}

async fn wait_gateway(profile: &Path, process: &Proc) -> Result<(u16, String), LaunchError> {
    let active = profile.join(GATEWAY_PORT_FILE);
    // With a profile it cannot decrypt, the engine runs in `<profiles>/profile-throwaway/pid-<pid>/` instead.
    let fallback = profile
        .parent()
        .unwrap_or(profile)
        .join(format!("profile-throwaway/pid-{}/{GATEWAY_PORT_FILE}", process.pid()));
    let deadline = Instant::now() + DEVTOOLS_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(code) = process.returncode() {
            return Err(LaunchError(if code == ENGINE_PROFILE_LOCKED_EXIT {
                "the browser profile is already in use by another process; close it before launching".into()
            } else {
                format!("the browser engine exited with code {code} before it was ready")
            }));
        }
        if let Some(parsed) = parse_gateway_port(&active).or_else(|| parse_gateway_port(&fallback)) {
            return Ok(parsed);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(LaunchError(format!(
        "the browser engine did not open its debugging port within {}s",
        DEVTOOLS_TIMEOUT.as_secs()
    )))
}

fn log_sink(log: &Path) -> io::Result<(Stdio, Stdio)> {
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent)?;
    }
    let sink = OpenOptions::new().create(true).append(true).open(log)?;
    Ok((sink.try_clone()?.into(), sink.into()))
}

fn spawn_browser(mut command: Command, log: &Path) -> Result<Proc, LaunchError> {
    let started = || -> io::Result<Proc> {
        let (out, err) = log_sink(log)?;
        command.stdout(out).stderr(err);
        Proc::spawn(command)
    };
    started().map_err(|e| LaunchError(format!("the browser could not be started: {e}")))
}

async fn create_page(cdp: &dyn Cdp) -> Result<String, CdpError> {
    cdp::enable_focus_on_new_pages(cdp).await?;
    let params = json!({"url": START_URL, "background": true});
    let created = cdp::send(cdp, "Target.createTarget", params).await?;
    created["targetId"].as_str().map(str::to_owned).ok_or_else(|| CdpError::Failed("'targetId'".into()))
}

async fn minimize(cdp: &dyn Cdp, target: &str) {
    // A window that will not minimise is still usable.
    if let Ok(window) = cdp::send(cdp, "Browser.getWindowForTarget", json!({"targetId": target})).await {
        let params = json!({"windowId": window["windowId"], "bounds": {"windowState": "minimized"}});
        let _ = cdp::send(cdp, "Browser.setWindowBounds", params).await;
    }
}

/// Start the CEF browser engine in gateway mode and attach Core's CDP client.
async fn launch_engine(
    dirs: &Dirs,
    binary: PathBuf,
    profile: &Path,
    log: &Path,
    with_viewer: bool,
) -> Result<Arc<Launched>, LaunchError> {
    let failed = |e: io::Error| LaunchError(format!("the browser engine could not be started: {e}"));
    fs::create_dir_all(profile).map_err(failed)?;
    let token = token_urlsafe(24);
    let _ = fs::remove_file(profile.join(GATEWAY_PORT_FILE)); // usually absent
    let mut command = Command::new(&binary);
    command.env_remove("NEXUS_BROWSER_PROFILE");
    command.env("NEXUS_BROWSER_CDP_TOKEN", &token);
    command.env("NEXUS_BROWSER_MOCK_KEYCHAIN", "1");
    command.arg("--profile").arg(profile);
    let (mut control_socket, mut viewer_token) = (None, None);
    if with_viewer {
        let run = dirs.home.join("run");
        nx_base::files::private_dir(&run).map_err(failed)?;
        let socket = run.join(format!("browser-{}.sock", token_hex(6)));
        let _ = fs::remove_file(&socket);
        let secret = token_urlsafe(24);
        command.env("NEXUS_BROWSER_VIEWER_TOKEN", &secret);
        command.arg("--socket").arg(&socket);
        (control_socket, viewer_token) = (Some(socket), Some(secret));
    } else {
        command.env_remove("NEXUS_BROWSER_VIEWER_TOKEN");
    }
    let process = spawn_browser(command, log)?;
    let attach = async {
        let (port, ws) = wait_gateway(profile, &process).await?;
        let failed = |e: CdpError| LaunchError(format!("the browser engine could not be attached: {e}"));
        let cdp: Arc<dyn Cdp> = CdpClient::connect(&ws, cdp::DEFAULT_TIMEOUT).await.map_err(failed)?;
        let picker = with_viewer.then(|| Picker::new(cdp.clone()));
        let target = create_page(&*cdp).await.map_err(failed)?;
        cdp::focus(&*cdp, &target).await;
        let mut engine_version = None;
        let viewers = watch_viewers(&*cdp);
        if with_viewer {
            let three = Duration::from_secs(3);
            // Older engines answer neither.
            if let Ok(info) = cdp.send_to("NexusEngine.getInfo", json!({}), None, three).await {
                engine_version = info["version"].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
            }
            if let Ok(reply) = cdp.send_to("NexusEngine.getViewers", json!({}), None, three).await {
                // An event is newer than this answer.
                let count = reply["count"].as_i64().unwrap_or(0);
                let _ = viewers.compare_exchange(UNKNOWN_VIEWERS, count, Ordering::Relaxed, Ordering::Relaxed);
            }
        }
        Ok::<_, LaunchError>((port, cdp, picker, target, engine_version, viewers))
    }
    .await;
    match attach {
        Err(error) => {
            process.stop().await;
            Err(error)
        }
        Ok((port, cdp, picker, target, engine_version, viewers)) => {
            let mut spec = LaunchedSpec::new(cdp);
            spec.process = Some(process);
            spec.port = port;
            spec.target = target;
            spec.binary = binary;
            spec.cdp_token = Some(token);
            spec.is_engine = true;
            spec.control_socket = control_socket;
            spec.viewer_token = viewer_token;
            spec.engine_version = engine_version;
            spec.viewers = Some(viewers);
            let launched = Launched::new(spec);
            if let Some(picker) = picker {
                let _ = launched.picker.set(picker);
            }
            Ok(launched)
        }
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, LaunchError> {
    tokio::task::spawn_blocking(work).await.map_err(|e| LaunchError(e.to_string()))
}

async fn attach_chrome(profile: &Path, process: &Proc) -> Result<(u16, Arc<dyn Cdp>, String), LaunchError> {
    let failed = |e: CdpError| LaunchError(format!("the browser could not be attached: {e}"));
    let (port, ws) = wait_devtools(profile, process).await?;
    let cdp: Arc<dyn Cdp> = CdpClient::connect(&ws, cdp::DEFAULT_TIMEOUT).await.map_err(failed)?;
    let target = create_page(&*cdp).await.map_err(failed)?;
    Ok((port, cdp, target))
}

/// Start the browser, create its first page in the background and minimise it unless `restore`.
pub async fn launch(
    dirs: &Dirs,
    engine: &str,
    restore: bool,
    extension_config: Option<Value>,
) -> Result<Arc<Launched>, LaunchError> {
    let (dirs, engine) = (dirs.clone(), engine.to_owned());
    let prepared = {
        let dirs = dirs.clone();
        blocking(move || -> Result<_, LaunchError> {
            let found = resolve_engine(&dirs, &engine)?;
            let profile = dirs.profile_dir();
            if found.engine == engines::CEF {
                return Ok((found, profile, None, None));
            }
            let failed = |e: io::Error| LaunchError(format!("the browser profile could not be prepared: {e}"));
            fs::create_dir_all(&profile).map_err(failed)?;
            let extension = dirs.ensure_extension();
            if let (Some(extension), Some(config)) = (&extension, &extension_config) {
                write_extension_config(extension, config).map_err(failed)?;
            }
            if found.is_nexus
                && let Some(extension) = &extension
            {
                allow_extension_microphone(&profile, extension)?;
            }
            let theme = (found.is_nexus && extension.is_some()).then(|| dirs.ensure_theme()).flatten();
            let _ = fs::remove_file(profile.join("DevToolsActivePort")); // usually absent
            Ok((found, profile, extension, theme))
        })
        .await??
    };
    let (found, profile, extension, theme) = prepared;
    if found.engine == engines::CEF {
        return launch_engine(&dirs, found.binary, &profile, &log_path(&dirs), true).await;
    }
    let heading = headless();
    let mut command = Command::new(&found.binary);
    command.args(launch_args(&profile, extension.as_deref(), heading, theme.as_deref()));
    let process = spawn_browser(command, &log_path(&dirs))?;
    match attach_chrome(&profile, &process).await {
        Err(error) => {
            process.stop().await;
            Err(error)
        }
        Ok((port, cdp, target)) => {
            let window = if heading {
                "headless"
            } else if restore {
                "normal"
            } else {
                "minimized"
            };
            if !heading && !restore {
                minimize(&*cdp, &target).await;
            }
            cdp::focus(&*cdp, &target).await;
            let mut spec = LaunchedSpec::new(cdp);
            spec.process = Some(process);
            spec.port = port;
            spec.target = target;
            spec.extension = found.is_nexus && extension.is_some();
            spec.binary = found.binary;
            spec.name = found.name;
            spec.window = window.into();
            spec.headless = heading;
            Ok(Launched::new(spec))
        }
    }
}

/// A separate headless browser on its own temporary profile, for phone device emulation.
///
/// It never loads the Nexus extension or the user's persistent profile, and its window is never shown.
pub async fn launch_phone(dirs: &Dirs, engine: &str) -> Result<(Arc<Launched>, PathBuf), LaunchError> {
    let (search, engine) = (dirs.clone(), engine.to_owned());
    let found = blocking(move || resolve_engine(&search, &engine)).await??;
    let profile = std::env::temp_dir().join(format!("nexus-phone-{}", token_hex(8)));
    let failed = |e: io::Error| LaunchError(format!("the phone browser could not be started: {e}"));
    nx_base::files::private_dir(&profile).map_err(failed)?;
    let log = log_path(dirs).with_file_name("phone.log");
    let launched = if found.engine == engines::CEF {
        launch_engine(dirs, found.binary, &profile, &log, false).await
    } else {
        let mut command = Command::new(&found.binary);
        command.args(launch_args(&profile, None, true, None));
        match spawn_browser(command, &log) {
            Err(error) => Err(error),
            Ok(process) => match attach_chrome(&profile, &process).await {
                Err(error) => {
                    process.stop().await;
                    Err(error)
                }
                Ok((port, cdp, target)) => {
                    cdp::focus(&*cdp, &target).await;
                    let mut spec = LaunchedSpec::new(cdp);
                    spec.process = Some(process);
                    spec.port = port;
                    spec.target = target;
                    spec.binary = found.binary;
                    spec.name = found.name;
                    Ok(Launched::new(spec))
                }
            },
        }
    };
    match launched {
        Ok(launched) => Ok((launched, profile)),
        Err(error) => {
            let _ = fs::remove_dir_all(&profile);
            Err(error)
        }
    }
}

/// `config.json` in the copied extension: Core's loopback URL and this launch's token (mode 0600).
pub fn write_extension_config(extension: &Path, config: &Value) -> io::Result<()> {
    let path = extension.join("config.json");
    let _ = fs::remove_file(&path); // absent on a fresh copy
    let mut file = nx_base::files::create_new(&path, 0o600)?;
    file.write_all(nx_base::json::py_dumps(config, &Default::default()).as_bytes())
}

/// Delete the persistent Nexus profile (the caller has stopped the browser first). Blocking.
pub fn clear_profile(dirs: &Dirs) {
    let _ = fs::remove_dir_all(dirs.profile_dir()); // may not exist
}
