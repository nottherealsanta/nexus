//! One browser and its own browser-use process (`BrowserProcess` in `browser.py`).
//!
//! `nexus` (Core launches Nexus Browser and browser-use attaches over CDP) or `user` (`--cli-mcp`, the user's
//! Chrome). Two browsers need two processes because overlapping calls in one browser-use process cross-talk
//! (spike 62). Each has its own lock, idle reaping, restart notice and tab ownership.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::future::BoxFuture;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedMutexGuard;

use crate::assets;
use crate::cdp::lock;
use crate::discovery::{self, BrowserSettings, PACKAGE};
use crate::install::{Dirs, platform_name};
use crate::launcher::{self, LaunchError, Launched};
use crate::mcp::{Connection, Connector, McpResult, ServerConfig};
use crate::snippets::*;
use crate::tools::*;
use crate::util::{hex, token_hex};

pub const OWN_FLAG: &str = "--mcp"; // own mode: Core launches the browser and browser-use attaches over CDP
pub const CHROME_FLAG: &str = "--cli-mcp"; // the user's Chrome when remote debugging is on
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(180); // the first start downloads the package
pub const CALL_TIMEOUT: Duration = Duration::from_secs(120);
pub const IDLE_SECONDS: f64 = 600.0; // a session's tabs close, and with no use anywhere the process quits, after this
pub const PHONE_IDLE_SECONDS: f64 = 600.0;
pub const SHOT_TIMEOUT: Duration = Duration::from_secs(5); // a preview that takes longer is a 503, not a wait
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);

pub const MINIMIZED_HINT: &str =
    "[Nexus: the browser window is minimized; call show_browser() if the user wants to see this page]";
pub const PAGE_SIZE_NOTICE: &str = "[Nexus notice: page size reset] the user started a comment, so the page's device \
                                    emulation was cleared; it now fills the real window.";
pub const DEVICE_RESET_NOTICE: &str = "[Nexus notice: device emulation reset] the visible Nexus browser always stays desktop, so the device metrics, \
     touch and safe-area overrides that call set were cleared. For phone layouts use new_phone_tab(url, \
     device=\"iphone\"|\"android\") in browser_exec: it opens the page in a separate hidden browser.";
pub const RESTART_NOTICE: &str = "[Nexus notice: browser restarted] browser-use was not running (it stopped, Nexus restarted, or the browser \
     setting changed), so this call started it again. Tabs and variables from earlier browser_exec calls are gone; \
     open the page again with new_tab(url).";
const SHARED: &str = "shared";

/// The command before the flag: `uvx --from <package> python <launcher>`.
pub fn default_command(launcher: &Path) -> Vec<String> {
    let script = launcher.to_string_lossy();
    ["uvx", "--from", PACKAGE, "python", &*script].map(str::to_owned).to_vec()
}

/// What the owner of the browsers (the runtime) provides.
pub trait BrowserHost: Send + Sync {
    /// `browser.*` events; `session` is `None` for events that belong to no session.
    fn publish(&self, kind: &str, data: Value, session: Option<&str>);
    /// The `browser.show_window` setting.
    fn show_window(&self) -> bool {
        false
    }
    /// Whether the session has a turn running.
    fn busy(&self, _session: &str) -> bool {
        false
    }
    /// Tell a session's timeline something happened to its tab.
    fn forward_notice(&self, _session: &str, _text: &str) {}
    fn title_of(&self, _session: &str) -> String {
        String::new()
    }
    /// `(Core URL, API token)` for the standalone browser window.
    fn core_env(&self) -> (String, String) {
        (String::new(), String::new())
    }
}

/// The machine the browsers run on. [`LocalMachine`] is the real one; tests stand in.
#[async_trait]
pub trait Machine: Send + Sync {
    fn dirs(&self) -> &Dirs;
    fn settings(&self) -> BrowserSettings;
    fn has_display(&self) -> bool {
        launcher::has_display()
    }
    fn find_uvx(&self) -> Option<String> {
        discovery::find_uvx()
    }
    async fn launch(&self, restore: bool, extension_config: Option<Value>) -> Result<Arc<Launched>, LaunchError>;
    async fn launch_phone(&self) -> Result<(Arc<Launched>, PathBuf), LaunchError>;
    async fn requirements(&self) -> Value;
    /// The running user browser's `(name, websocket URL)`, or why it cannot be reached.
    async fn user_browser_endpoint(&self) -> Result<(String, String), String>;
}

pub struct LocalMachine {
    pub dirs: Dirs,
    pub settings: Arc<dyn Fn() -> BrowserSettings + Send + Sync>,
}

#[async_trait]
impl Machine for LocalMachine {
    fn dirs(&self) -> &Dirs {
        &self.dirs
    }
    fn settings(&self) -> BrowserSettings {
        (self.settings)()
    }
    async fn launch(&self, restore: bool, extension_config: Option<Value>) -> Result<Arc<Launched>, LaunchError> {
        launcher::launch(&self.dirs, &self.settings().engine, restore, extension_config).await
    }
    async fn launch_phone(&self) -> Result<(Arc<Launched>, PathBuf), LaunchError> {
        launcher::launch_phone(&self.dirs, &self.settings().engine).await
    }
    async fn requirements(&self) -> Value {
        let (dirs, settings) = (self.dirs.clone(), self.settings());
        tokio::task::spawn_blocking(move || discovery::requirements(&dirs, &settings, false))
            .await
            .unwrap_or_else(|error| json!({"ok": false, "uvx": null, "problems": [error.to_string()]}))
    }
    async fn user_browser_endpoint(&self) -> Result<(String, String), String> {
        let settings = self.settings();
        tokio::task::spawn_blocking(move || discovery::user_browser_endpoint(&settings, &discovery::Host::local()))
            .await
            .map_err(|e| e.to_string())?
    }
}

/// What the service hangs on the Nexus browser.
pub(crate) trait Hooks: Send + Sync {
    /// Something the extension shows changed (tabs, a call began or ended).
    fn changed(&self);
    /// The browser went away: the extension token stops working.
    fn stopped(&self);
    /// Written into the extension at launch.
    fn extension_config(&self) -> Option<Value>;
    fn on_front(self: Arc<Self>, tab: Option<String>, session: Option<String>) -> BoxFuture<'static, ()>;
    fn on_stop(self: Arc<Self>) -> BoxFuture<'static, ()>;
}

/// Page targets now open: `(id, (title, url))` in the browser's order.
pub(crate) type Tabs = Vec<(String, (String, String))>;

pub(crate) fn find<'a>(tabs: &'a Tabs, id: &str) -> Option<&'a (String, String)> {
    tabs.iter().find(|(t, _)| t == id).map(|(_, v)| v)
}

/// Python's `dict.update`: known keys keep their place.
fn update(into: &mut Tabs, from: &Tabs) {
    for (id, value) in from {
        match into.iter_mut().find(|(t, _)| t == id) {
            Some(entry) => entry.1 = value.clone(),
            None => into.push((id.clone(), value.clone())),
        }
    }
}

struct PhoneBrowser {
    launched: Arc<Launched>,
    profile: PathBuf,
    daemon: String,
    last_used: f64,
}

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The knobs tests and development change.
pub struct Options {
    /// Empty: the real browser-use, with the launcher written to the Nexus home.
    pub command: Vec<String>,
    /// Added to browser-use's environment (dev/test: point `--cli-mcp` at a stand-in Chrome).
    pub extra_env: Vec<(String, String)>,
    /// `None`: check uvx and a browser only for the real command (not a test stand-in).
    pub check: Option<bool>,
    pub idle_seconds: f64,
    pub phone_idle_seconds: f64,
    /// How often the idle check runs.
    pub interval: Duration,
    pub clock: Clock,
    /// How long a tab preview may take.
    pub shot_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        let start = Instant::now();
        Self {
            command: Vec::new(),
            extra_env: Vec::new(),
            check: None,
            idle_seconds: IDLE_SECONDS,
            phone_idle_seconds: PHONE_IDLE_SECONDS,
            interval: Duration::from_secs(30),
            clock: Arc::new(move || start.elapsed().as_secs_f64()),
            shot_timeout: SHOT_TIMEOUT,
        }
    }
}

