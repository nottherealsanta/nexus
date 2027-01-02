//! The runtime and agent loop (`runtime.py` and its helpers).
//!
//! `Runtime` is shared as an `Arc`; each section of `runtime.py` is one file with its own `impl Runtime` block.
//! `PORTING.md` lists what is ported. Source files not declared below are unchecked drafts that do not
//! compile: they are not part of the crate and nothing in them counts as ported.
//!
//! ## Lock order
//!
//! Async locks, outermost first: a mutation lock, then `report_lock`, then `worktree_lock`, then `file_lock`.
//! Take them only in that order. `state` is a synchronous leaf lock: it is never held across an await, a store
//! call, a publish, or while another lock is taken. No lock is held across a provider call, a tool run or an
//! approval or question wait.

pub mod agent_loop;
pub mod approvals;
pub mod assembly;
pub(crate) mod channel_turn;
pub mod checks;
pub mod children;
pub mod common;
pub mod continuation;
pub mod core_api;
pub mod handoff;
pub mod handoff_tail;
pub mod idempotency;
pub(crate) mod manager_turn;
pub mod mcp_skills;
pub mod models;
pub mod oneshot;
pub mod perf;
pub mod policy;
pub mod preferences;
pub mod projects;
pub mod prompt;
pub mod questions;
pub mod rate_hold;
pub mod recovery;
pub mod registry;
pub mod services;
pub mod sessions;
pub mod snapshots;
mod state;
pub mod surfaces;
pub mod ticket_notice;
#[cfg(test)]
pub mod test_support;
mod turn;
pub mod workers;
pub mod workspace;

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use nx_store::{Store, bus::Bus, inputs::Inputs, retention};
use nx_types::{CancellationToken, RetryPolicy};

pub use handoff::HandoffRun;
pub use services::{Service, Services};
pub use state::{InboxItem, PendingApproval, PendingQuestionWait, State, TurnHandle};

pub struct Runtime {
    /// `shared()` upgrades this; tasks and callbacks hold it so they never keep the runtime alive by accident.
    weak: Weak<Runtime>,
    pub store: Store,
    pub bus: Bus,
    pub inputs: Inputs,
    pub rate_holds: nx_store::rate_holds::RateHolds,
    pub(crate) state: Mutex<State>,
    /// Serializes publishing `running_shells` changes across concurrent job starts and finishes.
    pub(crate) shell_count_lock: Mutex<()>,
    pub kernels: nx_tools::kernels::Kernels,
    pub jobs: Arc<nx_tools::bash_jobs::Jobs>,
    /// Serializes Nexus file mutations for this daemon.
    pub file_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes worktree create/delete so they cannot conflict.
    pub worktree_lock: tokio::sync::Mutex<()>,
    /// Serializes report-route delivery and handoff route moves.
    pub report_lock: tokio::sync::Mutex<()>,
    /// Serializes rate-hold release with report deferral; never held across an await.
    rate_hold_gate: Mutex<()>,
    /// Wakes the rate-hold timer when a hold is taken, moved or released.
    rate_hold_wake: tokio::sync::Notify,
    pub retry_policy: RetryPolicy,
    pub retention: Arc<retention::Retention>,
    pub perf: perf::Perf,
    pub mutation_lifetime: f64,
    /// The Manager, automations, scheduled sends and attention; set once after construction.
    services: OnceLock<Arc<dyn Services>>,
    pub(crate) providers: OnceLock<assembly::Providers>,
    /// Titles and automatic handoffs make their own model requests; tests with scripted providers turn
    /// this off.
    pub background_requests: AtomicBool,
    /// Built on first use by their sections.
    pub(crate) checks: OnceLock<Arc<dyn std::any::Any + Send + Sync>>,
    pub(crate) mcp_manager: OnceLock<Arc<nx_mcp::McpManager>>,
    pub(crate) mcp_logins_cell: OnceLock<Arc<nx_mcp::oauth::Logins>>,
    pub(crate) browser_service: OnceLock<Arc<nx_browser::service::BrowserService>>,
    pub(crate) lsp_manager: OnceLock<Arc<nx_lsp::LspManager>>,
    /// `(Core URL, API token)` for the standalone browser window; set by the server.
    pub(crate) core_env: OnceLock<(String, String)>,
    /// Every turn task, until the end of its bookkeeping (its `state.turns` entry goes earlier).
    turn_tasks: tokio_util::task::TaskTracker,
}

#[async_trait::async_trait]
impl retention::RetentionHost for Runtime {
    fn busy_sessions(&self) -> HashSet<String> {
        let state = self.state();
        let asking = state.questions.values().map(|wait| wait.question.session_id.clone());
        state.turns.keys().cloned().chain(asking).collect()
    }

