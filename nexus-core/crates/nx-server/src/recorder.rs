//! The recorder's wiring (`recorder/host.py` construction in `server.py`): store, service, scheduler and the
//! one worker thread, with the event bus and client streams behind `nx-recorder`'s seams.

use std::sync::{Arc, OnceLock, Weak};

use nx_recorder::api::{ExportPins, Inflight, MAX_TRANSCRIPT_EXPORTS, RECORDER_MAX_INFLIGHT_BODIES};
use nx_recorder::host::{HostLimits, HostScheduler, RecorderHost};
use nx_recorder::scheduler::RecorderScheduler;
use nx_recorder::service::{ClientStreams, RecorderService, SchedulerHooks, ViewLookup};
use nx_recorder::store::RecorderStore;
use nx_types::EventSink;
use nx_voice::manager::VoiceManager;

use crate::client_views::ClientViews;

/// The service needs the scheduler's hooks and the scheduler needs the service.
struct Hooks(OnceLock<Arc<RecorderScheduler>>);

impl SchedulerHooks for Hooks {
    fn audio_committed(&self, recording_id: &str, generation: u64, durable_offset: u64) {
        if let Some(scheduler) = self.0.get() {
            scheduler.audio_committed(recording_id, generation, durable_offset);
        }
    }

    fn capture_ended(&self, recording_id: &str, generation: u64, end_offset: u64, state: &str) {
        if let Some(scheduler) = self.0.get() {
            scheduler.capture_ended(recording_id, generation, end_offset, state);
        }
    }

    fn recovered(&self, recording_ids: Vec<String>) {
        if let Some(scheduler) = self.0.get() {
            scheduler.recovered(recording_ids);
        }
    }

    fn cancel(&self, recording_id: &str) {
        if let Some(scheduler) = self.0.get() {
            scheduler.cancel(recording_id);
        }
    }
}

/// `StreamsAdapter`: detaches are queued to the recorder worker, never run on the closing stream's task.
struct Streams {
    views: Arc<ClientViews>,
    host: Arc<OnceLock<Weak<RecorderHost>>>,
}

impl ClientStreams for Streams {
    fn has_stream(&self, stream_id: &str) -> bool {
        self.views.has_stream(stream_id)
    }

    fn view_for(&self, stream_id: &str) -> ViewLookup {
        let view = self.views.view_for(stream_id);
        match view.as_ref().and_then(|view| view["client_id"].as_str()) {
            Some(client) => ViewLookup::Client(client.to_owned()),
            None => ViewLookup::Missing,
        }
    }

    // The service's observer is what `RecorderHost::submit_detach` ends up calling.
    fn on_detach(&self, _observer: Arc<dyn Fn(&str) -> bool + Send + Sync>) {
        let host = self.host.clone();
        self.views.on_detach(Arc::new(move |stream_id: &str| {
            if let Some(host) = host.get().and_then(Weak::upgrade) {
                host.submit_detach(stream_id);
            }
        }));
    }
}

pub struct Recorder {
    pub store: Arc<RecorderStore>,
    pub service: Arc<RecorderService>,
    pub scheduler: Arc<RecorderScheduler>,
    pub host: Arc<RecorderHost>,
    pub inflight: Arc<Inflight>,
    pub exports: ExportPins,
}

impl Recorder {
    /// Build over the private recordings directory and start the worker. Must run in a Tokio runtime.
    pub fn open(
        views: Arc<ClientViews>,
        bus: Arc<dyn EventSink>,
        voice: VoiceManager,
    ) -> Result<Arc<Self>, nx_recorder::RecorderError> {
        let store = Arc::new(RecorderStore::open_default()?);
        let hooks = Arc::new(Hooks(OnceLock::new()));
        let slot = Arc::new(OnceLock::new());
        let streams = Arc::new(Streams { views, host: slot.clone() });
        let service = RecorderService::new(store.clone(), Some(bus), Some(streams), Some(hooks.clone()));
        let scheduler = RecorderScheduler::new(Arc::new(voice), service.clone(), store.clone(), None, None, None)?;
        let _ = hooks.0.set(scheduler.clone());
        let host = RecorderHost::new(
            service.clone(),
            Some(scheduler.clone() as Arc<dyn HostScheduler>),
            HostLimits::default(),
        )?;
        let _ = slot.set(Arc::downgrade(&host));
        host.start()?;
        Ok(Arc::new(Self {
            store,
            service,
            scheduler,
            host,
            inflight: Arc::new(Inflight::new(RECORDER_MAX_INFLIGHT_BODIES)),
            exports: ExportPins::new(MAX_TRANSCRIPT_EXPORTS),
        }))
    }
}
