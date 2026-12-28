//! Tests for the Cascade brain with a canned-SSE local HTTP server.

use super::*;
use crate::live::cascade_prompt::{STARTED_NOTE, SYSTEM_PROMPT};
use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

#[derive(Default)]
struct Gate {
    started: AtomicBool,
    open: AtomicBool,
    notify: Notify,
}

impl Gate {
    fn mark_started(&self) {
        self.started.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
    async fn wait_started(&self) {
        loop {
            if self.started.load(Ordering::Acquire) {
                return;
            }
            let notified = self.notify.notified();
            if self.started.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
    fn open(&self) {
        self.open.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
    async fn wait_open(&self) {
        loop {
            if self.open.load(Ordering::Acquire) {
                return;
            }
            let notified = self.notify.notified();
            if self.open.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

struct ServerState {
    replies: VecDeque<Vec<String>>,
    requests: Vec<Value>,
    template_requests: Vec<Value>,
    prefill_requests: Vec<Value>,
    prefetch_requests: Vec<Value>,
    summary_requests: Vec<Value>,
    last_prompt: String,
    prefill_hang: bool,
    prefill_started: Arc<Gate>,
    prefill_gate: Arc<Gate>,
    chat_gate: Option<Arc<Gate>>,
    template_transform: Option<Arc<dyn Fn(String) -> String + Send + Sync>>,
}

struct FakeServer {
    url: String,
    state: Arc<Mutex<ServerState>>,
    task: tokio::task::JoinHandle<()>,
}

fn event(delta: Value) -> String {
    format!("data: {}\n\n", json!({"choices": [{"delta": delta}]}))
}

fn done() -> String {
    "data: [DONE]\n\n".to_owned()
}

fn content_sse(parts: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = parts.iter().map(|part| event(json!({"content": part}))).collect();
    out.push(done());
    out
}

fn tool_sse(request: &str, text: &[&str], call_id: &str, split_args: bool) -> Vec<String> {
    let mut chunks: Vec<String> =
        text.iter().filter(|part| !part.is_empty()).map(|part| event(json!({"content": part}))).collect();
    let args = py_dumps(&json!({"text": request}), &PyOptions::default());
    if split_args {
        let mut mid = args.len() / 2;
        while !args.is_char_boundary(mid) {
            mid -= 1;
        }
        chunks.push(event(json!({"tool_calls": [{
            "index": 0, "id": call_id, "type": "function",
            "function": {"name": "delegate", "arguments": &args[..mid]},
        }]})));
        chunks.push(event(json!({"tool_calls": [{
            "index": 0, "function": {"arguments": &args[mid..]},
        }]})));
    } else {
        chunks.push(event(json!({"tool_calls": [{
            "index": 0, "id": call_id, "type": "function",
            "function": {"name": "delegate", "arguments": args},
        }]})));
    }
    chunks.push(done());
    chunks
}

fn two_tool_sse(first: &str, second: &str) -> Vec<String> {
    let args = |text: &str| py_dumps(&json!({"text": text}), &PyOptions::default());
    vec![
        event(json!({"tool_calls": [{
            "index": 0, "id": "call_1", "type": "function",
            "function": {"name": "delegate", "arguments": args(first)},
        }]})),
        event(json!({"tool_calls": [{
            "index": 1, "id": "call_2", "type": "function",
            "function": {"name": "delegate", "arguments": args(second)},
        }]})),
        done(),
    ]
}

fn render_prompt(messages: &[Value], tools: &Value) -> String {
    let mut out = format!("TOOLS:{}\n", py_dumps(tools, &PyOptions::compact().sorted()));
    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        let content = msg.get("content").and_then(Value::as_str).unwrap_or("");
        out.push_str(&format!("<|im_start|>{role}\n{content}"));
        if let Some(calls) = msg.get("tool_calls").filter(|v| !v.is_null()) {
            out.push_str(&py_dumps(calls, &PyOptions::compact().sorted()));
        }
        out.push_str("<|im_end|>\n");
    }
    out.push_str("<|im_start|>assistant\n");
    out
}

async fn write_json(stream: &mut TcpStream, body: &Value) {
    let text = body.to_string();
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        text.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(text.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn write_chunk(stream: &mut TcpStream, chunk: &str) -> std::io::Result<()> {
    stream.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await?;
    stream.write_all(chunk.as_bytes()).await?;
    stream.write_all(b"\r\n").await?;
    stream.flush().await
}

async fn write_headers_chunked(stream: &mut TcpStream) {
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    ).await;
    let _ = stream.flush().await;
}

async fn write_chunks(stream: &mut TcpStream, chunks: &[String]) {
    write_headers_chunked(stream).await;
    for chunk in chunks {
        if write_chunk(stream, chunk).await.is_err() {
            return;
        }
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let _ = stream.flush().await;
}

async fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<ServerState>>) {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let Ok(n) = stream.read(&mut buf).await else { return };
        if n == 0 {
            return;
        }
        data.extend_from_slice(&buf[..n]);
        if data.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if data.len() > 1 << 20 {
            return;
        }
    }
    let Some(head) = data.windows(4).position(|w| w == b"\r\n\r\n") else { return };
    let header_text = String::from_utf8_lossy(&data[..head]).to_string();
    let path = header_text.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut length = 0usize;
    for line in header_text.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let start = head + 4;
    while data.len() < start + length {
        let Ok(n) = stream.read(&mut buf).await else { return };
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
    }
    let body_bytes = &data[start..data.len().min(start + length)];
    let body: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);

    if path.ends_with("/apply-template") {
        let (messages, tools, transform) = {
            let mut s = state.lock().unwrap();
            s.template_requests.push(body.clone());
            let messages = body.get("messages").cloned().unwrap_or_else(|| json!([]));
            let tools = body.get("tools").cloned().unwrap_or_else(|| json!([]));
            (messages, tools, s.template_transform.clone())
        };
        let mut prompt = render_prompt(messages.as_array().map(Vec::as_slice).unwrap_or(&[]), &tools);
        if let Some(transform) = transform {
            prompt = transform(prompt);
        }
        state.lock().unwrap().last_prompt = prompt.clone();
        write_json(&mut stream, &json!({"prompt": prompt})).await;
        return;
    }
    if path.ends_with("/completion") {
        let (hang, started, gate) = {
            let mut s = state.lock().unwrap();
            s.prefill_requests.push(body.clone());
            (s.prefill_hang, s.prefill_started.clone(), s.prefill_gate.clone())
        };
        if hang {
            started.mark_started();
            write_headers_chunked(&mut stream).await;
            if write_chunk(&mut stream, "{}").await.is_err() {
                return;
            }
            gate.wait_open().await;
            let _ = stream.write_all(b"0\r\n\r\n").await;
            let _ = stream.flush().await;
        } else {
            write_json(&mut stream, &json!({"content": "", "stopped_limit": true})).await;
        }
        return;
    }
    if body.get("stream").and_then(Value::as_bool) == Some(false) {
        {
            let mut s = state.lock().unwrap();
            if body.get("tools").is_some() {
                s.prefetch_requests.push(body.clone());
            } else {
                s.summary_requests.push(body.clone());
            }
        }
        write_json(&mut stream, &json!({"choices": [{"message": {"content": ""}}]})).await;
        return;
    }
    let (chunks, gate) = {
        let mut s = state.lock().unwrap();
        s.requests.push(body.clone());
        let chunks = s.replies.pop_front().unwrap_or_else(|| content_sse(&[""]));
        (chunks, s.chat_gate.clone())
    };
    if let Some(gate) = gate {
        gate.mark_started();
        write_headers_chunked(&mut stream).await;
        gate.wait_open().await;
        for chunk in &chunks {
            if write_chunk(&mut stream, chunk).await.is_err() {
                return;
            }
        }
        let _ = stream.write_all(b"0\r\n\r\n").await;
        let _ = stream.flush().await;
        return;
    }
    write_chunks(&mut stream, &chunks).await;
}

impl FakeServer {
    async fn start(replies: Vec<Vec<String>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(ServerState {
            replies: replies.into(),
            requests: Vec::new(),
            template_requests: Vec::new(),
            prefill_requests: Vec::new(),
            prefetch_requests: Vec::new(),
            summary_requests: Vec::new(),
            last_prompt: String::new(),
            prefill_hang: false,
            prefill_started: Arc::new(Gate::default()),
            prefill_gate: Arc::new(Gate::default()),
            chat_gate: None,
            template_transform: None,
        }));
        let accept_state = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let state = accept_state.clone();
                tokio::spawn(async move { handle_connection(stream, state).await });
            }
        });
        Self { url: format!("http://{addr}/v1"), state, task }
    }
    async fn wait<F: Fn(&ServerState) -> bool>(&self, what: &str, pred: F) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if pred(&self.state.lock().unwrap()) {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }
    fn requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().requests.clone()
    }
    fn template_requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().template_requests.clone()
    }
    fn prefill_requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().prefill_requests.clone()
    }
    fn prefetch_requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().prefetch_requests.clone()
    }
    fn summary_requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().summary_requests.clone()
    }
    fn last_prompt(&self) -> String {
        self.state.lock().unwrap().last_prompt.clone()
    }
    fn push_reply(&self, chunks: Vec<String>) {
        self.state.lock().unwrap().replies.push_back(chunks);
    }
    fn set_prefill_hang(&self, hang: bool) {
        self.state.lock().unwrap().prefill_hang = hang;
    }
    fn set_chat_gate(&self, gate: Option<Arc<Gate>>) {
        self.state.lock().unwrap().chat_gate = gate;
    }
    fn prefill_gates(&self) -> (Arc<Gate>, Arc<Gate>) {
        let s = self.state.lock().unwrap();
        (s.prefill_started.clone(), s.prefill_gate.clone())
    }
    fn set_template_transform(&self, transform: Arc<dyn Fn(String) -> String + Send + Sync>) {
        self.state.lock().unwrap().template_transform = Some(transform);
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn llama_config() -> LlmConfig {
    LlmConfig { backend: "llamacpp".into(), model: "loyal".into(), max_tokens: 200, ..LlmConfig::default() }
}

struct Setup {
    brain: CascadeBrain,
    server: FakeServer,
    delegated: Arc<Mutex<Vec<(String, String)>>>,
    now: Arc<Mutex<f64>>,
}

impl Setup {
    fn advance(&self, seconds: f64) {
        *self.now.lock().unwrap() += seconds;
    }
    fn delegated(&self) -> Vec<(String, String)> {
        self.delegated.lock().unwrap().clone()
    }
}

async fn setup_with(config: LlmConfig, replies: Vec<Vec<String>>, options: Option<BrainOptions>) -> Setup {
    let server = FakeServer::start(replies).await;
    let mut config = config;
    config.url = server.url.clone();
    let delegated = Arc::new(Mutex::new(Vec::new()));
    let delegate_list = delegated.clone();
    let now = Arc::new(Mutex::new(100.0f64));
    let clock_now = now.clone();
    let mut options = options.unwrap_or_default();
    options.clock = Arc::new(move || *clock_now.lock().unwrap());
    let brain = CascadeBrain::with_options(
        config,
        Arc::new(move |id: &str, text: &str| {
            delegate_list.lock().unwrap().push((id.to_owned(), text.to_owned()));
        }),
        options,
    )
    .unwrap();
    Setup { brain, server, delegated, now }
}

async fn setup(replies: Vec<Vec<String>>) -> Setup {
    setup_with(LlmConfig::default(), replies, None).await
}

async fn setup_llama(replies: Vec<Vec<String>>) -> Setup {
    setup_with(llama_config(), replies, None).await
}

async fn collect(reply: &mut Reply) -> Vec<ReplyItem> {
    let mut items = Vec::new();
    while let Some(item) = reply.next().await.unwrap() {
        items.push(item);
    }
    items
}

fn clause(text: &str) -> ReplyItem {
    ReplyItem::Clause(Clause { text: text.to_owned() })
}
fn delegated_item(id: &str, text: &str, verbatim: &str, ack: bool) -> ReplyItem {
    ReplyItem::Delegated(Delegated { id: id.to_owned(), text: text.to_owned(), verbatim: verbatim.to_owned(), ack })
}

async fn announce_and_confirm(s: &Setup, spoken: &str) {
    s.server.push_reply(content_sse(&[spoken]));
    let mut announce = s.brain.announce();
    assert_eq!(collect(&mut announce).await, vec![clause(spoken)]);
    s.brain.spoken(spoken, false);
}

#[tokio::test]
async fn plain_reply_clauses_and_request_shape() {
    let s = setup(vec![content_sse(&["Hello ", "there. How are ", "you doing today?"])]).await;
    let mut reply = s.brain.reply("Hi");
    let items = collect(&mut reply).await;
    assert_eq!(items, vec![clause("Hello there."), clause("How are you doing today?")]);
    assert!(s.delegated().is_empty());

    let body = &s.server.requests()[0];
    assert_eq!(body["model"], CASCADE_MODEL_DEFAULT);
    assert_eq!(body["stream"], true);
    assert_eq!(body["temperature"], 0.7);
    assert_eq!(body["top_p"], 0.8);
    assert_eq!(body["top_k"], 20);
    assert_eq!(body["min_p"], 0.0);
    assert_eq!(body["presence_penalty"], 1.5);
    assert_eq!(body["enable_thinking"], false);
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("chat_template_kwargs").is_none());
    assert!(body.get("cache_prompt").is_none());
    assert_eq!(body["max_tokens"], 400);
    assert_eq!(body["tools"][0]["function"]["name"], "delegate");
    let roles: Vec<&str> = body["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["system", "user"]);
    assert_eq!(body["messages"][1]["content"], "Hi");

    s.brain.spoken("Hello there. How are you doing today?", false);
    assert!(s.brain.pending().is_empty());
}

#[tokio::test]
async fn llamacpp_reply_keeps_old_request_shape() {
    let s = setup_llama(vec![content_sse(&["Hello."])]).await;
    let mut reply = s.brain.reply("Hi");
    assert_eq!(collect(&mut reply).await, vec![clause("Hello.")]);
    let requests = s.server.requests();
    let body = &requests[0];
    assert_eq!(body["model"], "loyal");
    assert_eq!(body["chat_template_kwargs"], json!({"enable_thinking": false}));
    assert_eq!(body["cache_prompt"], true);
    assert_eq!(body["max_tokens"], 200);
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn access_refusal_regex() {
    assert!(is_access_refusal("I don't have any way to see your sessions."));
    assert!(is_access_refusal("I can't see your computer or projects."));
    assert!(is_access_refusal("I cannot access your files."));
    assert!(is_access_refusal("There is no access to the system."));
    assert!(!is_access_refusal("Sure, let me check on that."));
    assert!(!is_access_refusal("I can help with small talk or jokes."));
}

#[tokio::test]
async fn refusal_first_clause_retries_with_required_tool_choice() {
    let s = setup(vec![
        content_sse(&["I don't have access to your computer, projects, or sessions."]),
        tool_sse("what projects are running right now?", &[], "call_1", true),
    ])
    .await;
    let mut reply = s.brain.reply("what projects are running right now?");
    let items = collect(&mut reply).await;
    assert_eq!(
        items,
        vec![delegated_item(
            "d1",
            "what projects are running right now?",
            "what projects are running right now?",
            true
        )]
    );
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "what projects are running right now?".to_owned())]);
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);
    let choices: Vec<String> =
        s.server.requests().iter().map(|b| b["tool_choice"].as_str().unwrap().to_owned()).collect();
    assert_eq!(choices, vec!["auto", "required"]);
    let text = String::from_utf8(dumps(&Value::Array(s.brain.messages()))).unwrap();
    assert!(!text.contains("don't have access"));
}

