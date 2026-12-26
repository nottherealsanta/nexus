//! `nx_runtime::services::Services` over `nx-services` (attention, automations, scheduled sends and autoarchive).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use async_trait::async_trait;
use nx_runtime::services::Services;
use nx_runtime::Runtime;
use nx_services::attention::Attention;
use nx_services::autoarchive::AutoArchive;
use nx_services::automations::service::{AutomationService, Options as AutomationOptions};
use nx_services::scheduled_sends::service::{Options as ScheduledOptions, ScheduledSendService};
use nx_services::scheduled_sends::store::ScheduledSendStore;
use nx_types::{CoreApi, CoreError, EventSink, Observer, Publish, Session};
use serde_json::Value;

/// Attention recomputes in a task, as Python's does. A session going busy is noted for the next
/// recompute, but must not beat the `session.updated` published in the same synchronous prompt.
struct AttentionEvents {
    inner: Arc<dyn EventSink>,
}

#[async_trait]
impl EventSink for AttentionEvents {
    fn publish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        self.inner.publish(kind, data, to)
    }

    async fn apublish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        self.inner.apublish(kind, data, to).await
    }

    fn deliver_stored(&self, event: Value) {
        self.inner.deliver_stored(event);
    }

    fn subscribe(&self) -> futures::stream::BoxStream<'static, Value> {
        self.inner.subscribe()
    }

    fn observe(&self, observer: Observer) {
        self.inner.observe(Arc::new(move |kind, data| {
            if kind == "session.status" && data["status"] == "busy" && data["turn_finished"].is_null() {
                return;
            }
            observer(kind, data);
        }));
    }
}

pub(crate) struct ServerServices {
    pub(crate) attention: Arc<Attention>,
    autoarchive: AutoArchive,
    pub(crate) automations: AutomationService,
    pub(crate) scheduled_sends: ScheduledSendService,
    pub(crate) views: Arc<crate::manager::SharedViews>,
    pub(crate) manager: Arc<nx_manager::service::ManagerService>,
}

#[async_trait]
impl Services for ServerServices {
    fn start(&self) {
        self.attention.start();
        self.autoarchive.start();
        self.automations.start();
        self.scheduled_sends.start();
    }

    async fn stop(&self) {
        self.autoarchive.stop().await;
        self.attention.close().await;
        self.automations.stop().await;
        self.scheduled_sends.stop().await;
    }

    async fn shutdown_manager(&self) {
        self.manager.shutdown().await;
    }

    fn manager_session_json(&self, session: &Session) -> Result<Value, CoreError> {
        Ok(self.manager.session_json(session))
    }

    fn manager_agent(
        &self,
        session: &Session,
    ) -> Result<Option<nx_types::AgentSpec>, CoreError> {
        self.manager.build_agent(session).map(Some).map_err(CoreError::Invalid)
    }

    fn automation_tag(&self, session_id: &str) -> Result<Option<Value>, CoreError> {
        self.automations.session_tag(session_id)
    }

    fn attention_peek(&self, session_id: &str) -> Option<Value> {
        self.attention.peek(session_id)
    }

    fn attention_held(&self) -> HashSet<String> {
        self.attention.held()
    }

    fn attention_finished(&self) -> Option<Vec<String>> {
        let mut found: Vec<String> = self.attention.finished().into_iter().collect();
        found.sort();
        Some(found)
    }

    fn attention_load(&self) -> Result<(), CoreError> {
        self.attention.load()
    }

    fn attention_seen(&self, root_id: &str) {
        self.attention.seen(&[root_id.to_owned()]);
    }

    fn run_failed(&self, session_id: &str, error: &Value) {
        self.automations.run_failed(session_id, error);
    }

    fn after_turn(&self, session_id: &str) {
        self.manager.after_turn(session_id);
    }

    fn manager_preview_mark(&self, session_id: &str) -> Option<f64> {
        self.manager.with_state(|state| {
            let call = state.call.as_ref().filter(|call| call.active)?;
            state.turn.as_ref().filter(|turn| turn.episode_id.as_deref() == Some(session_id))?;
            Some(call.preview_at)
        })
    }

    async fn manager_message_added(&self, session_id: &str, text: &str, before: Option<f64>) {
        let Some(before) = before else { return };
        let clean = nx_manager::redact::redact(text);
        let chars = clean.chars().count();
        let expected: String = if chars > 12_000 { clean.chars().skip(chars - 12_000).collect() } else { clean };
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let pending = self.manager.with_state(|state| {
                let call = state.call.as_ref().filter(|call| call.active)?;
                state.turn.as_ref().filter(|turn| turn.episode_id.as_deref() == Some(session_id))?;
                let processed = call.preview_at != before
                    && call.preview.as_ref().is_some_and(|preview| {
                        expected.is_empty()
                            || preview.get("text").and_then(Value::as_str) == Some(expected.as_str())
                    });
                (!processed).then_some(())
            });
            if pending.is_none() || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }

    fn validate_automation(
        &self,
        scope: &str,
        name: &Value,
        content: &Value,
        project_id: Option<&str>,
    ) -> Result<(), String> {
        self.automations
            .validate(scope, name, content, project_id)
            .map(|_| ())
            .map_err(|error| error.message().to_owned())
    }
}

fn registry() -> &'static Mutex<HashMap<usize, Weak<ServerServices>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, Weak<ServerServices>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Attach the services to this runtime once; a second call for the same runtime returns the first ones.
pub(crate) fn install(runtime: &Arc<Runtime>) -> Result<Arc<ServerServices>, CoreError> {
    let key = Arc::as_ptr(runtime) as usize;
    {
        let table = registry().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(services) = table.get(&key).and_then(Weak::upgrade) {
            return Ok(services);
        }
    }
    let core: Arc<dyn CoreApi> = runtime.clone();
    let events: Arc<dyn EventSink> = Arc::new(AttentionEvents { inner: Arc::new(runtime.bus.clone()) });
    let autoarchive = AutoArchive::new(core.clone());
    let automations = AutomationService::new(core.clone(), runtime.store.clone(), AutomationOptions::default());
    let path = ScheduledSendStore::default_path()?;
    let scheduled_store = ScheduledSendStore::open(path)?;
    let scheduled_sends = ScheduledSendService::new(core.clone(), scheduled_store, ScheduledOptions::default());
    let attention = Attention::new(core, runtime.store.clone(), events)?;
    let views = crate::manager::SharedViews::new();
    let manager = crate::manager::install(runtime, views.clone())?;
    let installed = Arc::new(ServerServices {
        attention,
        autoarchive,
        automations,
        scheduled_sends,
        views,
        manager,
    });
    {
        let mut table = registry().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        table.retain(|_, weak| weak.strong_count() > 0);
        let existing = table.get(&key).and_then(Weak::upgrade);
        if let Some(existing) = existing {
            return Ok(existing);
        }
        table.insert(key, Arc::downgrade(&installed));
    }
    runtime.set_services(installed.clone());
    Ok(installed)
}

/// The services attached to this runtime.
pub(crate) fn of(runtime: &Arc<Runtime>) -> Option<Arc<ServerServices>> {
    let key = Arc::as_ptr(runtime) as usize;
    let table = registry().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    table.get(&key).and_then(Weak::upgrade)
}
