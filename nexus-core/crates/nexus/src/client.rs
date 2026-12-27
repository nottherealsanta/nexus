//! A small HTTP client for the daemon's `/api/*` (`client.py`). The CLI uses it; other surfaces (TUI, NSH)
//! speak the same API from their own languages.
//!
//! `events()` yields the durable event stream. Each event carries `id` (the stored row id) and `cursor`
//! (`<log generation>:<id>`); pass the last one back as `cursor=` (sent as `Last-Event-ID`) to resume without
//! losing or duplicating an event. A cursor this log cannot serve raises `ResyncRequired` with the current
//! generation and head before any event is yielded; the caller reloads state and resumes from `head_cursor`.
//! `bus.overflow` is yielded as an ordinary event with `data.dropped_after`; reconnect from the last cursor you
//! applied.

use std::collections::VecDeque;
use std::time::Duration;

use nx_llm::sse::{LineDecoder, SseParser};
use serde_json::{Map, Value};

pub const RESYNC_CODES: [&str; 4] = ["invalid_cursor", "cursor_generation", "cursor_ahead", "history_unavailable"];

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub resync: bool,
    pub code: Option<String>,
    #[allow(dead_code)]
    pub generation: Option<String>,
    #[allow(dead_code)]
    pub head: Option<i64>,
    #[allow(dead_code)]
    pub head_cursor: Option<String>,
    #[allow(dead_code)]
    pub floor: Option<i64>,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
            resync: false,
            code: None,
            generation: None,
            head: None,
            head_cursor: None,
            floor: None,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

#[derive(Debug, Clone)]
pub enum CallError {
    Api(Box<ApiError>),
    /// A transport failure (`httpx.TransportError`).
    Transport(String),
    /// Anything else Python raises as a ValueError from decoding (`response.json()`).
    Other(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Api(e) => write!(f, "{e}"),
            CallError::Transport(m) | CallError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for CallError {}

fn json_error(status: u16, body: &str) -> ApiError {
    match nx_base::json::loads(body) {
        Ok(Value::Object(data)) => {
            let message = data
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| truncate_chars(body, 500));
            let code = data.get("code").and_then(Value::as_str).map(str::to_string);
            let resync = data.get("resync").and_then(Value::as_bool).unwrap_or(false)
                || code.as_deref().is_some_and(|c| RESYNC_CODES.contains(&c));
            let int = |key: &str| data.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));
            let string = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
            ApiError {
                status,
                message,
                resync,
                code,
                generation: string("generation"),
                head: int("head"),
                head_cursor: string("head_cursor"),
                floor: int("floor"),
            }
        }
        _ => ApiError::new(status, truncate_chars(body, 500)),
    }
}

pub fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn authorization_header(token: &str) -> String {
    format!("Bearer {token}")
}

