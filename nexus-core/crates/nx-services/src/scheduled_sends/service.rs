//! One loop in the daemon, like `autoarchive`. It is deliberately separate from automations: a scheduled send is a
//! user's message, not a scheduled agent run, and it must still fire when automations are disabled. A due record is
//! claimed atomically before any session is created, so it can never fire twice.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use nx_base::compat::py_strip;
use nx_base::time::parse_iso;
use nx_types::{CoreApi, CoreError, NewSession, Project, PromptOptions, Publish};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::store::{NewSend, ScheduledSendStore};
use crate::util::{Clock, lock, panic_text, system_clock};
use crate::{ProviderLookup, default_providers};

pub const TICK_SECONDS: f64 = 5.0;
pub const LATE_SECONDS: f64 = 60.0;
pub const INTERRUPTED_SECONDS: f64 = 120.0;

type Result<T> = std::result::Result<T, CoreError>;

pub struct Options {
    pub tick_seconds: f64,
    pub clock: Clock,
    pub providers: ProviderLookup,
}

impl Default for Options {
    fn default() -> Self {
        Self { tick_seconds: TICK_SECONDS, clock: system_clock(), providers: default_providers() }
    }
}

struct Inner {
    core: Arc<dyn CoreApi>,
    store: ScheduledSendStore,
    tick_seconds: f64,
    clock: Clock,
    providers: ProviderLookup,
    last_error: Mutex<Option<String>>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Records this process is firing; never swept as interrupted.
    inflight: Mutex<HashSet<String>>,
}

#[derive(Clone)]
pub struct ScheduledSendService(Arc<Inner>);

struct Inflight(ScheduledSendService, String);

impl Drop for Inflight {
    fn drop(&mut self) {
        lock(&self.0.0.inflight).remove(&self.1);
    }
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn parse_time(value: &Value) -> Result<f64> {
    let invalid = |m: &str| CoreError::Invalid(m.into());
    let bad = || invalid("deliver_at must be an RFC3339 timestamp");
    let value = value.as_str().map(py_strip).filter(|v| !v.is_empty()).ok_or_else(bad)?;
    let value = match value.strip_suffix('Z') {
        Some(rest) => format!("{rest}+00:00"),
        None => value.to_owned(),
    };
    let parsed = parse_iso(&value).ok_or_else(bad)?;
    if !value.get(10..).is_some_and(|rest| rest.contains(['+', '-', 'Z'])) {
        return Err(invalid("deliver_at must include a timezone offset"));
    }
    Ok(parsed)
}

impl ScheduledSendService {
    pub fn new(core: Arc<dyn CoreApi>, store: ScheduledSendStore, options: Options) -> Self {
        Self(Arc::new(Inner {
            core,
            store,
            tick_seconds: options.tick_seconds.max(1.0),
            clock: options.clock,
            providers: options.providers,
            last_error: Mutex::default(),
            task: Mutex::default(),
            inflight: Mutex::default(),
        }))
    }

    pub fn store(&self) -> &ScheduledSendStore {
        &self.0.store
    }

    pub fn last_error(&self) -> Option<String> {
        lock(&self.0.last_error).clone()
    }

    fn now(&self) -> f64 {
        (self.0.clock)()
    }

    fn publish(&self, record: &Value) {
        let data = json!({"scheduled_send": record});
        if let Err(error) = self.0.core.events().publish("scheduled_send.updated", data, Publish::default()) {
            tracing::error!("cannot publish a scheduled send: {error}");
        }
    }

