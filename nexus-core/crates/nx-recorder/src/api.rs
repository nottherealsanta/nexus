//! Transport-independent logic of the recorder HTTP API (plan 54, B3).
//!
//! Every handler validates cheaply before running the synchronous [`crate::service::RecorderService`] on
//! the recorder host's worker. This module holds that validation, body limits, error mapping, streaming
//! chunk reads, WAV peaks, transcript status/page reads and exports; the routes themselves live in
//! `nx-server`.
//!
//! Transport rules enforced here:
//!
//! * JSON bodies are capped at 4 KiB and must be `application/json`. Chunk bodies must be
//!   `application/octet-stream`, are capped at `MAX_CHUNK_BYTES` by Content-Length *and* by a streaming
//!   read, and at most `RECORDER_MAX_INFLIGHT_BODIES` are buffered at once.
//! * A WAV download is only produced for a recording whose capture has stopped.
//! * Raw lease tokens, recovery capabilities and stream ids never appear in a response body or error
//!   detail here.

use std::collections::HashMap;
use std::sync::Mutex;

use futures::Stream;
use nx_base::json::{PyOptions, loads, py_dumps};
use serde_json::{Map, Value, json};

use crate::error::RecorderError;
use crate::scheduler::RetryScope;
use crate::service::{MAX_SEGMENT_ID, MIN_RECOVERY_LENGTH};
use crate::store::{MAX_CHUNK_BYTES, MAX_SEQUENCE, RecorderStore, WavStream};
use crate::transcript::Transcript;
use crate::transcript_log::{MAX_PAGE_LIMIT, TranscriptLog};

pub const MAX_RECORDER_JSON: usize = 4096;
pub const RECORDER_MAX_INFLIGHT_BODIES: usize = 4;
pub const MAX_LEASE_HEADER: usize = 512;
pub const MAX_RECOVERY_HEADER: usize = 512;
pub const MAX_STREAM_HEADER: usize = 128;
pub const MAX_CLIENT_HEADER: usize = 128;
pub const MAX_LIST_LIMIT: u64 = 50;
pub const TRANSCRIPT_EXPORT_PAGE: u64 = MAX_PAGE_LIMIT;
pub const MAX_RETRY_SCOPE: usize = 100;
/// Concurrent exports pinning one recording's transcript against deletion.
pub const MAX_TRANSCRIPT_EXPORTS: usize = 4;
/// Total bounded wait for one later transcript page.
pub const EXPORT_PAGE_RETRY_SECONDS: f64 = 10.0;
pub const EXPORT_PAGE_RETRY_MIN_SLEEP: f64 = 0.05;
pub const EXPORT_PAGE_RETRY_MAX_SLEEP: f64 = 1.0;
pub const RETRYABLE_EXPORT_CODES: [&str; 2] = ["recorder_backpressure", "recorder_background_full"];
pub const TITLE_POLL_SECONDS: f64 = 2.0;
pub const TITLE_WAIT_SECONDS: f64 = 1800.0;
pub const TITLE_MAX_PAGES: usize = 20;
const DETAIL_KEYS: [&str; 7] =
    ["durable_offset", "final_sample_count", "sequence", "chunks", "durable_bytes", "start", "next_sequence"];

/// A recorder route rejection with the HTTP status, stable code and optional headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub headers: HashMap<String, String>,
}

impl HttpError {
    pub fn new(status: u16, code: &str, message: &str) -> Self {
        Self { status, code: code.to_owned(), message: message.to_owned(), headers: HashMap::new() }
    }
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.to_owned(), value.to_owned());
        self
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

/// The JSON error response for one recorder failure.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorResponse {
    pub status: u16,
    pub body: Value,
    pub headers: HashMap<String, String>,
}

/// A loop-local counter bounding buffered chunk bodies.
#[derive(Debug, Default)]
pub struct Inflight {
    limit: usize,
    used: Mutex<usize>,
}

/// A buffered chunk body with its slot; dropping it after the commit finishes frees the slot.
#[derive(Debug)]
pub struct ChunkBody {
    pub data: Vec<u8>,
    inflight: std::sync::Arc<Inflight>,
}

impl Drop for ChunkBody {
    fn drop(&mut self) {
        self.inflight.release();
    }
}

