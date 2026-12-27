//! The recorder HTTP surface (`recorder_api.py`): `nx-recorder` owns storage, leases, the transport checks
//! and response documents; these handlers order them as Python does.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use nx_recorder::RecorderError;
use nx_recorder::api::{self, HttpError};
use nx_recorder::host::RecorderUnavailable;
use nx_recorder::service::MAX_SEGMENT_ID;
use nx_recorder::store::WavStream;
use nx_recorder::transcript_log::{DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response, stream_response};
use crate::recorder::Recorder;

type Reply = BoxFuture<Result<HttpResponse, nx_types::CoreError>>;

pub enum Fail {
    Http(HttpError),
    Recorder(RecorderError),
    Unavailable(RecorderUnavailable),
}

impl From<HttpError> for Fail {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

impl From<RecorderError> for Fail {
    fn from(error: RecorderError) -> Self {
        Self::Recorder(error)
    }
}

impl From<RecorderUnavailable> for Fail {
    fn from(error: RecorderUnavailable) -> Self {
        Self::Unavailable(error)
    }
}

fn http(status: u16, code: &str, message: &str) -> Fail {
    Fail::Http(HttpError::new(status, code, message))
}

fn busy(code: &str, message: &str) -> Fail {
    Fail::Http(HttpError::new(503, code, message).with_header("retry-after", "1"))
}

fn headers_of(map: &HashMap<String, String>) -> Vec<(&str, String)> {
    map.iter().map(|(name, value)| (name.as_str(), value.clone())).collect()
}

fn reply(status: u16, value: &Value, mut headers: HashMap<String, String>) -> HttpResponse {
    headers.extend(api::cache_headers());
    HttpResponse::json_with(status, value, headers_of(&headers))
}

fn ok(value: &Value) -> HttpResponse {
    reply(200, value, HashMap::new())
}

fn refused(fail: Fail) -> HttpResponse {
    let error = match fail {
        Fail::Http(error) => api::http_error_response(&error),
        Fail::Recorder(error) => api::error_response(&error),
        Fail::Unavailable(error) => {
            let headers = error
                .retry_after
                .map(|after| HashMap::from([("retry-after".to_owned(), after.to_string())]))
                .unwrap_or_default();
            return reply(503, &json!({"error": error.message, "code": error.code}), headers);
        }
    };
    reply(error.status, &error.body, error.headers)
}

fn handle<F>(run: F) -> Reply
where
    F: Future<Output = Result<HttpResponse, Fail>> + Send + 'static,
{
    Box::pin(async move { Ok(run.await.unwrap_or_else(refused)) })
}

fn recorder(app: &App) -> Result<Arc<Recorder>, Fail> {
    Ok(app.recorder()?)
}

/// Request headers as `nx-recorder` reads them; the first of a repeated header wins, as in Starlette.
fn header_map(ctx: &Ctx) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (name, value) in &ctx.headers {
        map.entry(name.clone()).or_insert_with(|| value.clone());
    }
    map
}

fn recording_id(ctx: &Ctx) -> Result<String, Fail> {
    Ok(api::recording_id(ctx.param("id"))?)
}

async fn json_body(ctx: &mut Ctx) -> Result<Map<String, Value>, Fail> {
    let headers = header_map(ctx);
    let stream = ctx.body_stream();
    Ok(api::bounded_json(
        headers.get("content-type").map(String::as_str),
        headers.get("content-length").map(String::as_str),
        stream,
    )
    .await?)
}

async fn chunk_body(ctx: &mut Ctx, rec: &Recorder) -> Result<api::ChunkBody, Fail> {
    let headers = header_map(ctx);
    let stream = ctx.body_stream();
    Ok(api::bounded_chunk(
        headers.get("content-type").map(String::as_str),
        headers.get("content-length").map(String::as_str),
        stream,
        rec.inflight.clone(),
    )
    .await?)
}

