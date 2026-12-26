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
use nx_types::{CoreApi, CoreError, EventSink, Session};
use serde_json::{Map, Value, json};

pub(crate) struct ServerServices {
    core: Arc<Runtime>,
    pub(crate) attention: Arc<Attention>,
    autoarchive: AutoArchive,
    pub(crate) automations: AutomationService,
    pub(crate) scheduled_sends: ScheduledSendService,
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
        // With no Manager used Python's `manager.shutdown` only drains topic writes; none exist.
    }

    fn manager_session_json(&self, session: &Session) -> Result<Value, CoreError> {
        let snapshot = self.core.store.peek(|db| db.snapshot(&session.id)).map_err(CoreError::from)?;
        let tools = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.get("tools"))
            .cloned()
            .unwrap_or_else(|| {
                let names: Vec<Value> = nx_manager::tools::definitions()
                    .into_iter()
                    .filter_map(|definition| definition.get("name").cloned())
                    .collect();
                Value::Array(names)
            });
        let effort_source =
            if session.effort.as_deref().is_some_and(|effort| !effort.is_empty()) { "session" } else { "provider" };
        let mut out = Map::new();
        let mut put = |key: &str, value: Value| {
            out.insert(key.to_owned(), value);
        };
        put("id", json!(session.id));
        put("project_id", Value::Null);
        put("directory", json!(session.directory));
        put("title", json!(session.title));
        put("agent", json!(session.agent));
        put("kind", json!(session.kind));
        put("parent_id", Value::Null);
        put("fork", Value::Null);
        put("model", json!(session.model));
        put("model_source", json!("session"));
        put("effort", json!(session.effort));
        put("effort_source", json!(effort_source));
        put("tools", tools);
        put("disabled_tools", json!([]));
        put("status", json!(if self.core.has_turn(&session.id) { "busy" } else { "idle" }));
        put("archived", json!(session.archived != 0));
        put("revision", json!(session.revision));
        put("continued_from", json!(session.continued_from));
        put("created", json!(session.created));
        put("updated", json!(session.updated));
        put("last_user_message_at", json!(session.last_user_message_at));
        put("run_started_at", json!(session.run_started_at));
        put("children", json!([]));
        Ok(Value::Object(out))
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

    fn after_turn(&self, _session_id: &str) {
        // Manager wiring: Python schedules a topic line here when [manager] enabled is on.
        let enabled = nx_config::ConfigFile::user()
            .and_then(|file| file.read())
            .ok()
            .and_then(|values| values["values"]["manager"]["enabled"].as_bool())
            .unwrap_or(false);
        if enabled {
            tracing::warn!("manager.after_turn: the Manager is not wired yet; topic line not scheduled");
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
    let events: Arc<dyn EventSink> = Arc::new(runtime.bus.clone());
    let autoarchive = AutoArchive::new(core.clone());
    let automations = AutomationService::new(core.clone(), runtime.store.clone(), AutomationOptions::default());
    let path = ScheduledSendStore::default_path()?;
    let scheduled_store = ScheduledSendStore::open(path)?;
    let scheduled_sends = ScheduledSendService::new(core.clone(), scheduled_store, ScheduledOptions::default());
    let attention = Attention::new(core, runtime.store.clone(), events)?;
    let installed = Arc::new(ServerServices { core: runtime.clone(), attention, autoarchive, automations, scheduled_sends });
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
