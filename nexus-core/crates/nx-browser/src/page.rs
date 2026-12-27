//! What Core does inside a page over its engine CDP connection: hit testing (`browser_hittest.py`),
//! pausing animations (`browser_pause.py`) and comment screenshots (`browser_picker.py`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::assets::asset;
use crate::cdp::{Cdp, CdpError, DEFAULT_TIMEOUT, lock};

#[derive(Debug)]
pub enum PageError {
    Cdp(CdpError),
    /// Python `ValueError`.
    Value(String),
    /// Python `TypeError`.
    Type(String),
}

impl std::fmt::Display for PageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cdp(e) => e.fmt(f),
            Self::Value(m) | Self::Type(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for PageError {}

impl From<CdpError> for PageError {
    fn from(e: CdpError) -> Self {
        Self::Cdp(e)
    }
}

fn session_id(attached: &Value) -> Result<String, CdpError> {
    attached["sessionId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| CdpError::Failed("Target.attachToTarget returned no sessionId".into()))
}

async fn call(cdp: &dyn Cdp, session: &str, method: &str, params: Value, timeout: Duration) -> Result<Value, CdpError> {
    cdp.send_to(method, params, Some(session), timeout).await
}

async fn attach(cdp: &dyn Cdp, target: &str) -> Result<String, CdpError> {
    let params = json!({"targetId": target, "flatten": true});
    session_id(&cdp.send_to("Target.attachToTarget", params, None, DEFAULT_TIMEOUT).await?)
}

pub const HITTEST_SOURCE: &str = asset!("browser_hittest.js");
pub const HITTEST_WORLD: &str = "nexus-hittest";
pub const HITTEST_ACTIONS: [&str; 3] = ["point", "rect", "selection"];

/// Per-target isolated worlds on one CDP connection. The world is created on first use and recreated after a
/// navigation (the evaluate then fails with a stale context and the command retries once).
pub struct HitTest {
    cdp: Arc<dyn Cdp>,
    pub sessions: Mutex<HashMap<String, String>>,
    contexts: Mutex<HashMap<String, (String, i64)>>,
}

impl HitTest {
    pub fn new(cdp: Arc<dyn Cdp>) -> Self {
        Self { cdp, sessions: Mutex::default(), contexts: Mutex::default() }
    }

    pub async fn session(&self, target: &str) -> Result<String, CdpError> {
        if let Some(session) = lock(&self.sessions).get(target) {
            return Ok(session.clone());
        }
        let session = attach(&*self.cdp, target).await?;
        lock(&self.sessions).insert(target.into(), session.clone());
        call(&*self.cdp, &session, "Page.enable", json!({}), DEFAULT_TIMEOUT).await?;
        call(&*self.cdp, &session, "Runtime.enable", json!({}), DEFAULT_TIMEOUT).await?;
        Ok(session)
    }

    async fn context(&self, target: &str) -> Result<(String, i64), CdpError> {
        if let Some(cached) = lock(&self.contexts).get(target) {
            return Ok(cached.clone());
        }
        let missing = |what: &str| CdpError::Failed(format!("{what} is missing from the reply"));
        let session = self.session(target).await?;
        let cdp = &*self.cdp;
        let tree = call(cdp, &session, "Page.getFrameTree", json!({}), DEFAULT_TIMEOUT).await?;
        let frame = tree["frameTree"]["frame"]["id"].as_str().ok_or_else(|| missing("frame id"))?;
        let params = json!({"frameId": frame, "worldName": HITTEST_WORLD});
        let world = call(cdp, &session, "Page.createIsolatedWorld", params, DEFAULT_TIMEOUT).await?;
        let context = world["executionContextId"].as_i64().ok_or_else(|| missing("executionContextId"))?;
        // The same named world is reused on later calls, so this installs once per document. The script's own
        // guard makes a reinstall harmless.
        let params = json!({"expression": HITTEST_SOURCE, "contextId": context});
        call(cdp, &session, "Runtime.evaluate", params, DEFAULT_TIMEOUT).await?;
        lock(&self.contexts).insert(target.into(), (session.clone(), context));
        Ok((session, context))
    }

    pub fn forget(&self, target: &str) {
        lock(&self.contexts).remove(target);
        lock(&self.sessions).remove(target);
    }

    pub async fn command(&self, target: &str, command: &Value) -> Result<Value, PageError> {
        let started = Instant::now();
        let expression =
            format!("globalThis.__nexusHitTest({})", nx_base::json::py_dumps(command, &Default::default()));
        let unavailable = || PageError::Value("hit testing is unavailable on this page".into());
        for attempt in [1, 2] {
            let (session, context) = self.context(target).await?;
            let params = json!({"expression": expression, "contextId": context, "returnByValue": true});
            let mut result = match call(&*self.cdp, &session, "Runtime.evaluate", params, Duration::from_secs(15)).await
            {
                Ok(result) => result,
                Err(error) => {
                    self.forget(target);
                    match error {
                        CdpError::Failed(_) if attempt == 1 => continue,
                        error => return Err(error.into()),
                    }
                }
            };
            if crate::ext::truthy(result.get("exceptionDetails")) {
                self.forget(target);
                if attempt == 2 {
                    return Err(unavailable());
                }
                continue;
            }
            let mut value = result["result"]["value"].take();
            let Value::Object(map) = &mut value else {
                return Err(PageError::Type("hit testing returned no result".into()));
            };
            let millis = (started.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
            map.insert("roundtrip_ms".into(), json!(millis));
            return Ok(value);
        }
        Err(unavailable())
    }
}

pub const PAUSE_SOURCE: &str = asset!("browser_pause.js");
pub const PAUSE_ACTIONS: [&str; 3] = ["pause", "resume", "state"];
const COUNTS: [&str; 6] = ["animations", "media", "svg", "images", "timers", "frames"];

fn reply(paused: bool, counts: Option<&Map<String, Value>>) -> Value {
    let mut out = Map::new();
    out.insert("paused".into(), paused.into());
    for key in COUNTS {
        out.insert(key.into(), counts.and_then(|c| c.get(key)).cloned().unwrap_or_else(|| 0.into()));
    }
    Value::Object(out)
}

async fn release(cdp: &dyn Cdp, session: &str) {
    let timeout = Duration::from_secs(5);
    // The page or the connection may be gone; there is then nothing left to release.
    if call(cdp, session, "Animation.setPlaybackRate", json!({"playbackRate": 1}), timeout).await.is_ok() {
        let _ = call(cdp, session, "Animation.disable", json!({}), timeout).await;
    }
}

/// Releases a half-made pause if its future fails or is dropped.
struct ReleaseGuard(Option<(Arc<dyn Cdp>, String)>);

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        if let Some((cdp, session)) = self.0.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move { release(&*cdp, &session).await });
        }
    }
}

