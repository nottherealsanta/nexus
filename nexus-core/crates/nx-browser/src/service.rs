//! The two browsers a session can use, routed by the call's `browser` argument (`BrowserService` in
//! `browser.py`). Nexus's own never needs permission; the user's Chrome is approved by the runtime before a call
//! gets here. Tabs are owned by (session, browser); `tabs()` lists both.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::cdp::lock;
use crate::ext::{ExtensionHub, comment_message};
use crate::launcher::{BrowserWindow, Launched};
use crate::mcp::{Connector, McpResult};
use crate::page::{AnimationPause, HitTest, PageError, Picker};
use crate::process::{self, BrowserHost, BrowserProcess, Hooks, Machine, Options, PAGE_SIZE_NOTICE, output, wall};
use crate::snippets::{USER_TAB_MARK, open_user_tab};
use crate::tools::{BROWSER_ARG, BROWSERS, BrowserError, CHROME, EXEC, NEXUS};

pub const YIELD_PAUSE: f64 = 1.5; // an agent action waits for this long without user input in the tab
pub const YIELD_MAX: f64 = 30.0; // after this long of continuous user input the call gives up with a clear message

#[derive(Default)]
struct Shared {
    /// target -> the process clock's time of the user's last real input
    input: HashMap<String, f64>,
    /// target -> wall-clock time of it, for clients
    input_wall: HashMap<String, f64>,
    /// session -> page-size reset notices for its next browser call
    reset_notices: HashMap<String, Vec<String>>,
    /// event streams of local Rune desktop apps (plan 67 §4.2)
    viewer_clients: HashSet<String>,
    /// session -> the browsers its calls went to (this daemon)
    used: HashMap<String, HashSet<&'static str>>,
}

pub struct BrowserService {
    host: Arc<dyn BrowserHost>,
    pub nexus: Arc<BrowserProcess>,
    pub chrome: Arc<BrowserProcess>,
    pub ext: Arc<ExtensionHub>,
    pub browser_window: BrowserWindow,
    machine: Arc<dyn Machine>,
    shared: Mutex<Shared>,
    /// `(yield_pause, yield_max)` in seconds.
    yields: Mutex<(f64, f64)>,
}

fn not_found(message: String) -> BrowserError {
    BrowserError::TabNotFound(message)
}

impl Hooks for BrowserService {
    fn changed(&self) {
        self.ext.poke();
    }
    fn stopped(&self) {
        self.ext.revoke();
    }
    fn extension_config(&self) -> Option<Value> {
        Some(self.ext.new_launch())
    }
    fn on_front(self: Arc<Self>, tab: Option<String>, session: Option<String>) -> BoxFuture<'static, ()> {
        async move { self.front_hook(tab, session).await }.boxed()
    }
    fn on_stop(self: Arc<Self>) -> BoxFuture<'static, ()> {
        async move {
            self.browser_window.close(false).await;
            self.browser_window.set_closed_by_user(false);
        }
        .boxed()
    }
}