fn required(data: &Map<String, Value>, name: &str) -> Result<String, Fail> {
    Ok(api::text_field(data, name, true, 128)?.unwrap_or_default())
}

fn optional(data: &Map<String, Value>, name: &str) -> Result<Option<String>, Fail> {
    Ok(api::text_field(data, name, false, 128)?)
}

pub fn recordings(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        if ctx.method == "GET" {
            let limit = api::list_limit(ctx.query.get("limit"))?;
            let service = rec.service.clone();
            let items = rec.host.call(move || service.list(limit)).await??;
            return Ok(ok(&json!({"recordings": items})));
        }
        let data = json_body(&mut ctx).await?;
        let mode = match data.get("mode") {
            None | Some(Value::Null) => "create",
            Some(Value::String(mode)) if mode == "create" || mode == "resume" => mode,
            Some(_) => return Err(http(400, "bad_request", "mode must be 'create' or 'resume'")),
        };
        let client_id = required(&data, "client_id")?;
        let title = match data.get("title") {
            None | Some(Value::Null) => None,
            Some(Value::String(title)) => Some(title.clone()),
            Some(_) => return Err(http(400, "bad_request", "title must be a string or null")),
        };
        let headers = header_map(&ctx);
        let key = api::idempotency_key(&headers)?;
        let recovery = api::create_recovery(&headers)?;
        let service = rec.service.clone();
        if mode == "resume" {
            let resumed =
                rec.host.call(move || service.resume(&client_id, &key, &recovery, title.as_deref())).await??;
            return Ok(ok(&resumed));
        }
        let stream_id = required(&data, "stream_id")?;
        let bound = stream_id.clone();
        let created = rec
            .host
            .call_binding(bound, move || {
                service.create(&stream_id, &client_id, Some(&key), title.as_deref(), &recovery)
            })
            .await??;
        let status = if created["idempotent"].as_bool() == Some(true) { 200 } else { 201 };
        Ok(reply(status, &created, HashMap::new()))
    })
}

pub fn recording(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let service = rec.service.clone();
        if ctx.method == "PATCH" {
            let data = json_body(&mut ctx).await?;
            let title = data.get("title").and_then(Value::as_str).map(str::trim);
            let Some(title) = title.filter(|t| (1..=200).contains(&t.chars().count())).map(str::to_owned) else {
                return Err(http(400, "bad_request", "title must be a nonempty string of at most 200 characters"));
            };
            let state = rec.host.call(move || service.set_title(&id, &title, false)).await??;
            return Ok(ok(&state));
        }
        if ctx.method == "DELETE" {
            if rec.exports.active(&id) {
                return Err(http(
                    409,
                    "recording_export_active",
                    "a transcript export is still reading this recording; retry deletion",
                ));
            }
            if !rec.host.call(move || service.delete(&id)).await?? {
                return Err(http(404, "recording_not_found", "no such recording"));
            }
            return Ok(response(204, Vec::new(), None, vec![("cache-control", "no-store".into())]));
        }
        Ok(ok(&rec.host.call(move || service.get(&id)).await??))
    })
}

/// A read pin: the recording cannot be deleted until this drops.
struct ReadPin {
    rec: Arc<Recorder>,
    id: String,
}

impl ReadPin {
    fn take(rec: &Arc<Recorder>, id: &str) -> Option<Self> {
        rec.exports.acquire(id).then(|| Self { rec: rec.clone(), id: id.to_owned() })
    }
}

impl Drop for ReadPin {
    fn drop(&mut self) {
        self.rec.exports.release(&self.id);
    }
}

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Result<T, Fail> {
    tokio::task::spawn_blocking(job).await.map_err(|_| http(500, "recorder_error", "the recorder request failed"))
}

pub fn peaks(app: Arc<App>, ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let count = api::buckets(ctx.query.get("buckets"))?;
        let Some(_pin) = ReadPin::take(&rec, &id) else {
            return Err(busy("recording_export_busy", "too many recorder exports; retry shortly"));
        };
        let store = rec.store.clone();
        Ok(ok(&blocking(move || api::peaks(&store, &id, count)).await??))
    })
}