impl Inflight {
    pub fn new(limit: usize) -> Self {
        Self { limit, used: Mutex::new(0) }
    }
    fn acquire(&self) -> bool {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        if *used >= self.limit {
            return false;
        }
        *used += 1;
        true
    }
    fn release(&self) {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        *used = used.saturating_sub(1);
    }
    pub fn in_use(&self) -> usize {
        *self.used.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Read pins: a transcript export must finish before its recording can be deleted. Bounded per recording;
/// released by the response on completion, error or client disconnect.
#[derive(Debug, Default)]
pub struct ExportPins {
    limit: usize,
    active: Mutex<HashMap<String, usize>>,
}

impl ExportPins {
    pub fn new(limit: usize) -> Self {
        Self { limit, active: Mutex::default() }
    }
    pub fn acquire(&self, recording_id: &str) -> bool {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let count = active.get(recording_id).copied().unwrap_or(0);
        if count >= self.limit {
            return false;
        }
        active.insert(recording_id.to_owned(), count + 1);
        true
    }
    pub fn release(&self, recording_id: &str) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        match active.get(recording_id).copied().unwrap_or(0) {
            count if count <= 1 => {
                active.remove(recording_id);
            }
            count => {
                active.insert(recording_id.to_owned(), count - 1);
            }
        }
    }
    pub fn active(&self, recording_id: &str) -> bool {
        self.active.lock().unwrap_or_else(|e| e.into_inner()).contains_key(recording_id)
    }
}

pub fn cache_headers() -> HashMap<String, String> {
    HashMap::from([("cache-control".to_owned(), "no-store".to_owned())])
}

/// Only integer progress fields; never a hash, token, stream id or free text from the store.
pub fn details(error: &RecorderError) -> Map<String, Value> {
    error
        .details
        .iter()
        .filter(|(key, value)| DETAIL_KEYS.contains(&key.as_str()) && value.as_i64().is_some())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn with_details(body: Value, error: &RecorderError) -> Value {
    let mut map = body.as_object().cloned().unwrap_or_default();
    map.extend(details(error));
    Value::Object(map)
}

/// Map a recorder/service/storage failure to the documented JSON error.
pub fn error_response(error: &RecorderError) -> ErrorResponse {
    if let Some(status) = error.status {
        let body = with_details(json!({"error": error.message, "code": error.code}), error);
        return ErrorResponse { status, body, headers: HashMap::new() };
    }
    match error.kind {
        crate::ErrorKind::NotFound => ErrorResponse {
            status: 404,
            body: json!({"error": error.message, "code": error.code}),
            headers: HashMap::new(),
        },
        crate::ErrorKind::Corrupt => ErrorResponse {
            status: 409,
            body: with_details(
                json!({"error": error.message,
                       "code": if error.code.is_empty() { "recording_corrupt".to_owned() } else { error.code.clone() }}),
                error,
            ),
            headers: HashMap::new(),
        },
        crate::ErrorKind::Security => {
            // The recording id would be the only useful context, and this layer does not log it either.
            tracing::warn!("recorder storage security check failed");
            ErrorResponse {
                status: 500,
                body: json!({"error": "the recording storage is not private", "code": "recording_insecure"}),
                headers: HashMap::new(),
            }
        }
        crate::ErrorKind::Conflict => ErrorResponse {
            status: 409,
            body: with_details(json!({"error": error.message, "code": error.code}), error),
            headers: HashMap::new(),
        },
        crate::ErrorKind::Invalid => ErrorResponse {
            status: 400,
            body: json!({"error": error.message, "code": error.code}),
            headers: HashMap::new(),
        },
        _ => {
            tracing::warn!("recorder request failed ({:?})", error.kind);
            let code = if error.code.is_empty() { "recorder_error" } else { &error.code };
            ErrorResponse {
                status: 500,
                body: json!({"error": "the recorder request failed", "code": code}),
                headers: HashMap::new(),
            }
        }
    }
}

pub fn http_error_response(error: &HttpError) -> ErrorResponse {
    ErrorResponse {
        status: error.status,
        body: json!({"error": error.message, "code": error.code}),
        headers: error.headers.clone(),
    }
}

fn media_type(content_type: Option<&str>) -> String {
    content_type.unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

fn content_length(raw: Option<&str>) -> Result<u64, HttpError> {
    let Some(raw) = raw else {
        return Err(HttpError::new(411, "length_required", "Content-Length is required"));
    };
    raw.parse::<i64>()
        .map_err(|_| HttpError::new(411, "length_required", "Content-Length must be an integer"))
        .and_then(|value| {
            u64::try_from(value)
                .map_err(|_| HttpError::new(411, "length_required", "Content-Length must not be negative"))
        })
}

/// Read a bounded JSON object body (at most 4 KiB, `application/json`).
pub async fn bounded_json<S>(
    content_type: Option<&str>,
    length: Option<&str>,
    stream: S,
) -> Result<Map<String, Value>, HttpError>
where
    S: Stream<Item = Vec<u8>>,
{
    if media_type(content_type) != "application/json" {
        return Err(HttpError::new(415, "unsupported_media_type", "recorder JSON requests must be application/json"));
    }
    if let Some(raw) = length {
        let parsed =
            raw.parse::<i64>().map_err(|_| HttpError::new(400, "bad_request", "Content-Length must be an integer"))?;
        if parsed < 0 {
            return Err(HttpError::new(400, "bad_request", "Content-Length must not be negative"));
        }
        if parsed as usize > MAX_RECORDER_JSON {
            return Err(HttpError::new(413, "request_too_large", "recorder request body is too large"));
        }
    }
    let mut raw = Vec::new();
    let mut stream = std::pin::pin!(stream);
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        raw.extend_from_slice(&chunk);
        if raw.len() > MAX_RECORDER_JSON {
            return Err(HttpError::new(413, "request_too_large", "recorder request body is too large"));
        }
    }
    if raw.is_empty() {
        return Ok(Map::new());
    }
    let text =
        String::from_utf8(raw).map_err(|_| HttpError::new(400, "invalid_json", "request body must be valid JSON"))?;
    let value = loads(&text).map_err(|_| HttpError::new(400, "invalid_json", "request body must be valid JSON"))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(HttpError::new(400, "invalid_json", "request body must be a JSON object")),
    }
}

/// `_optional_json`: an absent body is `{}`.
pub async fn optional_json<S>(
    content_type: Option<&str>,
    length: Option<&str>,
    stream: S,
) -> Result<Map<String, Value>, HttpError>
where
    S: Stream<Item = Vec<u8>>,
{
    if content_type.is_none_or(str::is_empty) && length.is_none_or(|l| l.is_empty() || l == "0") {
        return Ok(Map::new());
    }
    bounded_json(content_type, length, stream).await
}

/// Read one bounded chunk body. The returned [`ChunkBody`] owns its inflight budget until dropped, so the
/// route keeps it across `host.call` and at most `RECORDER_MAX_INFLIGHT_BODIES` commits are in flight.
pub async fn bounded_chunk<S>(
    content_type: Option<&str>,
    length: Option<&str>,
    stream: S,
    inflight: std::sync::Arc<Inflight>,
) -> Result<ChunkBody, HttpError>
where
    S: Stream<Item = Vec<u8>>,
{
    if media_type(content_type) != "application/octet-stream" {
        return Err(HttpError::new(415, "unsupported_media_type", "chunk bodies must be application/octet-stream"));
    }
    let length = content_length(length)?;
    if length > MAX_CHUNK_BYTES as u64 {
        return Err(HttpError::new(413, "chunk_too_large", &format!("chunk body exceeds {MAX_CHUNK_BYTES} bytes")));
    }
    if !inflight.acquire() {
        return Err(HttpError::new(503, "recorder_backpressure", "too many chunks are being received; retry shortly")
            .with_header("retry-after", "1"));
    }
    let mut data = Vec::new();
    let mut stream = std::pin::pin!(stream);
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        if data.len() + chunk.len() > MAX_CHUNK_BYTES {
            inflight.release();
            return Err(HttpError::new(413, "chunk_too_large", &format!("chunk body exceeds {MAX_CHUNK_BYTES} bytes")));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(ChunkBody { data, inflight })
}

pub fn recording_id(value: &str) -> Result<String, HttpError> {
    if crate::fsx::is_hex(value, 32) {
        Ok(value.to_owned())
    } else {
        Err(HttpError::new(400, "bad_request", "recording id must be 32 lowercase hex characters"))
    }
}

pub fn sequence(value: &str) -> Result<u64, HttpError> {
    let valid = (1..=9).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit());
    if !valid {
        return Err(HttpError::new(400, "bad_request", "chunk sequence must be a decimal integer"));
    }
    let sequence: u64 =
        value.parse().map_err(|_| HttpError::new(400, "bad_request", "chunk sequence must be a decimal integer"))?;
    if sequence > MAX_SEQUENCE {
        return Err(HttpError::new(400, "bad_request", "chunk sequence is out of range"));
    }
    Ok(sequence)
}

fn header<'a>(headers: &'a HashMap<String, String>, name: &str, required: bool) -> Result<Option<&'a str>, HttpError> {
    match headers.get(name).map(String::as_str) {
        None | Some("") => {
            if required {
                Err(HttpError::new(400, "bad_request", &format!("{name} is required")))
            } else {
                Ok(None)
            }
        }
        Some(value) => Ok(Some(value)),
    }
}

