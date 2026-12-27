//! GPT-Live signaling and sideband transport.
//!
//! The service protocol is undocumented and unverified. Keep credentials inside this module; every
//! surfaced transport error is whitespace-normalized, bounded, and scrubbed.
use std::{collections::BTreeSet, future::Future, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use reqwest::{
    Client,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::Value;
use tokio::{
    net::TcpStream,
    sync::{Mutex, Notify},
    task::JoinHandle,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{
        Error as WsError, Message,
        client::IntoClientRequest,
        http::{HeaderName as WsHeaderName, HeaderValue as WsHeaderValue},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use super::protocol::{CallRequest, LiveError, LiveEvent, LiveSession, close_message, parse_event};

pub const CALLS_URL: &str = "https://chatgpt.com/backend-api/codex/realtime/calls?intent=quicksilver&architecture=avas";
pub const SIDEBAND_URL: &str = "wss://api.openai.com/v1/live/{call_id}";
pub const ALPHA_HEADER: &str = "quicksilver=v2";
pub const CONNECT_ATTEMPTS: usize = 5;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const SIGNALING_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_ANSWER_BYTES: usize = 262_144;
pub const MAX_DETAIL_CHARS: usize = 300;
const JOIN_404_DELAYS: [Duration; 3] =
    [Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(800)];
const RECONNECT_MAX: Duration = Duration::from_secs(5);
const RECOVERY_GIVE_UP: Duration = Duration::from_secs(300);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const AUTH_CODES: [&str; 3] = ["live_auth", "live_forbidden", "live_rate_limited"];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallAnswer {
    pub call_id: String,
    pub answer_sdp: String,
}

/// The manager injects the sign-in source; the voice crate does not depend on the manager.
#[async_trait]
pub trait LiveAuth: Send + Sync {
    async fn headers(&self) -> Result<Vec<(String, String)>, LiveError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SidebandFrame {
    Text(String),
    Binary(Vec<u8>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SidebandConnectError {
    pub error: LiveError,
    pub status: Option<u16>,
}

impl SidebandConnectError {
    fn network(error: LiveError) -> Self {
        Self { error, status: None }
    }
    fn http(status: u16) -> Self {
        Self { error: error_for_status(status, "", true).error, status: Some(status) }
    }
}

#[async_trait]
pub trait SidebandSocket: Send + Sync {
    async fn send(&self, text: &str) -> Result<(), LiveError>;
    async fn recv(&self) -> Result<Option<SidebandFrame>, LiveError>;
    async fn close(&self, code: u16, reason: &str) -> Result<(), LiveError>;
}

#[async_trait]
pub trait SidebandConnector: Send + Sync {
    async fn connect(&self, url: &str, headers: HeaderMap) -> Result<Arc<dyn SidebandSocket>, SidebandConnectError>;
}

pub type EventFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
pub type EventHandler = Arc<dyn Fn(LiveEvent) -> EventFuture + Send + Sync>;
pub type ClosedHandler = Arc<dyn Fn(String, Option<String>) -> EventFuture + Send + Sync>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveHttpError {
    pub status: u16,
    pub error: LiveError,
    pub retryable: bool,
}

pub fn safe_detail(text: &str, limit: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    redact_bearer(&normalized).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(limit).collect()
}

fn redact_bearer(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.to_ascii_lowercase().find("bearer") {
        out.push_str(&rest[..index]);
        let after = &rest[index + 6..];
        let boundary =
            index == 0 || !rest[..index].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_');
        if !boundary {
            out.push_str("bearer");
            rest = after;
            continue;
        }
        out.push_str("***");
        let token_start = after.len() - after.trim_start().len();
        let trimmed = &after[token_start..];
        let token_len = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        rest = &trimmed[token_len..];
    }
    out.push_str(rest);
    out
}

pub fn error_for_status(status: u16, detail: &str, sideband: bool) -> LiveHttpError {
    let (code, message) = match status {
        401 => ("live_auth", "ChatGPT rejected the sign-in; run `nexus login codex` and try again".to_owned()),
        403 => (
            "live_forbidden",
            "GPT-Live is not available on this ChatGPT plan, or the voice allowance is used up".to_owned(),
        ),
        429 => ("live_rate_limited", "The GPT-Live usage limit was reached; try again later".to_owned()),
        404 | 410 if !sideband => (
            "live_unavailable",
            format!(
                "ChatGPT does not offer GPT-Live voice to this sign-in right now (HTTP {status} from its call endpoint). Typing to the Manager still works; try the voice again later"
            ),
        ),
        _ => {
            let mut text = if sideband {
                format!("sideband upgrade rejected ({status})")
            } else {
                format!("call creation failed ({status})")
            };
            if status == 404 || status == 410 {
                text.push_str("; the call is unavailable; not retrying");
            }
            if !detail.trim().is_empty() {
                text.push_str(": ");
                text.push_str(&safe_detail(detail, MAX_DETAIL_CHARS));
            }
            (if sideband { "live_sideband" } else { "live_signaling" }, text)
        }
    };
    LiveHttpError {
        status,
        error: LiveError::new(code, message),
        retryable: status == 408 || (500..600).contains(&status),
    }
}

pub fn parse_call_id(location: Option<&str>, base_url: &str, fallback: Option<&str>) -> Result<String, LiveError> {
    if let Some(location) = location {
        let resolved = if location.starts_with('/') {
            let scheme = base_url.find("://").map(|i| i + 3).unwrap_or(0);
            let host_end = base_url[scheme..].find('/').map(|i| scheme + i).unwrap_or(base_url.len());
            format!("{}{}", &base_url[..host_end], location.trim())
        } else {
            location.trim().to_owned()
        };
        let path = resolved.split(['?', '#']).next().unwrap_or("");
        if let Some(id) = path.split('/').rfind(|s| valid_call_id(s)) {
            return Ok(id.to_owned());
        }
    }
    if let Some(id) = fallback.map(str::trim).filter(|s| valid_call_id(s)) {
        return Ok(id.to_owned());
    }
    Err(LiveError::new("live_no_call_id", "The call was created but the response carried no valid call id"))
}

fn valid_call_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn terminal(error: &LiveError, status: Option<u16>) -> bool {
    status.is_some_and(|s| !(s == 408 || (500..600).contains(&s)))
        || AUTH_CODES.contains(&error.code.as_str())
        || error.code == "live_closed"
}

struct State {
    call_id: String,
    socket: Option<Arc<dyn SidebandSocket>>,
    headers: HeaderMap,
    auth_header_names: BTreeSet<String>,
    secrets: BTreeSet<String>,
    closing: bool,
    terminal: bool,
}

type DefaultWebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct DefaultSidebandSocket {
    sender: Mutex<futures::stream::SplitSink<DefaultWebSocket, Message>>,
    receiver: Mutex<futures::stream::SplitStream<DefaultWebSocket>>,
}

#[async_trait]
impl SidebandSocket for DefaultSidebandSocket {
    async fn send(&self, text: &str) -> Result<(), LiveError> {
        self.sender
            .lock()
            .await
            .send(Message::Text(text.to_owned().into()))
            .await
            .map_err(|error| LiveError::new("live_sideband", format!("sideband send failed: {error}")))
    }

    async fn recv(&self) -> Result<Option<SidebandFrame>, LiveError> {
        loop {
            match self.receiver.lock().await.next().await {
                Some(Ok(Message::Text(text))) => return Ok(Some(SidebandFrame::Text(text.to_string()))),
                Some(Ok(Message::Binary(data))) => return Ok(Some(SidebandFrame::Binary(data.to_vec()))),
                Some(Ok(Message::Close(_))) | None => return Ok(None),
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => continue,
                Some(Err(error)) => {
                    return Err(LiveError::new("live_sideband", format!("sideband receive failed: {error}")));
                }
            }
        }
    }

    async fn close(&self, code: u16, reason: &str) -> Result<(), LiveError> {
        let frame = CloseFrame { code: CloseCode::from(code), reason: reason.to_owned().into() };
        self.sender
            .lock()
            .await
            .send(Message::Close(Some(frame)))
            .await
            .map_err(|error| LiveError::new("live_sideband", format!("sideband close failed: {error}")))
    }
}

#[derive(Default)]
pub struct DefaultSidebandConnector;

#[async_trait]
impl SidebandConnector for DefaultSidebandConnector {
    async fn connect(&self, url: &str, headers: HeaderMap) -> Result<Arc<dyn SidebandSocket>, SidebandConnectError> {
        let mut request = url.into_client_request().map_err(|error| {
            SidebandConnectError::network(LiveError::new("live_sideband", format!("invalid sideband URL: {error}")))
        })?;
        for (name, value) in &headers {
            let name = WsHeaderName::from_bytes(name.as_str().as_bytes()).map_err(|_| {
                SidebandConnectError::network(LiveError::new("live_sideband", "Invalid sideband header"))
            })?;
            let value = WsHeaderValue::from_bytes(value.as_bytes()).map_err(|_| {
                SidebandConnectError::network(LiveError::new("live_sideband", "Invalid sideband header"))
            })?;
            request.headers_mut().insert(name, value);
        }
        let (socket, response) = match tokio_tungstenite::connect_async(request).await {
            Ok(result) => result,
            Err(WsError::Http(response)) => return Err(SidebandConnectError::http(response.status().as_u16())),
            Err(error) => {
                return Err(SidebandConnectError::network(LiveError::new(
                    "live_sideband",
                    format!("sideband connection failed: {error}"),
                )));
            }
        };
        if !response.status().is_success() {
            return Err(SidebandConnectError::http(response.status().as_u16()));
        }
        let (sender, receiver) = socket.split();
        Ok(Arc::new(DefaultSidebandSocket { sender: Mutex::new(sender), receiver: Mutex::new(receiver) }))
    }
}

/// Codex GPT-Live client. Use `new` for the default WebSocket stack or `new_with_connector` for a custom connector.
pub struct CodexLiveTransport {
    auth: Arc<dyn LiveAuth>,
    client: Client,
    connector: Arc<dyn SidebandConnector>,
    calls_url: String,
    sideband_url: String,
    state: Arc<Mutex<State>>,
    ready: Arc<Notify>,
    reader: Option<JoinHandle<()>>,
}

/// The HTTP client of the call signalling, as Python's httpx one: its `user-agent` unless the sign-in names one, and no
/// redirect, so the sign-in headers reach only the host they were made for.
pub fn signaling_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(nx_base::net::DEFAULT_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

impl CodexLiveTransport {
    pub fn new(auth: Arc<dyn LiveAuth>, client: Client) -> Self {
        Self::with_urls(auth, client, CALLS_URL, SIDEBAND_URL)
    }

    pub fn with_urls(
        auth: Arc<dyn LiveAuth>,
        client: Client,
        calls_url: impl Into<String>,
        sideband_url: impl Into<String>,
    ) -> Self {
        Self::with_urls_and_connector(auth, client, Arc::new(DefaultSidebandConnector), calls_url, sideband_url)
    }

    pub fn new_with_connector(auth: Arc<dyn LiveAuth>, client: Client, connector: Arc<dyn SidebandConnector>) -> Self {
        Self::with_urls_and_connector(auth, client, connector, CALLS_URL, SIDEBAND_URL)
    }

    pub fn with_urls_and_connector(
        auth: Arc<dyn LiveAuth>,
        client: Client,
        connector: Arc<dyn SidebandConnector>,
        calls_url: impl Into<String>,
        sideband_url: impl Into<String>,
    ) -> Self {
        Self {
            auth,
            client,
            connector,
            calls_url: calls_url.into(),
            sideband_url: sideband_url.into(),
            state: Arc::new(Mutex::new(State {
                call_id: String::new(),
                socket: None,
                headers: HeaderMap::new(),
                auth_header_names: BTreeSet::new(),
                secrets: BTreeSet::new(),
                closing: false,
                terminal: false,
            })),
            ready: Arc::new(Notify::new()),
            reader: None,
        }
    }

    async fn make_headers(&self) -> Result<HeaderMap, LiveError> {
        let supplied = self
            .auth
            .headers()
            .await
            .map_err(|e| LiveError::new("live_auth", safe_detail(&e.message, MAX_DETAIL_CHARS)))?;
        let mut headers = HeaderMap::new();
        for (key, value) in supplied {
            let name = HeaderName::from_bytes(key.to_ascii_lowercase().as_bytes())
                .map_err(|_| LiveError::new("live_auth", "Invalid authentication header"))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| LiveError::new("live_auth", "Invalid authentication header"))?;
            headers.insert(name, value);
        }
        let mut state = self.state.lock().await;
        state.auth_header_names.extend(headers.keys().map(|name| name.as_str().to_owned()));
        for (name, value) in &headers {
            let key = name.as_str();
            if ["authorization", "account", "token"].iter().any(|needle| key.contains(needle))
                && let Ok(value) = value.to_str()
            {
                state.secrets.insert(value.strip_prefix("Bearer ").unwrap_or(value).trim().to_owned());
            }
        }
        for secret in ["openai-alpha", "session-id", "thread-id", "x-session-id"] {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| LiveError::new("live_auth", "Could not create session headers"))?;
            let value = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
            let header_value = if secret == "openai-alpha" { ALPHA_HEADER.to_owned() } else { value };
            let name = HeaderName::from_bytes(secret.as_bytes())
                .map_err(|_| LiveError::new("live_auth", "Invalid session header"))?;
            let value = HeaderValue::from_str(&header_value)
                .map_err(|_| LiveError::new("live_auth", "Invalid session header"))?;
            headers.insert(name, value);
        }
        state.headers = headers.clone();
        Ok(headers)
    }

    async fn refresh_auth_headers(auth: &dyn LiveAuth, state: &Arc<Mutex<State>>) -> Result<HeaderMap, LiveError> {
        let supplied = auth
            .headers()
            .await
            .map_err(|error| LiveError::new("live_auth", safe_detail(&error.message, MAX_DETAIL_CHARS)))?;
        let mut refreshed = Vec::with_capacity(supplied.len());
        for (key, value) in supplied {
            let name = HeaderName::from_bytes(key.to_ascii_lowercase().as_bytes())
                .map_err(|_| LiveError::new("live_auth", "Invalid authentication header"))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| LiveError::new("live_auth", "Invalid authentication header"))?;
            refreshed.push((name, value));
        }
        let mut state = state.lock().await;
        for name in &state.auth_header_names.clone() {
            if !refreshed.iter().any(|(new_name, _)| new_name.as_str() == name)
                && let Ok(name) = HeaderName::from_bytes(name.as_bytes())
            {
                state.headers.remove(name);
            }
        }
        state.auth_header_names.clear();
        for (name, value) in refreshed {
            let key = name.as_str().to_owned();
            if ["authorization", "account", "token"].iter().any(|needle| key.contains(needle))
                && let Ok(value_text) = value.to_str()
            {
                state.secrets.insert(value_text.strip_prefix("Bearer ").unwrap_or(value_text).trim().to_owned());
            }
            state.auth_header_names.insert(key);
            state.headers.insert(name, value);
        }
        Ok(state.headers.clone())
    }

    fn clean(state: &State, text: &str) -> String {
        let mut cleaned = text.to_owned();
        for secret in &state.secrets {
            if !secret.is_empty() {
                cleaned = cleaned.replace(secret, "***");
            }
        }
        safe_detail(&cleaned, MAX_DETAIL_CHARS)
    }

    pub async fn start(
        &mut self,
        offer_sdp: &str,
        session: &LiveSession,
        on_event: EventHandler,
        on_closed: ClosedHandler,
    ) -> Result<CallAnswer, LiveError> {
        let mut headers = self.make_headers().await?;
        headers.insert(reqwest::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(reqwest::header::ACCEPT, HeaderValue::from_static("*/*"));
        let payload = CallRequest { sdp: offer_sdp.to_owned(), session: session.clone() }.to_payload();
        let mut response = None;
        for attempt in 0..2 {
            let result = timeout(
                SIGNALING_TIMEOUT,
                self.client.post(&self.calls_url).headers(headers.clone()).body(nx_base::json::dumps(&payload)).send(),
            )
            .await;
            let current = match result {
                Err(_) => return Err(LiveError::new("live_signaling", "Timed out creating the call")),
                Ok(Err(err)) if err.is_timeout() => {
                    return Err(LiveError::new("live_signaling", "Timed out creating the call"));
                }
                Ok(Err(err)) => {
                    return Err(LiveError::new(
                        "live_signaling",
                        format!("Could not reach GPT-Live: {}", network_error_kind(&err)),
                    ));
                }
                Ok(Ok(response)) => response,
            };
            if current.status().is_server_error() && attempt == 0 {
                sleep(Duration::from_millis(200)).await;
                continue;
            }
            response = Some(current);
            break;
        }
        let response = response.ok_or_else(|| LiveError::new("live_signaling", "Could not reach GPT-Live"))?;
        let status = response.status();
        let location = response.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let fallback = response.headers().get("openai-session-id").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let body = timeout(SIGNALING_TIMEOUT, response.text())
            .await
            .map_err(|_| LiveError::new("live_signaling", "Timed out creating the call"))?
            .map_err(|e| {
                LiveError::new("live_signaling", format!("Could not reach GPT-Live: {}", network_error_kind(&e)))
            })?;
        if !status.is_success() {
            let state = self.state.lock().await;
            return Err(error_for_status(status.as_u16(), &Self::clean(&state, &body), false).error);
        }
        if body.trim().is_empty() {
            return Err(LiveError::new("live_signaling", "The call was created but the SDP answer was empty"));
        }
        if body.len() > MAX_ANSWER_BYTES {
            return Err(LiveError::new("live_signaling", "The SDP answer was unexpectedly large"));
        }
        let call_id = parse_call_id(location.as_deref(), &self.calls_url, fallback.as_deref())?;
        {
            let mut state = self.state.lock().await;
            state.call_id = call_id.clone();
        }
        // The call exists once we have an answer; open its sideband before returning media to the caller.
        let socket = self.connect(true).await?;
        {
            let mut state = self.state.lock().await;
            state.socket = Some(socket);
        }
        self.ready.notify_waiters();
        let state = self.state.clone();
        let ready = self.ready.clone();
        let connector = self.connector.clone();
        let auth = self.auth.clone();
        let sideband_url = self.sideband_url.clone();
        on_event(LiveEvent::SidebandOpen).await;
        self.reader = Some(tokio::spawn(async move {
            reader_loop(state, ready, connector, auth, sideband_url, on_event, on_closed).await;
        }));
        Ok(CallAnswer { call_id, answer_sdp: body })
    }

    async fn connect(&self, join: bool) -> Result<Arc<dyn SidebandSocket>, LiveError> {
        let (call_id, headers, closing) = {
            let state = self.state.lock().await;
            (state.call_id.clone(), state.headers.clone(), state.closing)
        };
        if closing {
            return Err(LiveError::new("live_closed", "The call is closing"));
        }
        let url = self.sideband_url.replace("{call_id}", &percent_encode(&call_id));
        let mut early_404 = 0usize;
        let mut attempt = 0usize;
        let mut last;
        loop {
            if self.state.lock().await.closing {
                return Err(LiveError::new("live_closed", "The call is closing"));
            }
            match timeout(CONNECT_TIMEOUT, self.connector.connect(&url, headers.clone())).await {
                Ok(Ok(socket)) => return Ok(socket),
                Ok(Err(connect_error)) => {
                    let error = connect_error.error;
                    if join && connect_error.status == Some(404) && early_404 < JOIN_404_DELAYS.len() {
                        sleep(JOIN_404_DELAYS[early_404]).await;
                        early_404 += 1;
                        continue;
                    }
                    if terminal(&error, connect_error.status) {
                        return Err(self.scrub(error).await);
                    }
                    last = error;
                }
                Err(_) => last = LiveError::new("live_sideband", "sideband connection timed out"),
            }
            attempt += 1;
            if attempt >= if join { CONNECT_ATTEMPTS } else { 1 } {
                break;
            }
            sleep(Duration::from_millis(200u64.saturating_mul(1u64 << (attempt - 1).min(10)))).await;
        }
        let last = self.scrub(last).await;
        Err(LiveError::new("live_sideband", format!("Could not open the sideband connection: {}", last.message)))
    }

    async fn scrub(&self, error: LiveError) -> LiveError {
        let state = self.state.lock().await;
        LiveError::new(error.code, Self::clean(&state, &error.message))
    }

    pub async fn send(&self, message: &Value) -> Result<(), LiveError> {
        let deadline = Instant::now() + SEND_WAIT_TIMEOUT;
        let text = serde_json::to_string(message)
            .map_err(|_| LiveError::new("live_not_connected", "The GPT-Live message could not be encoded"))?;
        loop {
            let notified = self.ready.notified();
            let (socket, closing, terminal) = {
                let state = self.state.lock().await;
                (state.socket.clone(), state.closing, state.terminal)
            };
            if closing || terminal || self.reader.is_none() {
                return Err(not_sent("closed"));
            }
            if let Some(socket) = socket {
                match timeout(SEND_TIMEOUT, socket.send(&text)).await {
                    Ok(Ok(())) => return Ok(()),
                    Ok(Err(error)) => {
                        {
                            let mut state = self.state.lock().await;
                            state.socket = None;
                        }
                        let state = self.state.lock().await;
                        let reason = Self::clean(&state, &error.message);
                        return Err(LiveError::new(
                            "live_send_ambiguous",
                            format!(
                                "A message to GPT-Live may or may not have been delivered ({reason}); it was not retried."
                            ),
                        ));
                    }
                    Err(_) => {
                        let state = self.state.lock().await;
                        let reason = Self::clean(&state, "send timed out");
                        return Err(LiveError::new(
                            "live_send_ambiguous",
                            format!(
                                "A message to GPT-Live may or may not have been delivered ({reason}); it was not retried."
                            ),
                        ));
                    }
                }
            }
            if timeout_at(deadline, notified).await.is_err() {
                return Err(not_sent("timed out waiting for the connection"));
            }
        }
    }

    pub async fn close(&mut self, reason: &str) {
        let socket = {
            let mut state = self.state.lock().await;
            if state.closing {
                return;
            }
            state.closing = true;
            state.terminal = true;
            state.socket.take()
        };
        if let Some(socket) = socket {
            let _ = timeout(CLOSE_TIMEOUT, socket.send(&close_message().to_string())).await;
            let _ = timeout(CLOSE_TIMEOUT, socket.close(1000, &reason.chars().take(100).collect::<String>())).await;
        }
        self.ready.notify_waiters();
        if let Some(reader) = self.reader.take() {
            reader.abort();
            let _ = reader.await;
        }
        let mut state = self.state.lock().await;
        state.headers.clear();
    }
}

fn not_sent(why: &str) -> LiveError {
    LiveError::new(
        "live_not_connected",
        format!("The GPT-Live sideband is not connected ({why}); the message was not sent"),
    )
}

fn network_error_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "Timeout"
    } else if error.is_connect() {
        "Connect"
    } else {
        "Request"
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn reader_loop(
    state: Arc<Mutex<State>>,
    ready: Arc<Notify>,
    connector: Arc<dyn SidebandConnector>,
    auth: Arc<dyn LiveAuth>,
    sideband_url: String,
    on_event: EventHandler,
    on_closed: ClosedHandler,
) {
    let mut lost_at = None;
    let mut attempts = 0u32;
    loop {
        let (socket, closing, call_id, secrets) = {
            let state = state.lock().await;
            (state.socket.clone(), state.closing, state.call_id.clone(), state.secrets.clone())
        };
        if closing {
            break;
        }
        let socket = match socket {
            Some(socket) => socket,
            None => {
                let start = *lost_at.get_or_insert_with(Instant::now);
                attempts = attempts.saturating_add(1);
                if start.elapsed() >= RECOVERY_GIVE_UP {
                    (on_closed)("sideband_lost".into(), Some("recovery attempts exhausted".into())).await;
                    break;
                }
                let shift = attempts.saturating_sub(1).min(10);
                let delay = Duration::from_millis(200u64.saturating_mul(1u64 << shift)).min(RECONNECT_MAX);
                sleep(delay).await;
                if state.lock().await.closing {
                    break;
                }
                let url = sideband_url.replace("{call_id}", &percent_encode(&call_id));
                let refreshed = match timeout(
                    Duration::from_secs(5),
                    CodexLiveTransport::refresh_auth_headers(auth.as_ref(), &state),
                )
                .await
                {
                    Ok(Ok(headers)) => headers,
                    Ok(Err(error)) => {
                        let message = scrub_secrets(&error.message, &secrets);
                        if terminal(&error, None) || error.code == "live_auth" {
                            (on_closed)("sideband_lost".into(), Some(message)).await;
                            break;
                        }
                        continue;
                    }
                    Err(_) => {
                        (on_closed)("sideband_lost".into(), Some("Timed out refreshing credentials".into())).await;
                        break;
                    }
                };
                match timeout(CONNECT_TIMEOUT, connector.connect(&url, refreshed)).await {
                    Ok(Ok(socket)) => {
                        {
                            let mut state = state.lock().await;
                            state.socket = Some(socket.clone());
                        }
                        ready.notify_waiters();
                        (on_event)(LiveEvent::SidebandReconnected { gap_s: start.elapsed().as_secs_f64() }).await;
                        lost_at = None;
                        attempts = 0;
                        continue;
                    }
                    Ok(Err(connect_error)) => {
                        let message = scrub_secrets(&connect_error.error.message, &secrets);
                        if terminal(&connect_error.error, connect_error.status) {
                            (on_closed)("sideband_lost".into(), Some(message)).await;
                            break;
                        }
                    }
                    Err(_) => {}
                }
                continue;
            }
        };
        match socket.recv().await {
            Ok(Some(SidebandFrame::Text(text))) => (on_event)(parse_event(&text)).await,
            Ok(Some(SidebandFrame::Binary(_))) => {
                (on_closed)("protocol_error".into(), Some("Unexpected binary sideband frame".into())).await;
                break;
            }
            Ok(None) => {
                (on_closed)("remote_closed".into(), None).await;
                break;
            }
            Err(error) => {
                let message = scrub_secrets(&error.message, &secrets);
                {
                    let mut state = state.lock().await;
                    state.socket = None;
                }
                let _ = timeout(CLOSE_TIMEOUT, socket.close(1011, "sideband lost")).await;
                lost_at = Some(Instant::now());
                if error.code == "live_closed" {
                    (on_closed)("remote_closed".into(), None).await;
                    break;
                }
                if terminal(&error, None) {
                    (on_closed)("sideband_lost".into(), Some(message)).await;
                    break;
                }
            }
        }
    }
    let socket = {
        let mut state = state.lock().await;
        state.terminal = true;
        state.socket.take()
    };
    ready.notify_waiters();
    if let Some(socket) = socket {
        let _ = timeout(CLOSE_TIMEOUT, socket.close(1000, "")).await;
    }
}

fn scrub_secrets(text: &str, secrets: &BTreeSet<String>) -> String {
    let mut value = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            value = value.replace(secret, "***");
        }
    }
    safe_detail(&value, MAX_DETAIL_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_texts_and_terminal_statuses_match_transport_contract() {
        assert_eq!(
            error_for_status(401, "ignored", false).error.message,
            "ChatGPT rejected the sign-in; run `nexus login codex` and try again"
        );
        assert_eq!(error_for_status(404, "ignored", false).error.code, "live_unavailable");
        assert!(error_for_status(503, "busy", false).retryable);
        assert_eq!(
            error_for_status(410, "gone", true).error.message,
            "sideband upgrade rejected (410); the call is unavailable; not retrying: gone"
        );
    }

    #[test]
    fn location_and_fallback_ids_are_validated() {
        assert_eq!(
            parse_call_id(Some("/calls/call_1"), "https://example.test/calls", None).ok().as_deref(),
            Some("call_1")
        );
        assert_eq!(parse_call_id(None, "https://example.test/calls", Some("call-2")).ok().as_deref(), Some("call-2"));
        assert_eq!(
            parse_call_id(None, "https://example.test/calls", Some("bad/id")).err().map(|e| e.code),
            Some("live_no_call_id".into())
        );
    }

    #[test]
    fn detail_scrubs_bearers_and_limits_unicode_by_characters() {
        assert_eq!(safe_detail("  error\nBearer abc.def  ", 40), "error ***");
        assert_eq!(safe_detail("😀😀😀", 2), "😀😀");
    }

    #[tokio::test]
    async fn default_connector_preserves_http_refusal_status_from_a_local_server() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local port");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept connection");
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request).await;
            stream
                .write_all(b"HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .expect("write refusal");
        });
        let error = match DefaultSidebandConnector.connect(&format!("ws://{address}/call"), HeaderMap::new()).await {
            Ok(_) => panic!("HTTP refusal must not be treated as a successful connection"),
            Err(error) => error,
        };
        assert_eq!(error.status, Some(410));
        assert_eq!(error.error.code, "live_sideband");
        assert_eq!(error.error.message, "sideband upgrade rejected (410); the call is unavailable; not retrying");
        server.await.expect("server task");
    }
}

#[cfg(test)]
mod user_agent_tests {
    use super::*;

    #[tokio::test]
    async fn signalling_names_itself() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = listener.accept().unwrap().0;
            let mut head = Vec::new();
            let mut chunk = [0; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                head.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            String::from_utf8(head).unwrap()
        });
        let _ = signaling_client().get(url).send().await;
        assert!(server.join().unwrap().contains("user-agent: python-httpx/0.28.1\r\n"));
    }
}