#[tokio::test]
async fn refusal_after_required_retry_is_discarded() {
    let s = setup(vec![
        content_sse(&["I can't see your sessions."]),
        content_sse(&["I still cannot access your projects."]),
    ])
    .await;
    let mut reply = s.brain.reply("what sessions are running?");
    assert!(collect(&mut reply).await.is_empty());
    assert!(s.delegated().is_empty());
    let choices: Vec<String> =
        s.server.requests().iter().map(|b| b["tool_choice"].as_str().unwrap().to_owned()).collect();
    assert_eq!(choices, vec!["auto", "required"]);
    let messages = s.brain.messages();
    assert_eq!(messages.len(), 2);
    let text = String::from_utf8(dumps(&Value::Array(messages))).unwrap();
    assert!(!text.contains("I can't see your"));
    assert!(!text.contains("I still cannot access your"));
}

#[tokio::test]
async fn tool_call_only_yields_delegated_ack_true() {
    let s = setup(vec![tool_sse("What's the weather in Bangalore?", &[], "call_1", true)]).await;
    let mut reply = s.brain.reply("what's the weather in Bangalore");
    let items = collect(&mut reply).await;
    assert_eq!(
        items,
        vec![delegated_item("d1", "What's the weather in Bangalore?", "what's the weather in Bangalore", true)]
    );
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "What's the weather in Bangalore?".to_owned())]);
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);
    s.brain.add_result("d1", "27 degrees, light rain");
    assert!(s.brain.pending().is_empty());
    s.server.push_reply(content_sse(&["It is 27 degrees in Bangalore."]));
    let mut announce = s.brain.announce();
    collect(&mut announce).await;
    let requests = s.server.requests();
    let msgs = requests.last().unwrap()["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().take(5).map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["system", "user", "assistant", "tool", "user"]);
    let assistant = &msgs[2];
    assert_eq!(assistant["content"], "");
    assert_eq!(assistant["tool_calls"][0]["id"], "d1");
    assert_eq!(assistant["tool_calls"][0]["function"]["name"], "delegate");
    let args: Value =
        serde_json::from_str(assistant["tool_calls"][0]["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(args, json!({"text": "What's the weather in Bangalore?"}));
    assert_eq!(msgs[3]["tool_call_id"], "d1");
    assert_eq!(msgs[3]["content"], STARTED_NOTE);
    assert_eq!(msgs[4]["content"], "[Result for \"What's the weather in Bangalore?\"]: 27 degrees, light rain");
}

#[tokio::test]
async fn text_then_tool_call_yields_clause_then_delegated_ack_false() {
    let s =
        setup(vec![tool_sse("Check the weather in Bangalore", &["Sure, let me check on that."], "call_1", true)]).await;
    let mut reply = s.brain.reply("weather in Bangalore");
    let items = collect(&mut reply).await;
    assert_eq!(
        items,
        vec![
            clause("Sure, let me check on that."),
            delegated_item("d1", "Check the weather in Bangalore", "weather in Bangalore", false),
        ]
    );
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "Check the weather in Bangalore".to_owned())]);
    let msgs = s.brain.messages();
    assert_eq!(msgs[msgs.len() - 2]["role"], "assistant");
    assert_eq!(msgs[msgs.len() - 2]["content"], "Sure, let me check on that.");
    assert_eq!(msgs[msgs.len() - 2]["tool_calls"][0]["id"], "d1");
    assert_eq!(msgs[msgs.len() - 1]["role"], "tool");
}