pub fn lease(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    match header(headers, "x-recorder-lease", false)? {
        Some(value) if value.len() <= MAX_LEASE_HEADER => Ok(value.to_owned()),
        _ => Err(HttpError::new(403, "invalid_lease", "the capture lease is missing or invalid")),
    }
}

pub fn recovery(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    match header(headers, "x-recorder-recovery", false)? {
        Some(value) if value.len() <= MAX_RECOVERY_HEADER => Ok(value.to_owned()),
        _ => Err(HttpError::new(403, "invalid_lease", "the recovery token is missing or invalid")),
    }
}

/// The client-owned recovery capability required by create; never echoed or logged.
pub fn create_recovery(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    let value = headers.get("x-recorder-recovery").map(String::as_str);
    let valid = value.is_some_and(|v| {
        v.len() >= MIN_RECOVERY_LENGTH
            && v.len() <= MAX_RECOVERY_HEADER
            && v.bytes().all(|b| (0x21..=0x7e).contains(&b))
    });
    if !valid {
        return Err(HttpError::new(
            400,
            "recovery_required",
            &format!(
                "X-Recorder-Recovery must be {MIN_RECOVERY_LENGTH}-{MAX_RECOVERY_HEADER} printable ASCII characters"
            ),
        ));
    }
    Ok(value.unwrap_or_default().to_owned())
}

