//! The runtime and agent loop (`runtime.py` and its helpers).
//!
//! `Runtime` is shared as an `Arc`; each section of `runtime.py` is one file with its own `impl Runtime` block.
//!
//! ## Lock order
//!
//! Async locks, outermost first: a mutation lock (`idempotency`), then `report_lock`, then `worktree_lock`, then
//! `file_lock`. Take them only in that order. `state` is a synchronous leaf lock: it is never held across an await,
//! a store call, a publish, or while another lock is taken. No lock is held across a provider call, a tool run or an
//! approval or question wait.
#![recursion_limit = "256"]

pub mod common;
pub mod idempotency;
pub mod projects;
pub mod models;
pub mod preferences;
pub mod registry;
pub mod snapshots;
pub mod sessions;
pub mod workspace;
pub mod surfaces;
pub mod oneshot;
pub mod policy;
pub mod assembly;
pub mod mcp_skills;
pub mod children;
pub mod prompt;
pub mod turn;
pub mod approvals;
pub mod questions;
pub mod agent_loop;
pub mod recovery;
pub mod continuation;
pub mod handoff_tail;
pub mod checks;
pub mod perf;
pub mod core_api;
pub mod services;
mod state;
#[cfg(test)]
pub mod test_support;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use nx_store::{Store, bus::Bus, inputs::Inputs, retention};
use nx_types::{CancellationToken, RetryPolicy};

pub use services::{Service, Services};
pub use state::{State, TurnHandle};

pub struct Runtime {
    /// `shared()` upgrades this; tasks and callbacks hold it so they never keep the runtime alive by accident.
    weak: Weak<Runtime>,
    pub store: Store,
    pub bus: Bus,
    pub inputs: Inputs,
    pub(crate) state: Mutex<State>,
    pub kernels: nx_tools::kernels::Kernels,
    pub jobs: nx_tools::bash_jobs::Jobs,
    /// Serializes Nexus file mutations for this daemon.
    pub file_lock: tokio::sync::Mutex<()>,
    /// Serializes worktree create/delete so they cannot conflict.
    pub worktree_lock: tokio::sync::Mutex<()>,
    /// Serializes report-route delivery and handoff route moves.
    pub(crate) report_lock: tokio::sync::Mutex<()>,
    pub retry_policy: RetryPolicy,
    pub retention: Arc<retention::Retention>,
    pub mutation_lifetime: f64,
    /// The Manager, automations, scheduled sends and attention; set once after construction.
    pub(crate) services: OnceLock<Arc<dyn Services>>,
    /// Built on first use by their sections.
    pub(crate) mcp_manager: OnceLock<Arc<nx_mcp::McpManager>>,
    pub(crate) mcp_logins_cell: OnceLock<Arc<nx_mcp::oauth::Logins>>,
    pub(crate) browser_service: OnceLock<Arc<nx_browser::service::BrowserService>>,
    pub(crate) lsp_manager: OnceLock<Arc<nx_lsp::LspManager>>,
}

#[async_trait::async_trait]
impl retention::RetentionHost for Runtime {
    fn busy_sessions(&self) -> HashSet<String> {
        let state = self.state();
        let asking = state.questions.values().map(|wait| wait.question.session_id.clone());
        state.turns.keys().cloned().chain(asking).collect()
    }

    async fn session_compacted(&self, session_id: &str) {
        let warmer = self.state().warmers.remove(session_id);
        if let Some(warmer) = warmer {
            warmer.stop().await;
        }
    }
}

