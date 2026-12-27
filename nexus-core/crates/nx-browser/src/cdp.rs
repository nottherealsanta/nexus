//! A small async CDP client for the browser Core launches itself (`browser_cdp.py`).
//!
//! Only what the launch recipe needs: send a method and await its result, and react to
//! `Target.attachedToTarget` for new pages (so focus emulation is enabled on every page).
//! browser-use keeps its own connection; this one never drives the agent's tabs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// A CDP method returned an error, the connection closed, or it did not answer in time.
#[derive(Clone, Debug, PartialEq)]
pub enum CdpError {
    Failed(String),
    Timeout,
}

impl std::fmt::Display for CdpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(message) => f.write_str(message),
            Self::Timeout => Ok(()),
        }
    }
}

impl std::error::Error for CdpError {}

/// Called with each event message (`method`, `params`, `sessionId`).
pub type Listener = Arc<dyn Fn(&Value) + Send + Sync>;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The listeners of one connection.
#[derive(Default)]
pub struct Listeners {
    next: AtomicU64,
    items: Mutex<Vec<(u64, Listener)>>,
}

impl Listeners {
    pub fn add(&self, listener: Listener) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.items).push((id, listener));
        id
    }

    pub fn remove(&self, id: u64) {
        lock(&self.items).retain(|(other, _)| *other != id);
    }

    pub fn emit(&self, message: &Value) {
        let items: Vec<Listener> = lock(&self.items).iter().map(|(_, l)| l.clone()).collect();
        for listener in items {
            listener(message);
        }
    }
}

