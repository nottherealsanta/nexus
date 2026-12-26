//! Whole loop turns against a scripted provider, and the turn task's lifetime.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::StreamExt;
use nx_types::{
    CancellationToken, Event, FnTool, Message, Part, Phase, Provider, ProviderError, Request, Role, Stop, Text, Tool,
    ToolCall, ToolError, ToolSpec,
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
            LoopEvent::RetryScheduled { .. } => "retry_scheduled".into(),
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
