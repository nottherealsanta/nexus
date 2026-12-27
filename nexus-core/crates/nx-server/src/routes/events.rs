//! `GET /api/event`: the replay-to-live SSE stream (`server.py`, `eventlog.py`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nx_store::eventlog::{Stream as EventStream, format_cursor, parse_cursor};
use nx_types::CoreError;
use serde_json::{Value, json};

use crate::app::{App, BoxFuture, Ctx, VERSION};
use crate::http::{HttpResponse, stream_response};

/// One SSE frame; live-only deltas and stream control carry no `id:` line.
pub fn sse(event: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(id) = event.get("id").filter(|id| !id.is_null()) {
        let cursor = event
            .get("cursor")
            .filter(|cursor| !cursor.is_null())
            .and_then(|cursor| match cursor {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .unwrap_or_else(|| match id {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            });
        lines.push(format!("id: {cursor}"));
    }
    lines.push(format!("event: {}", event.get("type").and_then(Value::as_str).unwrap_or("")));
    lines.push(format!("data: {}", nx_base::json::dumps_string(event)));
    let mut out = lines.join("\n");
    out.push_str("\n\n");
    out
}

struct SseState {
    app: Arc<App>,
    stream: Option<EventStream>,
    first: Option<String>,
    done: bool,
}

impl Drop for SseState {
    fn drop(&mut self) {
        // Dropping the Stream runs its close listeners; the count says open bodies are gone.
        self.stream = None;
        self.app.open_streams.fetch_sub(1, Ordering::SeqCst);
    }
}

fn sse_body(state: SseState) -> crate::http::ByteStream {
    let stream = futures::stream::unfold(state, |mut state| async move {
        if let Some(frame) = state.first.take() {
            return Some((Ok(bytes::Bytes::from(frame)), state));
        }
        if state.done {
            return None;
        }
        let next = {
            let app = &state.app;
            let shutdown = app.shutdown.cancelled();
            match state.stream.as_mut() {
                None => None,
                Some(stream) => {
                    tokio::select! {
                        _ = shutdown => None,
                        result = stream.next() => Some(result),
                    }
                }
            }
        };
        match next {
            None => None,
            Some(Ok(Some(event))) => Some((Ok(bytes::Bytes::from(sse(&event))), state)),
            Some(Ok(None)) => None,
            Some(Err(error)) => {
                state.done = true;
                Some((Err(std::io::Error::other(error.to_string())), state))
            }
        }
    });
    Box::pin(stream)
}

pub fn events(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let only: Option<String> = ctx.query.get("session").filter(|session| !session.is_empty()).map(str::to_owned);
        let store = app.runtime.store.clone();
        if let Some(only) = &only {
            let id = only.clone();
            let found = store.r(move |db| Ok(db.session(&id)?.is_some())).await.map_err(CoreError::from)?;
            if !found {
                // `runtime.session(only)`: an unknown filter cannot be followed; the client must resync.
                return Err(CoreError::NotFound(format!("no session {only}")));
            }
        }
        let generation = store.log_generation().to_owned();
        // An explicit query cursor wins over an automatic `Last-Event-ID`.
        let supplied: Option<String> = if ctx.query.has("cursor") {
            Some(ctx.query.get("cursor").unwrap_or("").to_owned())
        } else {
            ctx.header("last-event-id").map(str::to_owned)
        };
        let after = match supplied {
            None => None,
            Some(text) => {
                let store = store.clone();
                let generation = generation.clone();
                let (head, floor) =
                    store.r(|db| Ok((db.log_head()?, db.log_floor()?))).await.map_err(CoreError::from)?;
                match parse_cursor(&text, &generation, head, floor) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        let store = store.clone();
                        let error = store.r(move |db| Ok(error.into_core(db))).await.map_err(CoreError::from)?;
                        return Err(error);
                    }
                }
            }
        };
        let mut stream =
            EventStream::open(&store, &app.runtime.bus, after, only.as_deref()).map_err(CoreError::from)?;
        app.client_views.attach(&mut stream);
        let generation = stream.generation.clone();
        let head = stream.head;
        let stream_id = stream.stream_id.clone();
        let floor = store.r(|db| db.log_floor()).await.map_err(CoreError::from)?;
        let mut connected = serde_json::Map::new();
        connected.insert("version".into(), json!(VERSION));
        connected.insert("generation".into(), json!(generation));
        connected.insert("head".into(), json!(head));
        connected.insert("head_cursor".into(), json!(format_cursor(&generation, head)));
        connected.insert("resumed_from".into(), json!(after));
        connected.insert("session".into(), json!(only));
        connected.insert("floor".into(), json!(floor));
        connected.insert("stream_id".into(), json!(stream_id));
        let connected = Value::Object(connected);
        let first = format!("event: server.connected\ndata: {}\n\n", nx_base::json::dumps_string(&connected));
        app.open_streams.fetch_add(1, Ordering::SeqCst);
        let body = sse_body(SseState { app: app.clone(), stream: Some(stream), first: Some(first), done: false });
        Ok(stream_response(
            200,
            body,
            Some("text/event-stream"),
            vec![
                ("cache-control", "no-cache".to_owned()),
                ("x-nexus-log-generation", generation),
                ("x-accel-buffering", "no".to_owned()),
            ],
        ))
    })
}