impl BrowserService {
    /// `options` builds the settings of each of the two processes.
    pub fn new(
        host: Arc<dyn BrowserHost>,
        machine: Arc<dyn Machine>,
        connector: Arc<dyn Connector>,
        options: impl Fn(&str) -> Options,
    ) -> Arc<Self> {
        let [nexus, chrome] = [NEXUS, CHROME]
            .map(|name| BrowserProcess::new(name, host.clone(), machine.clone(), connector.clone(), options(name)));
        let (process, titles) = (nexus.clone(), host.clone());
        // What the extension shows: each owned page of the Nexus browser, its session, title and whether it works.
        let ext = ExtensionHub::new(
            Box::new(move || {
                let (owned, active) = {
                    let state = process.state();
                    (state.owned.clone(), state.active.keys().cloned().collect::<HashSet<_>>())
                };
                let mut targets = Map::new();
                for (session, tabs) in owned {
                    for tab in tabs {
                        let working = titles.busy(&session) || active.contains(&session);
                        targets.insert(
                            tab,
                            json!({"session": session, "title": titles.title_of(&session), "working": working}),
                        );
                    }
                }
                json!({"targets": targets})
            }),
            Duration::from_secs(1),
        );
        let service = Arc::new(Self {
            host,
            nexus,
            chrome,
            ext,
            browser_window: BrowserWindow::default(),
            machine,
            shared: Mutex::default(),
            yields: Mutex::new((YIELD_PAUSE, YIELD_MAX)),
        });
        let weak = Arc::downgrade(&service);
        let hooks: std::sync::Weak<dyn Hooks> = weak.clone();
        let _ = service.nexus.hooks.set(hooks);
        let (input, inspect) = (weak.clone(), weak);
        service.ext.hooks(
            Arc::new(move |target| {
                if let Some(service) = input.upgrade() {
                    service.note_input(target);
                }
            }),
            Arc::new(move |target| {
                let service = inspect.upgrade();
                async move {
                    if let Some(service) = service {
                        service.inspect_target(&target).await;
                    }
                }
                .boxed()
            }),
        );
        service
    }

    pub fn process(&self, browser: &str) -> Result<&Arc<BrowserProcess>, BrowserError> {
        match browser {
            NEXUS => Ok(&self.nexus),
            CHROME => Ok(&self.chrome),
            _ => Err(BrowserError::Invalid(format!("browser must be one of {}", BROWSERS.join(", ")))),
        }
    }

    pub fn extension(&self) -> bool {
        self.nexus.state().extension
    }

    /// The session that owns this page of the Nexus browser (the only browser with the extension).
    pub fn owner_of_target(&self, target: &str) -> Option<String> {
        self.nexus.owner_of(target)
    }

    /// Control socket path, viewer token, and engine version for local live viewers.
    pub fn viewer(&self) -> Option<Value> {
        let launched = self.nexus.launched()?;
        if !launched.alive() || !launched.is_engine {
            return None;
        }
        let socket = launched.control_socket.as_ref()?;
        let token = launched.viewer_token.as_ref().filter(|t| !t.is_empty())?;
        Some(json!({"socket": socket.to_string_lossy(), "token": token, "engine_version": launched.engine_version}))
    }

    /// Whether a Rune desktop app is connected to show browser tabs (not just an engine viewer).
    pub fn has_viewer_client(&self) -> bool {
        !lock(&self.shared).viewer_clients.is_empty()
    }

    /// A local Rune app reports that it can show browser panes on this event stream.
    pub async fn register_viewer_client(&self, stream_id: &str) {
        lock(&self.shared).viewer_clients.insert(stream_id.into());
        if self.browser_window.alive() {
            self.browser_window.close(false).await;
            self.browser_window.set_closed_by_user(false);
        }
    }

    /// The event stream closed (the app quit or lost Core): future shows fall back to the window.
    pub fn detach_viewer_client(&self, stream_id: &str) {
        lock(&self.shared).viewer_clients.remove(stream_id);
    }

    async fn maybe_open_window(&self, force: bool, tab: Option<&str>) -> bool {
        let Some(launched) = self.nexus.launched().filter(|l| l.alive() && l.is_engine) else { return false };
        if !self.machine.has_display() {
            return false;
        }
        if self.has_viewer_client() {
            // The app shows the tab in a pane; never start the separate window beside it.
            if self.browser_window.alive() {
                self.browser_window.close(false).await;
                self.browser_window.set_closed_by_user(false);
            }
            return false;
        }
        if !force && self.browser_window.closed_by_user() {
            return false;
        }
        if self.browser_window.alive() {
            if force {
                self.browser_window.set_closed_by_user(false);
            }
            return true;
        }
        let mut viewers = launched.viewers();
        let timeout = Duration::from_millis(1500);
        if let Ok(reply) = launched.cdp.send_to("NexusEngine.getViewers", json!({}), None, timeout).await
            && let Some(count) = reply["count"].as_i64()
        {
            viewers = count;
            launched.set_viewers(count);
        }
        if viewers > 0 {
            return false;
        }
        let (url, token) = self.host.core_env();
        let opened = match self.browser_window.open(Some(&url), Some(&token), tab).await {
            Ok(opened) => opened,
            Err(error) => {
                tracing::warn!("the browser window could not be started: {error}");
                false
            }
        };
        if opened {
            self.nexus.state().window_state = "normal".into();
            self.nexus.window_changed();
        }
        opened
    }