pub fn stream_header(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    let value = header(headers, "x-recorder-stream", false)?.unwrap_or("");
    if value.len() > MAX_STREAM_HEADER {
        return Err(HttpError::new(400, "bad_request", "X-Recorder-Stream is too long"));
    }
    Ok(value.to_owned())
}

pub fn client_header(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    let value = header(headers, "x-recorder-client", false)?.unwrap_or("");
    if value.len() > MAX_CLIENT_HEADER {
        return Err(HttpError::new(400, "bad_request", "X-Recorder-Client is too long"));
    }
    Ok(value.to_owned())
}

pub fn text_field(
    data: &Map<String, Value>,
    name: &str,
    required: bool,
    limit: usize,
) -> Result<Option<String>, HttpError> {
    match data.get(name) {
        None | Some(Value::Null) => {
            if required {
                Err(HttpError::new(400, "bad_request", &format!("{name} is required")))
            } else {
                Ok(None)
            }
        }
        Some(Value::String(value)) if value.is_empty() => {
            if required {
                Err(HttpError::new(400, "bad_request", &format!("{name} is required")))
            } else {
                Ok(None)
            }
        }
        Some(Value::String(value)) if value.chars().count() <= limit => Ok(Some(value.clone())),
        Some(_) => {
            Err(HttpError::new(400, "bad_request", &format!("{name} must be a string of at most {limit} characters")))
        }
    }
}

pub fn int_field(data: &Map<String, Value>, name: &str) -> Result<Option<u64>, HttpError> {
    match data.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| HttpError::new(400, "bad_request", &format!("{name} must be a non-negative integer"))),
    }
}

pub fn sample_start(headers: &HashMap<String, String>) -> Result<u64, HttpError> {
    let raw = header(headers, "x-sample-start", false)?;
    match raw {
        Some(raw) if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) => raw
            .parse::<u64>()
            .map_err(|_| HttpError::new(400, "bad_request", "X-Sample-Start must be a non-negative integer")),
        _ => Err(HttpError::new(400, "bad_request", "X-Sample-Start must be a non-negative integer")),
    }
}

