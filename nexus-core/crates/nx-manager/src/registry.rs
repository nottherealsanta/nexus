//! One `ManagerService` per General agent, and reloading the agents on disk without a restart.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use nx_config::ConfigFile;
use nx_store::Store;
use nx_types::{CoreApi, EventSink, Session};
use serde_json::Value;

use crate::consent::Consent;
use crate::general::{self, GeneralAgent, GeneralSet};
use crate::retrieval::{Clock, HandleRegistry, Retriever};
use crate::service::{ManagerService, SharedManager};
use crate::view::ViewSource;

/// `runtime.events` shared across the agents.
pub fn events_of(runtime: &Arc<dyn CoreApi>) -> Arc<dyn EventSink> {
    runtime.events()
}

/// The live agent definition of one ManagerService; a broken or removed agent keeps its service but refuses new
/// turns with this reason.
pub struct AgentBinding {
    id: String,
    current: Mutex<Result<GeneralAgent, String>>,
}

impl AgentBinding {
    pub fn new(agent: GeneralAgent) -> Self {
        Self { id: agent.id.clone(), current: Mutex::new(Ok(agent)) }
    }

    pub fn unavailable(id: &str, error: String) -> Self {
        Self { id: id.to_owned(), current: Mutex::new(Err(error)) }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn agent(&self) -> Result<GeneralAgent, String> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, value: Result<GeneralAgent, String>) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = value;
    }

    pub fn available(&self) -> bool {
        self.agent().is_ok()
    }
}

pub type Configure = Arc<dyn Fn(&Arc<ManagerService>) + Send + Sync>;

pub struct Registry {
    home: PathBuf,
    shared: SharedManager,
    views: Option<Arc<dyn ViewSource>>,
    configure: Configure,
    agents: Mutex<GeneralSet>,
    services: Mutex<HashMap<String, Arc<ManagerService>>>,
    refresh_lock: Mutex<()>,
    initialized: AtomicBool,
    /// Directed edges asker -> asked while a turn is blocked waiting for an asked turn.
    wait_graph: Mutex<Vec<(String, String)>>,
    channel: Mutex<Option<Arc<crate::channel::ChannelService>>>,
    follow: Mutex<Option<Arc<dyn crate::follow::Follow>>>,
}