    /// A page is shown (`show_browser()`) or fronted: open it in Rune, else the standalone window.
    async fn front_hook(&self, tab: Option<String>, session: Option<String>) {
        let tab = tab.or_else(|| {
            let state = self.nexus.state();
            session.and_then(|s| state.newest(&state.owned_by(&s)))
        });
        if let Some(tab) = &tab {
            self.nexus.publish_open(tab);
        }
        self.maybe_open_window(true, tab.as_deref()).await;
        self.nexus.publish_front(tab.as_deref());
    }

    fn launched(&self) -> Result<Arc<Launched>, BrowserError> {
        let launched = self
            .nexus
            .launched()
            .filter(|l| l.alive())
            .ok_or_else(|| BrowserError::NotRunning("the Nexus browser is not running".into()))?;
        if launched.headless && !(launched.is_engine && self.machine.has_display()) {
            return Err(BrowserError::TabHidden("the browser is hidden; turn on Show browser window".into()));
        }
        Ok(launched)
    }

    /// Restore and focus the Nexus window and bring `tab` (or the last used owned tab) forward; never starts it.
    pub async fn show(&self, tab: Option<&str>) -> Result<String, BrowserError> {
        let launched = self.launched()?;
        let process = &self.nexus;
        let mut tab = tab.map(str::to_owned);
        let owner = tab.as_deref().and_then(|t| process.owner_of(t));
        if let Some(tab) = &tab
            && owner.is_none()
        {
            return Err(not_found(format!("no session owns tab {tab}")));
        }
        let mut live = None;
        if let Some(conn) = process.running() {
            live = process.live(&conn).await;
            if let Some(live) = &live {
                process.reconcile(live);
            }
        }
        {
            let state = process.state();
            if let Some(named) = &tab {
                if state.owner_of(named).is_none() {
                    // The tab closed outside Nexus (or was lost when browser-use restarted): use another live tab
                    // of the same session, most recent first, and otherwise just restore the window.
                    tab = state.newest(&state.owned_by(owner.as_deref().unwrap_or_default()));
                }
            } else if let Some((last, _)) = state.last_used.iter().max_by(|a, b| a.1.total_cmp(b.1)) {
                tab = state.newest(&state.owned_by(last));
            }
            if tab.is_none()
                && let Some(live) = &live
            {
                // No owned tab left: any live page restores the window.
                tab = state.newest(live.iter().map(|(t, _)| t));
            }
        }
        if launched.is_engine {
            if let Some(tab) = &tab {
                process.publish_open(tab);
            }
            self.maybe_open_window(true, tab.as_deref()).await;
            if let Some(tab) = &tab {
                let params = json!({"targetId": tab});
                // The pane already shows the tab.
                let _ = launched.cdp.send_to("Target.activateTarget", params, None, Duration::from_secs(4)).await;
            }
            process.publish_front(tab.as_deref());
            process.state().window_state = "normal".into();
            process.window_changed();
            return Ok(process.window());
        }
        launched.show(tab.as_deref()).await.map_err(|_| {
            BrowserError::TabUnavailable("the browser window could not come forward; the tab may have closed".into())
        })?;
        process.state().window_state = launched.window();
        process.window_changed();
        Ok(launched.window())
    }

    /// Minimise the Nexus window.
    pub async fn hide(&self) -> Result<String, BrowserError> {
        let launched = self.launched()?;
        if launched.is_engine {
            self.browser_window.close(true).await;
            self.nexus.state().window_state = "minimized".into();
            self.nexus.window_changed();
            return Ok(self.nexus.window());
        }
        launched.hide().await.map_err(|e| BrowserError::TabUnavailable(format!("the browser did not answer: {e}")))?;
        self.nexus.state().window_state = launched.window();
        self.nexus.window_changed();
        Ok(launched.window())
    }