/// Per-target pause state on one CDP connection; shares [`HitTest`]'s page sessions.
///
/// Three layers freeze a page: CSS animations, transitions and Web Animations through
/// `Animation.setPlaybackRate(0)`; requestAnimationFrame and timer callbacks, SVG SMIL, media and GIFs through
/// `browser_pause.js` in the page's main world (a page's own scripts are what it has to stop); and the state is
/// Core's: a main-frame navigation or reload ends the pause and sets the playback rate back. CDP virtual time
/// was tried and rejected: it stops timers but not rAF or CSS, and leaving `pause` fast-forwards every pending
/// timer instead of returning to real time.
pub struct AnimationPause {
    cdp: Arc<dyn Cdp>,
    hit: Arc<HitTest>,
    held: Mutex<HashMap<String, Map<String, Value>>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl AnimationPause {
    pub fn new(cdp: Arc<dyn Cdp>, hit: Arc<HitTest>) -> Arc<Self> {
        let me = Arc::new(Self { cdp: cdp.clone(), hit, held: Mutex::default(), locks: Mutex::default() });
        let weak: Weak<Self> = Arc::downgrade(&me);
        cdp.listeners().add(Arc::new(move |message| {
            if let Some(me) = weak.upgrade() {
                me.event(message);
            }
        }));
        me
    }

    fn event(&self, message: &Value) {
        if message["method"] != "Page.frameNavigated" || message["params"]["frame"].get("parentId").is_some() {
            return;
        }
        let Some(session) = message["sessionId"].as_str() else { return };
        let targets: Vec<String> =
            lock(&self.hit.sessions).iter().filter(|(_, s)| *s == session).map(|(t, _)| t.clone()).collect();
        for target in targets {
            if lock(&self.held).remove(&target).is_some() {
                let (cdp, session) = (self.cdp.clone(), session.to_owned());
                tokio::spawn(async move { release(&*cdp, &session).await });
            }
        }
    }

    async fn main(&self, session: &str, action: &str) -> Result<Value, CdpError> {
        let action = nx_base::json::py_dumps(&action.into(), &Default::default());
        let params = json!({"expression": format!("({PAUSE_SOURCE})({action})"), "returnByValue": true});
        let mut result = call(&*self.cdp, session, "Runtime.evaluate", params, Duration::from_secs(15)).await?;
        let failed = crate::ext::truthy(result.get("exceptionDetails"));
        let value = result["result"]["value"].take();
        if failed || !value.is_object() {
            return Err(CdpError::Failed("the page did not accept the animation command".into()));
        }
        Ok(value)
    }

    pub async fn command(&self, target: &str, action: &str) -> Result<Value, PageError> {
        if !PAUSE_ACTIONS.contains(&action) {
            return Err(PageError::Value("action must be pause, resume or state".into()));
        }
        let turn = lock(&self.locks).entry(target.into()).or_default().clone();
        let _turn = turn.lock().await;
        let session = self.hit.session(target).await?;
        let held = lock(&self.held).get(target).cloned();
        if action != "pause" && held.is_none() {
            return Ok(reply(false, None));
        }
        let ten = Duration::from_secs(10);
        match action {
            "state" => {
                // A new document the navigation event missed has no shim state; do not keep claiming a pause.
                if !crate::ext::truthy(self.main(&session, "state").await?.get("paused")) {
                    lock(&self.held).remove(target);
                    release(&*self.cdp, &session).await;
                    return Ok(reply(false, None));
                }
                Ok(reply(true, held.as_ref()))
            }
            "pause" => {
                call(&*self.cdp, &session, "Animation.enable", json!({}), ten).await?;
                let mut guard = ReleaseGuard(Some((self.cdp.clone(), session.clone())));
                let frozen = async {
                    call(&*self.cdp, &session, "Animation.setPlaybackRate", json!({"playbackRate": 0}), ten).await?;
                    self.main(&session, "pause").await
                }
                .await;
                if frozen.is_err() {
                    release(&*self.cdp, &session).await;
                }
                guard.0 = None;
                let page = frozen?;
                let params = json!({"expression": "document.getAnimations().length", "returnByValue": true});
                let counted = call(&*self.cdp, &session, "Runtime.evaluate", params, ten).await?;
                let animations = counted["result"]["value"].as_f64().unwrap_or(0.0) as i64;
                let mut counts = Map::new();
                counts.insert("animations".into(), animations.into());
                for key in ["media", "svg", "images", "timers", "frames"] {
                    let value = if key == "timers" { 0.into() } else { page[key].clone() };
                    counts.insert(key.into(), value);
                }
                let result = reply(true, Some(&counts));
                lock(&self.held).insert(target.into(), counts);
                Ok(result)
            }
            _ => {
                let mut counts = lock(&self.held).remove(target).unwrap_or_default();
                let mut guard = ReleaseGuard(Some((self.cdp.clone(), session.clone())));
                let page = self.main(&session, "resume").await;
                release(&*self.cdp, &session).await;
                guard.0 = None;
                counts.insert("timers".into(), page?["timers"].clone());
                Ok(reply(false, Some(&counts)))
            }
        }
    }
}

type Attached = watch::Receiver<Option<Result<(), CdpError>>>;

#[derive(Default)]
struct Pages {
    sessions: HashMap<String, String>,
    ready: HashMap<String, (Attached, tokio::task::AbortHandle)>,
    pending: HashSet<String>,
}

/// Captures comment screenshots on Core's engine CDP connection.
pub struct Picker {
    cdp: Arc<dyn Cdp>,
    pages: Mutex<Pages>,
    listener: Mutex<Option<u64>>,
}

impl Picker {
    pub fn new(cdp: Arc<dyn Cdp>) -> Arc<Self> {
        let me = Arc::new(Self { cdp: cdp.clone(), pages: Mutex::default(), listener: Mutex::default() });
        let weak = Arc::downgrade(&me);
        let id = cdp.listeners().add(Arc::new(move |message| {
            if let Some(me) = weak.upgrade() {
                me.event(message);
            }
        }));
        *lock(&me.listener) = Some(id);
        me
    }