impl Runtime {
    pub fn new(store: Store, bus: Bus) -> nx_store::Result<Arc<Self>> {
        use nx_llm::retry::Retry;
        let settings = retention::Settings::default();
        let inputs = Inputs::new(store.clone())?;
        let mutation_lifetime = settings.mutation_lifetime;
        let wire_bytes = settings.wire_bytes;
        let retention = Arc::new(retention::Retention::new(store.clone(), bus.clone(), settings));
        let pressure = Arc::downgrade(&retention);
        store.peek(|db| {
            db.set_pressure(
                Some(wire_bytes),
                Some(Arc::new({
                    let pressure = pressure.clone();
                    move || {
                        if let Some(retention) = pressure.upgrade() {
                            retention.note_pressure();
                        }
                    }
                })),
            );
            Ok(())
        })?;
        Ok(Arc::new_cyclic(|weak: &Weak<Self>| {
            let active = weak.clone();
            Self {
                weak: weak.clone(),
                kernels: nx_tools::kernels::Kernels::new(Some(Arc::new(move |sid: &str| {
                    active.upgrade().is_some_and(|runtime| runtime.has_turn(sid))
                }))),
                jobs: nx_tools::bash_jobs::Jobs::new(),
                store,
                bus,
                inputs,
                state: Mutex::default(),
                file_lock: Default::default(),
                worktree_lock: Default::default(),
                report_lock: Default::default(),
                retry_policy: RetryPolicy::from_env(),
                retention,
                mutation_lifetime,
                services: OnceLock::new(),
                mcp_manager: OnceLock::new(),
                mcp_logins_cell: OnceLock::new(),
                browser_service: OnceLock::new(),
                lsp_manager: OnceLock::new(),
            }
        }))
    }

    pub fn shared(&self) -> Arc<Self> {
        // `new` is the only constructor, so a `&self` always comes from the Arc.
        self.weak.upgrade().unwrap_or_else(|| unreachable!("Runtime outlives its borrows"))
    }

    pub fn weak(&self) -> Weak<Self> {
        self.weak.clone()
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn has_turn(&self, session_id: &str) -> bool {
        self.state().turns.contains_key(session_id)
    }

    pub fn set_services(&self, services: Arc<dyn Services>) {
        let _ = self.services.set(services);
    }

    pub async fn start_maintenance(&self) {
        self.retention.note_pressure();
        let retention = self.retention.clone();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(retention.run_forever(self.shared(), cancel.clone()));
        self.state().maintenance = Some((cancel, task));
        if let Some(services) = self.services.get() {
            services.start();
        }
    }

    pub async fn shutdown(&self) {
        if let Some(services) = self.services.get() {
            services.shutdown_manager().await;
        }
        let (background, turns) = {
            let mut state = self.state();
            (std::mem::take(&mut state.background), state.turns.keys().cloned().collect::<Vec<_>>())
        };
        for task in background {
            task.abort();
        }
        for session_id in turns {
            // A failure to close one turn must not keep the others running; recovery finishes it at next start.
            if let Err(error) = self.interrupt(&session_id, "the daemon is shutting down").await {
                tracing::warn!("interrupting {session_id} at shutdown failed: {error}");
            }
        }
        self.close_questions(None, "the daemon is shutting down");
        if let Some(services) = self.services.get() {
            services.stop().await;
        }
        let maintenance = self.state().maintenance.take();
        if let Some((cancel, task)) = maintenance {
            cancel.cancel();
            if let Err(error) = task.await {
                tracing::warn!("retention stopped badly: {error}");
            }
        }
        self.jobs.shutdown().await;
        self.kernels.shutdown().await;
        let projects: HashSet<String> = self.state().project_mcps.keys().cloned().collect();
        let mut managers: HashMap<String, Arc<nx_mcp::ProjectMcp>> = std::mem::take(&mut self.state().project_mcps);
        for project in projects {
            if let Some(manager) = managers.remove(&project) {
                manager.close().await;
            }
        }
        if let Some(mcp) = self.mcp_manager.get() {
            mcp.close().await;
        }
        if let Some(browser) = self.browser_service.get() {
            browser.close().await;
        }
        if let Some(lsp) = self.lsp_manager.get() {
            lsp.close().await;
        }
        nx_tools::skills::install::release_all();
    }
}