    pub fn window(&self) -> String {
        self.nexus.window()
    }

    pub fn uses(&self, session_id: &str) -> Vec<&'static str> {
        let shared = lock(&self.shared);
        let used = shared.used.get(session_id);
        BROWSERS.into_iter().filter(|b| used.is_some_and(|u| u.contains(b))).collect()
    }

    pub async fn open_user_tab(&self, session_id: &str, url: &str) -> Result<String, BrowserError> {
        let code = json!({"code": open_user_tab(url)});
        let (result, _) = self.nexus.call(session_id, EXEC, code, || false).await?;
        if result.is_error {
            let detail: String = output(&result).chars().take(200).collect();
            return Err(BrowserError::TabUnavailable(format!("the browser could not open the link: {detail}")));
        }
        let text = output(&result);
        let tab = text.lines().find_map(|l| l.strip_prefix(USER_TAB_MARK)).unwrap_or_default().trim().to_owned();
        if tab.is_empty() || self.nexus.owner_of(&tab).as_deref() != Some(session_id) {
            return Err(BrowserError::TabUnavailable("the browser did not report an owned tab for the link".into()));
        }
        self.front_hook(Some(tab.clone()), None).await;
        Ok(tab)
    }

    /// Run one browser tool for a session. `used_before(browser)` says whether the session used that browser in
    /// an earlier daemon.
    pub async fn call(
        &self,
        session_id: &str,
        tool: &str,
        arguments: Value,
        used_before: impl FnOnce(&str) -> bool + Send,
    ) -> Result<(McpResult, Option<String>), BrowserError> {
        let browser = match arguments.get(BROWSER_ARG) {
            Some(value) if crate::ext::truthy(Some(value)) => value.as_str().unwrap_or_default(),
            _ => NEXUS,
        };
        let process = self.process(browser)?.clone();
        lock(&self.shared).used.entry(session_id.into()).or_default().insert(process.name);
        let name = process.name;
        let (result, mut notice) = process.call(session_id, tool, arguments, || used_before(name)).await?;
        let pending = lock(&self.shared).reset_notices.remove(session_id);
        if let Some(pending) = pending.filter(|p| !p.is_empty()) {
            let pending = pending.join("\n");
            notice = Some(match notice {
                Some(notice) => format!("{pending}\n{notice}"),
                None => pending,
            });
        }
        Ok((result, notice))
    }

    pub async fn tabs(&self) -> Vec<Value> {
        let (mut tabs, more) = futures::join!(self.nexus.tabs(), self.chrome.tabs());
        tabs.extend(more);
        tabs
    }

    // -- shared control (plan 68 D2): the user and the agent use the same tab -----------------------------------

    pub fn yields(&self) -> (f64, f64) {
        *lock(&self.yields)
    }

    pub fn set_yields(&self, pause: f64, max: f64) {
        *lock(&self.yields) = (pause, max);
    }

    fn now(&self) -> f64 {
        let clock = self.nexus.options().clock.clone();
        clock()
    }

    /// The user did something real in this owned Nexus-browser page (the viewer or extension reports it).
    pub fn note_input(&self, target: &str) {
        if self.nexus.owner_of(target).is_none() {
            return;
        }
        let now = self.now();
        {
            let mut shared = lock(&self.shared);
            shared.input.insert(target.into(), now);
            shared.input_wall.insert(target.into(), wall());
        }
        self.ext.poke();
    }

    pub fn last_input(&self, target: &str) -> Option<f64> {
        lock(&self.shared).input.get(target).copied()
    }

    pub fn last_input_wall(&self, target: &str) -> Option<f64> {
        lock(&self.shared).input_wall.get(target).copied()
    }

    /// The session's owned tab with user input within `yield_pause`, if any (the most recent one).
    pub fn user_active(&self, session_id: &str) -> Option<String> {
        let now = self.now();
        let pause = self.yields().0;
        let owned = self.nexus.state().owned_by(session_id);
        let shared = lock(&self.shared);
        owned
            .into_iter()
            .map(|tab| (shared.input.get(&tab).copied().unwrap_or(0.0), tab))
            .filter(|(at, _)| now - at < pause)
            .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
            .map(|(_, tab)| tab)
    }

    /// Tell clients the agent is waiting for the user to pause (`waiting`) or no longer is (`idle`).
    pub fn publish_yield(&self, target: &str, session_id: &str, state: &str) {
        let data = json!({"target": target, "session": session_id, "state": state, "action": null, "x": null,
                          "y": null, "at": wall()});
        self.host.publish("browser.activity", data, Some(session_id));
    }

    /// Point-and-comment started on this page: clear any page-size emulation an agent left on it.
    pub async fn inspect_target(&self, target: &str) {
        if self.nexus.owner_of(target).is_some() {
            self.reset_page_size(target).await;
        }
    }

    fn owned_page(&self, target: &str) -> Result<Option<Arc<Launched>>, BrowserError> {
        if self.nexus.owner_of(target).is_none() {
            return Err(not_found(format!("no session owns tab {target}")));
        }
        Ok(self.nexus.launched().filter(|l| l.alive()))
    }

    pub fn picker_for(&self, target: &str) -> Result<Arc<Picker>, BrowserError> {
        self.owned_page(target)?
            .and_then(|l| l.picker.get().cloned())
            .ok_or_else(|| not_found("picker is unavailable for this browser".into()))
    }

    fn hit_parts(&self, target: &str) -> Result<(Arc<Launched>, Arc<HitTest>), BrowserError> {
        let launched =
            self.owned_page(target)?.ok_or_else(|| not_found("hit testing is unavailable for this browser".into()))?;
        let tester = launched.hittest.get_or_init(|| Arc::new(HitTest::new(launched.cdp.clone()))).clone();
        Ok((launched, tester))
    }

    /// The isolated-world hit tester for an owned Nexus-browser page (plan 68 step 3).
    pub fn hittest_for(&self, target: &str) -> Result<Arc<HitTest>, BrowserError> {
        Ok(self.hit_parts(target)?.1)
    }

    /// The outer error is about the tab; the inner one about the page.
    pub async fn hit_test(&self, target: &str, command: &Value) -> Result<Result<Value, PageError>, BrowserError> {
        let (launched, tester) = self.hit_parts(target)?;
        if command["action"] == "animations" {
            let pauser = launched.pauser.get_or_init(|| AnimationPause::new(launched.cdp.clone(), tester)).clone();
            let action = match command.get("animations") {
                None => "state",
                Some(value) => value.as_str().unwrap_or_default(),
            };
            return Ok(pauser.command(target, action).await);
        }
        Ok(tester.command(target, command).await)
    }

    /// The body of a comment made in Rune, with a cropped screenshot when one can be taken.
    pub async fn comment_body(&self, target: &str, pins: Value) -> Result<Value, BrowserError> {
        let picker = self.picker_for(target)?;
        let mut info = process::find(&self.nexus.state().info, target).cloned().unwrap_or_default();
        if let Some(page) = self.nexus.page_info(target).await? {
            let row = json!([target, page["title"].as_str().unwrap_or(""), page["url"].as_str().unwrap_or("")]);
            if let Some((_, found)) = self.nexus.rows(&[row]).and_then(|r| r.into_iter().next()) {
                info = found;
            }
        }
        let mut body = json!({"target": target, "title": info.0, "url": info.1, "pins": pins});
        comment_message(&body, None).map_err(BrowserError::Invalid)?;
        // A capture failure must not lose the comment.
        if let Ok((raw, width, height)) = picker.screenshot(target).await {
            let pins = body["pins"].clone();
            let cropped = tokio::task::spawn_blocking(move || crop(&raw, width, height, &pins)).await;
            if let Ok(Some(jpeg)) = cropped {
                let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
                body["image"] = json!({"mime": "image/jpeg", "data": data});
            }
        }
        Ok(body)
    }

    /// Clear the owning session's page-size emulation and leave it a notice for its next browser call.
    pub async fn reset_page_size(&self, target: &str) -> bool {
        let Some(session) = self.nexus.owner_of(target) else { return false };
        let changed = self.nexus.reset_emulation(target).await;
        if changed {
            lock(&self.shared).reset_notices.entry(session).or_default().push(PAGE_SIZE_NOTICE.into());
        }
        changed
    }

    fn holder(&self, tab_id: &str) -> Result<&Arc<BrowserProcess>, BrowserError> {
        [&self.nexus, &self.chrome]
            .into_iter()
            .find(|p| p.owner_of(tab_id).is_some())
            .ok_or_else(|| not_found(format!("no session owns tab {tab_id}")))
    }

    pub async fn close_tab(&self, tab_id: &str) -> Result<(), BrowserError> {
        self.holder(tab_id)?.close_tab(tab_id).await
    }

    pub async fn front(&self, tab_id: &str) -> Result<(), BrowserError> {
        self.holder(tab_id)?.front(tab_id).await
    }

    pub async fn screenshot(&self, tab_id: &str) -> Result<(Vec<u8>, &'static str), BrowserError> {
        self.holder(tab_id)?.screenshot(tab_id).await
    }

    pub async fn release(&self, session_ids: &[String]) {
        {
            let mut shared = lock(&self.shared);
            for session in session_ids {
                shared.used.remove(session);
            }
        }
        futures::join!(self.nexus.release(session_ids), self.chrome.release(session_ids));
    }

    /// The turn ended: no hidden phone browser outlives it.
    pub async fn turn_ended(&self, session_id: &str) {
        futures::join!(self.nexus.turn_ended(session_id), self.chrome.turn_ended(session_id));
    }

    pub async fn clear_profile(&self) -> Result<(), BrowserError> {
        self.nexus.clear_profile().await
    }

    pub async fn stop(&self) {
        futures::join!(self.nexus.stop(), self.chrome.stop());
    }

    pub async fn close(&self) {
        futures::join!(self.nexus.close(), self.chrome.close());
        self.ext.close();
    }
}