#[tokio::test]
async fn guard_drops_mechanism_talk_before_yield() {
    let s = setup(vec![content_sse(&[
        "I can't search the web directly, so I'll delegate it. The capital of France is Paris. I'll call the function now. The Manager will handle it.",
    ])]).await;
    let mut reply = s.brain.reply("capital of France");
    let items = collect(&mut reply).await;
    assert_eq!(items, vec![clause("The capital of France is Paris.")]);
    assert_eq!(
        sanitize_assistant_text("I'll use the tool. The capital is Paris. Ask the manager."),
        "The capital is Paris."
    );
}

#[tokio::test]
async fn same_words_while_pending_do_not_redelegate_or_ask_to_repeat() {
    let s = setup(vec![
        tool_sse("What time is it?", &[], "call_1", true),
        tool_sse("What time is it?", &[], "call_2", true),
    ])
    .await;
    let mut first = s.brain.reply("what time is it");
    assert_eq!(collect(&mut first).await, vec![delegated_item("d1", "What time is it?", "what time is it", true)]);
    let mut second = s.brain.reply("what time is it");
    assert!(collect(&mut second).await.is_empty());
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "What time is it?".to_owned())]);
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);
    assert_eq!(s.server.requests().len(), 2);
    let msgs = s.brain.messages();
    let last = msgs.last().unwrap();
    assert_eq!(last["role"], "tool");
    assert_eq!(last["content"], ALREADY_DELEGATED_NOTE);
    let text = String::from_utf8(dumps(&Value::Array(msgs))).unwrap();
    assert!(!text.contains("Ask the user to repeat it"));
    assert!(!text.contains("Nothing was heard"));
}

#[tokio::test]
async fn same_words_after_result_dispatch_again() {
    let s = setup(vec![
        tool_sse("What time is it?", &[], "call_1", true),
        tool_sse("what time is it", &[], "call_2", true),
    ])
    .await;
    let mut first = s.brain.reply("what time is it");
    collect(&mut first).await;
    s.brain.add_result("d1", "3 PM");
    s.advance(30.0);
    let mut second = s.brain.reply("what time is it");
    assert_eq!(
        collect(&mut second).await,
        vec![delegated_item("d2", "what time is it", "what time is it", true)]
    );
    assert_eq!(
        s.delegated(),
        vec![("d1".to_owned(), "What time is it?".to_owned()), ("d2".to_owned(), "what time is it".to_owned())]
    );
    assert_eq!(s.brain.pending(), vec!["d2".to_owned()]);
    let text = String::from_utf8(dumps(&Value::Array(s.brain.messages()))).unwrap();
    assert!(!text.contains("already retrieved"));
}

