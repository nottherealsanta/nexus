//! In-process event bus and the durable event log it publishes through (`bus.py`).
//!
//! An event is `{"seq", "time", "type", "session_id", "data", "id"}`. `id` is the row id in the `event` table:
//! the canonical reconnect identity. `seq` is only this daemon's publish order.
//!
//! **Persist before publish.** A durable event is committed before any subscriber receives it; if the log
//! fails, the error reaches the caller and nothing is delivered. Commit and delivery happen under one bus lock,
//! so delivery order is id order whichever thread publishes. A live-only event has `id: null`.
//!
//! Each subscriber has a bounded queue. One that falls more than `queue_max` events behind is cut off with a
//! final `bus.overflow` event carrying its last enqueued id; it is never silently skipped.
//!
//! Lock order: the store's connection, then the bus. Delivery therefore never waits for the database.
//!
//! Observers run on the bus's own thread, in delivery order, with no store or bus lock held: a commit may be on
//! the store's writer thread, where an observer that published or wrote would wait for itself.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use nx_base::time::now;
use nx_types::{CoreError, EventSink, Observer, Publish};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::db::{compact, lock};
use crate::error::Result;
use crate::events::{Body, NewEvent};
use crate::payloads;
use crate::threads::Store;

pub const QUEUE_MAX: usize = 10_000;
const OBSERVER_THREAD: &str = "bus-observers";

struct Subscriber {
    key: u64,
    sender: mpsc::Sender<Value>,
    /// The last durable id put on the queue.
    last: Option<i64>,
}

#[derive(Default)]
struct State {
    seq: i64,
    next_key: u64,
    subscribers: Vec<Subscriber>,
}

struct Inner {
    queue_max: usize,
    store: Option<Store>,
    state: Mutex<State>,
    observers: Mutex<Vec<Observer>>,
    /// The observer thread's queue, started with the first observer; the thread ends when the bus is dropped.
    observed: Mutex<Option<Sender<Observed>>>,
}

enum Observed {
    Event(Vec<Observer>, Value),
    Flush(Sender<()>),
}

fn run_observers(queue: Receiver<Observed>) {
    for item in queue {
        match item {
            Observed::Event(observers, event) => {
                let kind = event["type"].as_str().unwrap_or_default();
                for observer in observers {
                    if catch_unwind(AssertUnwindSafe(|| observer(kind, &event["data"]))).is_err() {
                        tracing::error!("a bus observer panicked on {kind}");
                    }
                }
            }
            Observed::Flush(done) => drop(done.send(())),
        }
    }
}

/// Clones share one bus.
#[derive(Clone)]
pub struct Bus(Arc<Inner>);

impl Default for Bus {
    fn default() -> Self {
        Self::new(None, QUEUE_MAX)
    }
}

/// One registered live subscriber, opened at a durable watermark. Dropping it unregisters it.
pub struct Subscription {
    bus: Weak<Inner>,
    key: u64,
    receiver: mpsc::Receiver<Value>,
    pub head: i64,
    pub generation: String,
}

impl Subscription {
    /// The next event, or `None` once the subscription is cut off or closed.
    pub async fn get(&mut self) -> Option<Value> {
        self.receiver.recv().await
    }

    pub fn close(&mut self) {
        if let Some(bus) = self.bus.upgrade() {
            lock(&bus.state).subscribers.retain(|s| s.key != self.key);
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.close();
    }
}

/// Encode (and split and compress a wire body) before the bus lock is taken.
fn prepare(store: &Store, kind: &str, data: &Value) -> Result<Body> {
    if !payloads::is_wire(kind) {
        return Ok(Body::Json(compact(data)));
    }
    let mut prepared = payloads::prepare_body(data, kind == "wire_request");
    payloads::compress_missing(&mut prepared, |sha| payloads::stored(&store.db().conn, sha))?;
    Ok(Body::Wire(prepared))
}

impl Bus {
    /// A bus over `store`'s event log; without one nothing is stored.
    pub fn new(store: Option<Store>, queue_max: usize) -> Self {
        let (state, observers, observed) = Default::default();
        Self(Arc::new(Inner { queue_max, store, state, observers, observed }))
    }

    pub fn subscriber_count(&self) -> usize {
        lock(&self.0.state).subscribers.len()
    }

    /// Number and (when durable) commit one event, then deliver it unless `live` is false.
    fn emit(&self, kind: &str, data: Value, to: Publish, body: Body, deliver: bool) -> Result<Value> {
        let store = self.0.store.as_ref().filter(|_| to.durable);
        let db = store.map(Store::db);
        let mut state = lock(&self.0.state);
        state.seq += 1;
        // A deletion is global in storage and delivery alike: its session row may be gone, and the tombstone
        // must survive the cascade.
        let session_id = to.session_id.filter(|_| kind != "session.deleted");
        let at = now();
        let mut event = json!({"seq": state.seq, "time": at, "type": kind, "session_id": session_id, "data": data});
        if !to.durable {
            event["id"] = Value::Null;
        }
        if let Some(db) = db {
            let id = db.append_event(NewEvent {
                session_id: session_id.as_deref(),
                seq: state.seq,
                time: at,
                kind,
                data: &event["data"],
                turn_id: to.turn_id.as_deref(),
                body,
            })?;
            let Some(id) = id else { return Ok(event) };
            event["id"] = id.into();
        }
        if deliver {
            self.deliver(&mut state, &event);
        }
        Ok(event)
    }

