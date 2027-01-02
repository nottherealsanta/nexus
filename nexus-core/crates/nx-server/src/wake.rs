//! The wake listener's wiring (`server.py`): client streams behind `nx-services`' seam, what a held lease
//! warms, and the Web Push watcher.

use std::sync::{Arc, Weak};

use futures::StreamExt;
use nx_services::push::SessionInfo;
use nx_services::wake::{Streams, WakeService};
use nx_store::retention::RetentionHost;
use nx_types::EventSink;
use serde_json::Value;

use crate::app::App;
use crate::client_views::ClientViews;

struct Views(Arc<ClientViews>);

impl Streams for Views {
    fn has_stream(&self, stream_id: &str) -> bool {
        self.0.has_stream(stream_id)
    }

    fn view_for(&self, stream_id: &str) -> Value {
        self.0.view_for(stream_id).unwrap_or(Value::Null)
    }
}

pub fn service(bus: Arc<dyn EventSink>, views: Arc<ClientViews>) -> Arc<WakeService> {
    let wake = Arc::new(WakeService::new(Some(bus), Some(Arc::new(Views(views.clone())))));
    let weak = Arc::downgrade(&wake);
    views.on_detach(Arc::new(move |stream_id: &str| {
        if let Some(wake) = weak.upgrade() {
            wake.on_stream_detached(stream_id);
        }
    }));
    wake
}

/// A held lease means a turn is likely: keep the speech worker loaded and warm both speech models.
pub fn warm_on_hold(app: &Arc<App>) {
    let weak: Weak<App> = Arc::downgrade(app);
    app.wake.set_hold_callback(Some(Arc::new(move |held| {
        let (Some(app), Ok(runtime)) = (weak.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        app.speech().set_wake_hold(held);
        if !held {
            return;
        }
        runtime.spawn(async move {
            let speech = nx_config::ConfigFile::user().and_then(|file| file.read());
            if let Ok(data) = speech {
                let values = &data["values"]["speech"];
                let _ = app.speech().warm(values["tts_model"].as_str(), values["voice"].as_str()).await;
            }
            if let Err(error) = app.voice().prepare().await {
                tracing::warn!("wake STT warm failed: {}", error.code);
            }
        });
    })));
}

/// A session's title and its root's, for a notification; a deleted session is simply absent.
fn session_info(app: &App, session_id: Option<&str>) -> Option<SessionInfo> {
    let store = &app.runtime.store;
    let id = session_id?;
    let session = store.peek(|db| db.session(id)).ok()??;
    let mut root = session.clone();
    let mut seen = std::collections::HashSet::new();
    while let Some(parent_id) = root.parent_id.clone() {
        if !seen.insert(root.id.clone()) {
            break;
        }
        let Ok(Some(parent)) = store.peek(|db| db.session(&parent_id)) else { break };
        root = parent;
    }
    let general = matches!(root.kind.as_str(), "manager" | "chat");
    Some(SessionInfo { id: session.id, title: session.title, root_id: root.id, root_title: root.title, general })
}

/// Whether the root session or one of its children is running a turn or waiting for an answer.
fn busy(app: &App, root_id: &str) -> bool {
    app.runtime.busy_sessions().iter().any(|id| session_info(app, Some(id)).is_some_and(|s| s.root_id == root_id))
}

/// The push watcher and the wake lease sweeper, until the daemon stops.
pub fn start(app: &Arc<App>) {
    let mut events = app.runtime.bus.subscribe();
    let watcher = app.clone();
    app.owned.spawn(async move {
        loop {
            let event = tokio::select! {
                event = events.next() => event,
                () = watcher.shutdown.cancelled() => return,
            };
            let Some(event) = event else { return };
            watcher.push.observe(&event, &|id| session_info(&watcher, id), &|root| busy(&watcher, root));
        }
    });
    let sweeper = app.clone();
    app.owned.spawn(async move {
        tokio::select! {
            () = sweeper.wake.run() => {}
            () = sweeper.shutdown.cancelled() => {}
        }
    });
}