pub fn chunk(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let sequence = api::sequence(ctx.param("seq"))?;
        let headers = header_map(&ctx);
        let lease = api::lease(&headers)?;
        let stream_id = api::stream_header(&headers)?;
        let start = api::sample_start(&headers)?;
        let sha = api::sha(&headers)?;
        let body = chunk_body(&mut ctx, &rec).await?;
        let service = rec.service.clone();
        // The body keeps its inflight slot until the commit is done.
        let result = rec
            .host
            .call(move || {
                service.put_chunk(&id, Some(sequence), Some(start), &body.data, &sha, &lease, Some(&stream_id), None)
            })
            .await??;
        Ok(ok(&result))
    })
}

pub fn heartbeat(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let lease = api::lease(&header_map(&ctx))?;
        let data = json_body(&mut ctx).await?;
        let stream_id = required(&data, "stream_id")?;
        let service = rec.service.clone();
        Ok(ok(&rec.host.call(move || service.heartbeat(&id, &lease, Some(&stream_id), None)).await??))
    })
}

pub fn rebind(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let lease = api::lease(&header_map(&ctx))?;
        let data = json_body(&mut ctx).await?;
        let stream_id = required(&data, "stream_id")?;
        let client_id = required(&data, "client_id")?;
        let service = rec.service.clone();
        let bound = stream_id.clone();
        let state = rec.host.call_binding(bound, move || service.rebind(&id, &lease, &stream_id, &client_id)).await??;
        Ok(ok(&state))
    })
}

pub fn stop(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let lease = api::lease(&header_map(&ctx))?;
        let data = json_body(&mut ctx).await?;
        let stream_id = optional(&data, "stream_id")?;
        let last = api::int_field(&data, "final_sample_count")?;
        let service = rec.service.clone();
        let state = rec.host.call(move || service.stop(&id, &lease, last, stream_id.as_deref(), None)).await??;
        Ok(ok(&state))
    })
}

pub fn recover(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let token = api::recovery(&header_map(&ctx))?;
        let data = json_body(&mut ctx).await?;
        let client_id = required(&data, "client_id")?;
        let last = api::int_field(&data, "final_sample_count")?;
        let stream_id = optional(&data, "stream_id")?;
        let service = rec.service.clone();
        let state =
            rec.host.call(move || service.recover_stop(&id, &token, &client_id, last, stream_id.as_deref())).await??;
        Ok(ok(&state))
    })
}

pub fn recover_chunk(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let sequence = api::sequence(ctx.param("seq"))?;
        let headers = header_map(&ctx);
        let token = api::recovery(&headers)?;
        let client_id = api::client_header(&headers)?;
        let stream_id = headers.get("x-recorder-stream").filter(|value| !value.is_empty()).cloned();
        if stream_id.as_ref().is_some_and(|value| value.len() > api::MAX_STREAM_HEADER) {
            return Err(http(400, "bad_request", "X-Recorder-Stream is too long"));
        }
        let start = api::sample_start(&headers)?;
        let sha = api::sha(&headers)?;
        let body = chunk_body(&mut ctx, &rec).await?;
        let service = rec.service.clone();
        let result = rec
            .host
            .call(move || {
                service.recover_upload(
                    &id,
                    Some(sequence),
                    Some(start),
                    &body.data,
                    &sha,
                    &token,
                    &client_id,
                    stream_id.as_deref(),
                )
            })
            .await??;
        Ok(ok(&result))
    })
}

struct Wav {
    first: Option<Vec<u8>>,
    rest: Option<WavStream>,
    _pin: ReadPin,
}

fn broken() -> std::io::Error {
    std::io::Error::other("the recording could not be read")
}