/// The pins' area of the screenshot (with a margin), at most 1600 px a side, as JPEG.
fn crop(png: &[u8], viewport_width: f64, viewport_height: f64, pins: &Value) -> Option<Vec<u8>> {
    let image = image::load_from_memory(png).ok()?.to_rgb8();
    let (width, height) = image.dimensions();
    if viewport_width <= 0.0 || viewport_height <= 0.0 {
        return None;
    }
    let (sx, sy) = (f64::from(width) / viewport_width, f64::from(height) / viewport_height);
    let pins = pins.as_array()?;
    let edge = |key: &str, size: Option<&str>, pin: &Value| {
        Some(pin[key].as_f64()? + size.map_or(Some(0.0), |s| pin[s].as_f64())?)
    };
    let least = |key| pins.iter().filter_map(|p| edge(key, None, p)).fold(f64::INFINITY, f64::min);
    let most = |key, size| pins.iter().filter_map(|p| edge(key, Some(size), p)).fold(f64::NEG_INFINITY, f64::max);
    let x0 = ((least("x") - 24.0) * sx).max(0.0) as i64;
    let y0 = ((least("y") - 24.0) * sy).max(0.0) as i64;
    let x1 = i64::from(width).min(((most("x", "w") + 24.0) * sx) as i64);
    let y1 = i64::from(height).min(((most("y", "h") + 24.0) * sy) as i64);
    let mut picture = image::DynamicImage::ImageRgb8(image);
    if x1 - x0 > 8 && y1 - y0 > 8 {
        picture = picture.crop_imm(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
    }
    if picture.width() > 1600 || picture.height() > 1600 {
        picture = picture.resize(1600, 1600, image::imageops::FilterType::CatmullRom);
    }
    let mut out = Cursor::new(Vec::new());
    picture.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)).ok()?;
    Some(out.into_inner())
}