pub(crate) struct State {
    generation: String,
    connection: Option<Arc<dyn Connection>>,
    headed: bool,
    user_settings: Option<(String, String, String)>,
    /// Sessions whose process has run once in this daemon.
    started: HashSet<String>,
    /// session -> CDP targets it owns (opened by it, or taken over), in the order sessions first owned one.
    pub(crate) owned: Vec<(String, BTreeSet<String>)>,
    /// Targets a session opened: only these are closed when their owner ends.
    opened: HashSet<String>,
    /// target -> (title, url), as of the last look.
    pub(crate) info: Tabs,
    /// Targets that showed the minimised-window hint once.
    minimized_hinted: HashSet<String>,
    /// `chrome`: becomes `own` if `--cli-mcp` fell back to its own Chromium.
    kind: &'static str,
    chrome_failure: String,
    /// The browser Core started itself (nexus only).
    pub(crate) launched: Option<Arc<Launched>>,
    /// stopped | minimized | normal | headless
    pub(crate) window_state: String,
    /// The Nexus extension is loaded (Nexus Browser only).
    pub(crate) extension: bool,
    pub(crate) last_used: HashMap<String, f64>,
    last_any: f64,
    phone: Vec<(String, PhoneBrowser)>,
    /// session -> browser calls of it running now (the overlay says "working")
    pub(crate) active: HashMap<String, usize>,
    /// Targets with device emulation, as of the last look after a call.
    tracked: Vec<String>,
    reaper: Option<tokio::task::JoinHandle<()>>,
}

impl State {
    pub(crate) fn owner_of(&self, tab: &str) -> Option<String> {
        self.owned.iter().find(|(_, tabs)| tabs.contains(tab)).map(|(sid, _)| sid.clone())
    }

    fn tabs_of(&mut self, session: &str) -> &mut BTreeSet<String> {
        let at = match self.owned.iter().position(|(s, _)| s == session) {
            Some(at) => at,
            None => {
                self.owned.push((session.into(), BTreeSet::new()));
                self.owned.len() - 1
            }
        };
        &mut self.owned[at].1
    }

    pub(crate) fn owned_by(&self, session: &str) -> Vec<String> {
        self.owned.iter().find(|(s, _)| s == session).map(|(_, t)| t.iter().cloned().collect()).unwrap_or_default()
    }

    /// The most recently seen of these targets (the tab list's own order).
    pub(crate) fn newest<'a>(&self, tabs: impl IntoIterator<Item = &'a String>) -> Option<String> {
        let order = |tab: &str| self.info.iter().position(|(t, _)| t == tab).map_or(-1, |i| i as i64);
        let mut tabs: Vec<&String> = tabs.into_iter().collect();
        tabs.sort();
        // Python's `max` keeps the first of equals.
        tabs.into_iter().rev().max_by_key(|t| order(t)).cloned()
    }
}

/// What one of Core's look-arounds read.
#[derive(Default)]
struct Look {
    present: Option<Tabs>,
    extra: Vec<Value>,
    pinned: Vec<String>,
    actions: Vec<Value>,
}

struct LookFor {
    blocked: Option<Vec<String>>,
    pins: bool,
    pointer: bool,
    tracked: bool,
    activity: bool,
}

const PLAIN: LookFor = LookFor { blocked: None, pins: false, pointer: false, tracked: false, activity: false };

pub(crate) fn output(result: &McpResult) -> String {
    result.content.first().and_then(|b| b["text"].as_str()).unwrap_or_default().to_owned()
}

fn marked<'a>(text: &'a str, mark: &str) -> Option<&'a str> {
    text.lines().find_map(|line| line.strip_prefix(mark))
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

pub(crate) fn wall() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn pattern(cell: &'static OnceLock<Option<Regex>>, source: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(source).ok()).as_ref()
}

fn matches(cell: &'static OnceLock<Option<Regex>>, source: &str, text: &str) -> bool {
    pattern(cell, source).is_some_and(|r| r.is_match(text))
}

static SWITCH: OnceLock<Option<Regex>> = OnceLock::new();
static QUOTED: OnceLock<Option<Regex>> = OnceLock::new();
static PHONE_USE: OnceLock<Option<Regex>> = OnceLock::new();
static PHONE_CLOSE: OnceLock<Option<Regex>> = OnceLock::new();

/// Counts a session's running call; dropping it (also on cancellation) ends the count.
struct Active(Arc<BrowserProcess>, String);

impl Drop for Active {
    fn drop(&mut self) {
        let Active(process, session) = self;
        process.touch(session);
        {
            let mut state = process.state();
            let count = state.active.get(session).copied().unwrap_or(1).saturating_sub(1);
            if count == 0 {
                state.active.remove(session);
            } else {
                state.active.insert(session.clone(), count);
            }
        }
        process.changed();
    }
}

/// What has to happen after `browser_exec` ran, however it ended.
struct Aftermath {
    process: Arc<BrowserProcess>,
    conn: Arc<dyn Connection>,
    session: String,
    before: Option<Tabs>,
    code: String,
}

struct ExecTurn(Option<(Aftermath, OwnedMutexGuard<()>)>);

impl ExecTurn {
    /// Spawned, so that it finishes even if the caller is dropped while waiting.
    fn finish(&mut self) -> Option<tokio::task::JoinHandle<(Vec<Value>, HashSet<String>)>> {
        let (after, turn) = self.0.take()?;
        let handle = tokio::runtime::Handle::try_current().ok()?;
        Some(handle.spawn(async move {
            let result = after.process.clone().after_exec(after).await;
            drop(turn);
            result
        }))
    }
}

impl Drop for ExecTurn {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Shows the agent overlay again however the screenshot ends.
struct Restore(Option<(Arc<BrowserProcess>, Vec<String>)>);

impl Drop for Restore {
    fn drop(&mut self) {
        if let Some((process, targets)) = self.0.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move { process.overlay(&targets, false).await });
        }
    }
}

pub struct BrowserProcess {
    pub name: &'static str,
    home_key: String,
    host: Arc<dyn BrowserHost>,
    machine: Arc<dyn Machine>,
    connector: Arc<dyn Connector>,
    options: Mutex<Options>,
    state: Mutex<State>,
    /// One `browser_exec` at a time, so a call's new tabs belong to exactly its session.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// One process start at a time.
    starting: tokio::sync::Mutex<()>,
    pub(crate) hooks: OnceLock<Weak<dyn Hooks>>,
}

impl BrowserProcess {
    pub fn new(
        name: &'static str,
        host: Arc<dyn BrowserHost>,
        machine: Arc<dyn Machine>,
        connector: Arc<dyn Connector>,
        options: Options,
    ) -> Arc<Self> {
        let home = nx_types::resolve_path(&machine.dirs().home);
        let home_key = hex(&Sha256::digest(home.as_os_str().as_encoded_bytes())[..4]);
        let state = State {
            generation: token_hex(6),
            connection: None,
            headed: false,
            user_settings: None,
            started: HashSet::new(),
            owned: Vec::new(),
            opened: HashSet::new(),
            info: Vec::new(),
            minimized_hinted: HashSet::new(),
            kind: if name == NEXUS { "own" } else { "chrome" },
            chrome_failure: String::new(),
            launched: None,
            window_state: "stopped".into(),
            extension: false,
            last_used: HashMap::new(),
            last_any: 0.0,
            phone: Vec::new(),
            active: HashMap::new(),
            tracked: Vec::new(),
            reaper: None,
        };
        Arc::new(Self {
            name,
            home_key,
            host,
            machine,
            connector,
            options: Mutex::new(options),
            state: Mutex::new(state),
            turn: Arc::default(),
            starting: tokio::sync::Mutex::new(()),
            hooks: OnceLock::new(),
        })
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn options(&self) -> MutexGuard<'_, Options> {
        lock(&self.options)
    }