#[tokio::test]
async fn opposite_requests_with_similar_hints_are_both_dispatched() {
    let s = setup(vec![
        tool_sse("Open the Preview app on the user's Mac.", &[], "call_1", true),
        tool_sse("Quit the Preview app on the user's Mac.", &[], "call_2", true),
    ])
    .await;
    let mut first = s.brain.reply("open the preview app");
    assert_eq!(
        collect(&mut first).await,
        vec![delegated_item("d1", "Open the Preview app on the user's Mac.", "open the preview app", true)]
    );
    let mut second = s.brain.reply("quit the preview");
    assert_eq!(
        collect(&mut second).await,
        vec![delegated_item("d2", "Quit the Preview app on the user's Mac.", "quit the preview", true)]
    );
    assert_eq!(s.brain.pending(), vec!["d1".to_owned(), "d2".to_owned()]);

    let s = setup(vec![
        tool_sse("Turn on the light.", &[], "call_1", true),
        tool_sse("Turn off the light.", &[], "call_2", true),
    ])
    .await;
    let mut first = s.brain.reply("turn on the light");
    assert_eq!(
        collect(&mut first).await,
        vec![delegated_item("d1", "Turn on the light.", "turn on the light", true)]
    );
    let mut second = s.brain.reply("turn off the light");
    assert_eq!(
        collect(&mut second).await,
        vec![delegated_item("d2", "Turn off the light.", "turn off the light", true)]
    );
    assert_eq!(s.brain.pending(), vec!["d1".to_owned(), "d2".to_owned()]);
}

#[tokio::test]
async fn two_pending_delegations_keep_their_own_verbatim_words() {
    let s = setup(vec![tool_sse("hint one", &[], "call_1", true), tool_sse("hint two", &[], "call_2", true)]).await;
    let mut first = s.brain.reply("first request words");
    assert_eq!(collect(&mut first).await, vec![delegated_item("d1", "hint one", "first request words", true)]);
    let mut second = s.brain.reply("second request words");
    assert_eq!(collect(&mut second).await, vec![delegated_item("d2", "hint two", "second request words", true)]);
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "hint one".to_owned()), ("d2".to_owned(), "hint two".to_owned())]);
}

#[tokio::test]
async fn two_delegate_calls_in_one_reply_make_one_delegation_with_both_hints() {
    let s = setup(vec![two_tool_sse("hint one", "hint two")]).await;
    let mut reply = s.brain.reply("clone my repo My AI to my repos folder");
    assert_eq!(
        collect(&mut reply).await,
        vec![delegated_item("d1", "hint one\nhint two", "clone my repo My AI to my repos folder", true)]
    );
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "hint one\nhint two".to_owned())]);
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);
    assert_eq!(s.server.requests().len(), 1, "merged calls do not add another spoken turn");
    let msgs = s.brain.messages();
    let merged = msgs.iter().find(|msg| msg["tool_call_id"] == "d2").expect("merged call result");
    assert_eq!(merged["role"], "tool");
    assert_eq!(merged["content"], ALREADY_DELEGATED_NOTE);
    let text = String::from_utf8(dumps(&Value::Array(msgs))).unwrap();
    assert!(!text.contains("Ask the user"));
    assert!(!text.contains("Nothing was heard"));
}

#[tokio::test]
async fn a_delegate_call_with_no_user_words_at_all_gets_a_failed_result() {
    let s = setup(vec![two_tool_sse("first hint", "second hint"), content_sse(&["Please repeat that."])]).await;
    let mut reply = s.brain.reply("");
    assert_eq!(collect(&mut reply).await, vec![clause("Please repeat that.")]);
    assert!(s.delegated().is_empty());
    assert!(s.brain.pending().is_empty());
    let msgs = s.brain.messages();
    for id in ["d1", "d2"] {
        let failed = msgs.iter().find(|msg| msg["tool_call_id"] == id).expect("failed tool result");
        assert_eq!(failed["role"], "tool");
        assert_eq!(failed["content"], FAILED_DELEGATION_NOTE);
    }
    assert!(FAILED_DELEGATION_TEXT.contains("Ask the user to repeat it."));
    assert_eq!(msgs.last().unwrap()["content"], "Please repeat that.");
}

#[tokio::test]
async fn answers_to_a_question_result_are_delegated_even_when_model_only_says_sure() {
    for answer in ["yes", "no"] {
        let s = setup(vec![tool_sse("push nexus to GitHub", &[], "call_1", true)]).await;
        let mut first = s.brain.reply("push nexus to GitHub");
        assert_eq!(
            collect(&mut first).await,
            vec![delegated_item("d1", "push nexus to GitHub", "push nexus to GitHub", true)]
        );
        s.brain.add_result("d1", "Shall I push nexus to GitHub?");
        announce_and_confirm(&s, "Shall I push nexus to GitHub?").await;
        s.server.push_reply(content_sse(&["Sure."]));
        let mut answer_reply = s.brain.reply(answer);
        assert_eq!(collect(&mut answer_reply).await, vec![clause("Sure."), delegated_item("d2", "", answer, false)]);
        assert_eq!(
            s.delegated(),
            vec![("d1".to_owned(), "push nexus to GitHub".to_owned()), ("d2".to_owned(), String::new())]
        );
        assert_eq!(s.brain.pending(), vec!["d2".to_owned()]);
    }
}

#[tokio::test]
async fn a_second_yes_to_a_second_question_is_dispatched() {
    let s = setup(vec![tool_sse("push nexus to GitHub", &[], "call_1", true)]).await;
    let mut first = s.brain.reply("push nexus to GitHub");
    assert_eq!(
        collect(&mut first).await,
        vec![delegated_item("d1", "push nexus to GitHub", "push nexus to GitHub", true)]
    );
    s.brain.add_result("d1", "Shall I push nexus to GitHub?");
    announce_and_confirm(&s, "Shall I push nexus to GitHub?").await;
    s.server.push_reply(tool_sse("yes", &[], "call_2", true));
    let mut first_yes = s.brain.reply("yes");
    assert_eq!(collect(&mut first_yes).await, vec![delegated_item("d2", "yes", "yes", true)]);
    s.brain.add_result("d2", "Shall I push the tag too?");
    announce_and_confirm(&s, "Shall I push the tag too?").await;
    s.server.push_reply(tool_sse("yes", &[], "call_3", true));
    let mut second_yes = s.brain.reply("yes");
    assert_eq!(collect(&mut second_yes).await, vec![delegated_item("d3", "yes", "yes", true)]);
    assert_eq!(
        s.delegated(),
        vec![
            ("d1".to_owned(), "push nexus to GitHub".to_owned()),
            ("d2".to_owned(), "yes".to_owned()),
            ("d3".to_owned(), "yes".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_result_without_a_question_leaves_small_talk_undelegated() {
    let s = setup(vec![tool_sse("push nexus to GitHub", &[], "call_1", true)]).await;
    let mut first = s.brain.reply("push nexus to GitHub");
    collect(&mut first).await;
    s.brain.add_result("d1", "Pushed nexus to GitHub.");
    announce_and_confirm(&s, "Pushed nexus to GitHub.").await;
    s.server.push_reply(content_sse(&["You're welcome."]));
    let mut small = s.brain.reply("hello there");
    assert_eq!(collect(&mut small).await, vec![clause("You're welcome.")]);
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "push nexus to GitHub".to_owned())]);
    assert!(s.brain.pending().is_empty());
}

#[tokio::test]
async fn an_end_phrase_after_a_question_result_is_not_delegated() {
    let s = setup(vec![tool_sse("push nexus to GitHub", &[], "call_1", true)]).await;
    let mut first = s.brain.reply("push nexus to GitHub");
    collect(&mut first).await;
    s.brain.add_result("d1", "Shall I push nexus to GitHub?");
    announce_and_confirm(&s, "Shall I push nexus to GitHub?").await;
    s.server.push_reply(content_sse(&["Bye."]));
    let mut bye = s.brain.reply("bye");
    assert_eq!(collect(&mut bye).await, vec![clause("Bye.")]);
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "push nexus to GitHub".to_owned())]);
    assert!(s.brain.pending().is_empty());
}

