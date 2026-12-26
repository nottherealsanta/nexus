//! What the three HTTP adapters share: clients, header dicts, errors and the event generator.

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use futures::StreamExt;
use nx_types::{Event, EventStream, Phase, ProviderError};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::sse::{LineDecoder, SseParser};
use crate::util::head;

pub const ERROR_BODY_CHARS: usize = 4_000;
pub const CACHE_KEY_MAX: usize = 64;

/// Request headers in insertion order; setting an existing name replaces its value, as a dict does.
pub type Headers = Vec<(String, String)>;

pub fn set_header(headers: &mut Headers, name: &str, value: impl Into<String>) {
    match headers.iter_mut().find(|(k, _)| k == name) {
        Some(entry) => entry.1 = value.into(),
        None => headers.push((name.into(), value.into())),
    }
}

pub fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

pub fn redacted(headers: &Headers) -> Map<String, Value> {
    nx_types::redact_headers(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

pub(crate) fn response_headers(response: &reqwest::Response) -> Map<String, Value> {
    let mut joined: Headers = Vec::new();
    for (name, value) in response.headers() {
        let value: String = value.as_bytes().iter().map(|&b| char::from(b)).collect();
        match joined.iter_mut().find(|(k, _)| k == name.as_str()) {
            Some(entry) => {
                entry.1.push_str(", ");
                entry.1.push_str(&value);
            }
            None => joined.push((name.as_str().into(), value)),
        }
    }
    redacted(&joined)
}

/// What httpx sends for Python when no header names another. Sign-in hosts (GitHub, and those behind bot
/// filters) may refuse a request without one; a request's own `user-agent` replaces it.
pub const DEFAULT_USER_AGENT: &str = "python-httpx/0.28.1";

/// Redirects are never followed. `read` bounds each read, as httpx's `Timeout` does.
pub(crate) fn client(read: Duration, connect: Duration) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .connect_timeout(connect)
        .read_timeout(read)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

pub(crate) fn stream_client() -> Result<reqwest::Client, ProviderError> {
    client(Duration::from_secs(300), Duration::from_secs(15))
        .map_err(|_| ProviderError::new("could not create an HTTP client"))
}

/// The httpx exception class of a failure, and whether it is a `TransportError`.
pub fn error_kind(error: &reqwest::Error) -> (&'static str, bool) {
    if error.is_connect() {
        return (if error.is_timeout() { "ConnectTimeout" } else { "ConnectError" }, true);
    }
    if error.is_timeout() {
        return ("ReadTimeout", true);
    }
    let mut source = std::error::Error::source(error);
    let mut io = false;
    while let Some(cause) = source {
        let text = cause.to_string();
        if text.contains("connection closed") || text.contains("end of file") || text.contains("unexpected EOF") {
            return ("RemoteProtocolError", true);
        }
        io |= cause.is::<std::io::Error>();
        source = cause.source();
    }
    if io {
        ("ReadError", true)
    } else if error.is_builder() {
        ("LocalProtocolError", true)
    } else if error.is_decode() {
        ("DecodingError", false)
    } else {
        ("RemoteProtocolError", true)
    }
}

pub(crate) fn network_error(origin: &str, error: &reqwest::Error, phase: Phase) -> ProviderError {
    let (kind, transport) = error_kind(error);
    ProviderError {
        message: format!("{origin}: network error: {kind}"),
        phase,
        network_kind: transport.then(|| kind.to_string()),
        ..ProviderError::default()
    }
}

/// A bounded Retry-After value (seconds or HTTP date), or `None` when unusable.
pub fn retry_after_seconds(value: Option<&str>) -> Option<f64> {
    let text = value.filter(|v| !v.is_empty())?.trim();
    let seconds = match text.parse::<f64>() {
        Ok(seconds) => seconds,
        Err(_) => http_date(text)? - crate::util::now(),
    };
    seconds.is_finite().then(|| seconds.clamp(0.0, 3600.0))
}

/// `parsedate_to_datetime(text).timestamp()`.
pub(crate) fn http_date(text: &str) -> Option<f64> {
    let parsed = jiff::fmt::rfc2822::parse(text).ok()?;
    Some(parsed.timestamp().as_second() as f64)
}

pub(crate) fn retry_after(response: &reqwest::Response) -> Option<f64> {
    retry_after_seconds(response.headers().get("retry-after").and_then(|v| v.to_str().ok()))
}

/// The error for a status of 400 or more, with the start of the body.
pub(crate) async fn status_error(
    origin: &str,
    response: reqwest::Response,
) -> Result<ProviderError, ProviderError> {
    let status = response.status().as_u16();
    let wait = retry_after(&response);
    let raw = response.bytes().await.map_err(|e| network_error(origin, &e, Phase::Transport))?;
    Ok(ProviderError {
        message: format!("{origin}: HTTP {status}"),
        status: Some(status),
        body: Some(head(&String::from_utf8_lossy(&raw), ERROR_BODY_CHARS).to_string()),
        phase: Phase::Response,
        retry_after: wait,
        network_kind: None,
    })
}

/// The server-sent events of a response.
pub(crate) struct SseBody {
    response: reqwest::Response,
    decoder: LineDecoder,
    parser: SseParser,
    lines: VecDeque<String>,
    ended: bool,
}

pub(crate) enum SseError {
    Network(reqwest::Error),
    TooLarge(&'static str),
}

impl SseBody {
    pub(crate) fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            decoder: LineDecoder::default(),
            parser: SseParser::default(),
            lines: VecDeque::new(),
            ended: false,
        }
    }

    pub(crate) async fn next(&mut self) -> Result<Option<(String, String)>, SseError> {
        loop {
            while let Some(line) = self.lines.pop_front() {
                if let Some(event) = self.parser.line(&line).map_err(SseError::TooLarge)? {
                    return Ok(Some(event));
                }
            }
            if self.ended {
                return Ok(self.parser.finish());
            }
            match self.response.chunk().await.map_err(SseError::Network)? {
                Some(chunk) => self.decoder.feed(&chunk, &mut self.lines),
                None => {
                    self.ended = true;
                    self.decoder.finish(&mut self.lines);
                }
            }
        }
    }
}

/// Where a provider's generator puts its events.
#[derive(Clone)]
pub(crate) struct Sink(mpsc::Sender<Result<Event, ProviderError>>);

impl Sink {
    /// The receiver lives in the same stream as the producer, so a failed send cannot be observed.
    pub(crate) async fn put(&self, event: Event) {
        let _ = self.0.send(Ok(event)).await;
    }
}

/// An `EventStream` from an async function, pulled by the consumer: nothing is spawned, so dropping the
/// stream drops the request.
pub(crate) fn generate<F, Fut>(run: F) -> EventStream
where
    F: FnOnce(Sink) -> Fut,
    Fut: Future<Output = Result<(), ProviderError>> + Send + 'static,
{
    let (sender, mut receiver) = mpsc::channel(1);
    let producer = run(Sink(sender.clone()));
    let producer = async move {
        if let Err(error) = producer.await {
            let _ = sender.send(Err(error)).await;
        }
        None
    };
    let events = futures::stream::poll_fn(move |cx| receiver.poll_recv(cx));
    Box::pin(futures::stream::select(events, futures::stream::once(producer).filter_map(futures::future::ready)))
}
