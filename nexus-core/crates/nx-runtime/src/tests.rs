//! Whole loop turns against a scripted provider, and the turn task's lifetime.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use nx_types::{
    CancellationToken, Event, EventSink, FnTool, Message, NewSession, Part, Phase, Provider, ProviderError, Reasoning,
    Request, Role, Stop, Text, Tool, ToolCall, ToolError, ToolSpec,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::Runtime;
use crate::agent_loop::{Agent, Host, LoopError, LoopEvent};

/// One entry per request: the events to send, and whether the stream then never ends.
type Script = (Vec<Result<Event, ProviderError>>, bool);

struct Scripted(Mutex<VecDeque<Script>>, Mutex<Vec<Request>>);

impl Scripted {
    fn new(scripts: impl IntoIterator<Item = Script>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(scripts.into_iter().collect()), Mutex::default()))
    }
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(Value::Null)
    }
    fn stream(&self, request: Request) -> nx_types::EventStream {
        self.1.lock().unwrap().push(request);
        let (events, hang) = self.0.lock().unwrap().pop_front().expect("an unscripted request");
        let events = futures::stream::iter(events);
        if hang { Box::pin(events.chain(futures::stream::pending())) } else { Box::pin(events) }
    }
}

#[derive(Default)]
struct Recorder {
    log: Mutex<Vec<String>>,
    saved: Mutex<Vec<Message>>,
    deny: bool,
    steers: Mutex<Vec<(String, Message)>>,
    delta: Notify,
    retries: Mutex<Vec<(bool, &'static str)>>,
    cancel: Mutex<Option<CancellationToken>>,
}

#[async_trait]
impl Host for Recorder {
    async fn emit(&self, event: LoopEvent) -> Result<(), LoopError> {
        let name = match &event {
            LoopEvent::Provider(Event::TextDelta { .. }) => {
                self.delta.notify_one();
                "delta".into()
            }
            LoopEvent::Provider(_) => return Ok(()),
            LoopEvent::MessageAdded { message, input_ids, .. } => {
                self.saved.lock().unwrap().push(message.clone());
                self.steers.lock().unwrap().retain(|(id, _)| !input_ids.contains(id));
                format!("message:{:?}", message.role)
            }
            LoopEvent::StepStart { step } => format!("step:{step}"),
            LoopEvent::ToolStart { call, .. } => format!("start:{}", call.id),
            LoopEvent::ToolEnd { result, .. } => format!("end:{}:{}", result.call_id, result.output),
            LoopEvent::TurnEnd { stop, steps } => format!("turn_end:{stop}:{steps}"),
            LoopEvent::RetryScheduled { discarded, phase, .. } => {
                self.retries.lock().unwrap().push((*discarded, phase));
                if *discarded && let Some(cancel) = self.cancel.lock().unwrap().as_ref() {
                    cancel.cancel();
                }
                "retry_scheduled".into()
            }
            LoopEvent::RetryStarted { .. } => "retry_started".into(),
            LoopEvent::RetryExhausted { .. } => "retry_exhausted".into(),
            other => format!("{other:?}"),
        };
        self.log.lock().unwrap().push(name);
        Ok(())
    }
    async fn approve(&self, _: &ToolCall, _: &Value) -> Result<bool, ToolError> {
        Ok(!self.deny)
    }
    fn steering(&self) -> Vec<(String, Message)> {
        self.steers.lock().unwrap().clone()
    }
}

fn user(text: &str) -> Message {
    Message { role: Role::User, parts: vec![Part::Text(Text { text: text.into(), ..Text::default() })] }
}

fn done(stop: Stop) -> Result<Event, ProviderError> {
    Ok(Event::Done { stop, response_id: None, detail: None })
}

fn text(value: &str) -> Script {
    let part = Part::Text(Text { text: value.into(), ..Text::default() });
    (vec![Ok(Event::TextDelta { text: value.into() }), Ok(Event::PartDone(part)), done(Stop::EndTurn)], false)
}

fn call() -> Script {
    let call =
        ToolCall { id: "c1".into(), name: "echo".into(), arguments: r#"{"say":"hi"}"#.into(), ..Default::default() };
    (vec![Ok(Event::PartDone(Part::ToolCall(call))), done(Stop::ToolCalls)], false)
}

fn agent(provider: Arc<Scripted>) -> Agent {
    let mut agent = Agent::new(provider, "m", std::env::temp_dir());
    agent.retry_policy.base_delay = 0.0;
    let echo = FnTool {
        spec: ToolSpec { name: "echo".into(), description: "Echo.".into(), parameters: json!({"type": "object"}) },
        run: Box::new(|args, _| Box::pin(async move { Ok(args["say"].as_str().unwrap_or_default().into()) })),
    };
    agent.tools.insert("echo".into(), Arc::new(echo) as Arc<dyn Tool>);
    agent
}

async fn run(agent: &mut Agent, host: &Arc<Recorder>) -> Result<(), LoopError> {
    agent.turn(host.clone(), Some(user("go")), Vec::new(), CancellationToken::new()).await
}

fn log(host: &Recorder) -> Vec<String> {
    host.log.lock().unwrap().clone()
}

fn retries(host: &Recorder) -> Vec<(bool, &'static str)> {
    host.retries.lock().unwrap().clone()
}

fn network_error(message: &str) -> ProviderError {
    ProviderError {
        message: message.into(),
        phase: Phase::Transport,
        network_kind: Some("ReadTimeout".into()),
        ..ProviderError::default()
    }
}

/// A response that streamed reasoning and then broke.
fn broken_reasoning(message: &str) -> Script {
    let part = Part::Reasoning(Reasoning { summary: "first attempt thinking".into(), ..Reasoning::default() });
    (
        vec![
            Ok(Event::ReasoningDelta { text: "first attempt thinking".into() }),
            Ok(Event::PartDone(part)),
            Err(network_error(message)),
        ],
        false,
    )
}

fn eligible(provider: Arc<Scripted>) -> Agent {
    let mut agent = agent(provider);
    agent.redo_broken_steps = 2;
    agent
}

#[tokio::test]
async fn text_and_tool_turns_keep_order_and_prefix() {
    let provider = Scripted::new([call(), text("done")]);
    let host = Arc::new(Recorder::default());
    run(&mut agent(provider.clone()), &host).await.unwrap();
    assert_eq!(
        log(&host),
        [
            "message:User",
            "step:1",
            "message:Assistant",
            "start:c1",
            "end:c1:hi",
            "message:Tool",
            "step:2",
            "delta",
            "message:Assistant",
            "turn_end:end_turn:2"
        ]
    );
    let requests = provider.1.lock().unwrap();
    assert_eq!(requests[0].tools, requests[1].tools);
    assert_eq!(requests[1].messages[..1], requests[0].messages[..]);
}

#[tokio::test]
async fn a_denied_call_gets_an_error_result() {
    let host = Arc::new(Recorder { deny: true, ..Recorder::default() });
    run(&mut agent(Scripted::new([call(), text("ok")])), &host).await.unwrap();
    assert!(log(&host).contains(&"end:c1:the user declined this tool call".to_owned()));
}

#[tokio::test]
async fn interrupt_in_mid_stream_commits_nothing_of_the_response() {
    let provider = Scripted::new([(vec![Ok(Event::TextDelta { text: "par".into() })], true)]);
    let host = Arc::new(Recorder::default());
    let cancel = CancellationToken::new();
    let mut agent = agent(provider);
    let turn = agent.turn(host.clone(), Some(user("go")), Vec::new(), cancel.clone());
    let (result, ()) = tokio::join!(turn, async {
        host.delta.notified().await;
        cancel.cancel();
    });
    assert!(matches!(result, Err(LoopError::Cancelled)));
    assert_eq!(host.saved.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_transient_failure_is_retried_and_a_permanent_one_is_not() {
    let failure = |status| {
        let error = ProviderError { status: Some(status), phase: Phase::Response, ..ProviderError::new("boom") };
        (vec![Err(error)], false)
    };
    let provider = Scripted::new([failure(503), text("ok"), failure(400)]);
    let host = Arc::new(Recorder::default());
    let mut agent = agent(provider);
    run(&mut agent, &host).await.unwrap();
    assert_eq!(log(&host)[..4], ["message:User", "step:1", "retry_scheduled", "retry_started"]);
    assert!(matches!(run(&mut agent, &host).await, Err(LoopError::Provider(e)) if e.status == Some(400)));
}

#[tokio::test]
async fn a_steer_is_delivered_before_the_next_step() {
    let host = Arc::new(Recorder::default());
    host.steers.lock().unwrap().push(("inp".into(), user("also")));
    run(&mut agent(Scripted::new([text("ok")])), &host).await.unwrap();
    assert_eq!(log(&host)[..3], ["message:User", "message:User", "step:1"]);
}

#[tokio::test]
async fn a_panicking_tool_gives_an_error_result() {
    let mut agent = agent(Scripted::new([call(), text("done")]));
    let boom = FnTool {
        spec: ToolSpec { name: "echo".into(), description: "Echo.".into(), parameters: json!({"type": "object"}) },
        run: Box::new(|_, _| Box::pin(async { panic!("boom") })),
    };
    agent.tools.insert("echo".into(), Arc::new(boom) as Arc<dyn Tool>);
    let host = Arc::new(Recorder::default());
    run(&mut agent, &host).await.unwrap();
    assert!(log(&host).contains(&"end:c1:internal error: the echo tool panicked: boom".to_owned()), "{:?}", log(&host));
}

#[tokio::test]
async fn a_turn_task_runs_to_its_end_when_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    nx_store::prepare_database(&path).unwrap();
    let store = nx_store::Store::open(&path).unwrap();
    let runtime = Runtime::new(store.clone(), nx_store::bus::Bus::new(Some(store), 1000)).unwrap();
    let finished = Arc::new(Mutex::new(false));
    let flag = finished.clone();
    assert!(runtime.spawn_turn("s", |_, cancel| async move {
        cancel.cancelled().await;
        tokio::task::yield_now().await;
        *flag.lock().unwrap() = true;
    }));
    assert!(!runtime.spawn_turn("s", |_, _| async {}));
    assert!(runtime.stop_turn("s").await);
    assert!(*finished.lock().unwrap() && !runtime.has_turn("s"));
    runtime.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_sub_agent_redo_discards_the_broken_response_after_reasoning() {
    let provider = Scripted::new([broken_reasoning("cut"), text("good")]);
    let host = Arc::new(Recorder::default());
    run(&mut eligible(provider.clone()), &host).await.unwrap();
    let saved = host.saved.lock().unwrap();
    let assistant: Vec<&Message> = saved.iter().filter(|m| m.role == Role::Assistant).collect();
    assert_eq!(assistant.len(), 1, "{:?}", log(&host));
    let json = assistant[0].to_json().to_string();
    assert!(!json.contains("first attempt thinking"), "{json}");
    assert!(json.contains("good"), "{json}");
    let requests = provider.1.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].messages, requests[1].messages);
    assert_eq!(requests[0].model, requests[1].model);
    assert_eq!(retries(&host), [(true, "retry_response")]);
}

#[tokio::test(start_paused = true)]
async fn a_break_in_tool_arguments_runs_the_tool_once_from_the_good_response() {
    let partial = (
        vec![
            Ok(Event::ToolCallStarted { id: "discarded".into(), name: "echo".into() }),
            Ok(Event::ToolArgsDelta { id: "discarded".into(), delta: "{\"say\":".into() }),
            Err(network_error("cut")),
        ],
        false,
    );
    let provider = Scripted::new([partial, call(), text("done")]);
    let host = Arc::new(Recorder::default());
    run(&mut eligible(provider.clone()), &host).await.unwrap();
    let events = log(&host);
    assert_eq!(events.iter().filter(|e| *e == "start:c1").count(), 1, "{events:?}");
    assert_eq!(events.iter().filter(|e| *e == "end:c1:hi").count(), 1, "{events:?}");
    assert!(!events.contains(&"start:discarded".to_owned()), "{events:?}");
    assert_eq!(provider.1.lock().unwrap().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_third_broken_response_fails_with_the_last_error() {
    let provider = Scripted::new([broken_reasoning("cut-1"), broken_reasoning("cut-2"), broken_reasoning("cut-3")]);
    let host = Arc::new(Recorder::default());
    match run(&mut eligible(provider.clone()), &host).await {
        Err(LoopError::Provider(error)) => assert_eq!(error.message, "cut-3"),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(provider.1.lock().unwrap().len(), 3);
    assert_eq!(retries(&host), [(true, "retry_response"), (true, "retry_response")]);
}

#[tokio::test(start_paused = true)]
async fn a_root_session_does_not_redo_a_broken_response() {
    let provider = Scripted::new([broken_reasoning("cut"), text("never")]);
    let host = Arc::new(Recorder::default());
    match run(&mut agent(provider.clone()), &host).await {
        Err(LoopError::Provider(error)) => assert_eq!(error.message, "cut"),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(provider.1.lock().unwrap().len(), 1);
    assert!(retries(&host).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_fork_does_not_redo_a_broken_response() {
    let provider = Scripted::new([broken_reasoning("cut"), text("never")]);
    let host = Arc::new(Recorder::default());
    let mut agent = agent(provider.clone());
    agent.redo_broken_steps = 0;
    match run(&mut agent, &host).await {
        Err(LoopError::Provider(error)) => assert_eq!(error.message, "cut"),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(provider.1.lock().unwrap().len(), 1);
    assert!(retries(&host).is_empty());
}

#[tokio::test(start_paused = true)]
async fn client_errors_after_output_are_not_redone() {
    for status in [429, 400] {
        let failure = ProviderError { status: Some(status), phase: Phase::Response, ..ProviderError::new("client") };
        let provider = Scripted::new([(vec![Ok(Event::TextDelta { text: "par".into() }), Err(failure)], false)]);
        let host = Arc::new(Recorder::default());
        match run(&mut eligible(provider.clone()), &host).await {
            Err(LoopError::Provider(error)) => assert_eq!(error.status, Some(status)),
            other => panic!("unexpected {other:?} for {status}"),
        }
        assert_eq!(provider.1.lock().unwrap().len(), 1, "status {status}");
        assert!(retries(&host).is_empty(), "status {status}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_discard_never_falls_back_to_another_model() {
    let failed_before_output =
        (vec![Err(ProviderError { status: Some(400), phase: Phase::Response, ..ProviderError::new("bad") })], false);
    let provider = Scripted::new([broken_reasoning("cut"), failed_before_output]);
    let fallback = Scripted::new([text("wrong model")]);
    let host = Arc::new(Recorder::default());
    let mut agent = eligible(provider.clone());
    agent.fallback_models =
        vec![("mock/fallback".into(), fallback.clone() as Arc<dyn Provider>, "fallback-model".into())];
    match run(&mut agent, &host).await {
        Err(LoopError::Provider(error)) => assert_eq!(error.status, Some(400)),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(provider.1.lock().unwrap().len(), 2);
    assert!(fallback.1.lock().unwrap().is_empty());
    assert_eq!(agent.model, "m");
}

#[tokio::test]
async fn interrupt_during_the_redo_wait_ends_the_turn_as_interrupted() {
    let provider = Scripted::new([broken_reasoning("cut"), text("never")]);
    let host = Arc::new(Recorder::default());
    let cancel = CancellationToken::new();
    *host.cancel.lock().unwrap() = Some(cancel.clone());
    match eligible(provider.clone()).turn(host.clone(), Some(user("go")), Vec::new(), cancel).await {
        Err(LoopError::Cancelled) => {}
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(provider.1.lock().unwrap().len(), 1);
    assert_eq!(host.saved.lock().unwrap().len(), 1);
    assert!(log(&host).contains(&"retry_scheduled".to_owned()));
    assert!(!log(&host).contains(&"retry_started".to_owned()));
}

#[tokio::test]
async fn a_discard_clears_the_live_partial_and_its_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    nx_store::prepare_database(&path).unwrap();
    let store = nx_store::Store::open(&path).unwrap();
    let bus = nx_store::bus::Bus::new(Some(store.clone()), 1000);
    let discarded = Arc::new(Notify::new());
    let flag = discarded.clone();
    bus.observe(Arc::new(move |kind: &str, data: &Value| {
        if kind == "retry_scheduled" && data["discarded"] == true {
            flag.notify_one();
        }
    }));
    let runtime = Runtime::new(store.clone(), bus.clone()).unwrap();
    let provider = Scripted::new([
        broken_reasoning("cut"),
        (vec![Ok(Event::TextDelta { text: "later".into() }), done(Stop::EndTurn)], true),
    ]);
    runtime.set_providers(Arc::new(move |_| Some((provider.clone() as Arc<dyn Provider>, "scripted".into()))));
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let project = runtime.open_project(&work.to_string_lossy(), None, false).unwrap();
    let fields = NewSession {
        title: Some("root".into()),
        model: Some("codex/scripted".into()),
        permission: Some("ask".into()),
        ..NewSession::default()
    };
    let root = runtime.create_session(&project, &fields, None, None).unwrap();
    let child_fields = NewSession { title: Some("child".into()), parent: Some(root.clone()), ..fields.clone() };
    let child = runtime.create_session(&project, &child_fields, None, None).unwrap();
    let args = crate::prompt::Prompt { text: "go".into(), ..Default::default() };
    runtime.prompt(&child.id, args).unwrap();
    tokio::time::timeout(Duration::from_secs(5), discarded.notified()).await.expect("no discarded retry");
    let (request_id, partial) = {
        let state = runtime.state();
        let partial = state.live_partials.get(&child.id).expect("live partial");
        (partial.request_id.clone(), partial.json())
    };
    assert_eq!(partial["parts"].as_array().map(Vec::len), Some(0), "{partial}");
    assert_eq!(partial["counts"].as_object().map(|c| c.len()), Some(0), "{partial}");
    let stored = store.db().request(&request_id).unwrap().expect("turn_request row");
    let text = stored["partial"].to_string();
    assert!(!text.contains("first attempt thinking"), "{text}");
    assert!(stored["partial"].is_null() || stored["partial"]["parts"].as_array().is_some_and(Vec::is_empty), "{text}");
    runtime.interrupt(&child.id, None).await.unwrap();
    runtime.turns_settled().await;
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_sub_agent_does_not_redo_an_anthropic_rate_limit_error_after_reasoning() {
    let rate_limit = nx_llm::anthropic::MessagesState::new("claude", None)
        .consume(&json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}))
        .unwrap_err();
    let part = Part::Reasoning(Reasoning { summary: "thinking".into(), ..Reasoning::default() });
    let script = (
        vec![Ok(Event::ReasoningDelta { text: "thinking".into() }), Ok(Event::PartDone(part)), Err(rate_limit)],
        false,
    );
    let provider = Scripted::new([script, text("never")]);
    let host = Arc::new(Recorder::default());
    match run(&mut eligible(provider.clone()), &host).await {
        Err(LoopError::Provider(error)) => assert!(error.message.contains("rate_limit_error"), "{}", error.message),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(provider.1.lock().unwrap().len(), 1);
    assert!(retries(&host).is_empty());
}

#[tokio::test]
async fn statuses_520_and_524_before_output_are_retried() {
    for status in [520u16, 524] {
        let failure = (
            vec![Err(ProviderError { status: Some(status), phase: Phase::Response, ..ProviderError::new("edge") })],
            false,
        );
        let provider = Scripted::new([failure, text("ok")]);
        let host = Arc::new(Recorder::default());
        run(&mut agent(provider.clone()), &host).await.unwrap();
        assert_eq!(provider.1.lock().unwrap().len(), 2, "status {status}");
        assert_eq!(retries(&host), [(false, "retry")], "status {status}");
    }
}