pub fn sha(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    let value = header(headers, "x-content-sha256", false)?.unwrap_or("");
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpError::new(400, "bad_request", "X-Content-SHA256 must be 64 hex characters"));
    }
    Ok(value.to_owned())
}

pub fn idempotency_key(headers: &HashMap<String, String>) -> Result<String, HttpError> {
    let Some(key) = headers.get("idempotency-key").map(String::as_str).filter(|k| !k.is_empty()) else {
        return Err(HttpError::new(
            400,
            "idempotency_key_required",
            "Idempotency-Key is required to start a recording",
        ));
    };
    let valid = (1..=128).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if !valid {
        return Err(HttpError::new(
            400,
            "bad_request",
            "Idempotency-Key must be 1-128 characters from A-Z, a-z, 0-9, '.', '_', ':' or '-'",
        ));
    }
    Ok(key.to_owned())
}

pub fn query_int(raw: Option<&str>, name: &str, default: i64, minimum: i64, maximum: i64) -> Result<i64, HttpError> {
    let Some(raw) = raw else { return Ok(default) };
    let negative = minimum < 0 && raw.starts_with('-') && raw.len() > 1 && raw[1..].bytes().all(|b| b.is_ascii_digit());
    let unsigned = !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit());
    if !(unsigned || negative) {
        return Err(HttpError::new(
            400,
            "bad_request",
            &format!("{name} must be an integer between {minimum} and {maximum}"),
        ));
    }
    let value: i64 = raw.parse().map_err(|_| {
        HttpError::new(400, "bad_request", &format!("{name} must be an integer between {minimum} and {maximum}"))
    })?;
    if !(minimum..=maximum).contains(&value) {
        return Err(HttpError::new(
            400,
            "bad_request",
            &format!("{name} must be an integer between {minimum} and {maximum}"),
        ));
    }
    Ok(value)
}

pub fn list_limit(raw: Option<&str>) -> Result<usize, HttpError> {
    let Some(raw) = raw else { return Ok(MAX_LIST_LIMIT as usize) };
    let valid = !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit());
    let value = if valid { raw.parse::<u64>().ok() } else { None };
    match value {
        Some(v) if (1..=MAX_LIST_LIMIT).contains(&v) => Ok(v as usize),
        _ => Err(HttpError::new(400, "bad_request", "limit must be an integer between 1 and 50")),
    }
}

/// `_scope`: `null`/absent means `failed`.
pub fn scope(value: Option<&Value>) -> Result<RetryScope, HttpError> {
    let bad = || HttpError::new(400, "bad_request", "scope must be 'failed', 'all' or a list of segment ids");
    match value {
        None | Some(Value::Null) => Ok(RetryScope::Failed),
        Some(Value::String(text)) if text == "failed" => Ok(RetryScope::Failed),
        Some(Value::String(text)) if text == "all" => Ok(RetryScope::All),
        Some(Value::Array(items)) => {
            if items.len() > MAX_RETRY_SCOPE {
                return Err(HttpError::new(400, "bad_request", "scope may name at most 100 segments"));
            }
            let mut ids = Vec::with_capacity(items.len());
            for item in items {
                match item.as_u64() {
                    Some(id) if id <= MAX_SEGMENT_ID => ids.push(id),
                    _ => {
                        return Err(HttpError::new(
                            400,
                            "bad_request",
                            "scope segment ids must be non-negative integers",
                        ));
                    }
                }
            }
            Ok(RetryScope::Explicit(ids))
        }
        _ => Err(bad()),
    }
}

pub fn buckets(raw: Option<&str>) -> Result<usize, HttpError> {
    let count = match raw {
        None => 400,
        Some(raw) => {
            raw.parse::<i64>().map_err(|_| HttpError::new(400, "bad_request", "buckets must be an integer"))?
        }
    };
    Ok(count.clamp(16, 4000) as usize)
}

fn round3(value: f64) -> f64 {
    // Python's round(x, 3) ties to even.
    (value * 1000.0).round_ties_even() / 1000.0
}