#[tokio::test]
async fn small_talk_before_a_question_is_announced_is_not_forced() {
    let s = setup(vec![tool_sse("push nexus to GitHub", &[], "call_1", true)]).await;
    let mut first = s.brain.reply("push nexus to GitHub");
    collect(&mut first).await;
    s.brain.add_result("d1", "Shall I push nexus to GitHub?");
    assert!(s.brain.has_pending_announcement());
    s.server.push_reply(content_sse(&["It is 3 PM."]));
    let mut small = s.brain.reply("oh, and what time is it");
    assert_eq!(collect(&mut small).await, vec![clause("It is 3 PM.")]);
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "push nexus to GitHub".to_owned())]);
    assert!(s.brain.has_pending_announcement());
    announce_and_confirm(&s, "Shall I push nexus to GitHub?").await;
    s.server.push_reply(content_sse(&["Sure."]));
    let mut yes = s.brain.reply("yes");
    assert_eq!(collect(&mut yes).await, vec![clause("Sure."), delegated_item("d2", "", "yes", false)]);
    assert_eq!(
        s.delegated(),
        vec![("d1".to_owned(), "push nexus to GitHub".to_owned()), ("d2".to_owned(), String::new())]
    );
}

#[tokio::test]
async fn a_second_unspoken_result_does_not_clear_the_question_backstop() {
    let s = setup(vec![
        tool_sse("push nexus to GitHub", &[], "call_1", true),
        tool_sse("check weather", &[], "call_2", true),
    ])
    .await;
    let mut first = s.brain.reply("push nexus to GitHub");
    collect(&mut first).await;
    let mut second = s.brain.reply("check weather");
    collect(&mut second).await;
    assert_eq!(s.brain.pending(), vec!["d1".to_owned(), "d2".to_owned()]);
    s.brain.add_result("d1", "Shall I push nexus to GitHub?");
    announce_and_confirm(&s, "Shall I push nexus to GitHub?").await;
    s.brain.add_result("d2", "It is sunny.");
    assert!(s.brain.has_pending_announcement());
    s.server.push_reply(content_sse(&["Sure."]));
    let mut yes = s.brain.reply("yes");
    assert_eq!(collect(&mut yes).await, vec![clause("Sure."), delegated_item("d3", "", "yes", false)]);
    assert_eq!(
        s.delegated(),
        vec![
            ("d1".to_owned(), "push nexus to GitHub".to_owned()),
            ("d2".to_owned(), "check weather".to_owned()),
            ("d3".to_owned(), String::new()),
        ]
    );
}

#[tokio::test]
async fn an_interrupted_question_announcement_is_not_armed_and_is_requeued() {
    let s = setup(vec![
        tool_sse("push nexus to GitHub", &[], "call_1", true),
        content_sse(&["Shall I push nexus to GitHub?"]),
        content_sse(&["Okay."]),
    ])
    .await;
    let mut first = s.brain.reply("push nexus to GitHub");
    collect(&mut first).await;
    s.brain.add_result("d1", "Shall I push nexus to GitHub?");
    let mut announce = s.brain.announce();
    let first_item = announce.next().await.unwrap();
    assert!(matches!(first_item, Some(ReplyItem::Clause(_))));
    drop(announce);
    s.brain.spoken("", true);
    assert!(s.brain.should_announce(0.0, false));
    let mut yes = s.brain.reply("yes");
    assert_eq!(collect(&mut yes).await, vec![clause("Okay.")]);
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "push nexus to GitHub".to_owned())]);
    assert!(s.brain.has_pending_announcement());
    assert!(s.brain.pending().is_empty());
}

#[tokio::test]
async fn a_newer_spoken_result_expires_an_unanswered_question() {
    let s = setup(vec![
        tool_sse("push nexus to GitHub", &[], "call_1", true),
        tool_sse("check weather", &[], "call_2", true),
    ])
    .await;
    let mut first = s.brain.reply("push nexus to GitHub");
    collect(&mut first).await;
    let mut second = s.brain.reply("check weather");
    collect(&mut second).await;
    s.brain.add_result("d1", "Shall I push nexus to GitHub?");
    announce_and_confirm(&s, "Shall I push nexus to GitHub?").await;
    s.brain.add_result("d2", "It is sunny.");
    announce_and_confirm(&s, "It is sunny.").await;
    s.server.push_reply(content_sse(&["Okay."]));
    let mut yes = s.brain.reply("yes");
    assert_eq!(collect(&mut yes).await, vec![clause("Okay.")]);
    assert_eq!(
        s.delegated(),
        vec![("d1".to_owned(), "push nexus to GitHub".to_owned()), ("d2".to_owned(), "check weather".to_owned())]
    );
}

#[tokio::test]
async fn add_result_inserts_message_immediately_and_pending_clears() {
    let s = setup(vec![tool_sse("weather in Bangalore", &[], "call_1", true)]).await;
    let mut reply = s.brain.reply("weather");
    collect(&mut reply).await;
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);
    s.brain.add_result("d1", "27 degrees");
    assert!(s.brain.pending().is_empty());
    let msgs = s.brain.messages();
    assert_eq!(
        msgs.last().unwrap(),
        &json!({
            "role": "user",
            "content": "[Result for \"weather in Bangalore\"]: 27 degrees",
        })
    );
}

#[tokio::test]
async fn should_announce_quiet_vs_speaking() {
    let s = setup(vec![tool_sse("weather in Bangalore", &[], "call_1", true)]).await;
    let mut reply = s.brain.reply("weather");
    collect(&mut reply).await;
    assert!(!s.brain.should_announce(0.0, false));
    s.brain.add_result("d1", "27 degrees");
    assert!(s.brain.should_announce(0.1, false));
    assert!(!s.brain.should_announce(0.1, true));
    assert!(!s.brain.should_announce(0.9, false));
}

