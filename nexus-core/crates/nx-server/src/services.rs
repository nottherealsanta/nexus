//! `nx_runtime::services::Services` over `nx-services` (attention, automations, scheduled sends and autoarchive).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use async_trait::async_trait;
use nx_llm::provider_usage::UsageCache;
use nx_manager::outbox::OutboxService;
use nx_runtime::Runtime;
use nx_runtime::services::Services;
use nx_services::attention::Attention;
use nx_services::autoarchive::AutoArchive;
use nx_services::automations::service::{AutomationService, Options as AutomationOptions};
use nx_services::scheduled_sends::service::{Options as ScheduledOptions, ScheduledSendService};
use nx_services::scheduled_sends::store::ScheduledSendStore;
use nx_services::tickets::service::{Options as TicketOptions, TicketService};
use nx_types::{CoreApi, CoreError, EventSink, Observer, Publish, RoutineRunRequest, Session, ToolError};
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
    pub(crate) outbox: Arc<OutboxService>,
    follow: crate::follow::FollowService,
    pub(crate) scheduled_sends: ScheduledSendService,
    pub(crate) tickets: TicketService,
    pub(crate) views: Arc<crate::manager::SharedViews>,
    pub(crate) manager: Arc<nx_manager::service::ManagerService>,
    pub(crate) registry: Arc<nx_manager::registry::Registry>,
    pub(crate) channel: Arc<nx_manager::channel::ChannelService>,
    pub(crate) usage: Arc<UsageCache>,
}

#[async_trait]
impl Services for ServerServices {
    fn start(&self) {
        self.attention.start();
        self.autoarchive.start();
        self.automations.start();
        self.scheduled_sends.start();
        self.tickets.start();
        self.follow.start();
    }

    async fn stop(&self) {
        self.follow.stop();
        self.autoarchive.stop().await;
        self.attention.close().await;
        self.automations.stop().await;
        self.scheduled_sends.stop().await;
        self.tickets.stop().await;
    }

    async fn shutdown_manager(&self) {
        // Before the running turns are interrupted: what they were doing is reported after the restart.
        self.follow.stop();
        for service in self.registry.services() {
            service.shutdown().await;
        }
    }

    fn manager_session_json(&self, session: &Session) -> Result<Value, CoreError> {
        Ok(self.manager.session_json(session))
    }

    fn manager_session_jsons(&self, sessions: &[Session]) -> Result<Vec<Value>, CoreError> {
        Ok(self.manager.session_jsons(sessions))
    }

    fn manager_agent(&self, session: &Session) -> Result<Option<nx_types::AgentSpec>, CoreError> {
        let service = self.registry.service_for_session(session).map_err(CoreError::Invalid)?;
        service.build_agent(session).map(Some).map_err(CoreError::Invalid)
    }

    fn channel_agent(&self, session: &Session) -> Result<Option<nx_types::AgentSpec>, CoreError> {
        self.channel.build_agent(session).map(Some)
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
        let service = self
            .registry
            .shared()
            .store
            .db()
            .session(session_id)
            .ok()
            .flatten()
            .and_then(|session| self.registry.service_for_session(&session).ok())
            .unwrap_or_else(|| self.manager.clone());
        service.after_turn(session_id);
    }

    fn turn_settled(&self, session_id: &str) {
        self.tickets.session_turn_ended(session_id);
        self.automations.routine_turn_ended(session_id);
    }

    async fn usage_snapshot(&self, max_age: f64) -> Option<Value> {
        let snapshot = self.usage.snapshot();
        let fetched = snapshot["fetched"].as_f64().unwrap_or(0.0);
        if nx_base::time::now() - fetched > max_age {
            return Some(self.usage.refresh().await.unwrap_or(snapshot));
        }
        Some(snapshot)
    }

