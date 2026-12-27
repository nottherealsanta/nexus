//! runtime.py 3320-3416: one-shot requests, conversation titles and `/btw`.
//!
//! One model request that never runs tools: titles and `/btw` use it. `/btw`'s fork creation lives here until
//! the `children.rs` port of `_fork` is wired in.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nx_store::SessionUpdate;
use nx_types::{
    CoreError, CoreResult, EventSink, Message, Part, Provider, Publish, Request, Role, Session, Text, ToolCall,
    ToolError,
};
use serde_json::{Value, json};

use crate::Runtime;
use crate::agent_loop::{Host, LoopError, LoopEvent};

pub(crate) const BTW_MARKER: &str = "[Nexus side question] This is a quick side question from the user, answered in \
a hidden side view that is not part of the main conversation. Only read: make no edits and run no long-running or \
heavy commands (no builds or full test suites). You have at most 10 tool calls and about two minutes, so be quick, \
answer fast and be very much to the point. Keep the reply short: answer in a few sentences or a short list, no \
headings, no preamble, no recap of what you looked at. Give more detail only if the question asks for it.\n\n\
Question: ";

const TITLE_TIMEOUT_S: u64 = 20;

/// A host for requests that are sent, never looped: no events, no approvals, messages unchanged.
pub(crate) struct NoHost;

#[async_trait]
impl Host for NoHost {
    async fn emit(&self, _event: LoopEvent) -> Result<(), LoopError> {
        Ok(())
    }
    async fn approve(&self, _call: &ToolCall, _args: &Value) -> Result<bool, ToolError> {
        Ok(false)
    }
}

fn title_request(model: String, prompt: Message) -> Request {
    Request {
        model,
        instructions: "You write short titles.".into(),
        messages: vec![prompt],
        tools: Vec::new(),
        reasoning_effort: None,
        conversation_id: None,
        thread_id: None,
        direct: None,
    }
}

impl Runtime {
    /// `provider_for(ref)` with the runtime's scripted-provider override.
    pub(crate) fn oneshot_provider(&self, reference: &str) -> CoreResult<(Arc<dyn Provider>, String)> {
        if let Some(found) = self.providers.get().and_then(|providers| providers(reference)) {
            return Ok(found);
        }
        nx_llm::hub::provider_for(reference, &|_| None).map_err(|e| CoreError::Upstream(e.message))
    }

    /// Record a one-shot exchange in the event stream, never in the agent's context.
    pub(crate) fn record_oneshot(&self, session_id: &str, kind: &str, result: &Value) {
        let mut data = json!({
            "kind": kind,
            "request": result["body"],
            "text": result["text"],
            "usage": result["usage"],
        });
        if let Some(model) = result.get("model") {
            data["model"] = model.clone();
        }
        if let Err(error) = self.bus.publish("oneshot", data, Publish::session(session_id)) {
            tracing::warn!("publishing oneshot for {session_id}: {error}");
        }
    }

    /// The agent for `session` with its stored history, and its request.
    pub(crate) fn oneshot_agent(&self, session: &Session) -> CoreResult<crate::assembly::Built> {
        let live = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut built = self.agent(session, &live)?;
        let history = self.store.db().messages(&session.id)?;
        built.agent.messages = history.into_iter().map(|stored| stored.message).collect();
        Ok(built)
    }

    /// `_oneshot_request`: the session's own provider and settled history plus one instruction.
    pub(crate) fn oneshot_request(
        &self,
        session: &Session,
        instruction: &str,
        messages: Option<&[Message]>,
        system: Option<&str>,
    ) -> CoreResult<(Arc<dyn Provider>, Request)> {
        if self.worker_ref(session)?.is_some() {
            return Err(CoreError::conflict(
                "External workers do not support one-shots; send a follow-up to the sub agent",
            ));
        }
        let built = self.oneshot_agent(session)?;
        let base = built.agent.request(&NoHost);
        let history_source: Vec<Message> = match messages {
            Some(messages) => messages.to_vec(),
            None => base.messages.clone(),
        };
        let settled = nx_llm::oneshot::settled(&history_source);
        let mut request = nx_llm::oneshot::with_instruction(&base, instruction, Some(settled));
        if let Some(system) = system {
            request.instructions = system.to_owned();
            request.tools.clear();
            request.reasoning_effort = None;
        }
        Ok((built.agent.provider.clone(), request))
    }

    /// A session whose model is not a mock gets model-generated titles.
    pub fn titled(&self, session: &Session) -> CoreResult<bool> {
        let snapshot = self.snapshot_for(session)?;
        let model = self.resolve_model(session, &snapshot["agent"])?.0;
        Ok(!model.starts_with("mock/"))
    }