#[tokio::test]
async fn four_second_rule_folds_result_into_next_reply() {
    let s = setup(vec![
        tool_sse("weather in Bangalore", &[], "call_1", true),
        content_sse(&["In Bangalore it is 27 degrees. Anything else?"]),
    ])
    .await;
    let mut first = s.brain.reply("weather in Bangalore");
    collect(&mut first).await;
    s.brain.add_result("d1", "27 degrees");
    s.advance(5.0);
    let mut second = s.brain.reply("what else");
    let items = collect(&mut second).await;
    assert_eq!(items, vec![clause("In Bangalore it is 27 degrees."), clause("Anything else?"),]);
    let requests = s.server.requests();
    let sent = requests.last().unwrap()["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
    assert!(sent.contains("27 degrees"));
    assert!(sent.contains("mention this first"));
    assert!(sent.contains("what else"));
    assert!(!s.brain.should_announce(0.0, false));
    let mut announce = s.brain.announce();
    assert!(collect(&mut announce).await.is_empty());
    s.brain.spoken("In Bangalore it is 27 degrees. Anything else?", false);
}

#[tokio::test]
async fn interrupted_announcement_is_reannounced() {
    let s = setup(vec![
        tool_sse("weather in Bangalore", &[], "call_1", true),
        content_sse(&["In Bangalore it is 27 degrees."]),
        content_sse(&["Bangalore weather is 27 degrees and sunny."]),
    ])
    .await;
    let mut first = s.brain.reply("weather in Bangalore");
    collect(&mut first).await;
    s.brain.add_result("d1", "27 degrees");
    let mut announce = s.brain.announce();
    let first_item = announce.next().await.unwrap();
    assert!(matches!(first_item, Some(ReplyItem::Clause(_))));
    drop(announce);
    s.brain.spoken("", true);
    assert!(s.brain.should_announce(0.0, false));
    let mut again = s.brain.announce();
    let items = collect(&mut again).await;
    assert!(!items.is_empty());
    assert!(matches!(items[0], ReplyItem::Clause(_)));
    let spoken: Vec<String> = items
        .into_iter()
        .filter_map(|item| match item {
            ReplyItem::Clause(c) => Some(c.text),
            _ => None,
        })
        .collect();
    s.brain.spoken(&spoken.join(" "), false);
    assert_eq!(s.server.requests().len(), 3);
    assert!(!s.brain.should_announce(0.0, false));
}

#[tokio::test]
async fn spoken_non_interrupted_announcement_done() {
    let s = setup(vec![
        tool_sse("weather in Bangalore", &[], "call_1", true),
        content_sse(&["In Bangalore it is 27 degrees."]),
    ])
    .await;
    let mut first = s.brain.reply("weather in Bangalore");
    collect(&mut first).await;
    s.brain.add_result("d1", "27 degrees");
    let mut announce = s.brain.announce();
    let items = collect(&mut announce).await;
    let texts: Vec<String> = items
        .into_iter()
        .filter_map(|item| match item {
            ReplyItem::Clause(c) => Some(c.text),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["In Bangalore it is 27 degrees."]);
    s.brain.spoken(&texts[0], false);
    assert!(!s.brain.should_announce(0.0, false));
}

#[tokio::test]
async fn barge_truncates_history_to_spoken_text() {
    let s = setup(vec![content_sse(&["First clause here. Second clause later."]), content_sse(&["Okay."])]).await;
    let mut first = s.brain.reply("tell me");
    let items = collect(&mut first).await;
    let texts: Vec<String> = items
        .into_iter()
        .filter_map(|item| match item {
            ReplyItem::Clause(c) => Some(c.text),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["First clause here.", "Second clause later."]);
    s.brain.spoken("First clause here.", true);
    let mut second = s.brain.reply("next question");
    collect(&mut second).await;
    let requests = s.server.requests();
    let msgs = requests.last().unwrap()["messages"].as_array().unwrap();
    let assistants: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "assistant").collect();
    assert_eq!(assistants.len(), 1);
    assert_eq!(assistants[0]["content"], "First clause here.");
    assert_eq!(msgs.last().unwrap(), &json!({"role": "user", "content": "next question"}));
    assert!(!requests.last().unwrap().to_string().contains("Second clause later"));
}

#[tokio::test]
async fn partial_prefill_uses_apply_template_and_exact_cut() {
    let s = setup_llama(vec![]).await;
    s.brain.prefill("what's the wea");
    s.server.wait("prefill", |st| st.prefill_requests.len() == 1).await;
    let templates = s.server.template_requests();
    let template = templates.last().unwrap();
    assert_eq!(
        template["messages"].as_array().unwrap().last().unwrap(),
        &json!({
            "role": "user", "content": "what's the wea",
        })
    );
    assert_eq!(template["tools"][0]["function"]["name"], "delegate");
    assert_eq!(template["chat_template_kwargs"], json!({"enable_thinking": false}));
    let prefill = s.server.prefill_requests();
    let body = prefill.last().unwrap();
    let last_prompt = s.server.last_prompt();
    let cut = &last_prompt[..last_prompt.rfind("what's the wea").unwrap() + "what's the wea".len()];
    assert_eq!(body["prompt"].as_str().unwrap(), cut);
    assert!(body["prompt"].as_str().unwrap().ends_with("what's the wea"));
    assert!(!body["prompt"].as_str().unwrap().ends_with("<|im_end|>\n"));
    assert_ne!(body["prompt"].as_str().unwrap(), last_prompt);
    assert_eq!(body["n_predict"], 0);
    assert_eq!(body["cache_prompt"], true);
    assert_eq!(body["stream"], false);
    assert_eq!(body["temperature"], 1.0);
    assert_eq!(body["top_p"], 0.95);
    assert_eq!(body["top_k"], 20);
    assert_eq!(body["min_p"], 0.0);
    assert_eq!(body["presence_penalty"], 1.5);
    assert!(s.server.requests().is_empty());
}

#[tokio::test]
async fn warm_prefills_system_tools_prefix_at_placeholder() {
    let s = setup_llama(vec![]).await;
    s.brain.warm().await;
    let templates = s.server.template_requests();
    let template = templates.last().unwrap();
    assert_eq!(template["messages"][0], json!({"role": "system", "content": SYSTEM_PROMPT}));
    assert_eq!(template["messages"][1]["role"], "user");
    assert_eq!(template["messages"][1]["content"], WARM_PLACEHOLDER);
    assert_eq!(template["tools"][0]["function"]["name"], "delegate");
    let prefill = s.server.prefill_requests();
    let body = prefill.last().unwrap();
    let last_prompt = s.server.last_prompt();
    let expected = &last_prompt[..last_prompt.find(WARM_PLACEHOLDER).unwrap()];
    assert_eq!(body["prompt"].as_str().unwrap(), expected);
    assert!(body["prompt"].as_str().unwrap().starts_with("TOOLS:"));
    assert!(body["prompt"].as_str().unwrap().contains(SYSTEM_PROMPT));
    assert_eq!(body["n_predict"], 0);
    assert_eq!(body["stream"], false);
}

#[tokio::test]
async fn partial_prefill_missing_text_skips() {
    let s = setup_llama(vec![]).await;
    s.server.set_template_transform(Arc::new(|prompt| prompt.replace("missing words", "[normalised]")));
    s.brain.prefill("missing words");
    s.server.wait("template", |st| st.template_requests.len() == 1).await;
    s.brain.prefill("missing words");
    s.server.wait("second template", |st| st.template_requests.len() == 2).await;
    assert!(s.server.prefill_requests().is_empty());
}

#[tokio::test]
async fn prefill_runs_serially_and_newest_pending_wins() {
    let s = setup_llama(vec![]).await;
    s.server.set_prefill_hang(true);
    let (started, gate) = s.server.prefill_gates();
    s.brain.prefill("first partial");
    started.wait_started().await;
    s.brain.prefill("second partial");
    s.brain.prefill("third partial");
    assert_eq!(s.server.prefill_requests().len(), 1);
    gate.open();
    s.server.wait("second prefill", |st| st.prefill_requests.len() >= 2).await;
    let prefills = s.server.prefill_requests();
    assert_eq!(prefills.len(), 2);
    assert!(prefills[0]["prompt"].as_str().unwrap().ends_with("first partial"));
    assert!(prefills[1]["prompt"].as_str().unwrap().ends_with("third partial"));
    for body in &prefills {
        assert!(!body["prompt"].as_str().unwrap().ends_with("second partial"));
    }
    assert!(s.server.requests().is_empty());
}

#[tokio::test]
async fn reply_waits_for_running_prefill_then_drops_queued_one() {
    let s = setup_llama(vec![content_sse(&["Hello."])]).await;
    s.server.set_prefill_hang(true);
    let (started, gate) = s.server.prefill_gates();
    s.brain.prefill("first partial");
    started.wait_started().await;
    s.brain.prefill("queued partial");
    let brain = s.brain.clone();
    let task = tokio::spawn(async move {
        let mut reply = brain.reply("first partial full");
        collect(&mut reply).await
    });
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(s.server.requests().is_empty());
    gate.open();
    let items = tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    assert_eq!(items, vec![clause("Hello.")]);
    s.server.wait("chat request", |st| st.requests.len() == 1).await;
    assert_eq!(s.server.requests().len(), 1);
    assert_eq!(s.server.prefill_requests().len(), 1);
    assert!(s.server.prefill_requests()[0]["prompt"].as_str().unwrap().ends_with("first partial"));
    assert!(s.brain.stats().last_waited_for_prefill_ms >= 0.0);
}

#[tokio::test]
async fn announce_waits_for_running_prefill() {
    let s = setup_llama(vec![
        tool_sse("weather in Bangalore", &[], "call_1", true),
        content_sse(&["In Bangalore it is 27 degrees."]),
    ])
    .await;
    let mut first = s.brain.reply("weather in Bangalore");
    collect(&mut first).await;
    s.brain.spoken("", false);
    s.brain.add_result("d1", "27 degrees");
    s.server.wait("result prefill", |st| st.prefill_requests.len() == 1).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if s.brain.stats().last_prefill_kind == Some("result") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    s.server.set_prefill_hang(true);
    let (started, gate) = s.server.prefill_gates();
    s.brain.prefill("queued partial");
    started.wait_started().await;
    let brain = s.brain.clone();
    let task = tokio::spawn(async move {
        let mut announce = brain.announce();
        collect(&mut announce).await
    });
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(s.server.requests().len(), 1);
    gate.open();
    let items = tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    let texts: Vec<String> = items
        .into_iter()
        .filter_map(|item| match item {
            ReplyItem::Clause(c) => Some(c.text),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["In Bangalore it is 27 degrees."]);
    s.server.wait("announce chat", |st| st.requests.len() == 2).await;
    assert_eq!(s.server.requests().len(), 2);
}

#[tokio::test]
async fn reply_drops_queued_prefill_and_proceeds_after_ceiling() {
    let options = BrainOptions { prefill_wait: Duration::from_millis(50), ..BrainOptions::default() };
    let s = setup_with(llama_config(), vec![content_sse(&["Hello."])], Some(options)).await;
    s.server.set_prefill_hang(true);
    let (started, gate) = s.server.prefill_gates();
    s.brain.prefill("first partial");
    started.wait_started().await;
    s.brain.prefill("queued partial");
    let mut reply = s.brain.reply("first partial full");
    let items = tokio::time::timeout(Duration::from_secs(2), collect(&mut reply)).await.unwrap();
    assert_eq!(items, vec![clause("Hello.")]);
    assert_eq!(s.server.prefill_requests().len(), 1);
    gate.open();
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(s.server.prefill_requests().len(), 1);
    assert!(s.server.prefill_requests()[0]["prompt"].as_str().unwrap().ends_with("first partial"));
}

#[tokio::test]
async fn result_prefill_uploads_full_rendered_prompt_once() {
    let s = setup_llama(vec![
        tool_sse("weather in Bangalore", &[], "call_1", true),
        content_sse(&["In Bangalore it is 27 degrees."]),
    ])
    .await;
    let mut first = s.brain.reply("weather in Bangalore");
    collect(&mut first).await;
    s.brain.spoken("", false);
    s.brain.add_result("d1", "27 degrees");
    s.server.wait("result prefill", |st| st.prefill_requests.len() == 1).await;
    let prefills = s.server.prefill_requests();
    let body = &prefills[0];
    assert_eq!(body["n_predict"], 0);
    assert_eq!(body["stream"], false);
    let prompt = body["prompt"].as_str().unwrap();
    assert!(prompt.contains("[Result for \"weather in Bangalore\"]: 27 degrees"));
    assert_eq!(prompt, s.server.last_prompt());
    assert!(prompt.ends_with("<|im_start|>assistant\n"));
    let mut announce = s.brain.announce();
    collect(&mut announce).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(s.server.prefill_requests().len(), 1);
}

#[tokio::test]
async fn mlx_warm_posts_one_tiny_request_and_partial_prefill_is_noop() {
    let s = setup(vec![]).await;
    s.brain.warm().await;
    s.brain.prefill("what's the wea");
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(s.server.template_requests().is_empty());
    assert!(s.server.prefill_requests().is_empty());
    assert!(s.server.requests().is_empty());
    let prefetch = s.server.prefetch_requests();
    assert_eq!(prefetch.len(), 1);
    let body = &prefetch[0];
    assert_eq!(body["max_tokens"], 1);
    assert_eq!(body["stream"], false);
    assert_eq!(body["model"], CASCADE_MODEL_DEFAULT);
    assert_eq!(body["messages"][0], json!({"role": "system", "content": SYSTEM_PROMPT}));
    assert_eq!(s.brain.stats().last_prefill_kind, None);
}

#[tokio::test]
async fn mlx_warm_swallows_request_errors() {
    let now = Arc::new(Mutex::new(0.0f64));
    let clock = now.clone();
    let brain = CascadeBrain::with_options(
        LlmConfig { url: "http://127.0.0.1:1/v1".into(), ..LlmConfig::default() },
        Arc::new(|_: &str, _: &str| {}),
        BrainOptions { clock: Arc::new(move || *clock.lock().unwrap()), ..BrainOptions::default() },
    )
    .unwrap();
    brain.warm().await;
}

#[tokio::test]
async fn mlx_result_prefetch_posts_next_turn_chat_completion() {
    let s = setup(vec![
        tool_sse("weather in Bangalore", &[], "call_1", true),
        content_sse(&["In Bangalore it is 27 degrees."]),
    ])
    .await;
    let mut first = s.brain.reply("weather in Bangalore");
    collect(&mut first).await;
    s.brain.spoken("", false);
    s.brain.add_result("d1", "27 degrees");
    s.server.wait("result prefetch", |st| st.prefetch_requests.len() == 1).await;
    assert_eq!(s.server.prefetch_requests().len(), 1);
    assert!(s.server.template_requests().is_empty());
    assert!(s.server.prefill_requests().is_empty());
    let prefetches = s.server.prefetch_requests();
    let body = &prefetches[0];
    assert_eq!(body["model"], CASCADE_MODEL_DEFAULT);
    assert_eq!(body["stream"], false);
    assert_eq!(body["max_tokens"], 1);
    assert_eq!(body["temperature"], 0.7);
    assert_eq!(body["top_p"], 0.8);
    assert_eq!(body["top_k"], 20);
    assert_eq!(body["presence_penalty"], 1.5);
    assert_eq!(body["enable_thinking"], false);
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("chat_template_kwargs").is_none());
    assert!(body.get("cache_prompt").is_none());
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["tools"][0]["function"]["name"], "delegate");
    let roles: Vec<&str> = body["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["system", "user", "assistant", "tool", "user"]);
    assert_eq!(body["messages"][4]["content"], "[Result for \"weather in Bangalore\"]: 27 degrees");
    let mut announce = s.brain.announce();
    collect(&mut announce).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(s.server.prefetch_requests().len(), 1);
}

#[tokio::test]
async fn compaction_summary_uses_backend_params() {
    let s = setup(vec![]).await;
    let result = s.brain.summarize(&[json!({"role": "user", "content": "hi"})]).await;
    assert_eq!(result, None);
    let summaries = s.server.summary_requests();
    let body = &summaries[0];
    assert_eq!(body["temperature"], 0.7);
    assert_eq!(body["top_p"], 0.8);
    assert_eq!(body["enable_thinking"], false);
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("chat_template_kwargs").is_none());
    assert!(body.get("cache_prompt").is_none());
    assert_eq!(body["max_tokens"], 400);
    assert_eq!(body["stream"], false);

    let s = setup_llama(vec![]).await;
    s.brain.summarize(&[json!({"role": "user", "content": "hi"})]).await;
    let summaries = s.server.summary_requests();
    let body = &summaries[0];
    assert_eq!(body["chat_template_kwargs"], json!({"enable_thinking": false}));
    assert_eq!(body["cache_prompt"], true);
    assert!(body.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn mlx_extra_body_and_reasoning_effort_override_defaults() {
    let cfg = LlmConfig {
        reasoning_effort: "none".into(),
        extra_body: json!({"temperature": 0.2, "custom_flag": true}),
        ..LlmConfig::default()
    };
    let s = setup_with(cfg.clone(), vec![content_sse(&["Hello."])], None).await;
    let mut reply = s.brain.reply("Hi");
    collect(&mut reply).await;
    let requests = s.server.requests();
    let body = &requests[0];
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["custom_flag"], true);
    assert_eq!(body["reasoning_effort"], "none");
    assert!(body.get("enable_thinking").is_none());

    let s = setup_with(cfg, vec![], None).await;
    s.brain.summarize(&[json!({"role": "user", "content": "hi"})]).await;
    let summaries = s.server.summary_requests();
    let body = &summaries[0];
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["custom_flag"], true);
    assert_eq!(body["reasoning_effort"], "none");
}

#[tokio::test]
async fn reply_closed_before_first_token_is_recorded() {
    let s = setup(vec![content_sse(&["Late reply."])]).await;
    let gate = Arc::new(Gate::default());
    s.server.set_chat_gate(Some(gate.clone()));
    let mut reply = s.brain.reply("fragment");
    {
        let mut next = Box::pin(reply.next());
        tokio::select! {
            _ = &mut next => panic!("reply finished before the server gate opened"),
            _ = gate.wait_started() => {}
        }
        drop(next);
    }
    drop(reply);
    assert_eq!(s.brain.stats().closed_before_token_count, 1);
    gate.open();
}

#[test]
fn clause_splitter_sentences_and_decimals() {
    let mut splitter = ClauseSplitter::default();
    assert!(splitter.feed("It is 17.5").is_empty());
    assert_eq!(splitter.feed(" degrees today. Next"), vec!["It is 17.5 degrees today."]);
    assert_eq!(splitter.feed(" sentence! Last one? "), vec!["Next sentence!", "Last one?"]);
    assert!(splitter.flush().is_empty());
}

#[test]
fn clause_splitter_first_comma_after_four_words() {
    let mut splitter = ClauseSplitter::default();
    assert_eq!(splitter.feed("Can you please check, "), vec!["Can you please check,"]);
    assert_eq!(splitter.feed("and let me know, okay. "), vec!["and let me know, okay."]);
    assert!(splitter.flush().is_empty());
}

#[test]
fn clause_splitter_comma_needs_four_words_and_ignores_numbers() {
    let mut splitter = ClauseSplitter::default();
    assert_eq!(splitter.feed("Sure, I can help with that, "), vec!["Sure, I can help with that,"]);
    let mut other = ClauseSplitter::default();
    assert!(other.feed("It costs 1,000 dollars for").is_empty());
    assert_eq!(other.feed(" two. More"), vec!["It costs 1,000 dollars for two."]);
    assert_eq!(other.flush(), vec!["More"]);
}

#[test]
fn clause_splitter_flush_and_newlines() {
    let mut splitter = ClauseSplitter::default();
    assert_eq!(splitter.feed("Line one\nLine"), vec!["Line one"]);
    assert_eq!(splitter.flush(), vec!["Line"]);
}

#[tokio::test]
async fn retract_last_turn_restores_history_after_clause_and_delegation() {
    let s = setup(vec![content_sse(&["Hello ", "there."])]).await;
    let before = s.brain.messages();
    let mut stream = s.brain.reply("fragment");
    let first = stream.next().await.unwrap();
    assert_eq!(first, Some(clause("Hello there.")));
    drop(stream);
    assert!(s.brain.messages().len() > before.len());
    s.brain.retract_last_turn();
    assert_eq!(s.brain.messages(), before);
    assert!(s.brain.pending().is_empty());

    let s = setup(vec![tool_sse("check the weather", &[], "call_1", true)]).await;
    let before = s.brain.messages();
    let mut stream = s.brain.reply("fragment");
    let item = stream.next().await.unwrap();
    assert!(matches!(item, Some(ReplyItem::Delegated(ref item))
        if item.text == "check the weather"));
    drop(stream);
    assert!(s.brain.messages().len() > before.len());
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);
    s.brain.retract_last_turn();
    assert_eq!(s.brain.messages(), before);
    assert!(s.brain.pending().is_empty());
    assert_eq!(s.delegated(), vec![("d1".to_owned(), "check the weather".to_owned())]);
}