    async fn session_compacted(&self, session_id: &str) {
        if self.is_rate_held(session_id)
            && let Err(error) = self.end_rate_hold(session_id)
        {
            tracing::warn!("clearing the rate hold of {session_id} on compaction failed: {error}");
        }
        let warmer = self.state().warmers.remove(session_id);
        if let Some(warmer) = warmer {
            warmer.stop().await;
        }
    }
}

impl Runtime {
    /// `bus` must have been built on `store`, so every event is durable before a subscriber sees it.
    pub fn new(store: Store, bus: Bus) -> nx_store::Result<Arc<Self>> {
        use nx_llm::retry::Retry;
        let settings = retention::Settings::from_env();
        let inputs = Inputs::new(store.clone())?;
        let rate_holds = nx_store::rate_holds::RateHolds::new(store.clone())?;
        let mutation_lifetime = settings.mutation_lifetime;
        let wire_bytes = settings.wire_bytes;
        let retention = Arc::new(retention::Retention::new(store.clone(), bus.clone(), settings));
        let pressure = Arc::downgrade(&retention);
        store.peek(|db| {
            let pressure = pressure.clone();
            db.set_pressure(
                Some(wire_bytes),
                Some(Arc::new(move || {
                    if let Some(retention) = pressure.upgrade() {
                        retention.note_pressure();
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
                jobs: Arc::new(nx_tools::bash_jobs::Jobs::new()),
                store,
                bus,
                inputs,
                rate_holds,
                state: Mutex::default(),
                shell_count_lock: Mutex::default(),
                file_lock: Default::default(),
                worktree_lock: Default::default(),
                report_lock: Default::default(),
                rate_hold_gate: Mutex::default(),
                rate_hold_wake: tokio::sync::Notify::new(),
                retry_policy: RetryPolicy::from_env(),
                retention,
                perf: perf::Perf::new(),
                mutation_lifetime,
                services: OnceLock::new(),
                providers: OnceLock::new(),
                background_requests: AtomicBool::new(true),
                checks: OnceLock::new(),
                mcp_manager: OnceLock::new(),
                mcp_logins_cell: OnceLock::new(),
                browser_service: OnceLock::new(),
                lsp_manager: OnceLock::new(),
                core_env: OnceLock::new(),
                turn_tasks: Default::default(),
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

    /// The parts of the response being streamed now, which no stored message holds yet.
    pub fn live_parts(&self, session_id: &str) -> Vec<serde_json::Value> {
        self.state().live_partials.get(session_id).map_or_else(Vec::new, |partial| partial.parts.clone())
    }

    pub fn set_services(&self, services: Arc<dyn Services>) {
        let _ = self.services.set(services);
    }

    pub(crate) fn services(&self) -> Option<&Arc<dyn Services>> {
        self.services.get()
    }

    /// Called once the event loop runs.
    pub async fn start_maintenance(&self) {
        self.retention.note_pressure();
        let retention = self.retention.clone();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(retention.run_forever(self.shared(), cancel.clone()));
        self.state().maintenance = Some((cancel, task));
        self.start_rate_hold_timer();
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
        for task in &background {
            task.abort();
        }
        for session_id in turns {
            if let Err(error) = self.interrupt(&session_id, Some("the daemon is shutting down")).await {
                tracing::warn!("interrupting {session_id} for shutdown failed: {error}");
            }
        }
        self.close_questions(None, "the daemon is shutting down");
        self.turns_settled().await;
        for task in background {
            // Aborted above; the result only says so.
            let _ = task.await;
        }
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
        let timer = self.state().rate_hold_timer.take();
        if let Some((cancel, task)) = timer {
            cancel.cancel();
            let _ = task.await;
        }
        self.jobs.shutdown().await;
        self.kernels.shutdown().await;
        Runtime::checks(self).stop().await;
        let mcp = self.mcp_manager.get().cloned();
        let browser = self.browser_service.get().cloned();
        let lsp = self.lsp_manager.get().cloned();
        let projects: Vec<_> = std::mem::take(&mut self.state().project_mcps).into_values().collect();
        let firecrawl = nx_tools::firecrawl::server();
        tokio::join!(
            async {
                if let Some(mcp) = mcp {
                    mcp.close().await;
                }
            },
            async {
                if let Some(browser) = browser {
                    browser.close().await;
                }
            },
            firecrawl.close(),
            async {
                if let Some(lsp) = lsp {
                    lsp.close().await;
                }
            },
            async {
                for manager in projects {
                    manager.close().await;
                }
            },
        );
        nx_tools::skills::install::release_all();
    }
}

#[cfg(test)]
mod features_parity;
#[cfg(test)]
mod handoff_parity;
#[cfg(test)]
mod orchestrate_tests;
#[cfg(test)]
mod rate_hold_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_parity;
#[cfg(test)]
mod workers_parity;