    async fn manager_catch_up(&self) {
        for service in self.registry.services() {
            service.pump_caught_up().await;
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

    async fn create_general_run_session(&self, request: RoutineRunRequest) -> Result<Session, CoreError> {
        self.registry.refresh_async().await.map_err(CoreError::Internal)?;
        let service = self.registry.service(&request.agent_id).ok_or_else(|| {
            let reason = self
                .registry
                .problem_for(&request.agent_id)
                .unwrap_or_else(|| format!("no General agent {:?} is available", request.agent_id));
            CoreError::Invalid(reason)
        })?;
        service.routine_start_check().map_err(CoreError::Invalid)?;
        service
            .new_routine_session(request)
            .await
            .map_err(|error| CoreError::Internal(error.to_string()))
    }

    fn general_agent_memory(&self, agent_id: &str) -> Result<String, CoreError> {
        Ok(self.registry.service(agent_id).map(|service| service.general_memory_block()).unwrap_or_default())
    }

    async fn routine_tell(&self, session_id: &str, args: &Value) -> Result<String, ToolError> {
        self.automations
            .routine_tell(session_id, args)
            .await
            .map_err(|error| ToolError::new(error.message().to_owned()))
    }

    fn routine_nothing(&self, session_id: &str) -> Result<String, ToolError> {
        self.automations
            .routine_nothing(session_id)
            .map_err(|error| ToolError::new(error.message().to_owned()))
    }

    fn ticket_for_session(&self, session_id: &str) -> Option<Value> {
        self.tickets.ticket_for_session(session_id)
    }

    fn ticket_notice(&self, session_id: &str) -> Option<Value> {
        let linked = self.tickets.ticket_for_session(session_id)?;
        let id = linked["id"].as_str()?;
        let detail = self.tickets.detail(id).ok()?;
        Some(serde_json::json!({
            "id": detail["id"],
            "status": detail["status"],
            "needs_you": detail["needs_you"],
            "updated": detail["updated"],
            "archived": detail["archived"],
        }))
    }

    async fn ticket_tool(&self, session: &Session, args: &Value) -> Result<String, ToolError> {
        nx_services::tickets::tool::run(&self.tickets, session, args).await
    }

    fn ticket_handoff(&self, old_session_id: &str, new_session_id: &str) -> Result<(), CoreError> {
        self.tickets.handoff_link(old_session_id, new_session_id)
    }

    fn ticket_archived(&self, session_ids: &[String]) -> Result<(), CoreError> {
        self.tickets.session_archived(session_ids)
    }

    fn ticket_directory(
        &self,
        session_id: &str,
        worktree: Option<&str>,
        branch: Option<&str>,
    ) -> Result<(), CoreError> {
        self.tickets.set_directory_fact(session_id, worktree, branch)
    }
}

fn registry() -> &'static Mutex<HashMap<usize, Weak<ServerServices>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, Weak<ServerServices>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Attach the services to this runtime once; a second call for the same runtime returns the first ones.
pub(crate) fn install(runtime: &Arc<Runtime>, usage: Arc<UsageCache>) -> Result<Arc<ServerServices>, CoreError> {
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
    let path = ScheduledSendStore::default_path()?;
    let scheduled_store = ScheduledSendStore::open(path)?;
    let scheduled_sends = ScheduledSendService::new(core.clone(), scheduled_store, ScheduledOptions::default());
    let attention = Attention::new(core.clone(), runtime.store.clone(), events)?;
    let tickets = TicketService::new(
        core.clone(),
        runtime.store.clone(),
        TicketOptions { attention: Some(attention.clone()), ..TicketOptions::default() },
    );
    let views = crate::manager::SharedViews::new();
    let manager_registry = crate::manager::install(runtime, views.clone())?;
    let manager = manager_registry.nex().map_err(CoreError::Internal)?;
    let channel = nx_manager::channel::ChannelService::new(manager.clone());
    manager_registry.set_channel(channel.clone());
    let outbox = OutboxService::new(runtime.store.clone(), manager_registry.clone());
    let follow = crate::follow::FollowService::new(runtime, outbox.clone(), tickets.clone());
    manager_registry.set_follow(Arc::new(follow.clone()));
    let automations = AutomationService::new(
        core.clone(),
        runtime.store.clone(),
        AutomationOptions { teller: Some(outbox.clone()), ..AutomationOptions::default() },
    );
    let installed = Arc::new(ServerServices {
        attention,
        autoarchive,
        automations,
        outbox,
        follow,
        scheduled_sends,
        tickets,
        views,
        manager,
        registry: manager_registry,
        channel,
        usage,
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

/// The channel service attached to this runtime, for the server routes and tests that plug in channel tools.
pub fn channel(runtime: &Arc<Runtime>) -> Option<Arc<nx_manager::channel::ChannelService>> {
    of(runtime).map(|services| services.channel.clone())
}