/// `urllib.parse.urlencode` escaping (httpx query parameters encode spaces as `+`).
fn query_escape(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

pub fn encode_query(params: &[(String, String)]) -> String {
    params.iter().map(|(k, v)| format!("{}={}", query_escape(k), query_escape(v))).collect::<Vec<_>>().join("&")
}

#[derive(Clone)]
pub struct Client {
    pub url: String,
    pub token: String,
    http: reqwest::Client,
    stream_http: reqwest::Client,
    local_discovery: bool,
}

impl Client {
    pub fn new(url: &str, token: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let stream_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Client {
            url: url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http,
            stream_http,
            local_discovery: false,
        }
    }

    /// Find the daemon, starting it if needed. Blocks; call from `spawn_blocking` inside a tokio runtime.
    pub fn connect() -> Result<Client, crate::error::Error> {
        let found = crate::daemon::ensure()?;
        let url = found.get("url").and_then(Value::as_str).unwrap_or_default();
        let token = found.get("token").and_then(Value::as_str).unwrap_or("");
        let mut client = Client::new(url, token);
        client.local_discovery = true;
        Ok(client)
    }

    /// Only locally discovered clients may refresh daemon credentials on restart.
    async fn refresh_local_connection(&mut self) -> bool {
        if !self.local_discovery {
            return false;
        }
        let found = tokio::task::spawn_blocking(crate::daemon::discover).await.unwrap_or_default();
        let Some(found) = found else { return false };
        let token = found.get("token").and_then(Value::as_str).unwrap_or("").to_string();
        let url = found.get("url").and_then(Value::as_str).unwrap_or("").trim_end_matches('/').to_string();
        if self.url == url && self.token == token {
            return false;
        }
        self.url = url;
        self.token = token;
        true
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
        params: &[(String, String)],
    ) -> reqwest::RequestBuilder {
        let mut url = format!("{}{}", self.url, path);
        if !params.is_empty() {
            url.push('?');
            url.push_str(&encode_query(params));
        }
        let verb = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut builder = self.http.request(verb, url);
        if !self.token.is_empty() {
            builder = builder.header("authorization", authorization_header(&self.token));
        }
        if let Some(key) = idempotency_key {
            builder = builder.header("idempotency-key", key);
        }
        if let Some(body) = body {
            let bytes = nx_base::json::dumps(body);
            builder = builder.header("content-type", "application/json").body(bytes);
        }
        builder
    }

    /// One JSON API call. A keyed mutation is retried on a transport failure with the same key.
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
        params: &[(String, String)],
    ) -> Result<Value, CallError> {
        let attempts = if idempotency_key.is_some() { 3 } else { 1 };
        let mut last_error: Option<String> = None;
        let mut response = None;
        for attempt in 1..=attempts {
            let builder = self.request(method, path, body, idempotency_key, params);
            match builder.send().await {
                Ok(r) => {
                    response = Some(r);
                    break;
                }
                Err(e) => {
                    last_error = Some(format_transport(&e));
                    if attempt >= attempts {
                        return Err(CallError::Transport(last_error.unwrap_or_default()));
                    }
                    tokio::time::sleep(Duration::from_secs_f64(0.25 * attempt as f64)).await;
                }
            }
        }
        let Some(response) = response else {
            return Err(CallError::Transport(last_error.unwrap_or_default()));
        };
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(|e| CallError::Transport(format_transport(&e)))?;
        if status >= 400 {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            return Err(CallError::Api(Box::new(json_error(status, &text))));
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        match nx_base::json::loads(&String::from_utf8_lossy(&bytes)) {
            Ok(value) => Ok(value),
            Err(e) => Err(CallError::Other(format!("invalid JSON from Core: {e}"))),
        }
    }

    pub async fn get(&self, path: &str, params: &[(String, String)]) -> Result<Value, CallError> {
        self.call("GET", path, None, None, params).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, CallError> {
        self.call("POST", path, Some(body), None, &[]).await
    }

    pub async fn patch(&self, path: &str, body: &Value) -> Result<Value, CallError> {
        self.call("PATCH", path, Some(body), None, &[]).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value, CallError> {
        self.call("DELETE", path, None, None, &[]).await
    }

    /// A fresh key for one user action; reuse it for transport retries only.
    pub fn new_idempotency_key() -> String {
        nx_base::ids::token_hex(16)
    }

    /// Projects, sessions, running/waiting state and a watermark to resume after.
    pub async fn snapshot(&self, session_id: Option<&str>, message_limit: Option<i64>) -> Result<Value, CallError> {
        let mut params: Vec<(String, String)> = Vec::new();
        if let Some(sid) = session_id {
            params.push(("session".into(), sid.into()));
        }
        if let Some(limit) = message_limit {
            params.push(("message_limit".into(), limit.to_string()));
        }
        self.get("/api/snapshot", &params).await
    }

    /// Stream a response body; an HTTP error is raised before any bytes are used.
    pub async fn download(&self, path: &str, params: &[(String, String)]) -> Result<reqwest::Response, CallError> {
        let builder = self.request("GET", path, None, None, params);
        let response = builder.send().await.map_err(|e| CallError::Transport(format_transport(&e)))?;
        let status = response.status().as_u16();
        if status >= 400 {
            let body = response.text().await.unwrap_or_default();
            let message = match nx_base::json::loads(&body) {
                Ok(Value::Object(data)) => {
                    data.get("error").and_then(Value::as_str).map(str::to_string).unwrap_or(body)
                }
                _ => body,
            };
            return Err(CallError::Api(Box::new(ApiError::new(status, message))));
        }
        Ok(response)
    }

    /// Server-sent events as dicts; the first is `server.connected`.
    pub async fn events(&self, session_id: Option<&str>, cursor: Option<&str>) -> Result<EventStream, CallError> {
        let mut params: Vec<(String, String)> = Vec::new();
        if let Some(sid) = session_id {
            params.push(("session".into(), sid.into()));
        }
        let mut url = format!("{}/api/event", self.url);
        if !params.is_empty() {
            url.push('?');
            url.push_str(&encode_query(&params));
        }
        let mut builder = self.stream_http.get(url);
        if !self.token.is_empty() {
            builder = builder.header("authorization", authorization_header(&self.token));
        }
        if let Some(cursor) = cursor {
            builder = builder.header("last-event-id", cursor);
        }
        let response = builder.send().await.map_err(|e| CallError::Transport(format_transport(&e)))?;
        let status = response.status().as_u16();
        if status >= 400 {
            let body = response.text().await.unwrap_or_default();
            return Err(CallError::Api(Box::new(json_error(status, &body))));
        }
        Ok(EventStream::new(response))
    }
}

fn format_transport(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "timed out".to_string()
    } else if error.is_connect() {
        format!("connection failed: {error}")
    } else {
        error.to_string()
    }
}

pub struct EventStream {
    response: reqwest::Response,
    decoder: LineDecoder,
    parser: SseParser,
    lines: VecDeque<String>,
    events: VecDeque<Value>,
    done: bool,
}

impl EventStream {
    fn new(response: reqwest::Response) -> Self {
        EventStream {
            response,
            decoder: LineDecoder::default(),
            parser: SseParser::default(),
            lines: VecDeque::new(),
            events: VecDeque::new(),
            done: false,
        }
    }

    fn next_event(&mut self) -> Option<Value> {
        self.events.pop_front()
    }

    fn push_line(&mut self, line: &str) {
        if let Ok(Some((name, data))) = self.parser.line(line) {
            self.events.push_back(make_event(&name, &data));
        }
    }

    pub async fn next(&mut self) -> Result<Option<Value>, CallError> {
        loop {
            if let Some(event) = self.next_event() {
                return Ok(Some(event));
            }
            if let Some(line) = self.lines.pop_front() {
                self.push_line(&line);
                continue;
            }
            if self.done {
                return Ok(None);
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => {
                    self.decoder.feed(&chunk, &mut self.lines);
                    while let Some(line) = self.lines.pop_front() {
                        self.push_line(&line);
                    }
                }
                Ok(None) => {
                    self.done = true;
                    self.decoder.finish(&mut self.lines);
                    while let Some(line) = self.lines.pop_front() {
                        self.push_line(&line);
                    }
                    if let Some((name, data)) = self.parser.finish() {
                        self.events.push_back(make_event(&name, &data));
                    }
                }
                Err(error) => return Err(CallError::Transport(format_transport(&error))),
            }
        }
    }
}

fn make_event(name: &str, data: &str) -> Value {
    let parsed = nx_base::json::loads(data).unwrap_or(Value::Null);
    match parsed {
        Value::Object(map) => {
            if map.contains_key("type") {
                Value::Object(map)
            } else {
                let mut out = Map::new();
                out.insert("type".into(), Value::String(name.to_string()));
                for (k, v) in map {
                    out.insert(k, v);
                }
                Value::Object(out)
            }
        }
        other => other,
    }
}

/// `Client.watch`: a self-healing event stream that reconnects, deduplicates and resyncs explicitly.
pub struct Watch {
    client: Client,
    session_id: Option<String>,
    current: Option<String>,
    last_id: Option<i64>,
    failures: usize,
    backoff: Vec<f64>,
    stream: Option<EventStream>,
    pending: Option<Value>,
}

impl Watch {
    pub fn new(client: Client, session_id: Option<&str>, cursor: Option<&str>) -> Self {
        Watch {
            client,
            session_id: session_id.map(str::to_string),
            current: cursor.map(str::to_string),
            last_id: None,
            failures: 0,
            backoff: vec![0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 30.0],
            stream: None,
            pending: None,
        }
    }

    #[cfg(test)]
    pub fn with_backoff(mut self, backoff: Vec<f64>) -> Self {
        self.backoff = backoff;
        self
    }

    async fn handle_error(&mut self, error: CallError) -> Result<(), CallError> {
        match error {
            CallError::Api(exc) if exc.resync => {
                let mut deleted = false;
                let mut state = match self.client.snapshot(self.session_id.as_deref(), None).await {
                    Ok(state) => state,
                    Err(CallError::Api(snapshot_error))
                        if snapshot_error.status == 404 && self.session_id.is_some() =>
                    {
                        deleted = true;
                        let mut state = self.client.snapshot(None, None).await?;
                        set_key(&mut state, "selected", Value::Null);
                        let sid = self.session_id.clone().unwrap_or_default();
                        set_key(&mut state, "deleted_session", Value::String(sid));
                        state
                    }
                    Err(other) => return Err(other),
                };
                self.advance_from(Some(&state));
                let mut data = Map::new();
                data.insert("reason".into(), exc.code.map_or(Value::Null, Value::String));
                data.insert("message".into(), Value::String(exc.message.clone()));
                data.insert("snapshot".into(), std::mem::take(&mut state));
                let mut event = Map::new();
                event.insert("type".into(), Value::String("client.resync".into()));
                event.insert("id".into(), Value::Null);
                event.insert("data".into(), Value::Object(data));
                self.pending = Some(Value::Object(event));
                if deleted {
                    self.session_id = None;
                }
                self.failures = 0;
                Ok(())
            }
            CallError::Api(exc) if exc.status == 401 => {
                if self.client.refresh_local_connection().await {
                    return Ok(());
                }
                if self.failures >= self.backoff.len() {
                    return Err(CallError::Api(exc));
                }
                self.failures += 1;
                Ok(())
            }
            CallError::Api(exc) if exc.status == 404 && self.session_id.is_some() => {
                let mut state = self.client.snapshot(None, None).await?;
                set_key(&mut state, "selected", Value::Null);
                let sid = self.session_id.clone().unwrap_or_default();
                set_key(&mut state, "deleted_session", Value::String(sid));
                self.advance_from(Some(&state));
                let mut data = Map::new();
                data.insert("reason".into(), Value::String("session_deleted".into()));
                data.insert("message".into(), Value::String(exc.message.clone()));
                data.insert("snapshot".into(), state);
                let mut event = Map::new();
                event.insert("type".into(), Value::String("client.resync".into()));
                event.insert("id".into(), Value::Null);
                event.insert("data".into(), Value::Object(data));
                self.pending = Some(Value::Object(event));
                self.session_id = None;
                self.failures = 0;
                Ok(())
            }
            CallError::Api(exc) => {
                if self.failures >= self.backoff.len() {
                    return Err(CallError::Api(exc));
                }
                self.failures += 1;
                Ok(())
            }
            other @ (CallError::Transport(_) | CallError::Other(_)) => {
                if self.failures >= self.backoff.len() {
                    return Err(other);
                }
                self.failures += 1;
                Ok(())
            }
        }
    }

    fn advance_from(&mut self, state: Option<&Value>) {
        if let Some(state) = state {
            let cursor = state.pointer("/watermark/head_cursor").and_then(Value::as_str).map(str::to_string);
            if cursor.is_some() {
                self.current = cursor;
            }
            let head = state.pointer("/watermark/head").and_then(|v| {
                v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            });
            if let Some(head) = head {
                self.last_id = Some(head);
            }
        }
    }

    async fn backoff_sleep(&self) {
        if self.backoff.is_empty() {
            tokio::task::yield_now().await;
            return;
        }
        let index = self.failures.saturating_sub(1).min(self.backoff.len() - 1);
        tokio::time::sleep(Duration::from_secs_f64(self.backoff[index])).await;
    }

    /// The next event of the stream. Runs until the stream permanently fails.
    pub async fn next(&mut self) -> Result<Value, CallError> {
        loop {
            if let Some(event) = self.pending.take() {
                return Ok(event);
            }
            if self.stream.is_none() {
                match self.client.events(self.session_id.as_deref(), self.current.as_deref()).await {
                    Ok(stream) => self.stream = Some(stream),
                    Err(error) => {
                        self.handle_error(error).await?;
                        if self.pending.is_some() {
                            continue;
                        }
                        self.backoff_sleep().await;
                        continue;
                    }
                }
            }
            let next = match self.stream.as_mut() {
                Some(stream) => stream.next().await,
                None => Ok(None),
            };
            let event = match next {
                Ok(Some(event)) => event,
                Ok(None) => {
                    self.stream = None;
                    // The server ended the stream without an error frame: reconnect, but do not spin forever.
                    if self.failures >= self.backoff.len() {
                        return Err(CallError::Api(Box::new(ApiError::new(
                            0,
                            "the event stream ended repeatedly; resync required",
                        ))));
                    }
                    self.failures += 1;
                    self.backoff_sleep().await;
                    continue;
                }
                Err(error) => {
                    self.stream = None;
                    self.handle_error(error).await?;
                    if self.pending.is_some() {
                        continue;
                    }
                    self.backoff_sleep().await;
                    continue;
                }
            };
            let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "server.connected" {
                if self.last_id.is_none() {
                    let resumed = event.get("resumed_from").filter(|v| !v.is_null());
                    let head = resumed.cloned().unwrap_or_else(|| {
                        event.get("head").cloned().filter(|v| !v.is_null()).unwrap_or(Value::from(0))
                    });
                    self.last_id = as_i64(&head);
                }
                if self.current.is_none() {
                    self.current = event.get("head_cursor").and_then(Value::as_str).map(str::to_string);
                }
                return Ok(event);
            }
            if kind == "bus.overflow" {
                let mut exc = ApiError::new(409, "event subscriber overflowed");
                exc.resync = true;
                exc.code = Some("bus.overflow".into());
                self.stream = None;
                self.handle_error(CallError::Api(Box::new(exc))).await?;
                continue;
            }
            let event_id = event.get("id").filter(|v| !v.is_null()).and_then(as_i64);
            if let (Some(event_id), Some(last_id)) = (event_id, self.last_id)
                && event_id <= last_id
            {
                continue;
            }
            if let Some(event_id) = event_id {
                self.last_id = Some(event_id);
            }
            if let Some(cursor) = event.get("cursor").and_then(Value::as_str) {
                self.current = Some(cursor.to_string());
            }
            self.failures = 0;
            return Ok(event);
        }
    }
}

fn as_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().map(|f| f as i64)).or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

fn set_key(value: &mut Value, key: &str, new: Value) {
    if let Value::Object(map) = value {
        map.insert(key.to_string(), new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding_matches_urlencode() {
        assert_eq!(
            encode_query(&[("project".into(), "p 1".into()), ("archived".into(), "exclude".into())]),
            "project=p+1&archived=exclude"
        );
    }

    #[test]
    fn stream_errors_detect_resync() {
        let error = json_error(
            409,
            "{\"error\": \"cursor gone\", \"resync\": true, \"code\": \"cursor_generation\", \"generation\": \"g\", \"head\": 7, \"head_cursor\": \"g:7\", \"floor\": 2}",
        );
        assert!(error.resync);
        assert_eq!(error.status, 409);
        assert_eq!(error.message, "cursor gone");
        assert_eq!(error.code.as_deref(), Some("cursor_generation"));
        assert_eq!(error.head, Some(7));
        assert_eq!(error.head_cursor.as_deref(), Some("g:7"));
        assert_eq!(error.floor, Some(2));
        let plain = json_error(500, "oops");
        assert!(!plain.resync);
        assert_eq!(plain.message, "oops");
        let code_only = json_error(400, "{\"code\": \"history_unavailable\"}");
        assert!(code_only.resync);
    }

    #[test]
    fn events_get_their_type_from_the_sse_name() {
        let event = make_event("session.status", "{\"status\": \"busy\"}");
        assert_eq!(event["type"], "session.status");
        assert_eq!(event["status"], "busy");
        let typed = make_event("message", "{\"type\": \"message.added\", \"id\": 1}");
        assert_eq!(typed["type"], "message.added");
    }

    #[tokio::test]
    async fn watch_yields_connected_then_dedupes_and_resyncs() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut requests: Vec<(String, String)> = Vec::new();
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = text.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("").to_string();
                let last_id = text
                    .lines()
                    .find_map(|l| l.to_lowercase().strip_prefix("last-event-id:").map(|v| v.trim().to_string()))
                    .unwrap_or_default();
                requests.push((path.clone(), last_id.clone()));
                if path.starts_with("/api/event") {
                    if last_id.is_empty() {
                        let body = "event: server.connected\ndata: {\"type\": \"server.connected\", \"head\": 0, \"head_cursor\": \"g:0\"}\n\nevent: message.added\ndata: {\"id\": 1, \"cursor\": \"g:1\", \"type\": \"message.added\"}\n\nevent: message.added\ndata: {\"id\": 2, \"cursor\": \"g:2\", \"type\": \"message.added\"}\n\n";
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                        continue;
                    }
                    let body = "{\"error\": \"cursor ahead\", \"resync\": true, \"code\": \"cursor_ahead\"}";
                    let response = format!(
                        "HTTP/1.1 409 Conflict\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    continue;
                }
                if path.starts_with("/api/snapshot") {
                    let body = "{\"watermark\": {\"head\": 5, \"head_cursor\": \"g:5\"}, \"sessions\": []}";
                    let response =
                        format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            }
        });
        let client = Client::new(&format!("http://127.0.0.1:{port}"), "");
        let mut watch = Watch::new(client, Some("s1"), None).with_backoff(vec![0.0]);
        let connected = watch.next().await.unwrap();
        assert_eq!(connected["type"], "server.connected");
        let first = watch.next().await.unwrap();
        assert_eq!(first["id"], 1);
        let second = watch.next().await.unwrap();
        assert_eq!(second["id"], 2);
        // The stream ended; after its backoff the watch reconnects with the last cursor, gets a resync
        // error, fetches a snapshot and yields client.resync.
        let next = watch.next().await.unwrap();
        assert_eq!(next["type"], "client.resync");
        assert_eq!(next["data"]["reason"], "cursor_ahead");
        assert_eq!(next["data"]["snapshot"]["watermark"]["head"], 5);
        server.abort();
    }
}
