//! Turn policy: background shell jobs and their notices, checks around commands, fork budgets and
//! prompt-cache warming.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures::FutureExt;
use nx_tools::bash::{self, Archive, CommandCheck, PendingCheck};
use nx_tools::bash_jobs::{Job, NOTICE_CHARS, Start};
use nx_types::{
    Event, EventSink, Message, Provider, Publish, Request, Role, Session, Tool, ToolContext, ToolError, ToolOutput,
    ToolSpec, clip,
};
use serde_json::{Map, Value, json};

use crate::InboxItem;
use crate::Runtime;
use crate::agent_loop::Notice;
use crate::assembly::config_value;
use crate::checks::{Checks, Facts, Pending};
use crate::turn::text_part;

struct RunCheck {
    checks: Arc<Checks>,
    session: Session,
    root: String,
}

struct RunningCheck(Pending);

#[async_trait]
impl CommandCheck for RunCheck {
    async fn begin(
        &self,
        command: &str,
        cwd: &Path,
        call_id: Option<&str>,
    ) -> Result<Option<Box<dyn PendingCheck>>, ToolError> {
        let cwd = cwd.to_string_lossy();
        let pending = self.checks.begin(&self.session, &self.root, command, &cwd, call_id).await;
        Ok(pending.map(|p| Box::new(RunningCheck(p)) as Box<dyn PendingCheck>))
    }
}

#[async_trait]
impl PendingCheck for RunningCheck {
    fn abort(self: Box<Self>) {
        // Dropping an unfinished record writes it as killed.
    }

    async fn finish(
        self: Box<Self>,
        code: i32,
        timed_out: bool,
        hidden: &str,
        pipestatus: &str,
    ) -> Result<(), ToolError> {
        let facts = Facts { timed_out, killed: false, hidden: hidden.into(), pipestatus: pipestatus.into() };
        self.0.finish(Some(i64::from(code)), facts).await;
        Ok(())
    }
}

