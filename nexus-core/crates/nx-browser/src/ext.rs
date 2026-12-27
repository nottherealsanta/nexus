//! The Nexus extension's channel to Core (`browser_ext.py`, plans 62.4 and 62.5).
//!
//! Only Nexus Browser loads the extension. At each launch Core writes `config.json` into the copied extension
//! (`{"core": "http://127.0.0.1:<port>", "token": <random per launch>}`); the extension's service worker keeps
//! a WebSocket to `/api/browser/ext/connect` (first frame `{"type": "hello", "token": …}`) and posts
//! point-and-comment messages to `/api/browser/ext/comment` with the token as a bearer. The token is never the
//! main API token and the main token is never accepted on these routes. Core pushes `{"type": "state",
//! "targets": {<targetId>: {session, title, working}}}`: the owned CDP targets of the Nexus browser. The
//! extension maps its own Chrome tab ids to those target ids with `chrome.debugger.getTargets` (no attach, so
//! no infobar), so a page can neither claim another session's tab nor see the token.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::future::BoxFuture;
use nx_types::Text;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::cdp::lock;

pub const PING_SECONDS: f64 = 20.0; // the extension pings this often, which keeps its MV3 service worker alive
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_PINS: usize = 20;
pub const MAX_GROUP_ELEMENTS: usize = 20;
pub const MAX_IMAGE_B64: usize = 8 * 1024 * 1024 * 4 / 3 + 64;
pub const ORIGIN: &str = "browser"; // the message `origin` clients label `via Browser`
pub const IMAGE_MIMES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

pub fn is_loopback(host: Option<&str>) -> bool {
    host.and_then(|h| h.parse::<IpAddr>().ok()).is_some_and(|ip| ip.is_loopback())
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => crate::py::repr(other),
    }
}