/// Compute peaks from the store's verified, bounded contiguous-prefix stream.
pub fn peaks(store: &RecorderStore, recording_id: &str, count: usize) -> Result<Value, RecorderError> {
    let mut stream: WavStream = store.stream_wav(recording_id)?;
    let Some(header) = stream.next().transpose()? else {
        return Err(RecorderError::base("recording_error", "the recording has no WAV header"));
    };
    if header.len() < 44 {
        return Err(RecorderError::base("recording_error", "the recording has no WAV header"));
    }
    let word = |at: usize| -> u32 {
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&header[at..at + 4]);
        u32::from_le_bytes(bytes)
    };
    let samples = (word(40) / 2) as usize;
    let rate = word(24);
    let count = count.min(samples);
    if count == 0 {
        return Ok(json!({"recording_id": recording_id, "sample_rate": rate, "samples": samples, "buckets": []}));
    }
    let mut peaks = vec![0i32; count];
    let mut position = 0usize;
    let mut index = 0usize;
    let mut values: Vec<i16> = Vec::new();
    for block in stream {
        let block = block?;
        if !block.len().is_multiple_of(2) {
            return Err(RecorderError::corrupt("chunk_short", "chunk ended with half a sample"));
        }
        values.clear();
        values.extend(block.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)));
        let mut offset = 0;
        while offset < values.len() && index < count {
            let boundary = (index + 1) * samples / count;
            let end = values.len().min(position + boundary.saturating_sub(position));
            let segment = values.get(offset..end).unwrap_or_default();
            if !segment.is_empty() {
                let high = i32::from(segment.iter().copied().max().unwrap_or(0));
                let low = (-i32::from(segment.iter().copied().min().unwrap_or(0))).min(32768);
                peaks[index] = peaks[index].max(high).max(low);
            }
            position += end - offset;
            offset = end;
            if position == boundary {
                index += 1;
            } else if end == offset {
                // A bucket that cannot advance in this block continues in the next.
                break;
            }
        }
    }
    let buckets: Vec<f64> = peaks.iter().map(|v| round3(f64::from(*v) / 32768.0)).collect();
    Ok(json!({"recording_id": recording_id, "sample_rate": rate, "samples": samples, "buckets": buckets}))
}

/// Fallback transcription status from the durable log when the scheduler has no loaded job.
pub fn transcript_log_status(store: &RecorderStore, recording_id: &str, active: bool) -> Result<Value, RecorderError> {
    let directory = store.transcript_dir(recording_id)?;
    let log = TranscriptLog::new(directory);
    let (_transcript, cursors) = log.replay(crate::transcript_log::Hint::Stored)?;
    let ended = cursors.segmentation.ended_at;
    let pending = cursors.counts.pending;
    let errors = cursors.counts.error;
    let state = if ended.is_none() {
        if active { "preparing" } else { "catching_up" }
    } else if pending > 0 {
        "catching_up"
    } else if errors > 0 {
        "failed"
    } else {
        "complete"
    };
    Ok(json!({
        "state": state,
        "transcript_revision": cursors.transcript_revision,
        "complete": state == "complete",
    }))
}

/// One worker-side bounded durable page read; the provider observes deletion and never recreates a parent.
pub fn read_transcript_page(
    store: &RecorderStore,
    recording_id: &str,
    after: i64,
    limit: u64,
) -> Result<Value, RecorderError> {
    let directory = store.transcript_dir(recording_id)?;
    let log = TranscriptLog::new(directory);
    let page = log.read_page(after, limit)?;
    Ok(json!({"segments": page.segments, "next_after": page.next_after}))
}

/// Assemble the transcript status from a scheduler snapshot, falling back to a durable log status.
pub fn transcript_status(state: &Value, snapshot: Option<&Value>, fallback: Value) -> Value {
    let Some(snapshot) = snapshot else { return fallback };
    let value = snapshot.get("state").and_then(Value::as_str).filter(|s| !s.is_empty());
    let state_name = value.map(str::to_owned).unwrap_or_else(|| {
        state.get("transcription_state").and_then(Value::as_str).unwrap_or("unavailable").to_owned()
    });
    let revision = snapshot.get("transcript_revision").and_then(Value::as_i64).unwrap_or(0);
    json!({
        "state": state_name,
        "transcript_revision": revision,
        "complete": state_name == "complete",
    })
}