    fn event(self: &Arc<Self>, message: &Value) {
        let params = &message["params"];
        match message["method"].as_str() {
            Some("Target.attachedToTarget" | "Target.targetInfoChanged" | "Target.targetCreated")
                if params["targetInfo"]["type"] == "page" =>
            {
                let Some(target) = params["targetInfo"]["targetId"].as_str() else { return };
                let mut pages = lock(&self.pages);
                if !pages.pending.insert(target.into()) {
                    return;
                }
                let (tx, rx) = watch::channel(None);
                let me = self.clone();
                let owned = target.to_owned();
                let task = tokio::spawn(async move {
                    let _ = tx.send(Some(me.attach(&owned).await));
                });
                pages.ready.insert(target.into(), (rx, task.abort_handle()));
            }
            Some("Target.detachedFromTarget") => {
                let session = params["sessionId"].as_str();
                let mut pages = lock(&self.pages);
                let gone: Vec<String> = pages
                    .sessions
                    .iter()
                    .filter(|(_, s)| Some(s.as_str()) == session)
                    .map(|(t, _)| t.clone())
                    .collect();
                for target in gone {
                    pages.sessions.remove(&target);
                    pages.ready.remove(&target);
                    pages.pending.remove(&target);
                }
            }
            Some("Target.targetDestroyed") => {
                let Some(target) = params["targetId"].as_str() else { return };
                let mut pages = lock(&self.pages);
                pages.sessions.remove(target);
                if let Some((_, task)) = pages.ready.remove(target) {
                    task.abort();
                }
                pages.pending.remove(target);
            }
            _ => {}
        }
    }