    fn deliver(&self, state: &mut State, event: &Value) {
        let observers = lock(&self.0.observers).clone();
        if !observers.is_empty()
            && let Some(queue) = lock(&self.0.observed).as_ref()
            && queue.send(Observed::Event(observers, event.clone())).is_err()
        {
            tracing::error!("the bus observer thread is gone");
        }
        let max = self.0.queue_max;
        state.subscribers.retain_mut(|subscriber| {
            let queued = subscriber.sender.max_capacity() - subscriber.sender.capacity();
            if queued >= max {
                let (generation, head) = match &self.0.store {
                    Some(store) => (store.log_generation().to_owned(), store.peek(|db| db.log_head()).unwrap_or(0)),
                    None => (String::new(), 0),
                };
                // The channel has one spare slot for this; dropping the sender then ends the queue.
                let _ = subscriber.sender.try_send(json!({
                    "time": now(), "type": "bus.overflow", "session_id": null, "id": null,
                    "data": {"dropped_after": subscriber.last, "generation": generation, "head": head},
                }));
                return false;
            }
            if let Some(id) = event["id"].as_i64() {
                subscriber.last = Some(id);
            }
            subscriber.sender.try_send(event.clone()).is_ok()
        });
    }

    /// `publish` with an already prepared wire body.
    pub fn publish_body(&self, kind: &str, data: Value, to: Publish, body: Body) -> Result<Value> {
        self.emit(kind, data, to, body, true)
    }

    /// Wait until observers have seen everything delivered so far. Returns at once when called by an observer.
    pub fn flush_observers(&self) {
        let (done, wait) = channel();
        let sent = lock(&self.0.observed).as_ref().is_some_and(|queue| queue.send(Observed::Flush(done)).is_ok());
        if sent && std::thread::current().name() != Some(OBSERVER_THREAD) {
            // An error means the thread ended, so there is nothing left to wait for.
            let _ = wait.recv();
        }
    }

    /// Commit one durable event without delivering it live: diagnostics a live client must not treat as part of
    /// a running turn.
    pub fn persist(&self, kind: &str, data: Value, to: Publish) -> Result<Value> {
        self.emit(kind, data, Publish { durable: true, ..to }, Body::Unprepared, false)
    }

    /// Encoding and the commit on the store's writer thread.
    async fn on_writer(&self, kind: &str, data: Value, to: Publish, deliver: bool) -> Result<Value> {
        let Some(store) = self.0.store.clone().filter(|_| to.durable) else {
            return self.emit(kind, data, to, Body::Unprepared, deliver);
        };
        let (bus, kind) = (self.clone(), kind.to_owned());
        store
            .steps(move |store| {
                let body = prepare(store, &kind, &data)?;
                bus.emit(&kind, data, to, body, deliver)
            })
            .await
    }

    /// `persist` off the async threads.
    pub async fn apersist(&self, kind: &str, data: Value, to: Publish) -> Result<Value> {
        self.on_writer(kind, data, Publish { durable: true, ..to }, false).await
    }

    /// Register a subscriber and read the durable head as one atomic boundary.
    pub fn open(&self) -> Result<Subscription> {
        // One spare slot for the overflow notice.
        let (sender, receiver) = mpsc::channel(self.0.queue_max + 1);
        let db = self.0.store.as_ref().map(Store::db);
        let mut state = lock(&self.0.state);
        let (head, generation) = match &db {
            Some(db) => (db.log_head()?, db.log_generation().to_owned()),
            None => (0, String::new()),
        };
        state.next_key += 1;
        let key = state.next_key;
        state.subscribers.push(Subscriber { key, sender, last: None });
        Ok(Subscription { bus: Arc::downgrade(&self.0), key, receiver, head, generation })
    }
}

#[async_trait]
impl EventSink for Bus {
    fn publish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        Ok(self.emit(kind, data, to, Body::Unprepared, true)?)
    }

    async fn apublish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        Ok(self.on_writer(kind, data, to, true).await?)
    }

    fn deliver_stored(&self, event: Value) {
        let mut state = lock(&self.0.state);
        self.deliver(&mut state, &event);
    }

    fn subscribe(&self) -> BoxStream<'static, Value> {
        match self.open() {
            Ok(subscription) => futures::stream::unfold(subscription, |mut subscription| async {
                subscription.get().await.map(|event| (event, subscription))
            })
            .boxed(),
            Err(error) => {
                tracing::error!("cannot subscribe to the event bus: {error}");
                futures::stream::empty().boxed()
            }
        }
    }

    fn observe(&self, observer: Observer) {
        let mut observed = lock(&self.0.observed);
        if observed.is_none() {
            let (sender, queue) = channel();
            match std::thread::Builder::new().name(OBSERVER_THREAD.into()).spawn(move || run_observers(queue)) {
                Ok(_) => *observed = Some(sender),
                Err(error) => tracing::error!("cannot start the bus observer thread: {error}"),
            }
        }
        lock(&self.0.observers).push(observer);
    }
}