/// At most one live-only provisional tail after `after` from the bounded in-memory transcript.
pub fn live_provisional(transcript: Option<&Transcript>, after: i64) -> Value {
    let Some(transcript) = transcript else { return json!({"provisional": null}) };
    let Ok(documents) = transcript.documents() else { return json!({"provisional": null}) };
    let provisional: Vec<Value> = documents
        .into_iter()
        .filter(|document| {
            document.get("status").and_then(Value::as_str) == Some("provisional")
                && document.get("segment_id").and_then(Value::as_i64).unwrap_or(-1) > after
        })
        .collect();
    json!({"provisional": provisional.last().cloned().unwrap_or(Value::Null)})
}

/// The JSON body of one transcript page read.
pub fn transcript_response(page: &Value, live: Value, status: &Value, active: bool) -> Value {
    json!({
        "segments": page.get("segments").cloned().unwrap_or(json!([])),
        "next_after": page.get("next_after").cloned().unwrap_or(Value::Null),
        "live": live,
        "transcript_revision": status.get("transcript_revision").cloned().unwrap_or(json!(0)),
        "state": status.get("state").cloned().unwrap_or(json!("unavailable")),
        "complete": status.get("complete").and_then(Value::as_bool).unwrap_or(false) && !active,
    })
}

/// Headers and expected size of a stopped recording's WAV download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WavDownload {
    pub headers: HashMap<String, String>,
    pub samples: u64,
}

/// Validate the public state for a WAV download and compute its headers from the WAV header.
pub fn wav_headers(recording_id: &str, state: &Value, header: &[u8]) -> Result<WavDownload, HttpError> {
    if state.get("active").and_then(Value::as_bool) == Some(true) {
        // A snapshot of a live capture would be labelled silence after the fact.
        return Err(HttpError::new(409, "recording_active", "stop the recording before downloading its audio"));
    }
    if state.get("sealed").and_then(Value::as_bool) != Some(true) {
        // An interrupted/unsealed capture is inactive but not stopped; recovery must seal its first.
        return Err(HttpError::new(
            409,
            "recording_not_stopped",
            "the recording is not sealed; recover its final offset before downloading audio",
        ));
    }
    if state.get("problems").and_then(Value::as_array).is_some_and(|p| !p.is_empty()) {
        return Err(HttpError::new(
            409,
            "recording_corrupt",
            "the recording has chunks that do not match their checksums",
        ));
    }
    if header.len() < 44 {
        return Err(HttpError::new(500, "recording_error", "the recording has no WAV header"));
    }
    let mut size_bytes = [0u8; 4];
    size_bytes.copy_from_slice(&header[40..44]);
    let data_size = u64::from(u32::from_le_bytes(size_bytes));
    if !data_size.is_multiple_of(2) {
        return Err(HttpError::new(409, "recording_corrupt", "the recording's WAV header is invalid"));
    }
    let expected = 2 * state.get("durable_offset").and_then(Value::as_u64).unwrap_or(0);
    if data_size < expected {
        // The size-only status read accepted the durable range, but the hash-verified export prefix is
        // shorter: a committed chunk no longer matches its recorded digest. Do not send a short 200.
        return Err(HttpError::new(
            409,
            "recording_corrupt",
            "the recording's committed audio does not match its checksums",
        ));
    }
    let short_id: String = recording_id.chars().take(8).collect();
    let mut headers = cache_headers();
    headers.insert("content-encoding".into(), "identity".into()); // never gzip PCM on the server
    headers.insert("content-disposition".into(), format!("attachment; filename=\"recording-{short_id}.wav\""));
    headers.insert("x-content-type-options".into(), "nosniff".into());
    headers.insert(
        "x-recording-complete".into(),
        if state.get("complete").and_then(Value::as_bool) == Some(true) { "1" } else { "0" }.into(),
    );
    headers.insert(
        "x-recording-holes".into(),
        state.get("holes").and_then(Value::as_array).map_or(0, Vec::len).to_string(),
    );
    let samples = data_size / 2;
    headers.insert("x-recording-samples".into(), samples.to_string());
    headers.insert("content-length".into(), (44 + data_size).to_string());
    Ok(WavDownload { headers, samples })
}

/// Headers of a transcript export (`.json` or `.txt`).
pub fn export_headers(recording_id: &str, as_json: bool, complete: bool) -> HashMap<String, String> {
    let short_id: String = recording_id.chars().take(8).collect();
    let suffix = if as_json { "json" } else { "txt" };
    let mut headers = cache_headers();
    headers.insert("x-content-type-options".into(), "nosniff".into());
    headers.insert("x-recorder-transcript-complete".into(), if complete { "true" } else { "false" }.into());
    headers.insert("content-disposition".into(), format!("attachment; filename=\"recording-{short_id}.{suffix}\""));
    headers
}

