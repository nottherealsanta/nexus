//! The holder's view, and moving it (docs/manager.md 10.5).
//!
//! Only the call's holder counts. `navigate` returns only after the client answers, or after the timeout, so the
//! Manager never says "opened it" for a move that did not happen. Every move pushes the view the user was in;
//! `back` pops it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::oneshot;

use crate::retrieval::lock;

pub const NAVIGATE_TIMEOUT: Duration = Duration::from_secs(5);
pub const BACK_DEPTH: usize = 10;

/// What the Manager needs from the server's per-stream view store.
pub trait ViewSource: Send + Sync {
    /// `{"project", "session", "panel"}` as the stream last reported it.
    fn view_for(&self, stream_id: &str) -> Option<Value>;
    /// Whether the client's event stream `stream_id` is connected.
    fn has_stream(&self, stream_id: &str) -> bool;
    /// Register the callback for a stream that closed (Python `views.on_detach`). The default does nothing;
    /// then the server calls [`ManagerService::on_stream_closed`] itself.
    fn on_detach(&self, _callback: Arc<dyn Fn(&str) + Send + Sync>) {}
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub project: Option<String>,
    pub session: Option<String>,
    pub panel: Option<String>,
}

impl View {
    pub fn is_empty(&self) -> bool {
        self.project.is_none() && self.session.is_none()
    }
}

type Reply = (bool, Option<String>);

#[derive(Default)]
struct Inner {
    back: Vec<View>,
    pending: HashMap<String, (String, oneshot::Sender<Reply>)>,
}

/// Removes the pending request however `navigate` ends, including being dropped.
struct Pending<'a>(&'a Mutex<Inner>, String);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        lock(self.0).pending.remove(&self.1);
    }
}

pub struct HolderView {
    views: Option<Arc<dyn ViewSource>>,
    timeout: Duration,
    inner: Mutex<Inner>,
}

impl HolderView {
    pub fn new(views: Option<Arc<dyn ViewSource>>, timeout: Duration) -> Self {
        Self { views, timeout, inner: Mutex::default() }
    }

    /// A new call, or the call moved to another client: the old history means nothing there.
    pub fn reset(&self) {
        let mut inner = lock(&self.inner);
        inner.back.clear();
        inner.pending.clear(); // dropping the senders ends the waits
    }

    /// Whether the stream is connected, as the server's view store knows.
    pub fn has_stream(&self, stream_id: &str) -> bool {
        self.views.as_ref().is_some_and(|views| views.has_stream(stream_id))
    }

    /// The holder's last reported view, or `None` when it has reported none.
    pub fn current(&self, stream_id: Option<&str>) -> Option<View> {
        let reported = self.views.as_ref()?.view_for(stream_id?)?;
        let get = |key: &str| reported.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(View { project: get("project"), session: get("session"), panel: get("panel") })
    }

    /// Move the holder and wait for its answer. Returns the view the user was in before; `Err` is what the
    /// Manager may say.
    pub async fn navigate(
        &self,
        stream_id: Option<&str>,
        publish: impl FnOnce(Map<String, Value>) + Send,
        target: Option<View>,
        back: bool,
    ) -> Result<Option<View>, String> {
        let stream_id = stream_id.ok_or("no client is holding the call")?;
        let before = self.current(Some(stream_id));
        let target = if back {
            Some(lock(&self.inner).back.last().cloned().ok_or("there is no earlier view to go back to")?)
        } else {
            target
        };
        let target = target.ok_or("navigate needs a project, a session or a panel")?;
        let request_id = nx_store::new_id("nav");
        let (sender, receiver) = oneshot::channel();
        lock(&self.inner).pending.insert(request_id.clone(), (stream_id.to_owned(), sender));
        let _pending = Pending(&self.inner, request_id.clone());
        let mut event = Map::new();
        event.insert("request_id".into(), request_id.into());
        if back {
            event.insert("back".into(), true.into());
        }
        for (key, value) in
            [("project", &target.project), ("session", &target.session), ("panel", &target.panel)]
        {
            if let Some(value) = value {
                event.insert(key.into(), value.clone().into());
            }
        }
        publish(event);
        let (ok, reason) = match tokio::time::timeout(self.timeout, receiver).await {
            Err(_) => return Err("the client did not confirm the move in time".into()),
            Ok(Err(_)) => return Err("the call moved to another client before the move was confirmed".into()),
            Ok(Ok(reply)) => reply,
        };
        if !ok {
            return Err(reason.filter(|r| !r.is_empty()).unwrap_or_else(|| "the client could not open that".into()));
        }
        let mut inner = lock(&self.inner);
        if back {
            inner.back.pop();
        } else if let Some(before) = before.as_ref().filter(|b| !b.is_empty() && **b != target) {
            inner.back.push(before.clone());
            let extra = inner.back.len().saturating_sub(BACK_DEPTH);
            inner.back.drain(..extra);
        }
        Ok(before)
    }

    /// The client's answer. False for an unknown, foreign or already answered request.
    pub fn result(&self, stream_id: &str, request_id: &str, ok: bool, reason: Option<String>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.pending.get(request_id).is_none_or(|(owner, _)| owner != stream_id) {
            return false;
        }
        inner.pending.remove(request_id).is_some_and(|(_, sender)| sender.send((ok, reason)).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_move_counts_only_when_the_holder_confirms_it() {
        let holder = Arc::new(HolderView::new(None, std::time::Duration::from_millis(50)));
        let target = View { session: Some("s".into()), ..View::default() };
        assert_eq!(
            holder.navigate(None, |_| {}, Some(target.clone()), false).await.unwrap_err(),
            "no client is holding the call"
        );
        let other = holder.clone();
        let moved = holder
            .navigate(
                Some("a"),
                move |event| {
                    let id = event["request_id"].as_str().unwrap().to_owned();
                    assert!(!other.result("b", &id, true, None), "another stream cannot answer");
                    assert!(other.result("a", &id, true, None));
                },
                Some(target.clone()),
                false,
            )
            .await;
        assert_eq!(moved, Ok(None));
        assert_eq!(
            holder.navigate(Some("a"), |_| {}, Some(target), false).await.unwrap_err(),
            "the client did not confirm the move in time"
        );
    }
}