    /// Try each `[context] title_models` ref in turn; with none working the first words stay.
    pub async fn retitle(&self, session_id: &str, first: &str, placeholder: &str) {
        let failed = |error: CoreError| tracing::warn!("titling session {session_id} failed: {error}");
        let session = match self.store.db().session(session_id) {
            Ok(Some(session)) => session,
            _ => return,
        };
        if session.title != placeholder {
            return;
        }
        match self.titled(&session) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => return failed(error),
        }
        let first: String = first.chars().take(2000).collect();
        let prompt = Message::new(
            Role::User,
            vec![Part::Text(Text::new(format!("{}\n\nMessage:\n{first}", nx_llm::oneshot::TITLE_INSTRUCTION)))],
        );
        let values = match crate::common::config_values() {
            Ok(values) => values,
            Err(error) => return failed(error),
        };
        let refs: Vec<String> = values["context"]["title_models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        for reference in refs {
            let Ok((provider, model)) = self.oneshot_provider(&reference) else { continue };
            let request = title_request(model, prompt.clone());
            let result = match tokio::time::timeout(
                Duration::from_secs(TITLE_TIMEOUT_S),
                nx_llm::oneshot::ask(provider.as_ref(), request),
            )
            .await
            {
                Ok(Ok(result)) => result,
                _ => continue,
            };
            let title = nx_llm::oneshot::clean_title(result["text"].as_str().unwrap_or_default());
            if title.is_empty() {
                continue;
            }
            let mut recorded = result;
            recorded["model"] = reference.into();
            self.record_oneshot(session_id, "title", &recorded);
            let current = match self.store.db().session(session_id) {
                Ok(session) => session,
                Err(_) => return,
            };
            if current.is_some_and(|current| current.title == placeholder) {
                let _ = self.update_session(session_id, SessionUpdate { title: Some(title), ..Default::default() });
            }
            return;
        }
    }

    /// Make a short title for a stopped voice recording; unusable configured models are skipped.
    pub async fn recording_title(&self, transcript: &str) -> CoreResult<Option<String>> {
        let values = crate::common::config_values()?;
        let refs: Vec<String> = values["context"]["title_models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let transcript: String = transcript.chars().take(4000).collect();
        let prompt = Message::new(
            Role::User,
            vec![Part::Text(Text::new(format!(
                "{}\n\nTranscript:\n{transcript}",
                nx_llm::oneshot::RECORDING_TITLE_INSTRUCTION
            )))],
        );
        for reference in refs {
            if reference.starts_with("mock/") {
                continue;
            }
            let Ok((provider, model)) = self.oneshot_provider(&reference) else { continue };
            let request = title_request(model, prompt.clone());
            let result = match tokio::time::timeout(
                Duration::from_secs(TITLE_TIMEOUT_S),
                nx_llm::oneshot::ask(provider.as_ref(), request),
            )
            .await
            {
                Ok(Ok(result)) => result,
                _ => continue,
            };
            let title = nx_llm::oneshot::clean_title(result["text"].as_str().unwrap_or_default());
            if !title.is_empty() {
                return Ok(Some(title));
            }
        }
        Ok(None)
    }

    /// A hidden read-only fork; only its own context changes, never the parent's.
    pub async fn btw(&self, session_id: &str, question: &str, request_id: Option<&str>) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if self.worker_ref(&session)?.is_some() {
            return Err(CoreError::conflict(
                "/btw is unavailable on external workers: the CLI's full context cannot be forked",
            ));
        }
        let question = nx_base::compat::py_strip(question);
        if question.is_empty() {
            return Err(CoreError::Invalid("question must not be empty".into()));
        }
        if let Some(request_id) = request_id
            && (request_id.is_empty() || request_id.chars().count() > 128)
        {
            return Err(CoreError::Invalid("request_id must be a string of 1 to 128 characters".into()));
        }
        let question = question.to_owned();
        let request_id = request_id.map_or_else(|| nx_base::ids::new_id("btw"), str::to_owned);
        let child = self.fork(&session, &question, Some(&question), None, true, 16).await?;
        let built = self.oneshot_agent(&child)?;
        let request = built.agent.request(&NoHost);
        let body = built.agent.provider.body_owned(request).map_err(|e| CoreError::Upstream(e.message))?;
        drop(built);
        let inherited_context =
            nx_base::json::py_dumps(&body, &nx_base::json::PyOptions::default().unicode().indented(2));
        drop(body);
        let info = child.fork_info().unwrap_or(Value::Null);
        let inherited = info["inherited"].clone();
        self.bus
            .apublish(
                "btw.started",
                json!({"session": child.id, "question": question, "request_id": request_id, "inherited": inherited}),
                Publish::session(session_id),
            )
            .await?;
        self.prompt(
            &child.id,
            crate::prompt::Prompt { text: format!("{BTW_MARKER}{question}"), ..Default::default() },
        )?;
        let mut result = json!({"session": child.id, "request_id": request_id, "inherited": inherited});
        result["inherited_context"] = Value::String(inherited_context);
        Ok(result)
    }

    /// What a client reads while or after a `/btw` side question.
    pub fn btw_state(&self, session_id: &str) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if session.kind != "btw" {
            return Err(CoreError::Invalid("not a side-question session".into()));
        }
        let info = session.fork_info().unwrap_or(Value::Null);
        let inherited = info["inherited"].as_u64().unwrap_or(0) as usize;
        let partial = self.state().live_partials.get(session_id).map(|partial| partial.json());
        let turns = self.store.db().turn_summaries(session_id, None, None, 1)?;
        let turns = turns["turns"].as_array().cloned().unwrap_or_default();
        let error = self
            .state()
            .errors
            .get(session_id)
            .cloned()
            .or_else(|| turns.last().and_then(|turn| turn["error"]["message"].as_str().map(str::to_owned)));
        let messages = self.store.db().messages(session_id)?;
        let messages: Vec<Value> = messages.iter().skip(inherited).map(crate::common::message_json).collect();
        let events = self.store.db().events(session_id, 0, 1000, Some(&["tool_start", "tool_end", "code.call"]))?;
        let head = self.store.db().log_head()?;
        Ok(json!({
            "session": session_id,
            "head": head,
            "calls": info["calls"],
            "inherited": inherited,
            "running": self.has_turn(session_id),
            "error": error,
            "messages": messages,
            "partial": partial,
            "events": events,
        }))
    }
}