fn collapse(text: &str) -> String {
    text.split(nx_base::compat::is_py_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

fn clip(text: String, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text;
    }
    let head: String = text.chars().take(limit - 1).collect();
    format!("{}…", head.trim_end_matches(nx_base::compat::is_py_space))
}

/// One short line of untrusted page text: whitespace collapsed, quotes softened, truncated.
fn line(value: Option<&Value>, limit: usize) -> String {
    clip(collapse(&text_of(value)).replace('"', "'"), limit)
}

/// One line of untrusted element HTML: whitespace collapsed, control characters dropped, clipped. Unlike
/// `line` it keeps quotes, so the snippet stays readable as HTML; it is still page data, never markup Core
/// interprets.
fn html(value: Option<&Value>) -> String {
    let text: String = collapse(&text_of(value))
        .chars()
        .filter(|&c| !matches!(c, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\x7f'))
        .collect();
    clip(text, 400)
}

/// A chip label, at most about 40 characters.
fn label(value: String) -> String {
    clip(value, 40)
}

fn number(value: Option<&Value>) -> Result<i64, String> {
    match value.and_then(Value::as_f64) {
        Some(n) if !n.is_nan() && n.abs() <= 1e7 => Ok(n.round_ties_even() as i64),
        _ => Err("pin position and size must be numbers".into()),
    }
}

pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `(target, parts, images)`.
pub type CommentMessage = (String, Vec<Text>, Vec<Value>);

/// Parse a point-and-comment post; `Err` on a malformed one.
///
/// The parts are what the model reads and the timeline shows, in order: a visible text part per pin with the
/// (optional) tab owner and the user's comment, then that pin's collapsed chip holding the element or region
/// info. The model reads each chip's `text`; clients show its short `label`. `owner_title` names the tab's
/// owner when the message goes to a root session instead, adding `in <owner_title>'s tab`.
pub fn comment_message(body: &Value, owner_title: Option<&str>) -> Result<CommentMessage, String> {
    let body = body.as_object().ok_or("body must be an object")?;
    let target = body
        .get("target")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty() && t.chars().count() <= 128)
        .ok_or("target must be the tab's CDP target id")?;
    let pins = body
        .get("pins")
        .and_then(Value::as_array)
        .filter(|p| (1..=MAX_PINS).contains(&p.len()))
        .ok_or_else(|| format!("pins must hold 1 to {MAX_PINS} entries"))?;
    let owner = owner_title.filter(|t| !t.is_empty()).map(|t| Value::from(t.to_owned()));
    let place = owner.map(|o| format!(" in {}'s tab", line(Some(&o), 80))).unwrap_or_default();
    let header =
        format!("Browser comment on {} (\"{}\"){place}:", line(body.get("url"), 500), line(body.get("title"), 120));
    let mut parts = Vec::new();
    for (index, pin) in pins.iter().enumerate() {
        let index = index + 1;
        let pin = pin.as_object().ok_or("each pin must be an object")?;
        let size = |m: &Map<String, Value>| -> Result<(i64, i64, i64, i64), String> {
            Ok((number(m.get("x"))?, number(m.get("y"))?, number(m.get("w"))?, number(m.get("h"))?))
        };
        let (x, y, w, h) = size(pin)?;
        let comment = line(pin.get("comment"), 2000);
        let selector = line(pin.get("selector"), 200);
        let kind = match pin.get("kind") {
            Some(kind) if truthy(Some(kind)) => kind.as_str().unwrap_or_default(),
            _ if truthy(pin.get("region")) => "region",
            _ => "element",
        };
        if !["element", "region", "group", "text"].contains(&kind) {
            return Err("a pin kind must be element, region, group or text".into());
        }
        let (role, name) = (line(pin.get("role"), 40), line(pin.get("name"), 80));
        let (short, chip) = if kind == "region" || (kind == "element" && selector.is_empty()) {
            (label(format!("region {x},{y} {w}×{h}")), format!("[region {index}: at {x},{y} {w}×{h}]"))
        } else if kind == "text" {
            let selected = line(pin.get("text"), 2000);
            if selected.is_empty() {
                return Err("a text pin needs the selected text".into());
            }
            let mut chip = format!("[text {index}: \"{selected}\" · at {x},{y} {w}×{h}");
            let mut what = Vec::new();
            if !selector.is_empty() {
                what.push(format!("selector {selector}"));
            }
            if !role.is_empty() {
                what.push(format!("role {role}"));
            }
            if !name.is_empty() {
                what.push(format!("\"{name}\""));
            }
            if !what.is_empty() {
                chip += &format!("\nin {}", what.join(" · "));
            }
            chip.push(']');
            (label(format!("text: \"{selected}\"")), chip)
        } else if kind == "group" {
            let members = pin
                .get("elements")
                .and_then(Value::as_array)
                .filter(|m| (1..=MAX_GROUP_ELEMENTS).contains(&m.len()))
                .ok_or_else(|| format!("a group pin needs 1 to {MAX_GROUP_ELEMENTS} elements"))?;
            let count = members.len();
            let word = if count == 1 { "element" } else { "elements" };
            let mut chip = format!("[group {index}: {count} {word} · at {x},{y} {w}×{h}");
            for (n, member) in members.iter().enumerate() {
                let member = member.as_object().ok_or("each group element must be an object")?;
                let member_selector = line(member.get("selector"), 200);
                let member_role = line(member.get("role"), 40);
                let member_name = line(member.get("name"), 80);
                let (mx, my, mw, mh) = size(member)?;
                let mut clause = if member_selector.is_empty() {
                    "element".to_owned()
                } else {
                    format!("selector {member_selector}")
                };
                if !member_role.is_empty() {
                    clause += &format!(" · role {member_role}");
                }
                if !member_name.is_empty() {
                    clause += &format!(" · \"{member_name}\"");
                }
                chip += &format!("\n{}. {clause} · at {mx},{my} {mw}×{mh}", n + 1);
            }
            chip.push(']');
            (label(format!("group: {count} {word}")), chip)
        } else {
            let mut what = format!("selector {selector}");
            if !role.is_empty() {
                what += &format!(" · role {role}");
            }
            if !name.is_empty() {
                what += &format!(" · \"{name}\"");
            }
            let mut chip = format!("[element {index}: {what} · at {x},{y} {w}×{h}");
            let snippet = html(pin.get("html"));
            if !snippet.is_empty() {
                chip += &format!("\nhtml: {snippet}");
            }
            chip.push(']');
            (label(format!("element: {selector}")), chip)
        };
        let head = if index == 1 { header.as_str() } else { "" };
        let said = if comment.is_empty() { String::new() } else { format!(" {comment}") };
        parts.push(Text::new(format!("{head}\n{index}.{said} ")));
        let mut part = Text::new(chip);
        part.collapsed = true;
        part.label = Some(short);
        parts.push(part);
    }
    if !pins.iter().any(|p| p.is_object() && !line(p.get("comment"), 1).is_empty()) {
        return Err("write a comment on at least one pin".into());
    }
    let mut images = Vec::new();
    if let Some(image) = body.get("image").filter(|i| !i.is_null()) {
        let mime = image.get("mime").and_then(Value::as_str).filter(|m| IMAGE_MIMES.contains(m));
        let data = image.get("data").and_then(Value::as_str).filter(|d| !d.is_empty() && d.len() <= MAX_IMAGE_B64);
        let (Some(mime), Some(data)) = (mime, data) else {
            return Err("image must be {mime: png|jpeg|webp, data: base64} of at most 8 MiB".into());
        };
        let ext = mime.split_once('/').map_or("", |(_, e)| e).replace("jpeg", "jpg");
        images
            .push(json!({"name": format!("browser-comment.{ext}"), "data_url": format!("data:{mime};base64,{data}")}));
    }
    Ok((target.to_owned(), parts, images))
}

/// What the server sends on an extension WebSocket.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    /// Accept the connection (always before any text).
    Accept,
    Text(String),
    Close(u16),
}

type State = dyn Fn() -> Value + Send + Sync;
type OnInput = Arc<dyn Fn(&str) + Send + Sync>;
type OnInspect = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Default)]
struct Hub {
    token: Option<String>,
    core_url: String, // the daemon's URL; the extension always gets its loopback form
    sockets: HashMap<u64, mpsc::UnboundedSender<Frame>>,
    next: u64,
    last: Option<Value>,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// The token, the connected service workers and the state pushed to them. `state()` computes the current
/// `targets` (called from the push loop and on `poke()`); nothing is pushed unless it changed.
pub struct ExtensionHub {
    state: Box<State>,
    pub interval: Duration,
    hub: Mutex<Hub>,
    on_input: OnceLock<OnInput>,
    on_inspect: OnceLock<OnInspect>,
}

struct Socket(Arc<ExtensionHub>, u64);

impl Drop for Socket {
    fn drop(&mut self) {
        lock(&self.0.hub).sockets.remove(&self.1);
    }
}

impl ExtensionHub {
    pub fn new(state: Box<State>, interval: Duration) -> Arc<Self> {
        Arc::new(Self {
            state,
            interval,
            hub: Mutex::default(),
            on_input: OnceLock::new(),
            on_inspect: OnceLock::new(),
        })
    }