#[tokio::test]
async fn retract_reapplies_result_arriving_during_inflight_fragment_reply() {
    let s = setup(vec![
        tool_sse("old request", &[], "call_1", true),
        content_sse(&["Partial fragment reply."]),
        content_sse(&["The old result is sunny."]),
    ])
    .await;
    let mut first = s.brain.reply("old question");
    let first_item = first.next().await.unwrap();
    assert!(matches!(first_item, Some(ReplyItem::Delegated(_))));
    drop(first);
    s.brain.spoken("", false);
    assert_eq!(s.brain.pending(), vec!["d1".to_owned()]);

    let mut stream = s.brain.reply("fragment");
    let item = stream.next().await.unwrap();
    assert_eq!(item, Some(clause("Partial fragment reply.")));
    s.brain.add_result("d1", "It is sunny.");
    drop(stream);
    s.brain.retract_last_turn();

    let results: Vec<Value> = s
        .brain
        .messages()
        .into_iter()
        .filter(|msg| {
            msg.get("role") == Some(&json!("user"))
                && msg
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| content.starts_with("[Result for \"old request\"]"))
        })
        .collect();
    assert_eq!(results.len(), 1);
    assert!(results[0]["content"].as_str().unwrap().contains("It is sunny."));
    assert!(s.brain.pending().is_empty());
    assert_eq!(s.brain.state().queue.len(), 1);
    let mut announce = s.brain.announce();
    assert_eq!(collect(&mut announce).await, vec![clause("The old result is sunny.")]);
    assert!(s.brain.state().queue.is_empty());
    let mut again = s.brain.announce();
    assert!(collect(&mut again).await.is_empty());
}
