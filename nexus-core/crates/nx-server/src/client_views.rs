//! Ephemeral views reported by clients, one per open event stream (`server.ClientViews`).

use std::sync::{Arc, Mutex};

use nx_store::eventlog::Stream;
use serde_json::{Map, Value, json};

type DetachListener = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct Inner {
    streams: std::collections::HashSet<String>,
    views: Vec<Map<String, Value>>,
    detach_listeners: Vec<DetachListener>,
    sequence: u64,
}

/// The key is the stream id issued in `server.connected`, never `client_id`: two windows can share a
/// client id, and a reconnect is a new subscriber. Closing the stream drops only its view.
#[derive(Default)]
pub struct ClientViews {
    inner: Mutex<Inner>,
}

pub struct Detached;

impl ClientViews {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn attach(self: &Arc<Self>, stream: &mut Stream) {
        let stream_id = stream.stream_id.clone();
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).streams.insert(stream_id.clone());
        let views = Arc::downgrade(self);
        stream.add_close_listener(move || {
            if let Some(views) = views.upgrade() {
                views.detach(&stream_id);
            }
        });
    }

    fn detach(&self, stream_id: &str) {
        let listeners = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.streams.remove(stream_id);
            inner.views.retain(|view| view.get("stream_id").and_then(Value::as_str) != Some(stream_id));
            inner.detach_listeners.clone()
        };
        for listener in listeners {
            listener(stream_id);
        }
    }

    /// Call `listener(stream_id)` when any stream closes (the Manager ends a call this way).
    pub fn on_detach(&self, listener: DetachListener) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).detach_listeners.push(listener);
    }

    pub fn has_stream(&self, stream_id: &str) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).streams.contains(stream_id)
    }

    /// One stream's view, for the in-process Manager. The HTTP API has no read route for it.
    pub fn view_for(&self, stream_id: &str) -> Option<Value> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.views.iter().find(|view| view.get("stream_id").and_then(Value::as_str) == Some(stream_id)).map(public)
    }

    pub fn report(
        &self,
        stream_id: &str,
        client_id: &str,
        project: Option<&str>,
        session: Option<&str>,
        panel: Option<&str>,
    ) -> Result<Value, nx_types::CoreError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.streams.contains(stream_id) {
            return Err(nx_types::CoreError::Conflict {
                message: "the event stream for this view is not connected; reconnect and report its new stream_id"
                    .into(),
                code: Some("stream_closed".into()),
                payload: None,
            });
        }
        if let Some(previous) =
            inner.views.iter().find(|view| view.get("stream_id").and_then(Value::as_str) == Some(stream_id))
            && previous.get("client_id").and_then(Value::as_str) != Some(client_id)
        {
            return Err(nx_types::CoreError::Conflict {
                message:
                    "this event stream is already bound to another client; open a new event stream and report from it"
                        .into(),
                code: Some("client_mismatch".into()),
                payload: None,
            });
        }
        inner.sequence += 1;
        let mut view = Map::new();
        view.insert("stream_id".into(), json!(stream_id));
        view.insert("client_id".into(), json!(client_id));
        view.insert("project".into(), json!(project));
        view.insert("session".into(), json!(session));
        view.insert("panel".into(), json!(panel));
        view.insert("updated".into(), json!(nx_base::time::now()));
        view.insert("_sequence".into(), json!(inner.sequence));
        inner.views.retain(|existing| existing.get("stream_id").and_then(Value::as_str) != Some(stream_id));
        let result = public(&view);
        inner.views.push(view);
        Ok(result)
    }

    pub fn views(&self) -> Vec<Value> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).views.iter().map(public).collect()
    }
}

fn public(view: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (key, value) in view {
        if !key.starts_with('_') {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}