    fn now(&self) -> f64 {
        let clock = self.options().clock.clone();
        clock()
    }

    fn hooks(&self) -> Option<Arc<dyn Hooks>> {
        self.hooks.get().and_then(Weak::upgrade)
    }

    fn changed(&self) {
        if let Some(hooks) = self.hooks() {
            hooks.changed();
        }
    }

    fn checking(&self) -> bool {
        let options = self.options();
        options.check.unwrap_or_else(|| options.command.is_empty())
    }

    pub fn window(&self) -> String {
        self.state().window_state.clone()
    }

    pub fn launched(&self) -> Option<Arc<Launched>> {
        self.state().launched.clone()
    }

    pub fn owner_of(&self, tab: &str) -> Option<String> {
        self.state().owner_of(tab)
    }

    /// Make `tab` a session's without a browser (tests of the crates above).
    #[doc(hidden)]
    pub fn adopt(&self, session: &str, tab: &str) {
        self.state().tabs_of(session).insert(tab.into());
    }

    fn daemon_name(&self) -> String {
        let kind = if self.name == NEXUS { 'n' } else { 'c' };
        format!("nx{}{kind}{}", self.home_key, self.state().generation)
    }

    fn visible_sync(&self) -> String {
        if self.name != NEXUS {
            return String::new();
        }
        visible_sync(&self.daemon_name())
    }