    /// `body` is the request: project, directory, agent, model, effort, worktree, text, deliver_at.
    pub fn create(&self, body: &Value) -> Result<Value> {
        let invalid = |m: String| CoreError::Invalid(m);
        let message = body["text"]
            .as_str()
            .filter(|t| !py_strip(t).is_empty())
            .ok_or_else(|| invalid("text must be a non-empty string".into()))?;
        let worktree = match body.get("worktree") {
            None => false,
            Some(Value::Bool(worktree)) => *worktree,
            Some(_) => return Err(invalid("worktree must be true or false".into())),
        };
        for name in ["project", "directory", "agent", "model", "effort"] {
            if !matches!(body[name], Value::Null | Value::String(_)) {
                return Err(invalid(format!("{name} must be a string")));
            }
        }
        let now = self.now();
        let deliver = parse_time(&body["deliver_at"])?;
        if deliver < now - 60.0 {
            return Err(invalid("deliver_at is more than 60 seconds in the past".into()));
        }
        let (directory, agent, model) = (text(&body["directory"]), text(&body["agent"]), text(&body["model"]));
        let core = &self.0.core;
        let target = match (body["project"].as_str(), &directory) {
            (Some(id), _) => match core.project(id) {
                Err(CoreError::NotFound(_)) => return Err(invalid(format!("unknown project {id}"))),
                found => found?,
            },
            (None, Some(directory)) => core.open_project(directory, None, false)?,
            (None, None) => return Err(invalid("project or directory is required".into())),
        };
        if let Some(agent) = &agent {
            core.check_agent(Some(&target.path), agent, Some(false))?;
        }
        let Some(model) = model.filter(|m| !py_strip(m).is_empty()) else {
            return Err(invalid("choose a model first".into()));
        };
        (self.0.providers)(&model).map_err(|e| {
            // An unknown provider is Python's `ValueError` (400); a broken account or sign-in is 502.
            if nx_llm::hub::split_ref(&model).is_err() {
                CoreError::Invalid(e.message)
            } else {
                CoreError::Upstream(e.message)
            }
        })?;
        let record = self.0.store.create(&NewSend {
            project: target.id,
            project_name: Some(target.name),
            directory,
            agent,
            model: Some(model),
            effort: text(&body["effort"]),
            worktree,
            text: message.to_owned(),
            deliver_at: deliver,
            created_at: now,
        })?;
        self.publish(&record);
        Ok(record)
    }

    pub fn listing(&self, include_finished: bool) -> Result<Vec<Value>> {
        self.0.store.listing(include_finished, self.now())
    }

    fn known(&self, id: &str) -> Result<()> {
        match self.0.store.get(id)? {
            Some(_) => Ok(()),
            None => Err(CoreError::NotFound(format!("no scheduled send {id}"))),
        }
    }

    /// Pending: cancel. Failed and not dismissed: dismiss. Anything else is a conflict.
    pub fn cancel(&self, id: &str) -> Result<Value> {
        self.known(id)?;
        let record = match self.0.store.cancel(id)? {
            Some(record) => Some(record),
            None => self.0.store.dismiss(id)?,
        };
        let record = record.ok_or_else(|| {
            CoreError::conflict("only a pending or an undismissed failed scheduled send can be removed")
        })?;
        self.publish(&record);
        Ok(record)
    }

    pub async fn send_now(&self, id: &str) -> Result<Value> {
        self.known(id)?;
        self.claim_and_fire(id, self.now())
            .await?
            .ok_or_else(|| CoreError::conflict("only a pending scheduled send can be sent now"))
    }

    // -- firing ------------------------------------------------------------------------------------------------------

