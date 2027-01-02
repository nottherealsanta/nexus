//! The HTTP server and its APIs (`server.py`, `fs_api.py`, `terminal_api.py`, `recorder_api.py`,
//! `wake.py`, `web.py`, `pwa_host.py`).

pub mod app;
pub mod client_views;
mod follow;
pub mod http;
pub mod idempotency;
pub mod local;
pub mod manager;
pub mod manager_live;
pub mod perf;
pub mod pwa;
pub mod recorder;
pub mod routes;
pub mod services;
pub mod source;
pub mod voice;
pub mod wake;
pub mod watch;
pub mod web;

fn setting(path: &str) -> serde_json::Value {
    let read = nx_config::ConfigFile::user().and_then(|file| file.read());
    read.ok().and_then(|data| data["values"].pointer(path).cloned()).unwrap_or_default()
}

fn pwa_enabled() -> bool {
    setting("/pwa/enabled") == true
}

fn search_url() -> String {
    setting("/web/search_url").as_str().unwrap_or_default().to_owned()
}

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};

pub use app::{
    API_VERSION_MAJOR, API_VERSION_MINOR, App, BoxFuture, Config, Ctx, Handler, MAX_BODY_BYTES, MAX_FILE_BODY_BYTES,
    MAX_PROMPT_BYTES, MAX_RECORDER_JSON, MAX_WAV_BYTES, RouteSpec, VERSION, build_app, build_app_with,
};
pub use client_views::ClientViews;
pub use http::{Body, HttpRequest, HttpResponse, Query};

/// The axum service: every path goes to [`App::handle`] so routing order, 404/405/redirect, auth and
/// the middleware are the Starlette router's.
pub fn router(app: Arc<App>) -> axum::Router {
    axum::Router::new()
        .route("/api/browser/ext/connect", axum::routing::any(routes::browser::ext_connect))
        .route("/api/manager/live/audio", axum::routing::any(manager_live::audio))
        .fallback(axum_handler)
        .with_state(app)
}

async fn axum_handler(State(app): State<Arc<App>>, request: axum::extract::Request) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(address)| address.ip());
    let method = parts.method.as_str().to_ascii_uppercase();
    let path = http::percent_decode(parts.uri.path(), false);
    let query_string = parts.uri.query().unwrap_or("").to_owned();
    let headers = parts
        .headers
        .iter()
        .map(|(name, value)| {
            (name.as_str().to_ascii_lowercase(), value.as_bytes().iter().map(|byte| *byte as char).collect::<String>())
        })
        .collect();
    let request = HttpRequest {
        method: method.clone(),
        path,
        query_string,
        headers,
        body: http::BodySource::Incoming(body),
        peer,
    };
    let response = app.handle(request).await;
    if method == "HEAD" {
        let mut response = response.into_axum();
        *response.body_mut() = axum::body::Body::empty();
        response
    } else {
        response.into_axum()
    }
}

/// Serve `app` on `listener` until [`App::shutdown`] cancels its token.
pub async fn serve(app: Arc<App>, listener: tokio::net::TcpListener) -> std::io::Result<()> {
    let shutdown = app.shutdown.clone();
    // Legacy agent copies a crash left behind.
    if let Ok(Err(error)) = tokio::task::spawn_blocking(nx_config::agent_overrides::startup_cleanup).await {
        tracing::warn!("legacy agent cleanup failed; continuing: {error}");
    }
    // Sign-ins a restart interrupted.
    if let Ok(Err(error)) = tokio::task::spawn_blocking(nx_llm::accounts::purge_pending).await {
        tracing::error!("could not drop unfinished accounts ({error}); continuing");
    }
    // Parse or download the catalog off the first turn; readiness is not delayed.
    app.owned.spawn(background(shutdown.clone(), async { nx_llm::catalog::warm().await }));
    app.owned.spawn(background(shutdown.clone(), app.providers.usage.clone().run()));
    let measured = app.clone();
    app.owned.spawn(background(shutdown.clone(), async move { measured.perf.watch().await }));
    app.providers.workers.warm_agy_models();
    wake::start(&app);
    watch::start(&app);
    app.search.startup();
    // Reconciles what a previous process left and starts transcribing.
    if let Err(error) = app.recorder() {
        tracing::warn!("the recorder did not start: {error}");
    }
    services::install(&app.runtime, app.providers.usage.clone()).map_err(std::io::Error::other)?;
    let (bus, stopping) = (app.runtime.bus.clone(), shutdown.child_token());
    app.owned.spawn(async move {
        let publish = move |kind: &str, data: serde_json::Value| {
            if let Err(error) = nx_types::EventSink::publish(&bus, kind, data, nx_types::Publish::default()) {
                tracing::warn!("publishing {kind} failed: {error}");
            }
        };
        let every = nx_files::diskspace::dev_low_file().map(|_| 1.0);
        nx_files::diskspace::monitor(&publish, every, None, stopping).await;
    });
    if let Some(pool) = app.live_pool.get().cloned() {
        app.owned.spawn(background(shutdown.clone(), async move { pool.run().await }));
    }
    app.runtime.start_maintenance().await;
    axum::serve(listener, router(app.clone()).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
}

/// A task that ends with the server.
async fn background(shutdown: tokio_util::sync::CancellationToken, task: impl std::future::Future<Output = ()>) {
    tokio::select! {
        () = shutdown.cancelled() => {}
        () = task => {}
    }
}
