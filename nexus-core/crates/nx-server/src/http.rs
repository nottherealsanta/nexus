//! HTTP request and response types the routes use, matching what Starlette and the JSON encoders in
//! `server.py` put on the wire.

use std::net::IpAddr;
use std::pin::Pin;

use bytes::Bytes;
use futures::Stream;
use nx_types::CoreError;
use serde_json::{Map, Value};

/// Request body: already read (tests, `App::handle`) or still coming from the socket (the axum server).
pub enum BodySource {
    Bytes(Vec<u8>),
    Incoming(axum::body::Body),
}

impl std::fmt::Debug for BodySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "Bytes({})", bytes.len()),
            Self::Incoming(_) => write!(f, "Incoming"),
        }
    }
}

#[derive(Debug)]
pub struct HttpRequest {
    pub method: String,
    /// Percent-decoded path, as Starlette's `scope["path"]`.
    pub path: String,
    pub query_string: String,
    /// Lowercase header names in arrival order; values are latin-1 decoded.
    pub headers: Vec<(String, String)>,
    pub body: BodySource,
    pub peer: Option<IpAddr>,
}

impl HttpRequest {
    pub fn new(method: &str, target: &str) -> Self {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Self {
            method: method.to_ascii_uppercase(),
            path: percent_decode(path, false),
            query_string: query.to_owned(),
            headers: Vec::new(),
            body: BodySource::Bytes(Vec::new()),
            peer: Some(IpAddr::from([127, 0, 0, 1])),
        }
    }

    pub fn header(method: &str, target: &str, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        let mut request = Self::new(method, target);
        request.headers = headers.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        request.body = BodySource::Bytes(body);
        request
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = BodySource::Bytes(body);
        self
    }

    pub fn query(&self) -> Query {
        Query::parse(&self.query_string)
    }

    pub fn get_header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
/// Starlette `QueryParams`, backed by `urllib.parse.parse_qsl(..., keep_blank_values=True)`.
pub struct Query(pub Vec<(String, String)>);

impl Query {
    pub fn parse(raw: &str) -> Self {
        let mut out = Vec::new();
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            out.push((percent_decode(name, true), percent_decode(value, true)));
        }
        Self(out)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(k, _)| k == name)
    }

    pub fn get_or_empty(&self, name: &str) -> &str {
        self.get(name).unwrap_or("")
    }

    pub fn multi_items(&self) -> &[(String, String)] {
        &self.0
    }
}

/// `urllib.parse.unquote`: `%XX` bytes decoded, bad escapes kept; `plus` also turns `+` into a space.
pub fn percent_decode(text: &str, plus: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(a), Some(b)) => {
                    out.push((a << 4) | b);
                    i += 3;
                }
                _ => {
                    out.push(bytes[i]);
                    i += 1;
                }
            },
            b'+' if plus => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

pub enum Body {
    Bytes(Vec<u8>),
    Stream(ByteStream),
}

impl Body {
    pub fn is_stream(&self) -> bool {
        matches!(self, Self::Stream(_))
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Stream(_) => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "Bytes({})", bytes.len()),
            Self::Stream(_) => write!(f, "Stream"),
        }
    }
}

/// A response before the gzip middleware sees it. Header names are lowercase in wire order.
#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

pub const CHARSET: &str = "utf-8";

/// `starlette.responses.Response`: headers given first, then `content-length`, then `content-type`.
pub fn response(status: u16, body: Vec<u8>, media_type: Option<&str>, headers: Vec<(&str, String)>) -> HttpResponse {
    let mut out: Vec<(String, String)> = headers.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
    let has = |out: &[(String, String)], name: &str| out.iter().any(|(k, _)| k == name);
    if !(status < 200 || status == 204 || status == 304) && !has(&out, "content-length") {
        out.push(("content-length".into(), body.len().to_string()));
    }
    if let Some(media_type) = media_type.filter(|_| !has(&out, "content-type")) {
        let content_type = if media_type.starts_with("text/") && !media_type.to_ascii_lowercase().contains("charset=") {
            format!("{media_type}; charset={CHARSET}")
        } else {
            media_type.to_owned()
        };
        out.push(("content-type".into(), content_type));
    }
    HttpResponse { status, headers: out, body: Body::Bytes(body) }
}

/// A streaming response: no content-length, media type added like `StreamingResponse`.
pub fn stream_response(
    status: u16,
    body: ByteStream,
    media_type: Option<&str>,
    headers: Vec<(&str, String)>,
) -> HttpResponse {
    let mut out: Vec<(String, String)> = headers.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
    if let Some(media_type) = media_type.filter(|_| !out.iter().any(|(k, _)| k == "content-type")) {
        let content_type = if media_type.starts_with("text/") && !media_type.to_ascii_lowercase().contains("charset=") {
            format!("{media_type}; charset={CHARSET}")
        } else {
            media_type.to_owned()
        };
        out.push(("content-type".into(), content_type));
    }
    HttpResponse { status, headers: out, body: Body::Stream(body) }
}

impl HttpResponse {
    pub fn response(status: u16, body: Vec<u8>, media_type: Option<&str>, headers: Vec<(&str, String)>) -> Self {
        response(status, body, media_type, headers)
    }

    /// `jsonenc.JSONResponse`: `nx_base::json::dumps` bytes, `application/json`.
    pub fn json(status: u16, value: &Value) -> Self {
        response(status, nx_base::json::dumps(value), Some("application/json"), Vec::new())
    }