    /// The firing runs as its own task: a caller that goes away does not leave it half done.
    async fn claim_and_fire(&self, id: &str, now: f64) -> Result<Option<Value>> {
        lock(&self.0.inflight).insert(id.to_owned());
        let guard = Inflight(self.clone(), id.to_owned());
        let Some(record) = self.0.store.claim(id, now)? else { return Ok(None) };
        let this = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            this.fire_claimed(record).await
        })
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))?
        .map(Some)
    }

    async fn fire(&self, record: &Value) -> Result<String> {
        let core = &self.0.core;
        let refused = |m: String| CoreError::Invalid(m);
        let project = match core.project(record["project"].as_str().unwrap_or_default()) {
            Err(CoreError::NotFound(_)) => return Err(refused("project no longer exists".into())),
            found => found?,
        };
        self.preflight(&project, record)?;
        let session = core.create_session_ready(&project, fields(record), None, false).await?;
        let options = PromptOptions { via: Some("scheduled".into()), ..PromptOptions::default() };
        if let Err(error) = core.prompt(&session.id, record["text"].as_str().unwrap_or_default(), options) {
            if let Err(failed) = core.delete_session(&session.id, false).await {
                tracing::error!(
                    "scheduled send {} could not remove its session {}: {failed}",
                    record["id"],
                    session.id
                );
            }
            return Err(refused(error.to_string()));
        }
        Ok(session.id)
    }

    /// The runtime's own session validation, with no session stored.
    fn preflight(&self, project: &Project, record: &Value) -> Result<()> {
        let core = &self.0.core;
        let set = |name: &str| record[name].as_str().filter(|v| !v.is_empty());
        if let Some(agent) = set("agent") {
            core.check_agent(Some(&project.path), agent, Some(false))
                .map_err(|e| CoreError::Invalid(format!("agent {agent} is no longer valid: {e}")))?;
        }
        if let Some(model) = set("model") {
            (self.0.providers)(model)
                .map_err(|e| CoreError::Invalid(format!("model {model} is no longer valid: {}", e.message)))?;
        }
        core.plan_session(project, fields(record)).map_err(|e| CoreError::Invalid(e.to_string()))?;
        Ok(())
    }

    async fn fire_claimed(&self, record: Value) -> Result<Value> {
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        let outcome = match AssertUnwindSafe(self.fire(&record)).catch_unwind().await {
            Ok(outcome) => outcome.map_err(|e| e.to_string()),
            Err(panic) => Err(format!("RuntimeError: {}", panic_text(&*panic))),
        };
        let session_id = match outcome {
            Ok(session_id) => session_id,
            Err(message) => {
                tracing::error!("scheduled send {id} failed: {message}");
                return Ok(match self.0.store.mark_failed(&id, &message)? {
                    Some(failed) => {
                        self.publish(&failed);
                        failed
                    }
                    None => record,
                });
            }
        };
        let sent_at = self.now();
        let late = sent_at - parse_time(&record["deliver_at"])? > LATE_SECONDS;
        Ok(match self.0.store.mark_sent(&id, &session_id, sent_at, late)? {
            Some(sent) => {
                self.publish(&sent);
                sent
            }
            None => record,
        })
    }

    /// One pass at `now` (the clock when None).
    pub async fn tick(&self, now: Option<f64>) -> Result<Vec<Value>> {
        let now = now.unwrap_or_else(|| self.now());
        self.sweep_interrupted(now)?;
        let mut fired = Vec::new();
        for record in self.0.store.due(now)? {
            fired.extend(self.claim_and_fire(record["id"].as_str().unwrap_or_default(), now).await?);
        }
        Ok(fired)
    }

    fn sweep_interrupted(&self, now: f64) -> Result<()> {
        let skip = lock(&self.0.inflight).clone();
        for record in self.0.store.fail_interrupted(now, INTERRUPTED_SECONDS, &skip)? {
            self.publish(&record);
        }
        Ok(())
    }

    pub fn start(&self) {
        if let Err(error) = self.sweep_interrupted(self.now()) {
            tracing::error!("scheduled-send sweep failed: {error}");
            *lock(&self.0.last_error) = Some(error.to_string());
        }
        let mut task = lock(&self.0.task);
        if task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let this = self.clone();
        *task = Some(tokio::spawn(async move {
            loop {
                // A scheduled send must never block the daemon.
                let failed = match AssertUnwindSafe(this.tick(None)).catch_unwind().await {
                    Ok(Ok(_)) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(panic) => Some(panic_text(&*panic)),
                };
                if let Some(error) = &failed {
                    tracing::error!("scheduled-send sweep failed: {error}");
                }
                *lock(&this.0.last_error) = failed;
                tokio::time::sleep(Duration::from_secs_f64(this.0.tick_seconds)).await;
            }
        }));
    }

    pub async fn stop(&self) {
        let task = lock(&self.0.task).take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}

fn fields(record: &Value) -> NewSession {
    NewSession {
        model: text(&record["model"]),
        effort: text(&record["effort"]),
        agent: text(&record["agent"]),
        directory: text(&record["directory"]),
        worktree: record["worktree"] == true,
        launched_by: Some("scheduled".into()),
        ..NewSession::default()
    }
}
