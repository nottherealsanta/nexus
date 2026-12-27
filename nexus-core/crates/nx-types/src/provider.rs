//! The provider trait (`llmhub/__init__.py`).

use std::pin::Pin;

use futures::Stream;
use serde_json::{Map, Value};

use crate::{Event, ProviderError, Request};

/// Ends after `Event::Done` or the first error. Dropping it closes the connection.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, ProviderError>> + Send + 'static>>;

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;

    /// The JSON this provider would send.
    fn body(&self, request: &Request) -> Result<Value, ProviderError>;

    /// As `body`, but providers can release history as they translate it to the wire format.
    fn body_owned(&self, request: Request) -> Result<Value, ProviderError> {
        self.body(&request)
    }

    fn stream(&self, request: Request) -> EventStream;

    /// The request as a zero-output prompt-cache refresh and the retention to schedule it with; `None`
    /// when a prewarm is impossible or pointless (only the Anthropic adapter has one).
    fn cache_refresh(&self, _request: &Request) -> Option<(Request, String)> {
        None
    }
}

const REDACTED_HEADERS: [&str; 7] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "chatgpt-account-id",
    "x-openai-internal-codex-residency",
    "x-api-key",
];

/// Credential headers replaced by `***`.
pub fn redact_headers<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Map<String, Value> {
    headers
        .into_iter()
        .map(|(k, v)| {
            let value = if REDACTED_HEADERS.contains(&k.to_lowercase().as_str()) { "***" } else { v };
            (k.to_string(), value.into())
        })
        .collect()
}