    pub async fn attach(&self, target: &str) -> Result<(), CdpError> {
        let session = attach(&*self.cdp, target).await?;
        lock(&self.pages).sessions.insert(target.into(), session.clone());
        call(&*self.cdp, &session, "Page.enable", json!({}), DEFAULT_TIMEOUT).await?;
        call(&*self.cdp, &session, "Runtime.enable", json!({}), DEFAULT_TIMEOUT).await?;
        Ok(())
    }

    /// `(png, viewport width, viewport height)`.
    pub async fn screenshot(&self, target: &str) -> Result<(Vec<u8>, f64, f64), CdpError> {
        let ready = lock(&self.pages).ready.get(target).map(|(rx, _)| rx.clone());
        if let Some(mut ready) = ready {
            let done =
                ready.wait_for(Option::is_some).await.map_err(|_| CdpError::Failed("attach cancelled".into()))?;
            if let Some(Err(error)) = done.as_ref() {
                return Err(error.clone());
            }
        }
        let missing = || CdpError::Failed(format!("no session for tab {target}"));
        let session = lock(&self.pages).sessions.get(target).cloned().ok_or_else(missing)?;
        let params = json!({"expression": "({width:innerWidth,height:innerHeight})", "returnByValue": true});
        let dimensions = call(&*self.cdp, &session, "Runtime.evaluate", params, DEFAULT_TIMEOUT).await?;
        let size = &dimensions["result"]["value"];
        let params = json!({"format": "png"});
        let result = call(&*self.cdp, &session, "Page.captureScreenshot", params, DEFAULT_TIMEOUT).await?;
        let data = result["data"].as_str().and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
        match (data, size["width"].as_f64(), size["height"].as_f64()) {
            (Some(data), Some(width), Some(height)) => Ok((data, width, height)),
            _ => Err(CdpError::Failed("the screenshot reply was not readable".into())),
        }
    }

    pub fn close(&self) {
        if let Some(id) = lock(&self.listener).take() {
            self.cdp.listeners().remove(id);
        }
        for (_, task) in lock(&self.pages).ready.values() {
            task.abort();
        }
    }
}