async fn wav_block(mut wav: Wav) -> Option<(Result<Bytes, std::io::Error>, Wav)> {
    if let Some(first) = wav.first.take() {
        return Some((Ok(first.into()), wav));
    }
    let mut rest = wav.rest.take()?;
    let read = tokio::task::spawn_blocking(move || {
        let block = rest.next();
        (rest, block)
    });
    let Ok((rest, block)) = read.await else { return Some((Err(broken()), wav)) };
    match block? {
        Ok(block) => {
            wav.rest = Some(rest);
            Some((Ok(block.into()), wav))
        }
        Err(_) => Some((Err(broken()), wav)),
    }
}

pub fn audio(app: Arc<App>, ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let Some(pin) = ReadPin::take(&rec, &id) else {
            return Err(busy(
                "recording_export_busy",
                "too many recorder exports are reading this recording; retry shortly",
            ));
        };
        let service = rec.service.clone();
        let wanted = id.clone();
        let state = rec.host.call(move || service.get(&wanted)).await??;
        let unready = state["active"].as_bool() == Some(true)
            || state["sealed"].as_bool() != Some(true)
            || state["problems"].as_array().is_some_and(|problems| !problems.is_empty());
        if unready {
            // Refused from the state alone, before the store is read.
            api::wav_headers(&id, &state, &[])?;
        }
        let store = rec.store.clone();
        let wanted = id.clone();
        let (rest, first) = blocking(move || -> Result<_, RecorderError> {
            let mut stream = store.stream_wav(&wanted)?;
            let first = stream.next().transpose()?.unwrap_or_default();
            Ok((stream, first))
        })
        .await??;
        let download = api::wav_headers(&id, &state, &first)?;
        let body = futures::stream::unfold(Wav { first: Some(first), rest: Some(rest), _pin: pin }, wav_block);
        Ok(stream_response(200, body.boxed(), Some("audio/wav"), headers_of(&download.headers)))
    })
}

async fn read_page(rec: &Recorder, id: &str, after: i64, limit: u64) -> Result<Value, Fail> {
    let store = rec.store.clone();
    let id = id.to_owned();
    Ok(rec.host.call(move || api::read_transcript_page(&store, &id, after, limit)).await??)
}

/// A page read after the 200 is sent waits out host backpressure instead of truncating the export.
async fn read_page_retrying(rec: &Recorder, id: &str, after: i64) -> Result<Value, Fail> {
    let deadline = Instant::now() + Duration::from_secs_f64(api::EXPORT_PAGE_RETRY_SECONDS);
    let mut delay = api::EXPORT_PAGE_RETRY_MIN_SLEEP;
    loop {
        match read_page(rec, id, after, api::TRANSCRIPT_EXPORT_PAGE).await {
            Err(Fail::Unavailable(error)) if api::RETRYABLE_EXPORT_CODES.contains(&error.code) => {
                let remaining = deadline.saturating_duration_since(Instant::now()).as_secs_f64();
                if remaining <= 0.0 {
                    return Err(Fail::Unavailable(error));
                }
                let wait = delay.max(error.retry_after.unwrap_or(0) as f64);
                let wait = wait.min(remaining).min(api::EXPORT_PAGE_RETRY_MAX_SLEEP);
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                delay = (delay * 2.0).min(api::EXPORT_PAGE_RETRY_MAX_SLEEP);
            }
            result => return result,
        }
    }
}

async fn status_of(rec: &Recorder, id: &str, state: &Value) -> Result<Value, Fail> {
    let snapshot = rec.scheduler.snapshot(id).filter(Value::is_object);
    if snapshot.is_some() {
        return Ok(api::transcript_status(state, snapshot.as_ref(), Value::Null));
    }
    let store = rec.store.clone();
    let id = id.to_owned();
    let active = state["active"].as_bool() == Some(true);
    Ok(rec.host.call(move || api::transcript_log_status(&store, &id, active)).await??)
}

async fn get_state(rec: &Recorder, id: &str) -> Result<Value, Fail> {
    let service = rec.service.clone();
    let id = id.to_owned();
    Ok(rec.host.call(move || service.get(&id)).await??)
}