#[async_trait]
pub trait Cdp: Send + Sync {
    async fn send_to(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, CdpError>;

    fn listeners(&self) -> &Listeners;

    async fn close(&self) {}
}

/// Shorthands over [`Cdp::send_to`].
pub async fn send(cdp: &dyn Cdp, method: &str, params: Value) -> Result<Value, CdpError> {
    cdp.send_to(method, params, None, DEFAULT_TIMEOUT).await
}

async fn focus_session(cdp: &dyn Cdp, session_id: &str) {
    // A page that is already gone needs no focus.
    let _ = cdp
        .send_to("Emulation.setFocusEmulationEnabled", json!({"enabled": true}), Some(session_id), DEFAULT_TIMEOUT)
        .await;
}

/// Enable focus emulation on one page, attaching it if it is not attached already.
pub async fn focus(cdp: &dyn Cdp, target_id: &str) {
    let attached = send(cdp, "Target.attachToTarget", json!({"targetId": target_id, "flatten": true})).await;
    // A failure means auto-attach already enabled it.
    if let Ok(attached) = attached
        && let Some(session) = attached["sessionId"].as_str()
    {
        focus_session(cdp, session).await;
    }
}

pub async fn enable_focus_on_new_pages(cdp: &dyn Cdp) -> Result<(), CdpError> {
    send(cdp, "Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}))
        .await
        .map(|_| ())
}

type Pending = HashMap<u64, oneshot::Sender<Result<Value, CdpError>>>;

struct Inner {
    id: AtomicU64,
    /// `None` once the connection has closed: nothing more can be answered.
    pending: Mutex<Option<Pending>>,
    out: mpsc::UnboundedSender<Message>,
    listeners: Listeners,
}

/// The WebSocket client.
pub struct CdpClient {
    inner: Arc<Inner>,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Drop for CdpClient {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl CdpClient {
    pub async fn connect(url: &str, timeout: Duration) -> Result<Arc<Self>, CdpError> {
        let config =
            WebSocketConfig::default().max_message_size(Some(64 * 1024 * 1024)).max_frame_size(Some(64 * 1024 * 1024));
        let connecting = tokio_tungstenite::connect_async_with_config(url, Some(config), false);
        let (socket, _) = tokio::time::timeout(timeout, connecting)
            .await
            .map_err(|_| CdpError::Timeout)?
            .map_err(|error| CdpError::Failed(error.to_string()))?;
        let (mut sink, mut stream) = socket.split();
        let (out, mut outgoing) = mpsc::unbounded_channel::<Message>();
        let inner = Arc::new(Inner {
            id: AtomicU64::new(0),
            pending: Mutex::new(Some(HashMap::new())),
            out,
            listeners: Listeners::default(),
        });
        let writer = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                let closing = matches!(message, Message::Close(_));
                if sink.send(message).await.is_err() || closing {
                    break;
                }
            }
        });
        let weak = Arc::downgrade(&inner);
        let reader = tokio::spawn(async move {
            let mut failure = String::from("CDP connection closed");
            while let Some(next) = stream.next().await {
                let text = match next {
                    Ok(Message::Text(text)) => text.to_string(),
                    Ok(Message::Binary(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                    Ok(_) => continue,
                    Err(error) => {
                        failure = format!("CDP connection closed: {error}");
                        break;
                    }
                };
                let message: Value = match serde_json::from_str(&text) {
                    Ok(message) => message,
                    Err(error) => {
                        failure = format!("CDP connection closed: {error}");
                        break;
                    }
                };
                let Some(inner) = weak.upgrade() else { return };
                dispatch(&inner, message);
            }
            if let Some(inner) = weak.upgrade() {
                fail(&inner, &failure);
            }
        });
        Ok(Arc::new(Self { inner, tasks: vec![reader.abort_handle(), writer.abort_handle()] }))
    }
}

fn fail(inner: &Inner, message: &str) {
    for (_, waiter) in lock(&inner.pending).take().into_iter().flatten() {
        let _ = waiter.send(Err(CdpError::Failed(message.to_owned())));
    }
}

fn dispatch(inner: &Arc<Inner>, message: Value) {
    if let Some(id) = message.get("id") {
        let waiter = id.as_u64().and_then(|id| lock(&inner.pending).as_mut().and_then(|p| p.remove(&id)));
        if let Some(waiter) = waiter {
            let result = match message.get("error") {
                Some(error) => Err(CdpError::Failed(format!("CDP: {}", crate::py::repr(error)))),
                None => Ok(message.get("result").cloned().unwrap_or_else(|| json!({}))),
            };
            let _ = waiter.send(result);
        }
        return;
    }
    if message["method"].as_str().is_none_or(str::is_empty) {
        return;
    }
    inner.listeners.emit(&message);
    let params = &message["params"];
    if message["method"] == "Target.attachedToTarget"
        && params["targetInfo"]["type"] == "page"
        && let Some(session) = params["sessionId"].as_str().filter(|s| !s.is_empty())
    {
        let session = session.to_owned();
        let inner = inner.clone();
        // Ends by itself: the request times out or the connection closes.
        tokio::spawn(async move {
            let params = json!({"enabled": true});
            let _ =
                request(&inner, "Emulation.setFocusEmulationEnabled", params, Some(&session), DEFAULT_TIMEOUT).await;
        });
    }
}

async fn request(
    inner: &Inner,
    method: &str,
    params: Value,
    session_id: Option<&str>,
    timeout: Duration,
) -> Result<Value, CdpError> {
    let id = inner.id.fetch_add(1, Ordering::Relaxed) + 1;
    let mut message = json!({"id": id, "method": method, "params": if params.is_null() { json!({}) } else { params }});
    if let Some(session) = session_id {
        message["sessionId"] = session.into();
    }
    let (tx, rx) = oneshot::channel();
    match lock(&inner.pending).as_mut() {
        Some(pending) => pending.insert(id, tx),
        None => return Err(CdpError::Failed("CDP connection closed".into())),
    };
    // Removes the entry however this future ends, including when it is dropped.
    struct Forget<'a>(&'a Inner, u64);
    impl Drop for Forget<'_> {
        fn drop(&mut self) {
            if let Some(pending) = lock(&self.0.pending).as_mut() {
                pending.remove(&self.1);
            }
        }
    }
    let _forget = Forget(inner, id);
    let text = nx_base::json::py_dumps(&message, &Default::default());
    if inner.out.send(Message::text(text)).is_err() {
        return Err(CdpError::Failed("CDP connection closed".into()));
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(CdpError::Failed("CDP connection closed".into())),
        Err(_) => Err(CdpError::Timeout),
    }
}

#[async_trait]
impl Cdp for CdpClient {
    async fn send_to(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        request(&self.inner, method, params, session_id, timeout).await
    }

    fn listeners(&self) -> &Listeners {
        &self.inner.listeners
    }

    async fn close(&self) {
        let _ = self.inner.out.send(Message::Close(None));
        for task in &self.tasks {
            task.abort();
        }
        fail(&self.inner, "CDP connection closed");
    }
}