pub fn export_media_type(as_json: bool) -> &'static str {
    if as_json { "application/json" } else { "text/plain; charset=utf-8" }
}

/// Collect the transcript text for title generation, bounded to `TITLE_MAX_PAGES` pages.
pub async fn transcript_text<F, Fut>(read_page: F) -> Result<String, HttpError>
where
    F: FnMut(i64, u64) -> Fut,
    Fut: std::future::Future<Output = Result<Value, HttpError>>,
{
    let mut read_page = read_page;
    let mut parts: Vec<String> = Vec::new();
    let mut after: i64 = -1;
    for _ in 0..TITLE_MAX_PAGES {
        let page = read_page(after, MAX_PAGE_LIMIT).await?;
        if let Some(segments) = page.get("segments").and_then(Value::as_array) {
            for segment in segments {
                if segment.get("status").and_then(Value::as_str) == Some("final") {
                    let text = segment.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    if !text.is_empty() {
                        parts.push(text.to_owned());
                    }
                }
            }
        }
        let segments_empty = page.get("segments").and_then(Value::as_array).is_none_or(Vec::is_empty);
        let next = export_next_after(&page, Some(after));
        if segments_empty || next.is_none() {
            break;
        }
        after = next.unwrap_or(after);
    }
    Ok(parts.join(" "))
}

/// Whether a stopped recording should get a generated title, returning its id.
pub fn title_needed(state: &Value) -> Option<String> {
    let recording_id = state.get("id").and_then(Value::as_str)?;
    let sealed = state.get("sealed").and_then(Value::as_bool).unwrap_or(false);
    let titled = state.get("title").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
    (sealed && !titled).then(|| recording_id.to_owned())
}

/// Whether a transcription status is final enough to stop waiting for the title text.
pub fn transcription_settled(state: &Value, snapshot: Option<&Value>) -> bool {
    let transcription = snapshot
        .and_then(|s| s.get("state"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| state.get("transcription_state").and_then(Value::as_str))
        .unwrap_or("");
    matches!(transcription, "complete" | "failed" | "unavailable")
}

/// One JSON export segment document, Python `json.dumps(..., ensure_ascii=False, sort_keys=True)`.
pub fn export_segment_json(document: &Value) -> String {
    py_dumps(document, &PyOptions::default().sorted().unicode())
}

pub fn export_json_header() -> &'static str {
    "{\"segments\":["
}

/// Append one page's JSON fragments; `emitted` tracks whether a comma is needed.
pub fn export_json_page(page: &Value, emitted: &mut bool, out: &mut Vec<String>) {
    if let Some(segments) = page.get("segments").and_then(Value::as_array) {
        for document in segments {
            if *emitted {
                out.push(",".to_owned());
            }
            *emitted = true;
            out.push(export_segment_json(document));
        }
    }
}

pub fn export_json_tail(complete: bool) -> String {
    format!("],\"complete\":{complete}}}")
}

/// Append one page's text-export fragments; `emitted` is whether any text came before.
pub fn export_txt_page(page: &Value, emitted: &mut bool, out: &mut Vec<String>) {
    if let Some(segments) = page.get("segments").and_then(Value::as_array) {
        for document in segments {
            if document.get("status").and_then(Value::as_str) == Some("skipped") {
                continue;
            }
            let text = document.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                continue;
            }
            if *emitted {
                out.push(" ".to_owned());
            }
            *emitted = true;
            out.push(text.to_owned());
        }
    }
}

/// Whether an unavailable code is transient host-admission backpressure worth retrying for an export page.
pub fn retryable_export_code(code: &str) -> bool {
    RETRYABLE_EXPORT_CODES.contains(&code)
}

/// The next page cursor of a transcript export, stopping on a missing or non-advancing cursor.
pub fn export_next_after(page: &Value, previous: Option<i64>) -> Option<i64> {
    let after = page.get("next_after").and_then(Value::as_i64)?;
    if after <= previous.unwrap_or(-1) {
        return None;
    }
    Some(after)
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;