    /// `json` for an answer that can be large: the value is freed while it is written.
    pub fn json_owned(status: u16, value: Value) -> Self {
        response(status, nx_base::json::dumps_owned(value), Some("application/json"), Vec::new())
    }

    pub fn json_with(status: u16, value: &Value, headers: Vec<(&str, String)>) -> Self {
        response(status, nx_base::json::dumps(value), Some("application/json"), headers)
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::json(status, &serde_json::json!({"error": message}))
    }

    pub fn plain(status: u16, text: &str) -> Self {
        response(status, text.as_bytes().to_vec(), Some("text/plain"), Vec::new())
    }

    pub fn html(text: String, headers: Vec<(&str, String)>) -> Self {
        response(200, text.into_bytes(), Some("text/html"), headers)
    }

    pub fn empty(status: u16) -> Self {
        response(status, Vec::new(), None, Vec::new())
    }

    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        let name = name.to_ascii_lowercase();
        if let Some(slot) = self.headers.iter_mut().find(|(k, _)| *k == name) {
            slot.1 = value.into();
        } else {
            self.headers.push((name, value.into()));
        }
    }

    pub fn add_header(&mut self, name: &str, value: impl Into<String>) {
        self.headers.push((name.to_ascii_lowercase(), value.into()));
    }

    pub fn get_header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn remove_header(&mut self, name: &str) {
        self.headers.retain(|(k, _)| k != name);
    }

    pub fn body_bytes(&self) -> Option<&[u8]> {
        match &self.body {
            Body::Bytes(bytes) => Some(bytes),
            Body::Stream(_) => None,
        }
    }

    pub fn into_axum(self) -> axum::response::Response {
        let mut builder = axum::response::Response::builder().status(self.status);
        for (name, value) in &self.headers {
            if let (Ok(name), Ok(value)) =
                (axum::http::HeaderName::from_bytes(name.as_bytes()), axum::http::HeaderValue::from_str(value))
            {
                builder = builder.header(name, value);
            }
        }
        let body = match self.body {
            Body::Bytes(bytes) => axum::body::Body::from(bytes),
            Body::Stream(stream) => axum::body::Body::from_stream(stream),
        };
        builder.body(body).unwrap_or_else(|_| {
            axum::response::Response::builder()
                .status(500)
                .body(axum::body::Body::from("Internal Server Error"))
                .unwrap_or_default()
        })
    }
}

/// A `CoreError` as the route wrapper answers it: status, envelope, and the cursor header.
pub fn error_response(error: &CoreError) -> HttpResponse {
    let envelope = error.envelope();
    if let CoreError::Cursor { .. } = error
        && let Some(generation) = envelope.get("generation").and_then(Value::as_str)
    {
        // `JSONResponse(payload, status_code=..., headers={"x-nexus-log-generation": ...})`
        return HttpResponse::json_with(
            error.status(),
            &envelope,
            vec![("x-nexus-log-generation", generation.to_owned())],
        );
    }
    HttpResponse::json(error.status(), &envelope)
}

/// The body a route reads with `server._body`: empty is `{}`, otherwise a JSON object.
pub fn json_object(raw: &[u8]) -> Result<Map<String, Value>, CoreError> {
    if raw.is_empty() {
        return Ok(Map::new());
    }
    let text = match std::str::from_utf8(raw) {
        Ok(text) => text,
        Err(error) => return Err(CoreError::Invalid(error.to_string())),
    };
    let value = nx_base::json::loads(text).map_err(|error| CoreError::Invalid(py_json_error(text, &error)))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(CoreError::Invalid("request body must be a JSON object".into())),
    }
}

/// Python's `json.JSONDecodeError` text for the first syntax error serde_json reports.
pub fn py_json_error(text: &str, error: &serde_json::Error) -> String {
    let message = error.to_string();
    let head = message.split(" at line ").next().unwrap_or("expected value");
    let (mut line, mut column) = (error.line(), error.column());
    let mut char_index = {
        let lines: Vec<&str> = text.split('\n').collect();
        let prev: usize = lines.iter().take(line.saturating_sub(1)).map(|l| l.chars().count() + 1).sum();
        prev + column.saturating_sub(1)
    };
    if head.contains("EOF") {
        // Python reports end-of-input at the end of the text.
        char_index = text.chars().count();
        let before = &text[..text.char_indices().nth(char_index).map_or(text.len(), |(index, _)| index)];
        let lines: Vec<&str> = before.split('\n').collect();
        line = lines.len().max(1);
        column = lines.last().map_or(1, |l| l.chars().count() + 1);
    }
    let trimmed = text.trim_end();
    let prefix = if head.contains("EOF") {
        match trimmed.chars().last() {
            Some(':') => "Expecting value",
            Some('{') | Some(',') => "Expecting property name enclosed in double quotes",
            Some('[') => "Expecting value",
            _ => "Expecting ',' delimiter",
        }
    } else if head.starts_with("expected value") || head.starts_with("expected ident") {
        "Expecting value"
    } else if head.starts_with("key must be a string") {
        "Expecting property name enclosed in double quotes"
    } else if head.starts_with("expected `:`") {
        "Expecting ':' delimiter"
    } else if head.starts_with("expected `,`") {
        "Expecting ',' delimiter"
    } else if head.starts_with("trailing characters") || head.starts_with("trailing comma") {
        "Extra data"
    } else if head.starts_with("invalid escape") || head.starts_with("control character") {
        "Invalid control character"
    } else {
        "Expecting value"
    };
    format!("{prefix}: line {line} column {column} (char {char_index})")
}

/// Integer text of a JSON value or a Python `int()`-able string (used for revisions and query numbers).
pub fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}
