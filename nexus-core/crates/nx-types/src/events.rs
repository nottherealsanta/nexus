//! Publishing events (`bus.py`), so leaf crates do not depend on the concrete bus.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde_json::Value;

use crate::CoreError;

#[derive(Clone, Debug, PartialEq)]
pub struct Publish {
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    /// False is live only: delivered with `id: null`, never stored.
    pub durable: bool,
}

impl Default for Publish {
    fn default() -> Self {
        Self { session_id: None, turn_id: None, durable: true }
    }
}

impl Publish {
    pub fn session(id: impl Into<String>) -> Self {
        Self { session_id: Some(id.into()), ..Self::default() }
    }
    pub fn live(mut self) -> Self {
        self.durable = false;
        self
    }
}

pub type Observer = Arc<dyn Fn(&str, &Value) + Send + Sync>;

#[async_trait]
pub trait EventSink: Send + Sync {
    /// Stored (when durable) before any subscriber sees it. Returns the event
    /// `{seq, time, type, session_id, data, id}`. Callable from any thread.
    fn publish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError>;

    /// `publish` with the commit off the async threads.
    async fn apublish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        self.publish(kind, data, to)
    }

    /// Deliver an announcement already committed with the change it describes.
    fn deliver_stored(&self, event: Value);

    /// Live events from now on.
    fn subscribe(&self) -> BoxStream<'static, Value>;

    /// Call `observer(type, data)` for every delivered event.
    fn observe(&self, observer: Observer);
}