/// A tool bound to the runtime without keeping it alive.
fn runtime_tool<F, Fut>(spec: ToolSpec, runtime: std::sync::Weak<Runtime>, run: F) -> Arc<dyn Tool>
where
    F: Fn(Arc<Runtime>, Value, ToolContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<ToolOutput, ToolError>> + Send + 'static,
{
    let run = Box::new(move |args, ctx| match runtime.upgrade() {
        Some(runtime) => run(runtime, args, ctx).boxed(),
        None => async { Err(ToolError::new("the daemon is shutting down")) }.boxed(),
    });
    Arc::new(nx_types::FnTool { spec, run })
}

fn job_id(args: &Value) -> Result<String, ToolError> {
    args["job_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::new("job_id must be a non-empty string"))
}

fn job_notice(job: &Job, target: &str) -> String {
    let done = job.snapshot();
    let mut head = format!(
        "→ Background Shell Done: {}\njob {} · {}",
        clip(&nx_base::compat::py_repr(&job.command), 500),
        job.id,
        done.status
    );
    if let Some(code) = done.exit_code {
        head.push_str(&format!(" · exit code {code}{}", done.hidden));
    }
    if done.dropped > 0 {
        head.push_str(&format!(" · {} chars dropped", done.dropped));
    }
    let tail = done.output.chars().count().saturating_sub(NOTICE_CHARS);
    let start = job.shown_until(target, tail);
    let mut output: String = done.output.chars().skip(start).collect();
    if output.is_empty() && !done.output.is_empty() {
        output = "[output already returned by bash_output]".to_owned();
    } else if start > tail {
        output = format!("[… output before this was already returned by bash_output …]\n{output}");
    } else if tail > 0 {
        output = format!("[… earlier output omitted …]\n{output}");
    }
    let output = if output.is_empty() { "(no output)" } else { &output };
    format!("{head}\n{output}\nUse bash_output(job_id=\"{}\") for the retained output.", job.id)
}

impl Runtime {
    // -- shell jobs and checks ---------------------------------------------------------------------------------

    pub(crate) fn bash_tool(
        &self,
        spec: ToolSpec,
        session: &Session,
        root: &str,
        settings: Arc<dyn nx_tools::Settings>,
        keeps_output: bool,
        has_code: bool,
    ) -> Arc<dyn Tool> {
        let (session, root) = (session.clone(), root.to_owned());
        runtime_tool(spec, self.weak(), move |runtime, args, mut ctx| {
            let (session, root, settings) = (session.clone(), root.clone(), settings.clone());
            async move {
                let background = match args.get("background") {
                    None => false,
                    Some(value) => value.as_bool().ok_or_else(|| ToolError::new("background must be a boolean"))?,
                };
                if background {
                    if args["capture"].as_bool().unwrap_or(false) {
                        return Err(ToolError::new("use capture=True on foreground bash or bash_output"));
                    }
                    return runtime.start_job(&session, &root, args, ctx).await;
                }
                if has_code && ctx.store_output.is_none() {
                    let (runtime, id) = (runtime.weak(), session.id.clone());
                    ctx.store_output = Some(Arc::new(move |key: String, text: String| {
                        let (runtime, id) = (runtime.clone(), id.clone());
                        async move {
                            Ok(match runtime.upgrade() {
                                Some(runtime) => runtime.kernels.store_output(&id, &key, &text, Some(&id)).await,
                                None => None,
                            })
                        }
                        .boxed()
                    }));
                }
                let checks = runtime.checks();
                checks.ready(&root).await;
                let archive = keeps_output.then(|| Archive {
                    jobs: runtime.jobs.clone(),
                    session_id: session.id.clone(),
                    root: root.clone(),
                });
                let check = Arc::new(RunCheck { checks, session, root });
                bash::run(args, ctx, settings.as_ref(), archive, Some(check)).await
            }
        })
    }

    pub(crate) fn bash_output_tool(&self, spec: ToolSpec, session: &Session, root: &str) -> Arc<dyn Tool> {
        let incremental = !spec.parameters["properties"]["wait"].is_null();
        let (session_id, root) = (session.id.clone(), root.to_owned());
        runtime_tool(spec, self.weak(), move |runtime, args, ctx| {
            let (session_id, root) = (session_id.clone(), root.clone());
            async move {
                let id = job_id(&args)?;
                let job = runtime.jobs.get(&id, Some(&runtime.job_root(&id, &root)))?;
                let reader = incremental.then_some(session_id.as_str());
                let steering =
                    runtime.inputs.has_pending(&session_id, Some("steer")).map_err(|e| ToolError(e.to_string()))?;
                bash::read_job(&job, args, &ctx, reader, steering).await
            }
        })
    }

    pub(crate) fn bash_kill_tool(&self, spec: ToolSpec, root: &str) -> Arc<dyn Tool> {
        let root = root.to_owned();
        runtime_tool(spec, self.weak(), move |runtime, args, _| {
            let root = root.clone();
            async move {
                let id = job_id(&args)?;
                let root = runtime.job_root(&id, &root);
                let job = runtime.jobs.kill(&id, Some(&root), false).await?;
                Ok(bash::killed(&job))
            }
        })
    }

    async fn start_job(
        self: &Arc<Self>,
        session: &Session,
        root: &str,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let command = args["command"]
            .as_str()
            .filter(|c| !nx_base::compat::py_strip(c).is_empty())
            .ok_or_else(|| ToolError::new("command must be a non-empty string"))?;
        let timeout = bash::timeout_value(bash::seconds(&args, "timeout")?, false)?;
        let source = match &ctx.call_id {
            Some(call_id) => self.store.db().running_tool_turn(&session.id, call_id),
            None => Ok(None),
        }
        .map_err(|e| ToolError(e.to_string()))?;
        let checks = self.checks();
        checks.ready(root).await;
        let directory = ctx.workspace.to_string_lossy().into_owned();
        let pending = checks.begin(session, root, command, &directory, ctx.call_id.as_deref()).await;
        let start = Start {
            session_id: session.id.clone(),
            root: root.to_owned(),
            command: command.to_owned(),
            directory: ctx.workspace.clone(),
            env: nx_tools::Settings::cargo_env(&crate::assembly::ConfigSettings, &ctx.workspace),
            timeout,
            tool_call_id: source.as_ref().and_then(|_| ctx.call_id.clone()),
            turn_id: source,
        };
        let weak = self.weak();
        let started = self.jobs.start(
            start,
            Arc::new(move |job: Arc<Job>| {
                let weak = weak.clone();
                async move {
                    if let Some(runtime) = weak.upgrade() {
                        runtime.job_finished(job).await;
                    }
                }
                .boxed()
            }),
        );
        let job = match started {
            Ok(job) => job,
            Err(error) => {
                if let Some(pending) = pending {
                    pending.discard();
                }
                return Err(error);
            }
        };
        let announced = self.bus.apublish("bash.started", job.json(false), Publish::session(&session.id)).await;
        announced.map_err(|e| ToolError(e.to_string()))?;
        self.publish_job_running_shells(&job);
        if let Some(pending) = pending {
            checks.job_started(&job.id, pending);
            if job.finished().is_some() {
                self.finish_job_check(&job).await;
            }
        }
        Ok(ToolOutput::from(bash::started(&job)))
    }

    async fn finish_job_check(&self, job: &Job) {
        let done = job.snapshot();
        let facts = Facts {
            timed_out: done.status == "timed_out",
            killed: done.status == "killed" || done.error.as_ref().is_some_and(|e| !e.is_empty()),
            hidden: done.hidden.clone(),
            pipestatus: job.pipestatus(),
        };
        self.checks().job_finished(&job.id, done.exit_code.map(i64::from), facts).await;
    }

    async fn job_finished(self: &Arc<Self>, job: Arc<Job>) {
        self.finish_job_check(&job).await;
        let mut data = job.json(false);
        data["output"] = clip(&job.output(), 30_000).into();
        if let Err(error) = self.bus.apublish("bash.finished", data, Publish::session(&job.session_id)).await {
            tracing::warn!("publishing bash.finished failed: {error}");
        }
        self.publish_job_running_shells(&job);
        if let Err(error) = self.deliver_job_notice(job) {
            tracing::warn!("delivering a job notice failed: {error}");
        }
    }

    fn publish_job_running_shells(&self, job: &Job) {
        let _guard = self.shell_count_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let session_id = match self.job_session(job) {
            Ok(Some(id)) => id,
            Ok(None) => job.session_id.clone(),
            Err(error) => {
                tracing::warn!("reading the continuation of job {} failed: {error}", job.id);
                job.session_id.clone()
            }
        };
        self.publish_running_shells_locked(&session_id);
    }

    /// Publish the session row of a session and each ancestor: their running job counts changed.
    pub(crate) fn publish_running_shells(&self, session_id: &str) {
        let _guard = self.shell_count_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.publish_running_shells_locked(session_id);
    }

    fn publish_running_shells_locked(&self, session_id: &str) {
        let mut current = Some(session_id.to_owned());
        let mut seen = HashSet::new();
        while let Some(id) = current.filter(|id| seen.insert(id.clone())) {
            match self.session(&id).and_then(|session| self.session_json(&session)) {
                Ok(data) => {
                    if let Err(error) = self.emit("session.updated", data, Some(&id)) {
                        tracing::warn!("publishing session.updated for {id} failed: {error}");
                    }
                }
                Err(error) => tracing::warn!("reading session {id} failed: {error}"),
            }
            current = match self.parent_of(&id) {
                Ok(parent) => parent,
                Err(error) => {
                    tracing::warn!("reading the parent of {id} failed: {error}");
                    None
                }
            };
        }
    }

    /// Tell the session that continues this job's work, never the one that handed it off.
    pub(crate) fn deliver_job_notice(&self, job: Arc<Job>) -> nx_types::CoreResult<()> {
        let Some(target) = self.job_session(&job)? else { return Ok(()) };
        if self.state().handoffs.contains(&target) && !self.has_turn(&target) {
            self.state().deferred_jobs.entry(target).or_default().push(job); // nothing can start until it settles
            return Ok(());
        }
        self.notify_session(&target, &job_notice(&job, &target), Vec::new(), !job.user_stopped())
    }

    /// Its session, or the continuation of a handoff made after the job started.
    pub(crate) fn job_session(&self, job: &Job) -> nx_types::CoreResult<Option<String>> {
        let db = self.store.db();
        let mut session = db.session(&job.session_id)?;
        let mut seen = std::collections::HashSet::new();
        while let Some(current) = &session {
            if !seen.insert(current.id.clone()) {
                break;
            }
            let newer = match db.continuation_of(&current.id)? {
                Some(id) => db.session(&id)?,
                None => None,
            };
            match newer {
                Some(newer) if newer.created >= job.started => session = Some(newer),
                _ => break,
            }
        }
        Ok(session.map(|s| s.id))
    }

    /// The tree a job is filed under: this one, or one this root continues after a handoff.
    fn job_root(&self, job_id: &str, root_id: &str) -> String {
        let Ok(job) = self.jobs.get(job_id, None) else { return root_id.to_owned() };
        let mut current = Some(root_id.to_owned());
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = current.filter(|id| seen.insert(id.clone())) {
            if job.root == id {
                return id;
            }
            current = self.store.db().session(&id).ok().flatten().and_then(|s| s.continued_from);
        }
        root_id.to_owned()
    }

    // -- notices -----------------------------------------------------------------------------------------------

    /// Deliver an automatic notice without waking an archived session. Busy: before the next model call.
    /// Idle: start a turn. Archived, or `wake` false while idle: save it as context only.
    pub(crate) fn notify_session(
        &self,
        session_id: &str,
        text: &str,
        notices: Vec<Map<String, Value>>,
        wake: bool,
    ) -> nx_types::CoreResult<()> {
        let Some(session) = self.store.db().session(session_id)? else { return Ok(()) };
        // The Manager is pull-only: a background job's result is context for the next user turn, never a new
        // turn or speech on its own. During an active turn it goes through the inbox so it lands after the
        // current tool result and before the next model call.
        let manager = matches!(session.kind.as_str(), "manager" | "chat");
        let busy = self.has_turn(session_id);
        // A held session saves notices as context; nothing may start a new turn for it before the hold lifts.
        let held = self.is_rate_held(session_id);
        if session.archived != 0 || held || (!busy && (!wake || manager)) {
            let message = Message { role: Role::User, parts: vec![text_part(text)] };
            let metadata: Vec<Value> = notices.into_iter().map(Value::Object).collect();
            let stored = self.store.db().append_message(session_id, &message, None, &metadata)?;
            self.publish_message(session_id, &stored)?;
        } else if busy {
            let item = match notices.into_iter().next() {
                Some(metadata) => {
                    InboxItem::Notice(Box::new(Notice { text: text.to_owned(), metadata: Some(metadata) }))
                }
                None => InboxItem::Text(text.to_owned()),
            };
            self.state().inboxes.entry(session_id.to_owned()).or_default().push(item);
        } else {
            self.prompt_notice(session_id, text, notices)?;
        }
        Ok(())
    }

    /// Add forward context now when idle, or before the next request when a turn is running.
    pub(crate) fn forward_notice(&self, session_id: &str, text: &str) -> nx_types::CoreResult<()> {
        if self.has_turn(session_id) {
            self.state().inboxes.entry(session_id.to_owned()).or_default().push(InboxItem::Text(text.to_owned()));
            return Ok(());
        }
        let message = Message { role: Role::User, parts: vec![text_part(text)] };
        let stored = self.store.db().append_message(session_id, &message, None, &[])?;
        self.publish_message(session_id, &stored)
    }

    pub(crate) fn btw_budget(&self, session_id: &str, calls: usize) -> nx_types::CoreResult<()> {
        let Some(session) = self.store.db().session(session_id)? else { return Ok(()) };
        if session.kind != "btw" {
            return Ok(());
        }
        let mut info = session.fork_info().unwrap_or_else(|| json!({}));
        info["calls"] = calls.into();
        self.store.db().set_fork_info(session_id, &info)?;
        self.publish_session(session_id, "btw.budget", json!({"calls": calls}));
        Ok(())
    }

    // -- prompt-cache warming ----------------------------------------------------------------------------------

    fn cache_warming_enabled() -> bool {
        config_value("sessions", "keep_cache_warm").as_bool().unwrap_or(true)
    }

    pub(crate) async fn stop_cache_warmer(&self, session_id: &str) {
        let warmer = self.state().warmers.get(session_id).cloned();
        if let Some(warmer) = warmer {
            warmer.stop().await;
        }
    }

    /// Warm only while the turn is blocked in a tool, or it ended with children that will notify it.
    pub(crate) async fn cache_waiting(&self, session_id: &str) {
        let (warmer, blocked, notifying) = {
            let state = self.state();
            (
                state.warmers.get(session_id).cloned(),
                state.cache_blocked.get(session_id).copied().unwrap_or(false),
                state.notify.values().any(|parent| parent == session_id),
            )
        };
        let Some(warmer) = warmer else { return }; // nothing armed for this session (yet)
        if !Runtime::cache_warming_enabled() {
            warmer.stop().await;
            return;
        }
        warmer.waiting(blocked || (!self.has_turn(session_id) && notifying)).await;
    }

    /// A real main-loop request is starting: cancel any refresh and re-arm from it.
    pub(crate) async fn cache_dispatch(
        &self,
        session_id: &str,
        provider: &Arc<dyn Provider>,
        request: &Request,
        model_ref: &str,
    ) {
        self.state().cache_blocked.insert(session_id.to_owned(), false);
        let prepared = Runtime::cache_warming_enabled().then(|| provider.cache_refresh(request)).flatten();
        let Some((refresh_request, retention)) = prepared else {
            self.stop_cache_warmer(session_id).await;
            return;
        };
        let warmer = self.state().warmers.entry(session_id.to_owned()).or_default().clone();
        let (weak, session_id, model_ref) = (self.weak(), session_id.to_owned(), model_ref.to_owned());
        let provider = provider.clone();
        let refresh: nx_llm::cache_warmer::Refresh = Arc::new(move || {
            let (weak, session_id, model_ref) = (weak.clone(), session_id.clone(), model_ref.clone());
            let (provider, request) = (provider.clone(), refresh_request.clone());
            async move {
                match weak.upgrade() {
                    Some(runtime) if Runtime::cache_warming_enabled() => {
                        runtime.run_cache_refresh(&session_id, &provider, request, model_ref).await
                    }
                    _ => false,
                }
            }
            .boxed()
        });
        warmer.waiting(false).await;
        warmer.arm(&retention, warmer.now(), refresh).await;
    }

    /// Send one zero-output refresh; it is diagnostic-only and never enters the turn.
    async fn run_cache_refresh(
        &self,
        session_id: &str,
        provider: &Arc<dyn Provider>,
        request: Request,
        model_ref: String,
    ) -> bool {
        use futures::StreamExt;
        let mut stream = provider.stream(request);
        let mut usage = None;
        while let Some(item) = stream.next().await {
            let event = match item {
                Ok(event) => event,
                Err(error) => {
                    tracing::warn!("cache refresh failed: {error}");
                    return false;
                }
            };
            match event {
                Event::WireRequest { .. } | Event::WireResponse { .. } | Event::WireEvent { .. } => {
                    let mut data = event.into_json();
                    data["cache_refresh"] = true.into();
                    let kind = data["type"].as_str().unwrap_or_default().to_owned();
                    if let Err(error) = self.bus.apersist(&kind, data, Publish::session(session_id)).await {
                        tracing::warn!("recording a cache refresh failed: {error}");
                    }
                }
                Event::Usage(found) => usage = Some(found),
                _ => {}
            }
        }
        let Some(usage) = usage else { return false };
        let session_id = session_id.to_owned();
        let done = self.store.w(move |db| db.record_cache_refresh_usage(&session_id, &model_ref, &usage)).await;
        if let Err(error) = done {
            tracing::warn!("recording cache refresh usage failed: {error}");
        }
        usage.cached_input_tokens > 0
    }
}

#[cfg(test)]
mod job_notice_tests {
    use std::sync::Arc;

    use nx_tools::bash;
    use nx_tools::bash_jobs::{Job, Jobs, Start};
    use nx_types::ToolContext;
    use serde_json::{Value, json};

    use super::job_notice;

    async fn job(command: &str) -> Arc<Job> {
        let start = Start {
            session_id: "s".into(),
            root: "s".into(),
            command: command.into(),
            directory: std::env::temp_dir(),
            env: Vec::new(),
            timeout: None,
            turn_id: None,
            tool_call_id: None,
        };
        let job = Jobs::new().start(start, Arc::new(|_| Box::pin(async {}))).unwrap();
        while job.finished().is_none() {
            job.wait(job.size(), 1.0).await;
        }
        job
    }

    async fn read(job: &Job, reader: &str, visible: bool, args: Value) {
        let mut ctx = ToolContext::new(std::env::temp_dir());
        ctx.model_visible = visible;
        bash::read_job(job, args, &ctx, Some(reader), false).await.unwrap();
    }

    fn body(job: &Job, target: &str) -> String {
        let notice = job_notice(job, target);
        let lines: Vec<&str> = notice.split('\n').collect();
        assert!(lines[1].contains("· exit code "), "{notice}");
        assert!(lines.last().unwrap().starts_with("Use bash_output(job_id="), "{notice}");
        lines[2..lines.len() - 1].join("\n")
    }

    #[tokio::test]
    async fn the_notice_drops_what_was_already_shown() {
        const ALL: &str = "[output already returned by bash_output]";
        const SEEN: &str = "[… output before this was already returned by bash_output …]";
        let cases: [(&[Value], String); 7] = [
            (&[], "abcdef".into()),
            (&[json!({})], ALL.into()),
            (&[json!({"limit": 2})], format!("{SEEN}\ncdef")),
            (&[json!({"offset": 3})], "abcdef".into()),
            (&[json!({"limit": 2}), json!({"offset": 4})], format!("{SEEN}\ncdef")),
            (&[json!({"limit": 2}), json!({"offset": 2, "limit": 2})], format!("{SEEN}\nef")),
            (&[json!({"offset": 4, "limit": 2}), json!({"offset": 0, "limit": 5})], ALL.into()),
        ];
        for (reads, expected) in cases {
            let job = job("printf abcdef").await;
            for args in reads {
                read(&job, "s", true, args.clone()).await;
            }
            assert_eq!(body(&job, "s"), expected, "{reads:?}");
        }

        let unicode = job("printf 'é€🙂日本'; exit 2").await;
        read(&unicode, "s", false, json!({"capture": true})).await;
        read(&unicode, "s", false, json!({"offset": 0})).await;
        read(&unicode, "other", true, json!({"offset": 0})).await;
        assert_eq!(body(&unicode, "s"), "é€🙂日本");
        read(&unicode, "s", true, json!({"offset": 0, "limit": 3})).await;
        assert_eq!(body(&unicode, "s"), format!("{SEEN}\n日本"));
        assert_eq!(body(&unicode, "continuation"), "é€🙂日本");
        assert!(job_notice(&unicode, "s").contains("exit code 2"));

        let long = job("printf 'aaaaaaaaaa%04000d' 0").await;
        let full = format!("[… earlier output omitted …]\n{}", "0".repeat(4000));
        assert_eq!(body(&long, "s"), full);
        read(&long, "s", true, json!({"limit": 10})).await;
        assert_eq!(body(&long, "s"), full);
        read(&long, "s", true, json!({"limit": 2})).await;
        assert_eq!(body(&long, "s"), format!("{SEEN}\n{}", "0".repeat(3998)));
    }
}

#[cfg(test)]
mod running_shells_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use nx_store::NewSession;
    use nx_store::bus::Bus;
    use nx_types::{Session, ToolContext};
    use serde_json::{Value, json};

    use crate::Runtime;

    fn runtime_with_bus() -> Arc<Runtime> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nexus.db");
        nx_store::prepare_database(&path).unwrap();
        let store = nx_store::Store::open(&path).unwrap();
        let bus = Bus::new(Some(store.clone()), 1000);
        std::mem::forget(dir);
        Runtime::new(store, bus).unwrap()
    }

    fn session(runtime: &Runtime, parent: Option<&Session>, model: &str) -> Session {
        let work = std::env::temp_dir();
        let db = runtime.store.db();
        let project = db.project_for_path(&work.to_string_lossy(), None, false).unwrap().0;
        let mut new = NewSession::new("t", "build");
        new.parent = parent.cloned();
        new.model = model.to_owned();
        db.create_session(&project, new).unwrap()
    }

    fn count(runtime: &Runtime, session: &Session) -> i64 {
        runtime.session_json(session).unwrap()["running_shells"].as_i64().unwrap()
    }

    fn continuation(runtime: &Runtime, parent: Option<&Session>, from: &Session) -> Session {
        let work = std::env::temp_dir();
        let db = runtime.store.db();
        let project = db.project_for_path(&work.to_string_lossy(), None, false).unwrap().0;
        let mut new = NewSession::new("continued", "build");
        new.parent = parent.cloned();
        new.model = from.model.clone();
        new.continued_from = Some(from.id.clone());
        db.create_session(&project, new).unwrap()
    }

    async fn start(runtime: &Arc<Runtime>, session: &Session, root: &str, command: &str) {
        let ctx = ToolContext::new(std::env::temp_dir());
        runtime.start_job(session, root, json!({"command": command, "background": true}), ctx).await.unwrap();
    }

    async fn eventually(mut ok: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_child_job_counts_on_its_parent_until_it_ends() {
        let runtime = runtime_with_bus();
        let parent = session(&runtime, None, "");
        let child = session(&runtime, Some(&parent), "");
        assert_eq!(count(&runtime, &parent), 0);
        assert_eq!(count(&runtime, &child), 0);

        start(&runtime, &child, &parent.id, "sleep 30").await;
        assert_eq!(count(&runtime, &child), 1);
        assert_eq!(count(&runtime, &parent), 1);
        let listed = runtime.sessions_json_body(&[parent.clone(), child.clone()]).unwrap();
        let rows: Value = serde_json::from_slice(&listed).unwrap();
        assert_eq!(rows[0]["running_shells"], 1);
        assert_eq!(rows[1]["running_shells"], 1);

        let job_id = runtime.jobs.list(None)[0].id.clone();
        runtime.jobs.kill(&job_id, None, false).await.unwrap();
        eventually(|| count(&runtime, &parent) == 0 && count(&runtime, &child) == 0).await;
    }

    #[tokio::test]
    async fn a_finished_job_publishes_both_counts_without_touching_updated() {
        let runtime = runtime_with_bus();
        let parent = session(&runtime, None, "");
        let child = session(&runtime, Some(&parent), "");
        let before = (parent.updated, child.updated);
        let stop = Arc::new(tokio::sync::Notify::new());
        let waiter = stop.clone();
        assert!(runtime.spawn_turn(&child.id, move |_, _| async move {
            waiter.notified().await;
        }));

        let mut events = runtime.bus.open().unwrap();
        start(&runtime, &child, &parent.id, "sleep 0.4").await;
        let mut started = 0;
        let mut finished = 0;
        let (mut start_child, mut start_parent, mut finish_child, mut finish_parent) = (false, false, false, false);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !(finish_child && finish_parent) {
                let Some(event) = events.get().await else { panic!("subscription closed") };
                if event["type"] != "session.updated" {
                    continue;
                }
                let id = event["session_id"].as_str().unwrap();
                let count = event["data"]["running_shells"].as_i64().unwrap();
                let updated = event["data"]["updated"].as_f64().unwrap();
                let expected_updated = if id == child.id { before.1 } else { before.0 };
                assert_eq!(updated, expected_updated, "{event}");
                if count == 1 {
                    started += 1;
                    if id == child.id {
                        start_child = true;
                    } else {
                        start_parent = true;
                    }
                } else if count == 0 {
                    finished += 1;
                    if id == child.id {
                        finish_child = true;
                    } else {
                        finish_parent = true;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!((started, finished), (2, 2));
        assert!(start_child && start_parent);
        assert_eq!(runtime.session(&child.id).unwrap().updated, before.1);
        assert_eq!(runtime.session(&parent.id).unwrap().updated, before.0);
        stop.notify_one();
    }

    #[tokio::test]
    async fn a_completion_notice_still_wakes_an_idle_session() {
        let runtime = runtime_with_bus();
        let session = session(&runtime, None, "a/b");
        start(&runtime, &session, &session.id, "printf done").await;
        eventually(|| {
            runtime
                .store
                .db()
                .turns_for_session(&session.id)
                .unwrap()
                .iter()
                .any(|t| t["data"]["notice"].as_bool() == Some(true))
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_short_jobs_publish_zero_last_for_the_child_and_parent() {
        let runtime = runtime_with_bus();
        let parent = session(&runtime, None, "");
        let child = session(&runtime, Some(&parent), "");
        let stop = Arc::new(tokio::sync::Notify::new());
        let waiter = stop.clone();
        assert!(runtime.spawn_turn(&child.id, move |_, _| async move {
            waiter.notified().await;
        }));
        let mut events = runtime.bus.open().unwrap();
        const JOBS: usize = 12;
        let mut tasks = Vec::new();
        for _ in 0..JOBS {
            let (runtime, child, root) = (runtime.clone(), child.clone(), parent.id.clone());
            tasks.push(tokio::spawn(async move {
                let ctx = ToolContext::new(std::env::temp_dir());
                runtime.start_job(&child, &root, json!({"command": "true", "background": true}), ctx).await.unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let expected = JOBS * 2;
        let (mut seen_child, mut seen_parent) = (0, 0);
        let (mut last_child, mut last_parent) = (-1, -1);
        tokio::time::timeout(Duration::from_secs(10), async {
            while seen_child < expected || seen_parent < expected {
                let Some(event) = events.get().await else { panic!("subscription closed") };
                if event["type"] != "session.updated" {
                    continue;
                }
                let id = event["session_id"].as_str().unwrap();
                let count = event["data"]["running_shells"].as_i64().unwrap();
                if id == child.id {
                    seen_child += 1;
                    last_child = count;
                } else if id == parent.id {
                    seen_parent += 1;
                    last_parent = count;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!((seen_child, seen_parent), (expected, expected));
        assert_eq!((last_child, last_parent), (0, 0));
        stop.notify_one();
    }

    #[tokio::test]
    async fn a_running_job_counts_on_the_continuation_after_a_handoff() {
        let runtime = runtime_with_bus();
        let parent = session(&runtime, None, "");
        let old = session(&runtime, Some(&parent), "");
        start(&runtime, &old, &parent.id, "sleep 30").await;
        assert_eq!(count(&runtime, &old), 1);
        assert_eq!(count(&runtime, &parent), 1);

        tokio::time::sleep(Duration::from_millis(5)).await;
        let new = continuation(&runtime, Some(&parent), &old);
        assert_eq!(count(&runtime, &old), 0);
        assert_eq!(count(&runtime, &new), 1);
        assert_eq!(count(&runtime, &parent), 1);

        let mut events = runtime.bus.open().unwrap();
        let job_id = runtime.jobs.list(None)[0].id.clone();
        runtime.jobs.kill(&job_id, None, false).await.unwrap();
        let mut last_new = None;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let Some(event) = events.get().await else { panic!("subscription closed") };
                if event["type"] != "session.updated" || event["session_id"].as_str() != Some(new.id.as_str()) {
                    continue;
                }
                last_new = event["data"]["running_shells"].as_i64();
                if last_new == Some(0) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(last_new, Some(0));
        assert_eq!(count(&runtime, &old), 0);
        assert_eq!(count(&runtime, &new), 0);
        assert_eq!(count(&runtime, &parent), 0);
    }
}

#[cfg(test)]
mod manager_notice_tests {
    use std::collections::{HashSet, VecDeque};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use futures::StreamExt;
    use nx_store::bus::Bus;
    use nx_store::{NewSession, Store, prepare_database};
    use nx_types::{
        AgentSpec, CoreResult, Event, EventStream, FnTool, Message, Part, Provider, ProviderError, Request, Role,
        Session, Stop, Text, Tool, ToolCall, ToolContext, ToolOutput, ToolSpec,
    };
    use serde_json::{Value, json};
    use tokio::sync::Notify;

    use crate::Runtime;
    use crate::prompt::Prompt;
    use crate::services::Services;

    struct Scripted {
        steps: Mutex<VecDeque<Vec<Result<Event, ProviderError>>>>,
        requests: Mutex<Vec<Vec<Message>>>,
    }

    impl Scripted {
        fn new(steps: Vec<Vec<Result<Event, ProviderError>>>) -> Arc<Self> {
            Arc::new(Self { steps: Mutex::new(steps.into()), requests: Mutex::default() })
        }
    }

    impl Provider for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }

        fn body(&self, _: &Request) -> Result<Value, ProviderError> {
            Ok(Value::Null)
        }

        fn stream(&self, request: Request) -> EventStream {
            self.requests.lock().unwrap().push(request.messages);
            let events = self.steps.lock().unwrap().pop_front().expect("an unscripted request");
            Box::pin(futures::stream::iter(events))
        }
    }

    struct Gated {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        requests: Mutex<usize>,
    }

    impl Gated {
        fn new(entered: Arc<Notify>, release: Arc<Notify>) -> Arc<Self> {
            Arc::new(Self { entered, release, requests: Mutex::default() })
        }
    }

    impl Provider for Gated {
        fn name(&self) -> &str {
            "gated"
        }

        fn body(&self, _: &Request) -> Result<Value, ProviderError> {
            Ok(Value::Null)
        }

        fn stream(&self, _: Request) -> EventStream {
            *self.requests.lock().unwrap() += 1;
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(
                futures::stream::once(async move {
                    entered.notify_one();
                    release.notified().await;
                    let text = "answered".to_owned();
                    let part = Part::Text(Text { text: text.clone(), ..Text::default() });
                    futures::stream::iter(vec![
                        Ok(Event::TextDelta { text }),
                        Ok(Event::PartDone(part)),
                        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
                    ])
                })
                .flatten(),
            )
        }
    }

    struct FakeManager {
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        workspace: PathBuf,
    }

    #[async_trait]
    impl Services for FakeManager {
        fn start(&self) {}
        async fn stop(&self) {}
        async fn shutdown_manager(&self) {}
        fn manager_session_json(&self, session: &Session) -> CoreResult<Value> {
            Ok(json!({"id": session.id, "kind": "manager"}))
        }
        fn manager_agent(&self, session: &Session) -> CoreResult<Option<AgentSpec>> {
            Ok(Some(AgentSpec {
                provider: self.provider.clone(),
                model: "scripted".into(),
                model_ref: "mock/scripted".into(),
                workspace: self.workspace.clone(),
                tools: self.tools.clone(),
                instructions: "test".into(),
                reasoning_effort: None,
                max_steps: 5,
                messages: Vec::new(),
                conversation_id: session.id.clone(),
            }))
        }
        fn automation_tag(&self, _: &str) -> CoreResult<Option<Value>> {
            Ok(None)
        }
        fn attention_peek(&self, _: &str) -> Option<Value> {
            None
        }
        fn attention_held(&self) -> HashSet<String> {
            HashSet::new()
        }
        fn validate_automation(&self, _: &str, _: &Value, _: &Value, _: Option<&str>) -> Result<(), String> {
            Ok(())
        }
    }

    fn setup(provider: Arc<dyn Provider>, tools: Vec<Arc<dyn Tool>>) -> (Arc<Runtime>, Session, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nexus.db");
        prepare_database(&path).unwrap();
        let store = Store::open(&path).unwrap();
        let runtime = Runtime::new(store.clone(), Bus::new(Some(store.clone()), 1000)).unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::mem::forget(dir);
        let project = runtime.store.db().project_for_path(&workspace.to_string_lossy(), None, false).unwrap().0;
        let mut new = NewSession::new("Manager", "manager");
        new.kind = "manager".into();
        new.model = "mock/scripted".into();
        new.directory = Some(workspace.to_string_lossy().into_owned());
        new.snapshot = Some(json!({
            "agent": {"name": "manager", "model": "mock/scripted", "effort": "", "steps": 5},
            "system_prompt": "", "directory": workspace.to_string_lossy(),
        }));
        let session = runtime.store.db().create_session(&project, new).unwrap();
        runtime.set_services(Arc::new(FakeManager { provider, tools, workspace: workspace.clone() }));
        (runtime, session, workspace)
    }

    fn message_text(message: &Message) -> String {
        message
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn roles(messages: &[Message]) -> Vec<Role> {
        messages.iter().map(|message| message.role).collect()
    }

    async fn wait_for_inbox(runtime: &Runtime, session_id: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if runtime.state().inboxes.get(session_id).is_some_and(|items| !items.is_empty()) {
                return;
            }
            assert!(Instant::now() < deadline, "the job notice never reached the inbox");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_running_manager_turn_delivers_a_job_notice_after_the_tool_result_in_order() {
        let call =
            ToolCall { id: "call_1".into(), name: "blocker".into(), arguments: "{}".into(), ..Default::default() };
        let first = vec![
            Ok(Event::PartDone(Part::ToolCall(call))),
            Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
        ];
        let answer = "finished".to_owned();
        let part = Part::Text(Text { text: answer.clone(), ..Text::default() });
        let second = vec![
            Ok(Event::TextDelta { text: answer }),
            Ok(Event::PartDone(part)),
            Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
        ];
        let provider = Scripted::new(vec![first, second]);
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (tool_entered, tool_release) = (entered.clone(), release.clone());
        let tool = Arc::new(FnTool {
            spec: ToolSpec {
                name: "blocker".into(),
                description: "blocks".into(),
                parameters: json!({"type": "object"}),
            },
            run: Box::new(move |_, _| {
                let entered = tool_entered.clone();
                let release = tool_release.clone();
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(ToolOutput::from("tool result"))
                })
            }),
        }) as Arc<dyn Tool>;
        let (runtime, session, workspace) = setup(provider.clone() as Arc<dyn Provider>, vec![tool]);
        runtime.prompt(&session.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
        tokio::time::timeout(Duration::from_secs(10), entered.notified()).await.expect("tool started");
        assert!(runtime.has_turn(&session.id));

        let started = runtime
            .start_job(
                &session,
                &session.id,
                json!({"command": "printf jobdone", "background": true}),
                ToolContext::new(workspace),
            )
            .await
            .unwrap();
        assert!(started.text.contains("job_"), "{}", started.text);
        wait_for_inbox(&runtime, &session.id).await;
        let before: Vec<Message> =
            runtime.store.db().messages(&session.id).unwrap().into_iter().map(|m| m.message).collect();
        assert_eq!(roles(&before), vec![Role::User, Role::Assistant], "{before:?}");
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), runtime.turns_settled()).await.expect("turn ended");

        let stored: Vec<Message> =
            runtime.store.db().messages(&session.id).unwrap().into_iter().map(|m| m.message).collect();
        assert_eq!(
            roles(&stored),
            vec![Role::User, Role::Assistant, Role::Tool, Role::User, Role::Assistant],
            "{stored:?}"
        );
        assert!(message_text(&stored[3]).contains("Background Shell Done"), "{:?}", message_text(&stored[3]));
        assert_eq!(message_text(&stored[4]), "finished");
        let requests = provider.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(roles(&requests[1]), vec![Role::User, Role::Assistant, Role::Tool, Role::User], "{:?}", requests[1]);
        assert!(message_text(&requests[1][3]).contains("Background Shell Done"));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_job_notice_left_when_a_manager_turn_ends_appends_without_starting_a_turn() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let provider = Gated::new(entered.clone(), release.clone());
        let (runtime, session, workspace) = setup(provider.clone() as Arc<dyn Provider>, Vec::new());
        runtime.prompt(&session.id, Prompt { text: "go".into(), ..Prompt::default() }).unwrap();
        tokio::time::timeout(Duration::from_secs(10), entered.notified()).await.expect("response started");
        let started = runtime
            .start_job(
                &session,
                &session.id,
                json!({"command": "printf late", "background": true}),
                ToolContext::new(workspace),
            )
            .await
            .unwrap();
        assert!(started.text.contains("job_"), "{}", started.text);
        wait_for_inbox(&runtime, &session.id).await;
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), runtime.turns_settled()).await.expect("turn ended");

        let stored: Vec<Message> =
            runtime.store.db().messages(&session.id).unwrap().into_iter().map(|m| m.message).collect();
        assert_eq!(roles(&stored), vec![Role::User, Role::Assistant, Role::User], "{stored:?}");
        assert!(message_text(&stored[2]).contains("Background Shell Done"), "{:?}", message_text(&stored[2]));
        let turns = runtime.store.db().turns_for_session(&session.id).unwrap();
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert!(!runtime.has_turn(&session.id));
        assert_eq!(*provider.requests.lock().unwrap(), 1);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn an_idle_manager_gets_a_job_notice_without_a_turn() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let provider = Gated::new(entered, release);
        let (runtime, session, workspace) = setup(provider as Arc<dyn Provider>, Vec::new());
        let started = runtime
            .start_job(
                &session,
                &session.id,
                json!({"command": "printf idle", "background": true}),
                ToolContext::new(workspace),
            )
            .await
            .unwrap();
        assert!(started.text.contains("job_"), "{}", started.text);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let stored = runtime.store.db().messages(&session.id).unwrap();
            if let Some(stored) = stored.first() {
                assert_eq!(stored.message.role, Role::User);
                assert!(message_text(&stored.message).contains("Background Shell Done"));
                break;
            }
            assert!(Instant::now() < deadline, "the idle job notice was never appended");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(runtime.store.db().turns_for_session(&session.id).unwrap().is_empty());
        assert!(!runtime.has_turn(&session.id));
        runtime.shutdown().await;
    }
}