pub fn transcript(app: Arc<App>, ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let after = api::query_int(ctx.query.get("after"), "after", -1, -1, MAX_SEGMENT_ID as i64)?;
        let limit =
            api::query_int(ctx.query.get("limit"), "limit", DEFAULT_PAGE_LIMIT as i64, 1, MAX_PAGE_LIMIT as i64)?;
        let state = get_state(&rec, &id).await?;
        let page = read_page(&rec, &id, after, limit as u64).await?;
        let status = status_of(&rec, &id, &state).await?;
        let live = api::live_provisional(rec.scheduler.transcript(&id).as_deref(), after);
        let active = state["active"].as_bool() == Some(true);
        Ok(ok(&api::transcript_response(&page, live, &status, active)))
    })
}

struct Export {
    pin: ReadPin,
    page: Option<Value>,
    queue: VecDeque<String>,
    previous: i64,
    emitted: bool,
    json: bool,
    complete: bool,
}

impl Export {
    /// Queue one page's fragments and read the next; the tail follows the last page.
    async fn advance(&mut self, page: Value) -> Result<(), Fail> {
        let mut out = Vec::new();
        if self.json {
            api::export_json_page(&page, &mut self.emitted, &mut out);
        } else {
            api::export_txt_page(&page, &mut self.emitted, &mut out);
        }
        self.queue.extend(out);
        if let Some(after) = page["next_after"].as_i64().filter(|after| *after > self.previous) {
            self.previous = after;
            let next = read_page_retrying(&self.pin.rec, &self.pin.id, after).await?;
            if next["segments"].as_array().is_some_and(|segments| !segments.is_empty()) {
                self.page = Some(next);
                return Ok(());
            }
        }
        if self.json {
            self.queue.push_back(api::export_json_tail(self.complete));
        }
        Ok(())
    }
}

async fn export_block(mut export: Export) -> Option<(Result<Bytes, std::io::Error>, Export)> {
    loop {
        if let Some(part) = export.queue.pop_front() {
            return Some((Ok(part.into()), export));
        }
        let page = export.page.take()?;
        if export.advance(page).await.is_err() {
            export.queue.clear();
            return Some((Err(broken()), export));
        }
    }
}

pub fn transcript_export(app: Arc<App>, ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        let Some(pin) = ReadPin::take(&rec, &id) else {
            return Err(busy(
                "transcript_export_busy",
                "too many transcript exports are reading this recording; retry shortly",
            ));
        };
        let state = get_state(&rec, &id).await?;
        let status = status_of(&rec, &id, &state).await?;
        let complete = status["complete"].as_bool() == Some(true) && state["active"].as_bool() != Some(true);
        let first = read_page_retrying(&rec, &id, -1).await?;
        let as_json = ctx.path.ends_with(".json");
        let mut export = Export {
            pin,
            page: Some(first),
            queue: VecDeque::new(),
            previous: -1,
            emitted: false,
            json: as_json,
            complete,
        };
        if as_json {
            export.queue.push_back(api::export_json_header().to_owned());
        }
        let body = futures::stream::unfold(export, export_block);
        let headers = api::export_headers(&id, as_json, complete);
        Ok(stream_response(200, body.boxed(), Some(api::export_media_type(as_json)), headers_of(&headers)))
    })
}

pub fn transcript_retry(app: Arc<App>, mut ctx: Ctx) -> Reply {
    handle(async move {
        let rec = recorder(&app)?;
        let id = recording_id(&ctx)?;
        get_state(&rec, &id).await?;
        let headers = header_map(&ctx);
        let stream = ctx.body_stream();
        let data = api::optional_json(
            headers.get("content-type").map(String::as_str),
            headers.get("content-length").map(String::as_str),
            stream,
        )
        .await?;
        let scope = api::scope(data.get("scope"))?;
        let result = rec.scheduler.retry(&id, scope).await.map_err(|error| http(409, error.code, error.message))?;
        Ok(reply(202, &result, HashMap::new()))
    })
}