    /// `on_input`: the user did something in an owned page. `on_inspect`: the user started point-and-comment.
    pub fn hooks(&self, on_input: OnInput, on_inspect: OnInspect) {
        let _ = self.on_input.set(on_input);
        let _ = self.on_inspect.set(on_inspect);
    }

    pub fn set_core_url(&self, url: &str) {
        lock(&self.hub).core_url = url.to_owned();
    }

    pub fn loopback_url(&self) -> String {
        let url = lock(&self.hub).core_url.clone();
        match reqwest::Url::parse(&url).ok().and_then(|u| u.port()) {
            Some(port) if port != 0 => format!("http://127.0.0.1:{port}"),
            _ => String::new(),
        }
    }

    /// A fresh token for a new browser launch (the old one stops working) and the `config.json` to write.
    pub fn new_launch(&self) -> Value {
        let token = crate::util::token_urlsafe(32);
        lock(&self.hub).token = Some(token.clone());
        json!({"core": self.loopback_url(), "token": token})
    }

    /// The browser is gone: its token stops working and its sockets close.
    pub fn revoke(&self) {
        let mut hub = lock(&self.hub);
        hub.token = None;
        hub.last = None;
        for (_, socket) in hub.sockets.drain() {
            let _ = socket.send(Frame::Close(4401));
        }
    }