impl Registry {
    /// Build the registry and one service per agent currently on disk. `configure` plugs the server's shared seams
    /// (external tools, provider lookup) into every service, including agents added later.
    pub fn new(
        home: PathBuf,
        shared: SharedManager,
        views: Option<Arc<dyn ViewSource>>,
        configure: Configure,
    ) -> Result<Arc<Self>, String> {
        let registry = Arc::new(Self {
            home,
            shared,
            views,
            configure,
            agents: Mutex::new(GeneralSet::default()),
            services: Mutex::new(HashMap::new()),
            refresh_lock: Mutex::new(()),
            initialized: AtomicBool::new(false),
            wait_graph: Mutex::new(Vec::new()),
            channel: Mutex::new(None),
            follow: Mutex::new(None),
        });
        registry.refresh();
        Ok(registry)
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn shared(&self) -> &SharedManager {
        &self.shared
    }

    /// Reload the agents on disk and bring the services in line. A changed agent updates its binding; a removed or
    /// broken one keeps its service (conversations stay readable) but marks it unavailable.
    pub fn refresh(self: &Arc<Self>) -> GeneralSet {
        let _guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        let first = !self.initialized.swap(true, Ordering::SeqCst);
        let previous = self.agents.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let loaded = general::load(&self.home);
        let mut services = self.services.lock().unwrap_or_else(|e| e.into_inner());
        for agent in &loaded.agents {
            if let Some(service) = services.get(&agent.id) {
                service.agent.set(Ok(agent.clone()));
            } else {
                let binding = Arc::new(AgentBinding::new(agent.clone()));
                match ManagerService::new_with(binding, self.shared.clone(), self.views.clone()) {
                    Ok(service) => {
                        service.set_registry(Arc::downgrade(self));
                        (self.configure)(&service);
                        services.insert(agent.id.clone(), service);
                    }
                    Err(error) => {
                        tracing::warn!(id = %agent.id, %error, "could not build the General agent service");
                    }
                }
            }
        }
        for (id, service) in services.iter() {
            if loaded.find(id).is_some() {
                continue;
            }
            let reason = loaded
                .problems
                .iter()
                .find(|problem| problem.id == *id)
                .map(|problem| format!("agent {id:?} is broken: {}", problem.error))
                .unwrap_or_else(|| format!("agent {id:?} is no longer available: its folder was removed"));
            service.agent.set(Err(reason));
        }
        drop(services);
        *self.agents.lock().unwrap_or_else(|e| e.into_inner()) = loaded.clone();
        if !first && previous != loaded {
            let _ = self.shared.events.publish("general.agents", serde_json::json!({}), nx_types::Publish::default());
        }
        loaded
    }

    /// The same reload on a blocking thread, for routes and turn starts.
    pub async fn refresh_async(self: &Arc<Self>) -> Result<GeneralSet, String> {
        let registry = self.clone();
        tokio::task::spawn_blocking(move || registry.refresh())
            .await
            .map_err(|error| format!("general agents loader failed: {error}"))
    }

    pub fn agents(&self) -> GeneralSet {
        self.agents.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn service(&self, id: &str) -> Option<Arc<ManagerService>> {
        self.services.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    pub fn services(&self) -> Vec<Arc<ManagerService>> {
        self.services.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// Nex's service: every `/api/manager/*` route means Nex.
    pub fn nex(&self) -> Result<Arc<ManagerService>, String> {
        self.service("nex").ok_or_else(|| "agent \"nex\" is not available".into())
    }

    /// The service that owns `session`: its snapshot's agent id, or Nex for old Manager sessions. Sessions of an
    /// agent whose service was never built (removed before startup) report the agent unavailable.
    pub fn service_for_session(&self, session: &Session) -> Result<Arc<ManagerService>, String> {
        let snapshot = self.shared.store.db().snapshot(&session.id).ok().flatten().unwrap_or(Value::Null);
        let owner = general::snapshot_agent_id(&snapshot);
        self.service(&owner).ok_or_else(|| format!("agent {owner:?} is not available"))
    }

    /// Record that `from` is waiting for `to`. Refuses an edge that would close a circle in the wait graph.
    pub fn begin_wait(self: &Arc<Self>, from: &str, to: &str) -> Result<WaitEdge, String> {
        let mut graph = self.wait_graph.lock().unwrap_or_else(|e| e.into_inner());
        let mut stack = vec![to.to_owned()];
        let mut seen = std::collections::HashSet::new();
        while let Some(node) = stack.pop() {
            if node == from {
                let name = self.agents().find(to).map_or_else(|| to.to_owned(), |agent| agent.name.clone());
                return Err(format!(
                    "{name} is busy with something for you right now; wait for their answer instead of asking back"
                ));
            }
            if !seen.insert(node.clone()) {
                continue;
            }
            for (edge_from, edge_to) in graph.iter() {
                if *edge_from == node {
                    stack.push(edge_to.clone());
                }
            }
        }
        graph.push((from.to_owned(), to.to_owned()));
        Ok(WaitEdge { registry: self.clone(), from: from.to_owned(), to: to.to_owned() })
    }

    pub fn peers(&self) -> Vec<GeneralAgent> {
        self.agents().agents
    }

    pub fn set_channel(&self, channel: Arc<crate::channel::ChannelService>) {
        *self.channel.lock().unwrap_or_else(|e| e.into_inner()) = Some(channel);
    }

    pub fn channel(&self) -> Option<Arc<crate::channel::ChannelService>> {
        self.channel.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_follow(&self, follow: Arc<dyn crate::follow::Follow>) {
        *self.follow.lock().unwrap_or_else(|e| e.into_inner()) = Some(follow);
    }

    pub fn follow(&self) -> Option<Arc<dyn crate::follow::Follow>> {
        self.follow.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn problem_for(&self, id: &str) -> Option<String> {
        let agents = self.agents();
        if agents.find(id).is_some() {
            return None;
        }
        agents
            .problems
            .iter()
            .find(|problem| problem.id == id)
            .map(|problem| format!("agent {id:?} is broken: {}", problem.error))
            .or_else(|| self.service(id).map(|_| format!("agent {id:?} is no longer available: its folder was removed")))
    }
}

/// The shared handles/retriever/consent over the store, for a service without a registry (tests, step-1 callers).
pub fn shared_manager(
    runtime: Arc<dyn CoreApi>,
    store: Store,
    config: ConfigFile,
    clock: Clock,
) -> SharedManager {
    SharedManager::new(runtime, store, config, clock)
}

/// Shared resources the registry constructs once (the service's own constructor does the same without a registry).
pub fn build_handles(store: &Store) -> Arc<HandleRegistry> {
    let handles_map = store.db().handles().unwrap_or_default();
    let store_for_assign = store.clone();
    Arc::new(
        HandleRegistry::new(
            handles_map.into_iter().collect::<Vec<_>>(),
            Some(Box::new(move |session_id, handle| {
                let _ = store_for_assign.db().save_handle(session_id, handle);
            })),
        )
        .unwrap_or_default(),
    )
}

pub fn build_retriever(store: Store, clock: Clock, handles: Arc<HandleRegistry>) -> Retriever {
    Retriever::new(store, Some(clock), Some(handles))
}

pub fn build_consent(store: Store, clock: Clock) -> Consent {
    Consent::new(store, clock)
}

pub fn weak_of(registry: &Arc<Registry>) -> Weak<Registry> {
    Arc::downgrade(registry)
}


/// One wait edge in the registry's wait graph; removed when the ask finishes or is dropped.
pub struct WaitEdge {
    registry: Arc<Registry>,
    from: String,
    to: String,
}

impl Drop for WaitEdge {
    fn drop(&mut self) {
        let mut graph = self.registry.wait_graph.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = graph.iter().position(|(a, b)| *a == self.from && *b == self.to) {
            graph.remove(index);
        }
    }
}