    async fn connection(&self, session_id: &str, headed: bool) -> Result<Arc<dyn Connection>, BrowserError> {
        let _starting = self.starting.lock().await;
        if let Some(conn) = self.state().connection.clone() {
            return Ok(conn);
        }
        let checking = self.checking();
        let (mut command, extra_env) = {
            let options = self.options();
            (options.command.clone(), options.extra_env.clone())
        };
        if command.is_empty() {
            let home = self.machine.dirs().home.clone();
            let unpacked = tokio::task::spawn_blocking(move || assets::unpack(&home))
                .await
                .map_err(std::io::Error::other)
                .and_then(|result| result)
                .map_err(|e| BrowserError::Unavailable(format!("the browser tools cannot start: {e}")))?;
            command = default_command(&unpacked.join("browser_launch.py"));
        }
        let mut program = command.remove(0);
        if checking && let Some(uvx) = self.machine.find_uvx() {
            program = uvx;
        }
        let mut flag = if self.name == NEXUS { OWN_FLAG } else { CHROME_FLAG };
        // BU_NAME names browser-use's CDP daemon: without a name per browser both processes share one daemon
        // (and so one browser), which is the spike-62 cross-talk across processes instead of within one.
        self.state().generation = token_hex(6);
        let mut env: Vec<(String, String)> = Vec::new();
        fn set(env: &mut Vec<(String, String)>, key: &str, value: &str) {
            match env.iter_mut().find(|(k, _)| k == key) {
                Some(entry) => entry.1 = value.into(),
                None => env.push((key.into(), value.into())),
            }
        }
        set(&mut env, "BH_TAB_MARKER", "0");
        set(&mut env, "NEXUS_BROWSER_HEADLESS", if headed { "0" } else { "1" });
        for (key, value) in &extra_env {
            set(&mut env, key, value);
        }
        set(&mut env, "BH_RUNTIME_DIR_SHARED", "1");
        set(&mut env, "BU_NAME", &self.daemon_name());
        if checking && self.name == CHROME {
            let (_, url) = self.machine.user_browser_endpoint().await.map_err(BrowserError::ChromeUnreachable)?;
            // The user's browser gives a WebSocket address; BU_CDP_URL is for an HTTP one and times out on ws://.
            set(&mut env, "BU_CDP_WS", &url);
            self.state().user_settings = Some(user_settings(&self.machine.settings()));
        }
        if checking && self.name == NEXUS {
            self.launch_own(headed).await?;
        }
        if let Some(launched) = self.launched() {
            flag = CHROME_FLAG; // browser-use attaches to the browser Core started
            set(&mut env, "BU_CDP_URL", &launched.cdp_url());
            set(&mut env, "NEXUS_BROWSER_HEADLESS", if launched.headless { "1" } else { "0" });
        }
        command.push(flag.into());
        let config = ServerConfig {
            name: SERVER.into(),
            command: program,
            args: command,
            env,
            connect_timeout: CONNECT_TIMEOUT,
            call_timeout: CALL_TIMEOUT,
        };
        let (host, name, session) = (self.host.clone(), self.name, session_id.to_owned());
        let publish = Arc::new(move |kind: &str, mut data: Value| {
            if let Some(map) = data.as_object_mut() {
                map.insert("browser".into(), name.into());
            }
            host.publish(&kind.replacen("mcp.", "browser.", 1), data, Some(&session));
        });
        let log_name = if self.name == NEXUS { SHARED } else { self.name };
        let log = self.machine.dirs().home.join(format!("logs/browser/{log_name}.log"));
        if let Some(parent) = log.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| BrowserError::Unavailable(format!("the browser tools cannot start: {e}")))?;
        }
        let conn = self.connector.connection(config, publish, log);
        let mut state = self.state();
        state.connection = Some(conn.clone());
        state.headed = headed;
        if self.name == CHROME {
            state.kind = "chrome"; // until browser-use says it fell back
            state.chrome_failure.clear();
        }
        Ok(conn)
    }

    /// Start Nexus Browser (or a system fallback) and leave browser-use to attach over CDP.
    async fn launch_own(&self, restore: bool) -> Result<(), BrowserError> {
        let config = self.hooks().and_then(|h| h.extension_config());
        let launched = self
            .machine
            .launch(restore, config)
            .await
            .map_err(|e| BrowserError::Unavailable(format!("the browser tools cannot start: {e}")))?;
        {
            let mut state = self.state();
            state.window_state = launched.window();
            state.extension = launched.extension;
            state.launched = Some(launched);
        }
        self.window_changed();
        Ok(())
    }

    pub(crate) fn window_changed(&self) {
        let data = {
            let state = self.state();
            json!({"browser": self.name, "window": state.window_state, "extension": state.extension})
        };
        self.host.publish("browser.window", data, None);
    }

    /// The page targets now open, and any extra result blocks (browser-use's browser note). With `blocked`, first
    /// sets the tabs `switch_tab` must refuse; with `pins`, also reads the tabs `switch_tab` pinned since the
    /// last look; with `activity`, the pointer and typing helpers' actions since the last look.
    async fn targets(&self, conn: &Arc<dyn Connection>, want: LookFor) -> Look {
        let app = match self.launched() {
            Some(l) if self.name == NEXUS && !l.is_engine && platform_name() == "darwin" => {
                l.binary.file_stem().unwrap_or_default().to_string_lossy().into_owned()
            }
            _ => String::new(),
        };
        let mut code = self.visible_sync();
        if let Some(blocked) = &want.blocked {
            code += &guard(blocked, self.name == NEXUS, self.hidden(), &app);
            if want.pointer {
                code += POINTER;
            }
        }
        code += LIST_TABS;
        for (wanted, snippet) in [(want.pins, PINS), (want.tracked, TRACKED_EMULATION), (want.activity, ACTIVITY)] {
            if wanted {
                code += "\n";
                code += snippet;
            }
        }
        self.state().tracked.clear();
        let mut look = Look::default();
        // Tab tracking must never fail the call.
        let Ok(result) = conn.call(EXEC, json!({"code": code})).await else { return look };
        let text = output(&result);
        let strings = |mark: &str| -> Result<Vec<String>, serde_json::Error> {
            let Some(line) = marked(&text, mark) else { return Ok(Vec::new()) };
            let items: Vec<Value> = serde_json::from_str(line)?;
            Ok(items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        };
        let Ok(pinned) = strings(PINS_MARK) else { return look };
        look.pinned = pinned;
        let Ok(tracked) = strings(TRACKED_MARK) else { return look };
        self.state().tracked = tracked;
        if let Some(line) = marked(&text, ACTIVITY_MARK) {
            let Ok(actions) = serde_json::from_str::<Vec<Value>>(line) else { return look };
            look.actions = actions.into_iter().filter(|a| a["target"].is_string()).collect();
        }
        let extra: Vec<Value> = result.content.iter().skip(1).cloned().collect();
        self.note_kind(&extra);
        if let Some(line) = marked(&text, TAB_MARK) {
            let Some(found) = self.tab_infos(line) else { return look };
            look.present = Some(found);
        }
        look.extra = extra;
        look
    }

    fn tab_infos(&self, line: &str) -> Option<Tabs> {
        let rows: Vec<Value> = serde_json::from_str(line).ok()?;
        self.rows(&rows)
    }

    pub(crate) fn rows(&self, rows: &[Value]) -> Option<Tabs> {
        let state = self.state();
        let engine = state.launched.as_ref().is_some_and(|l| l.is_engine);
        let mut found = Tabs::new();
        for row in rows {
            let text = |i: usize| row.get(i).map(|v| v.as_str().map_or_else(|| crate::py::repr(v), str::to_owned));
            let (target, mut title, mut url) = (text(0)?, text(1)?, text(2)?);
            if engine && url.starts_with("data:text/html,nexus-gateway-") {
                (title, url) =
                    find(&state.info, &target).cloned().unwrap_or_else(|| (String::new(), "about:blank".into()));
            }
            update(&mut found, &vec![(target, (title, url))]);
        }
        Some(found)
    }

    /// One agent pointer or typing action, for the live viewer's marker (viewport CSS px when known).
    fn publish_action(&self, session_id: &str, action: &Value) {
        if self.name != NEXUS {
            return;
        }
        let Some(target) = action["target"].as_str() else { return };
        let owner = self.owner_of(target).unwrap_or_else(|| session_id.into());
        let number = |key: &str| if action[key].is_number() { action[key].clone() } else { Value::Null };
        let data = json!({"target": target, "session": owner, "state": "acting", "action": action["action"],
                          "x": number("x"), "y": number("y"), "at": wall()});
        self.host.publish("browser.activity", data, Some(&owner));
    }

    fn note_kind(&self, blocks: &[Value]) {
        if self.name == NEXUS {
            return; // Core started this browser; browser-use's note describes the CDP attach
        }
        let mut state = self.state();
        for block in blocks {
            let text = block["text"].as_str().unwrap_or_default();
            if text.contains("own Chromium") {
                state.kind = "own";
                let joined = text.split(nx_base::compat::is_py_space).filter(|p| !p.is_empty());
                state.chrome_failure = joined.collect::<Vec<_>>().join(" ").chars().take(1000).collect();
            } else if text.contains("your own Chrome") || text.contains("BU_CDP") {
                state.kind = "chrome";
            }
        }
    }

    /// A `user` call never runs in browser-use's own fallback Chromium: it fails with how to fix it.
    fn unreachable(&self) -> Result<(), BrowserError> {
        let state = self.state();
        if self.name != CHROME || state.kind != "own" {
            return Ok(());
        }
        let reported =
            if state.chrome_failure.is_empty() { "no further details" } else { state.chrome_failure.as_str() };
        Err(BrowserError::ChromeUnreachable(format!(
            "your selected browser could not be attached; nothing was run. Browser connection reported: {reported}. \
             Check the selected browser's remote debugging and any approval prompt; an inaccessible browser profile \
             or a connection problem can also prevent discovery. Retry, or use browser: \"nexus\" instead (Nexus's \
             own browser)."
        )))
    }

    fn announce(&self, sessions: impl IntoIterator<Item = String>) {
        let sessions: BTreeSet<String> = sessions.into_iter().collect();
        for session in &sessions {
            let data = json!({"session": session, "browser": self.name});
            self.host.publish("browser.tabs", data, Some(session));
        }
        self.changed();
    }

    /// Tabs `switch_tab` must refuse for this session: owned by another session that has a turn running.
    fn blocked(&self, session_id: &str) -> Vec<String> {
        let owned = self.state().owned.clone();
        let mut tabs: Vec<String> = owned
            .into_iter()
            .filter(|(sid, _)| sid != session_id && self.host.busy(sid))
            .flat_map(|(_, tabs)| tabs)
            .collect();
        tabs.sort();
        tabs
    }

    /// The tabs `switch_tab` pinned during a call. A tab no session owns is adopted; one another session owns
    /// moves to this one (that session was idle when the call started; it gets a notice). Returns the sessions
    /// whose tabs changed.
    fn takeover(&self, session_id: &str, tabs: &[String], present: &Tabs) -> Vec<String> {
        let mut changed = Vec::new();
        let mut seen = HashSet::new();
        for tab in tabs {
            let Some((_, url)) = find(present, tab) else { continue };
            if !seen.insert(tab) {
                continue;
            }
            let owner = self.owner_of(tab);
            if owner.as_deref() == Some(session_id) {
                continue;
            }
            if let Some(owner) = owner {
                self.state().tabs_of(&owner).remove(tab);
                let place = if url.is_empty() { tab } else { url };
                let notice = format!(
                    "[Nexus notice: browser tab taken over] Another session took over your {} browser tab {place}.",
                    self.name
                );
                changed.push(owner.clone());
                self.host.forward_notice(&owner, &notice);
            }
            self.state().tabs_of(session_id).insert(tab.clone());
            changed.push(session_id.into());
        }
        changed
    }

    /// A clearer, earlier refusal for `switch_tab('<id>')` written out in the code; the run-time guard in the
    /// namespace covers ids found any other way.
    fn refuse_literal(&self, session_id: &str, code: &str, present: Option<&Tabs>) -> Result<(), BrowserError> {
        let Some(present) = present else { return Ok(()) };
        if !matches(&SWITCH, r"\bswitch_tab\s*\(", code) {
            return Ok(());
        }
        let blocked: HashSet<String> = self.blocked(session_id).into_iter().collect();
        let Some(quoted) = pattern(&QUOTED, r#"['"]([^'"\s]+)['"]"#) else { return Ok(()) };
        for found in quoted.captures_iter(code) {
            let tab = &found[1];
            if find(present, tab).is_some() && blocked.contains(tab) {
                return Err(BrowserError::TabBusy(format!(
                    "tab {tab} belongs to another session that is working right now; use another tab (new_tab) or try \
                     again when it is idle"
                )));
            }
        }
        Ok(())
    }

    /// `(result, notice)`. A call that has to start the process again (it died, a setting changed, or the daemon
    /// restarted after this session used the browser) does so at once, without the MCP backoff, and returns
    /// `RESTART_NOTICE`. `used_before()` says whether the session called a browser tool in an earlier daemon; it
    /// is asked only when a process starts.
    pub async fn call(
        self: &Arc<Self>,
        session_id: &str,
        tool: &str,
        arguments: Value,
        used_before: impl FnOnce() -> bool + Send,
    ) -> Result<(McpResult, Option<String>), BrowserError> {
        let mut arguments = arguments.as_object().cloned().unwrap_or_default();
        arguments.shift_remove(BROWSER_ARG);
        arguments.shift_remove(REASON_ARG);
        if tool == SCREENSHOT {
            let requested = arguments.get("max_dim").cloned().unwrap_or_else(|| 1200.into());
            let valid = requested.as_i64().is_some_and(|n| n > 0 && n <= SCREENSHOT_MAX_DIM);
            arguments.insert("max_dim".into(), if valid { requested } else { SCREENSHOT_MAX_DIM.into() });
        }
        let headed = self.name == NEXUS && self.host.show_window();
        let mut conn = self.state().connection.clone();
        if conn.is_some() && self.name == CHROME && self.checking() {
            let current = user_settings(&self.machine.settings());
            if self.state().user_settings.as_ref() != Some(&current) {
                self.stop().await;
                conn = None;
            }
        }
        if let Some(existing) = &conn {
            let dead = {
                let state = self.state();
                (self.name == NEXUS && state.headed != headed) || state.launched.as_ref().is_some_and(|l| !l.alive())
            };
            if existing.state() == "failed" || dead {
                self.stop().await;
                conn = None;
            }
        }
        let fresh = conn.as_ref().is_none_or(|c| c.state() != "connected");
        if fresh && self.checking() {
            let needed = self.machine.requirements().await;
            let missing =
                (needed["ok"] != true && self.name == NEXUS) || (self.name == CHROME && needed["uvx"].is_null());
            if missing {
                let problems: Vec<&str> =
                    needed["problems"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                return Err(BrowserError::Unavailable(format!(
                    "the browser tools cannot start: {}",
                    problems.join("; ")
                )));
            }
        }
        let started = self.state().started.contains(session_id);
        let again = fresh && (started || used_before());
        let conn = self.connection(session_id, headed).await?;
        self.touch(session_id);
        self.ensure_reaper();
        *self.state().active.entry(session_id.into()).or_default() += 1;
        let active = Active(self.clone(), session_id.into());
        self.changed();
        let original = match arguments.get("code") {
            Some(code) if tool == EXEC => code.as_str().map_or_else(|| crate::py::repr(code), str::to_owned),
            _ => String::new(),
        };
        let mut phone_close = false;
        if tool == EXEC && self.name == NEXUS {
            if matches(&PHONE_USE, r"\b(?:new_phone_tab|use_phone)\s*\(", &original) {
                self.ensure_phone(session_id).await?;
            }
            phone_close = matches(&PHONE_CLOSE, r"\bclose_phone\s*\(", &original);
            arguments.insert("code".into(), self.phone_code(session_id, &original).into());
        }
        let outcome = self.run(&conn, session_id, tool, Value::Object(arguments), &original, fresh).await;
        if matches!(outcome, Err(BrowserError::ChromeUnreachable(_))) {
            self.stop().await; // nothing of ours is in the fallback browser; the next call tries Chrome again
        }
        drop(active);
        let (mut result, navigated) = outcome?;
        if tool == EXEC && self.name == NEXUS {
            if !self.reset_visible_emulation().await.is_empty() {
                result.content.push(text_block(DEVICE_RESET_NOTICE));
            }
            if phone_close {
                self.close_phone(session_id).await;
            }
            let launched = self.launched();
            let show = original.contains("show_browser(");
            let hide = original.contains("hide_browser(");
            if let Some(launched) = &launched
                && !launched.headless
                && (show || hide)
            {
                self.refresh_window().await;
            }
            if launched.is_some_and(|l| l.is_engine)
                && let Some(hooks) = self.hooks()
            {
                if show {
                    hooks.on_front(None, Some(session_id.into())).await;
                } else if hide {
                    hooks.on_stop().await;
                }
            }
            if !navigated.is_empty() && self.window() == "minimized" && !self.hidden() {
                let mut state = self.state();
                let unseen: Vec<String> = navigated.difference(&state.minimized_hinted).cloned().collect();
                if !unseen.is_empty() {
                    state.minimized_hinted.extend(unseen);
                    result.content.push(text_block(MINIMIZED_HINT));
                }
            }
        }
        self.state().started.insert(session_id.into());
        Ok((result, again.then(|| RESTART_NOTICE.to_owned())))
    }

    async fn run(
        self: &Arc<Self>,
        conn: &Arc<dyn Connection>,
        session_id: &str,
        tool: &str,
        arguments: Value,
        original: &str,
        fresh: bool,
    ) -> Result<(McpResult, HashSet<String>), BrowserError> {
        let turn = self.turn.clone().lock_owned().await;
        if tool == EXEC {
            let want = LookFor { blocked: Some(self.blocked(session_id)), pointer: self.name == NEXUS, ..PLAIN };
            let look = self.targets(conn, want).await;
            self.unreachable()?;
            self.refuse_literal(session_id, original, look.present.as_ref())?;
            let mut exec = ExecTurn(Some((
                Aftermath {
                    process: self.clone(),
                    conn: conn.clone(),
                    session: session_id.into(),
                    before: look.present,
                    code: original.into(),
                },
                turn,
            )));
            let result = conn.call(tool, arguments).await;
            let (more, navigated) = match exec.finish() {
                Some(task) => task.await.unwrap_or_default(),
                None => Default::default(),
            };
            let mut result = result.map_err(BrowserError::Call)?;
            result.content.extend(look.extra);
            result.content.extend(more);
            return Ok((result, navigated));
        }
        let _turn = turn;
        if self.name == CHROME && fresh {
            self.targets(conn, PLAIN).await; // browser-use's note says whether it reached the user's Chrome
            self.unreachable()?;
        }
        let mut restore = Restore(None);
        if tool == SCREENSHOT {
            let owned = self.state().owned_by(session_id);
            if self.overlay(&owned, true).await {
                restore.0 = Some((self.clone(), owned));
            }
        }
        let result = if tool == SCREENSHOT {
            tokio::time::timeout(CAPTURE_TIMEOUT, conn.call(tool, arguments)).await.map_err(|_| BrowserError::Timeout)
        } else {
            Ok(conn.call(tool, arguments).await)
        };
        if let Some((process, targets)) = restore.0.take() {
            process.overlay(&targets, false).await;
        }
        Ok((result?.map_err(BrowserError::Call)?, HashSet::new()))
    }

    /// Turn what a `browser_exec` call did to the tabs into ownership. Returns browser-use's extra blocks and the
    /// tabs the call navigated.
    async fn after_exec(&self, after: Aftermath) -> (Vec<Value>, HashSet<String>) {
        let Aftermath { conn, session, before, code, .. } = after;
        let want = LookFor { pins: true, tracked: true, activity: true, ..PLAIN };
        let look = self.targets(&conn, want).await;
        let mut navigated = HashSet::new();
        let Some(present) = look.present else { return (look.extra, navigated) };
        for action in &look.actions {
            self.publish_action(&session, action);
        }
        let moved = self.takeover(&session, &look.pinned, &present);
        if !moved.is_empty() {
            self.announce(moved);
        }
        let snapshot = |state: &State, sid: &str| -> Vec<(String, Option<(String, String)>)> {
            state.owned_by(sid).into_iter().map(|t| (t.clone(), find(&state.info, &t).cloned())).collect()
        };
        let (was, changed) = {
            let mut state = self.state();
            let was: HashMap<String, _> =
                state.owned.iter().map(|(sid, _)| (sid.clone(), snapshot(&state, sid))).collect();
            let new: Vec<String> = before.as_ref().map_or_else(Vec::new, |before| {
                present.iter().filter(|(t, _)| find(before, t).is_none()).map(|(t, _)| t.clone()).collect()
            });
            state.tabs_of(&session).extend(new.iter().cloned());
            state.opened.extend(new);
            // browser-use's new_tab reuses a blank page (its own, made when it attached, or the browser's startup
            // page): a blank page this call made a page is the session's.
            let startup = state.launched.as_ref().map(|l| l.target());
            let blank = |url: &str| url.is_empty() || url == "about:blank";
            for (tab, (_, url)) in &present {
                let was_blank = before.as_ref().and_then(|b| find(b, tab)).is_some_and(|(_, old)| blank(old));
                if was_blank && state.owner_of(tab).is_none() && !blank(url) {
                    state.tabs_of(&session).insert(tab.clone());
                    if startup.as_ref() != Some(tab) {
                        state.opened.insert(tab.clone()); // the browser's own startup page is never closed
                    }
                }
            }
            for (_, tabs) in &mut state.owned {
                tabs.retain(|t| find(&present, t).is_some());
            }
            state.opened.retain(|t| find(&present, t).is_some());
            update(&mut state.info, &present);
            state.info.retain(|(t, _)| find(&present, t).is_some());
            if ["new_tab(", "goto_url("].iter().any(|token| code.contains(token)) {
                for (tab, (_, url)) in &present {
                    if before.as_ref().and_then(|b| find(b, tab)).is_none_or(|(_, old)| old != url) {
                        navigated.insert(tab.clone());
                    }
                }
            }
            let mut sessions: BTreeSet<String> = was.keys().cloned().collect();
            sessions.extend(state.owned.iter().map(|(s, _)| s.clone()));
            let changed: Vec<String> = sessions
                .into_iter()
                .filter(|sid| was.get(sid).cloned().unwrap_or_default() != snapshot(&state, sid))
                .collect();
            (was, changed)
        };
        drop(was);
        self.close_unowned_blanks(&conn, &present).await;
        self.announce(changed);
        (look.extra, navigated)
    }

    /// A `show_browser()`/`hide_browser()` helper changed the window behind Core: publish the real state.
    async fn refresh_window(&self) {
        let Some(launched) = self.launched().filter(|l| !l.headless) else { return };
        let params = json!({"targetId": launched.target()});
        // The window state is a convenience, never a call failure.
        let Ok(window) = launched.cdp.send_to("Browser.getWindowForTarget", params, None, Duration::from_secs(2)).await
        else {
            return;
        };
        let Some(found) = window["bounds"]["windowState"].as_str() else { return };
        if ["normal", "minimized"].contains(&found) && found != self.window() {
            self.state().window_state = found.into();
            self.window_changed();
        }
    }

    /// Hide (or show again) the agent overlay on these pages, on Core's own CDP connection. True when it ran.
    async fn overlay(&self, targets: &[String], hidden: bool) -> bool {
        let (launched, extension) = {
            let state = self.state();
            (state.launched.clone(), state.extension)
        };
        let Some(launched) = launched else { return false };
        if targets.is_empty() || !extension {
            return false;
        }
        let expression = overlay(hidden);
        let run = launched.overlay(targets, &expression);
        matches!(tokio::time::timeout(Duration::from_secs(3), run).await, Ok(Ok(())))
    }

    /// Clear the page-size emulation an agent left on this tab, in browser-use's own session. True when a size
    /// override was found and cleared.
    pub(crate) async fn reset_emulation(&self, target: &str) -> bool {
        if self.name != NEXUS {
            return false;
        }
        let Some(conn) = self.running() else { return false };
        let Ok(result) = self.internal(&conn, &reset_emulation(target), Duration::from_secs(5)).await else {
            return false;
        };
        let text = output(&result);
        let data = marked(&text, EMULATION_RESET_MARK).and_then(|l| serde_json::from_str::<Value>(l).ok());
        data.is_some_and(|d| crate::ext::truthy(d.get("changed")))
    }

    fn touch(&self, session_id: &str) {
        let now = self.now();
        let mut state = self.state();
        state.last_used.insert(session_id.into(), now);
        state.last_any = now;
        if let Some((_, phone)) = state.phone.iter_mut().find(|(s, _)| s == session_id) {
            phone.last_used = now;
        }
    }

    /// Once a session owns a page, drop the browser's unowned blank startup tab. Never touch an owned or real tab.
    async fn close_unowned_blanks(&self, conn: &Arc<dyn Connection>, present: &Tabs) {
        let (live, blanks) = {
            let state = self.state();
            let owned: Vec<String> =
                state.owned.iter().flat_map(|(_, t)| t).filter(|t| find(present, t).is_some()).cloned().collect();
            let blanks: Vec<String> = present
                .iter()
                .filter(|(t, (_, url))| !owned.contains(t) && (url.is_empty() || url == "about:blank"))
                .map(|(t, _)| t.clone())
                .collect();
            match owned.into_iter().next() {
                Some(live) if !blanks.is_empty() => (live, blanks),
                _ => return,
            }
        };
        let code = self.visible_sync() + &close_tabs(&blanks);
        let _ = conn.call(EXEC, json!({"code": code})).await; // tidying only
        let mut state = self.state();
        for tab in &blanks {
            state.info.retain(|(t, _)| t != tab);
            if let Some(launched) = &state.launched
                && &launched.target() == tab
            {
                launched.set_target(&live);
            }
        }
    }

    /// Close the tabs these sessions opened, and only those. Best effort: the browser may already be gone.
    async fn close_tabs(&self, session_ids: &[String]) {
        let (had, ids, conn) = {
            let mut state = self.state();
            let had: Vec<String> = session_ids.iter().filter(|s| !state.owned_by(s).is_empty()).cloned().collect();
            let mut gone = Vec::new();
            for session in session_ids {
                gone.extend(state.owned_by(session));
                state.owned.retain(|(s, _)| s != session);
            }
            // A tab the session only adopted (the user's own) stays open.
            let ids: Vec<String> = gone.iter().filter(|t| state.opened.contains(*t)).cloned().collect();
            for tab in &gone {
                state.info.retain(|(t, _)| t != tab);
                state.opened.remove(tab);
            }
            (had, ids, state.connection.clone())
        };
        if let Some(conn) = conn.filter(|c| !ids.is_empty() && c.state() == "connected") {
            let _turn = self.turn.lock().await;
            let code = self.visible_sync() + &close_tabs(&ids);
            let closed = tokio::time::timeout(Duration::from_secs(15), conn.call(EXEC, json!({"code": code}))).await;
            if matches!(closed, Ok(Ok(_))) {
                let code = self.visible_sync() + ENSURE_PAGE;
                let _ = tokio::time::timeout(Duration::from_secs(5), conn.call(EXEC, json!({"code": code}))).await;
            }
        }
        self.announce(had);
    }

    /// The sessions ended: close their tabs and forget them.
    pub async fn release(&self, session_ids: &[String]) {
        for session in session_ids {
            self.close_phone(session).await;
        }
        self.close_tabs(session_ids).await;
        let mut state = self.state();
        for session in session_ids {
            state.last_used.remove(session);
        }
    }

    /// The session's turn ended: its hidden phone browser does not outlive it.
    pub async fn turn_ended(&self, session_id: &str) {
        self.close_phone(session_id).await;
    }

    /// Close the tabs of sessions idle for `idle_seconds`; quit the process when no session used it that long.
    pub async fn reap(&self) {
        let now = self.now();
        let (idle_after, phone_after) = {
            let options = self.options();
            (options.idle_seconds, options.phone_idle_seconds)
        };
        if self.turn.try_lock().is_ok() {
            let stale: Vec<String> = self
                .state()
                .phone
                .iter()
                .filter(|(_, p)| now - p.last_used >= phone_after)
                .map(|(s, _)| s.clone())
                .collect();
            for session in stale {
                self.close_phone(&session).await;
            }
        }
        let (idle, with_tabs) = {
            let state = self.state();
            let idle: Vec<String> =
                state.last_used.iter().filter(|(_, at)| now - **at >= idle_after).map(|(s, _)| s.clone()).collect();
            let with_tabs: Vec<String> = idle.iter().filter(|s| !state.owned_by(s).is_empty()).cloned().collect();
            (idle, with_tabs)
        };
        self.close_tabs(&with_tabs).await;
        let quit = {
            let mut state = self.state();
            for session in &idle {
                state.last_used.remove(session);
            }
            state.connection.is_some() && now - state.last_any >= idle_after
        };
        if quit && self.turn.try_lock().is_ok() {
            self.stop().await;
        }
    }

    fn ensure_reaper(self: &Arc<Self>) {
        let interval = self.options().interval;
        let mut state = self.state();
        if state.reaper.as_ref().is_some_and(|r| !r.is_finished()) {
            return;
        }
        let weak = Arc::downgrade(self);
        state.reaper = Some(tokio::spawn(async move {
            while weak.upgrade().is_some_and(|me| me.state().connection.is_some()) {
                tokio::time::sleep(interval).await;
                let Some(me) = weak.upgrade() else { break };
                // Spawned: stopping the browser must not be cut short if the reaper is cancelled.
                let _ = tokio::spawn(async move { me.reap().await }).await;
            }
        }));
    }

    /// Close what the sessions opened, then quit the process (and with it the browser Core started).
    pub async fn stop(&self) {
        let phones: Vec<String> = self.state().phone.iter().map(|(s, _)| s.clone()).collect();
        for session in phones {
            self.close_phone(&session).await;
        }
        let sessions: Vec<String> = self.state().owned.iter().map(|(s, _)| s.clone()).collect();
        self.close_tabs(&sessions).await;
        let (conn, had) = {
            let mut state = self.state();
            let had: Vec<String> = state.owned.iter().filter(|(_, t)| !t.is_empty()).map(|(s, _)| s.clone()).collect();
            state.owned.clear();
            state.opened.clear();
            state.info.clear();
            state.minimized_hinted.clear();
            (state.connection.take(), had)
        };
        self.announce(had);
        if let Some(conn) = conn {
            if self.checking() && conn.state() == "connected" {
                let code = stop_phone_daemon(&self.daemon_name());
                let _ = self.internal(&conn, &code, Duration::from_secs(5)).await;
            }
            conn.retire();
            conn.close().await;
        }
        let (launched, was) = {
            let mut state = self.state();
            let was = std::mem::replace(&mut state.window_state, "stopped".into());
            state.extension = false;
            if self.name == CHROME {
                state.kind = "chrome";
            }
            (state.launched.take(), was)
        };
        if self.name == NEXUS {
            if let Some(hooks) = self.hooks() {
                hooks.clone().on_stop().await;
                hooks.stopped();
            }
            if was != "stopped" {
                self.window_changed();
            }
        }
        if let Some(launched) = launched {
            launched.close().await;
        }
    }

    /// Stop the Nexus browser and delete the shared profile. Refused while a browser call runs.
    pub async fn clear_profile(&self) -> Result<(), BrowserError> {
        if self.turn.try_lock().is_err() {
            return Err(BrowserError::Busy("a browser call is running".into()));
        }
        self.stop().await;
        let dirs = self.machine.dirs().clone();
        tokio::task::spawn_blocking(move || launcher::clear_profile(&dirs))
            .await
            .map_err(|e| BrowserError::Invalid(e.to_string()))
    }

    pub async fn close(&self) {
        let reaper = self.state().reaper.take();
        if let Some(reaper) = reaper {
            reaper.abort();
        }
        self.stop().await;
    }

    // -- the tabs the sessions own, for the resources view: none of this counts as agent activity -------------

    fn owner(&self, tab_id: &str) -> Result<String, BrowserError> {
        self.owner_of(tab_id).ok_or_else(|| BrowserError::TabNotFound(format!("no session owns tab {tab_id}")))
    }

    pub(crate) fn running(&self) -> Option<Arc<dyn Connection>> {
        self.state().connection.clone().filter(|c| c.state() == "connected")
    }

    pub(crate) fn hidden(&self) -> bool {
        if let Some(launched) = self.launched() {
            return if launched.is_engine { !self.machine.has_display() } else { launched.headless };
        }
        self.name == NEXUS && !self.host.show_window()
    }

    fn phone_daemon(&self, session_id: &str) -> String {
        let digest = hex(&Sha256::digest(session_id.as_bytes())[..4]);
        format!("np{}{}{digest}", self.home_key, self.state().generation)
    }

    /// Start this session's hidden phone browser on its temporary profile, if it is not running.
    async fn ensure_phone(&self, session_id: &str) -> Result<(), BrowserError> {
        let now = self.now();
        let existing = {
            let mut state = self.state();
            match state.phone.iter_mut().find(|(s, _)| s == session_id) {
                Some((_, phone)) if phone.launched.alive() => {
                    phone.last_used = now;
                    return Ok(());
                }
                found => found.is_some(),
            }
        };
        if existing {
            self.close_phone(session_id).await;
        }
        let daemon = self.phone_daemon(session_id);
        if let Some(conn) = self.running() {
            // Clear a daemon left behind by a crashed earlier phone browser.
            let _ = self.internal(&conn, &stop_phone_daemon(&daemon), Duration::from_secs(5)).await;
        }
        let (launched, profile) = self
            .machine
            .launch_phone()
            .await
            .map_err(|e| BrowserError::Unavailable(format!("the hidden phone browser could not start: {e}")))?;
        let phone = PhoneBrowser { launched, profile, daemon, last_used: self.now() };
        self.state().phone.push((session_id.into(), phone));
        Ok(())
    }

    /// Stop the session's phone browser, its daemon and its temporary profile.
    async fn close_phone(&self, session_id: &str) -> bool {
        let phone = {
            let mut state = self.state();
            state.phone.iter().position(|(s, _)| s == session_id).map(|at| state.phone.remove(at).1)
        };
        let Some(phone) = phone else { return false };
        if let Some(conn) = self.running() {
            let _ = self.internal(&conn, &stop_phone_daemon(&phone.daemon), Duration::from_secs(5)).await;
        }
        phone.launched.close().await;
        let _ = tokio::fs::remove_dir_all(&phone.profile).await;
        true
    }

    fn phone_code(&self, session_id: &str, code: &str) -> String {
        let visible = self.daemon_name();
        let (daemon, url) = self
            .state()
            .phone
            .iter()
            .find(|(s, _)| s == session_id)
            .map(|(_, p)| (p.daemon.clone(), p.launched.cdp_url()))
            .unwrap_or_default();
        format!("{PHONE_HELPERS}\n{}\n{code}", phone_config(session_id, &daemon, &url, &visible))
    }

    /// Clear device emulation the call left on visible tabs, and return the targets that were reset.
    async fn reset_visible_emulation(&self) -> Vec<String> {
        let tracked: BTreeSet<String> = self.state().tracked.iter().cloned().collect();
        if tracked.is_empty() || self.turn.try_lock().is_err() {
            return Vec::new();
        }
        let visible: BTreeSet<String> = {
            let state = self.state();
            let owned = state.owned.iter().flat_map(|(_, t)| t.iter().cloned());
            owned.chain(state.launched.as_ref().map(|l| l.target())).collect()
        };
        let mut changed = Vec::new();
        for target in visible.intersection(&tracked) {
            if self.reset_emulation(target).await {
                changed.push(target.clone());
            }
        }
        changed
    }

    /// One short call of Nexus's own, in the agent's turn order (the shared lock), not as agent activity.
    async fn internal(
        &self,
        conn: &Arc<dyn Connection>,
        code: &str,
        timeout: Duration,
    ) -> Result<McpResult, BrowserError> {
        let code = self.visible_sync() + code;
        let run = async {
            let _turn = self.turn.lock().await;
            conn.call(EXEC, json!({"code": code})).await
        };
        let silent = |why: &str| BrowserError::TabUnavailable(format!("the browser did not answer: {why}"));
        let result =
            tokio::time::timeout(timeout, run).await.map_err(|_| silent("TimeoutError"))?.map_err(|e| silent(&e))?;
        if result.is_error {
            let detail: String = output(&result).chars().take(200).collect();
            return Err(BrowserError::TabUnavailable(format!("the browser could not do that: {detail}")));
        }
        let extra: Vec<Value> = result.content.iter().skip(1).cloned().collect();
        self.note_kind(&extra);
        Ok(result)
    }

    /// The page targets open right now, or `None` when the browser did not answer.
    pub(crate) async fn live(&self, conn: &Arc<dyn Connection>) -> Option<Tabs> {
        let result = self.internal(conn, LIST_TABS, Duration::from_secs(2)).await.ok()?;
        let text = output(&result);
        self.tab_infos(marked(&text, TAB_MARK)?)
    }

    /// Drop owned targets that are no longer open (closed outside Nexus, or lost when browser-use restarted).
    /// Returns the dropped ids and publishes `browser.tabs` for each session whose tabs changed.
    pub(crate) fn reconcile(&self, live: &Tabs) -> Vec<String> {
        let (changed, dead) = {
            let mut state = self.state();
            let (mut changed, mut dead) = (Vec::new(), Vec::new());
            for (session, tabs) in &mut state.owned {
                let gone: Vec<String> = tabs.iter().filter(|t| find(live, t).is_none()).cloned().collect();
                if !gone.is_empty() {
                    tabs.retain(|t| !gone.contains(t));
                    changed.push(session.clone());
                    dead.extend(gone);
                }
            }
            for tab in &dead {
                state.info.retain(|(t, _)| t != tab);
                state.opened.remove(tab);
                state.minimized_hinted.remove(tab);
            }
            (changed, dead)
        };
        if !changed.is_empty() {
            self.announce(changed);
        }
        dead
    }

    /// Every tab a session owns, with its title and url. Never starts the process; a busy browser answers from
    /// the last look.
    pub async fn tabs(&self) -> Vec<Value> {
        let Some(conn) = self.running() else { return Vec::new() };
        if !self.state().owned.iter().any(|(_, t)| !t.is_empty()) {
            return Vec::new();
        }
        if self.turn.try_lock().is_ok()
            && let Some(live) = self.live(&conn).await
        {
            self.reconcile(&live);
            let mut state = self.state();
            update(&mut state.info, &live);
            state.info.retain(|(t, _)| find(&live, t).is_some());
        }
        let state = self.state();
        state
            .owned
            .iter()
            .flat_map(|(session, tabs)| tabs.iter().map(move |tab| (session, tab)))
            .map(|(session, tab)| {
                let (title, url) = find(&state.info, tab).cloned().unwrap_or_default();
                json!({"id": tab, "session": session, "browser": self.name, "title": title, "url": url,
                       "mode": state.kind})
            })
            .collect()
    }

    pub async fn close_tab(&self, tab_id: &str) -> Result<(), BrowserError> {
        let session = self.owner(tab_id)?;
        {
            let mut state = self.state();
            state.tabs_of(&session).remove(tab_id);
            state.info.retain(|(t, _)| t != tab_id);
            state.opened.remove(tab_id);
        }
        if let Some(conn) = self.running() {
            let code = close_tabs(&[tab_id.to_owned()]);
            // Best effort: the tab is forgotten either way.
            if self.internal(&conn, &code, Duration::from_secs(10)).await.is_ok() {
                let _ = self.internal(&conn, ENSURE_PAGE, Duration::from_secs(5)).await;
            }
        }
        self.announce([session]);
        Ok(())
    }

    /// Ask a connected Rune desktop app to open this tab in a browser pane (plan 67 §4.2).
    pub(crate) fn publish_open(&self, tab: &str) {
        let session = self.owner_of(tab);
        let data = json!({"tab": tab, "browser": self.name, "session": session});
        self.host.publish("browser.open", data, session.as_deref());
    }

    /// Tell local Rune viewers which tab came forward; the browser window selects and activates on it.
    pub(crate) fn publish_front(&self, tab: Option<&str>) {
        let session = tab.filter(|t| !t.is_empty()).and_then(|t| self.owner_of(t));
        let data = json!({"tab": tab, "browser": self.name, "activate": true});
        self.host.publish("browser.front", data, session.as_deref());
    }

    pub async fn front(&self, tab_id: &str) -> Result<(), BrowserError> {
        self.owner(tab_id)?;
        let conn = self.running();
        if let Some(conn) = &conn
            && let Some(live) = self.live(conn).await
        {
            self.reconcile(&live);
        }
        if self.owner_of(tab_id).is_none() {
            return Err(BrowserError::TabClosed(format!(
                "tab {tab_id} is closed; it is no longer open in the browser"
            )));
        }
        if self.hidden() {
            return Err(BrowserError::TabHidden("the browser is hidden; turn on Show browser window".into()));
        }
        if let Some(launched) = self.launched() {
            if launched.is_engine {
                if let Some(hooks) = self.hooks() {
                    hooks.on_front(Some(tab_id.into()), None).await;
                }
                let params = json!({"targetId": tab_id});
                // The pane already shows the tab.
                let _ = launched.cdp.send_to("Target.activateTarget", params, None, Duration::from_secs(4)).await;
                self.state().window_state = "normal".into();
            } else {
                // A window that cannot be restored is not an internal error.
                launched.show(Some(tab_id)).await.map_err(|_| {
                    BrowserError::TabUnavailable(
                        "the browser window could not come forward; the tab may have closed".into(),
                    )
                })?;
                self.state().window_state = launched.window();
            }
        }
        let Some(conn) = conn else {
            return Err(BrowserError::TabUnavailable("the browser is not running".into()));
        };
        self.internal(&conn, &front_tab(tab_id), Duration::from_secs(5)).await?;
        self.publish_front(Some(tab_id));
        Ok(())
    }

    /// `(image bytes, content type)` of that tab, at most `SHOT_WIDTH` wide, without activating anything.
    pub async fn screenshot(&self, tab_id: &str) -> Result<(Vec<u8>, &'static str), BrowserError> {
        let unavailable = |m: &str| BrowserError::TabUnavailable(m.into());
        self.owner(tab_id)?;
        let conn = self.running().ok_or_else(|| unavailable("the browser is not running"))?;
        let timeout = self.options().shot_timeout;
        let result = self.internal(&conn, &shot_tab(tab_id), timeout).await?;
        let text = output(&result);
        let line = marked(&text, SHOT_MARK).ok_or_else(|| unavailable("the tab could not be captured"))?;
        let (kind, path) = line.split_once(' ').unwrap_or((line, ""));
        let data = tokio::fs::read(path).await;
        if !path.is_empty() {
            let _ = tokio::fs::remove_file(path).await; // a leftover temp file is harmless
        }
        let data = data.map_err(|_| unavailable("the screenshot was not readable"))?;
        Ok((data, if kind == "jpeg" { "image/jpeg" } else { "image/png" }))
    }

    pub(crate) async fn page_info(&self, target: &str) -> Result<Option<Value>, BrowserError> {
        let Some(launched) = self.launched() else { return Ok(None) };
        let targets = launched
            .cdp
            .send_to("Target.getTargets", json!({}), None, Duration::from_secs(3))
            .await
            .map_err(|e| BrowserError::TabUnavailable(e.to_string()))?;
        let page = targets["targetInfos"]
            .as_array()
            .and_then(|all| all.iter().find(|i| i["targetId"] == target && i["type"] == "page"))
            .cloned()
            .ok_or_else(|| BrowserError::TabNotFound(format!("tab {target} is closed")))?;
        Ok(Some(page))
    }
}

fn user_settings(settings: &BrowserSettings) -> (String, String, String) {
    (settings.user_browser.clone(), settings.user_browser_path.clone(), settings.user_browser_profile.clone())
}