    pub fn authorized(&self, given: Option<&str>) -> bool {
        match (&lock(&self.hub).token, given) {
            (Some(token), Some(given)) if !token.is_empty() && token.len() == given.len() => {
                token.bytes().zip(given.bytes()).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
            }
            _ => false,
        }
    }

    pub fn connected(&self) -> bool {
        !lock(&self.hub).sockets.is_empty()
    }

    pub fn snapshot(&self) -> Value {
        let mut payload = json!({"type": "state"});
        if let (Value::Object(payload), Value::Object(state)) = (&mut payload, (self.state)()) {
            payload.extend(state);
        }
        payload
    }

    /// One service-worker connection: hello with the token, then state out, pings in. `incoming` yields the
    /// text frames (it ends when the peer leaves); the server applies `outgoing` in order.
    pub async fn serve(
        self: &Arc<Self>,
        peer_host: Option<&str>,
        mut incoming: mpsc::Receiver<String>,
        outgoing: mpsc::UnboundedSender<Frame>,
    ) {
        if !is_loopback(peer_host) {
            let _ = outgoing.send(Frame::Close(4403));
            return;
        }
        let _ = outgoing.send(Frame::Accept);
        let hello = tokio::time::timeout(HELLO_TIMEOUT, incoming.recv()).await;
        let hello: Option<Value> = hello.ok().flatten().and_then(|t| serde_json::from_str(&t).ok());
        if !hello.is_some_and(|h| h["type"] == "hello" && self.authorized(h["token"].as_str())) {
            let _ = outgoing.send(Frame::Close(4401));
            return;
        }
        let id = {
            let mut hub = lock(&self.hub);
            hub.next += 1;
            let id = hub.next;
            hub.sockets.insert(id, outgoing.clone());
            id
        };
        let _socket = Socket(self.clone(), id);
        self.ensure_task();
        let send = |payload: &Value| outgoing.send(Frame::Text(nx_base::json::dumps_string(payload))).is_ok();
        if !send(&self.snapshot()) {
            return;
        }
        while let Some(text) = incoming.recv().await {
            let Ok(message) = serde_json::from_str::<Value>(&text) else { break }; // the worker reconnects
            let target = message["target"].as_str();
            match (message["type"].as_str(), target) {
                (Some("ping"), _) if !send(&json!({"type": "pong"})) => break,
                (Some("input"), Some(target)) => {
                    if let Some(on_input) = self.on_input.get() {
                        on_input(target);
                    }
                }
                (Some("inspect"), Some(target)) => {
                    if let Some(on_inspect) = self.on_inspect.get() {
                        on_inspect(target.to_owned()).await;
                    }
                }
                _ => {}
            }
        }
    }

    fn ensure_task(self: &Arc<Self>) {
        let mut hub = lock(&self.hub);
        if hub.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let me = self.clone();
        hub.task = Some(tokio::spawn(async move {
            while me.connected() {
                me.push(false);
                tokio::time::sleep(me.interval).await;
            }
        }));
    }

    pub fn push(&self, force: bool) {
        if !self.connected() {
            return;
        }
        let payload = self.snapshot();
        let mut hub = lock(&self.hub);
        if !force && hub.last.as_ref() == Some(&payload) {
            return;
        }
        let text = nx_base::json::dumps_string(&payload);
        hub.last = Some(payload);
        hub.sockets.retain(|_, socket| socket.send(Frame::Text(text.clone())).is_ok());
    }

    /// Something that changes the state happened: push now rather than at the next tick.
    pub fn poke(self: &Arc<Self>) {
        if self.connected() && tokio::runtime::Handle::try_current().is_ok() {
            // Spawned: the caller may hold the lock `state()` reads.
            let me = self.clone();
            tokio::spawn(async move { me.push(false) });
        }
    }

    pub fn close(&self) {
        let mut hub = lock(&self.hub);
        if let Some(task) = hub.task.take() {
            task.abort();
        }
        for (_, socket) in hub.sockets.drain() {
            let _ = socket.send(Frame::Close(4401));
        }
    }
}
