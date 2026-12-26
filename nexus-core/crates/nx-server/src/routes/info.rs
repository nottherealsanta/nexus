//! `/api/info` and `/inspector` (`server.py`).

use std::sync::Arc;

use nx_types::CoreError;
use serde_json::{Map, Value, json};

use crate::app::{API_VERSION_MAJOR, API_VERSION_MINOR, App, BoxFuture, Ctx, VERSION};
use crate::http::HttpResponse;
use crate::idempotency::IDEMPOTENCY_MAX;
use nx_store::eventlog::format_cursor;

pub const INSPECTOR_HTML: &str = include_str!("../../../../nexus/inspector/index.html");
pub const INSPECTOR_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:";

/// `Route("/inspector", inspector)`: the static page, no token needed, no route wrapper.
pub fn inspector(_app: Arc<App>, _ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        Ok(HttpResponse::html(
            INSPECTOR_HTML.to_owned(),
            vec![
                ("content-security-policy", INSPECTOR_CSP.to_owned()),
                ("cache-control", "no-store".to_owned()),
                ("referrer-policy", "no-referrer".to_owned()),
            ],
        ))
    })
}

pub fn info(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let generation = app.runtime.store.log_generation().to_owned();
        let code = app.code.clone();
        let disk_fn = app.code_on_disk.clone();
        let disk = tokio::task::spawn_blocking(move || disk_fn())
            .await
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        let store = app.runtime.store.clone();
        let (head, floor) = store.r(|db| Ok((db.log_head()?, db.log_floor()?))).await.map_err(CoreError::from)?;
        let retention = app.runtime.retention.clone();
        let retention_status = tokio::task::spawn_blocking(move || retention.metrics())
            .await
            .map_err(|error| CoreError::Internal(error.to_string()))?
            .map_err(CoreError::from)?;
        let folders = matches!(ctx.query_param("disk_folders").to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
        let disk_status = nx_files::diskspace::status(folders).await;
        let policy = app.runtime.retry_policy;
        let mut out = Map::new();
        out.insert("name".into(), json!("nexus"));
        out.insert("version".into(), json!(VERSION));
        out.insert("api_version".into(), json!({"major": API_VERSION_MAJOR, "minor": API_VERSION_MINOR}));
        out.insert("code".into(), json!(code));
        out.insert("code_disk".into(), json!(disk));
        out.insert("stale".into(), json!(disk != code));
        out.insert("pid".into(), json!(std::process::id()));
        out.insert("home".into(), json!(home.to_string_lossy()));
        out.insert("url".into(), json!(app.url));
        out.insert("disk".into(), disk_status);
        let mut log = Map::new();
        log.insert("generation".into(), json!(generation));
        log.insert("head".into(), json!(head));
        log.insert("head_cursor".into(), json!(format_cursor(&generation, head)));
        log.insert("floor".into(), json!(floor));
        log.insert("floor_cursor".into(), json!(format_cursor(&generation, floor)));
        out.insert("log".into(), Value::Object(log));
        out.insert("retention".into(), app.runtime.retention.settings.to_json());
        out.insert("retention_status".into(), retention_status);
        out.insert(
            "retry".into(),
            json!({
                "max_attempts": policy.max_attempts,
                "base_delay": policy.base_delay,
                "max_wait": policy.max_wait,
                "max_elapsed": policy.max_elapsed,
            }),
        );
        out.insert(
            "idempotency".into(),
            json!({"header": "Idempotency-Key", "max_length": IDEMPOTENCY_MAX,
                   "lifetime_seconds": app.runtime.mutation_lifetime}),
        );
        Ok(HttpResponse::json(200, &Value::Object(out)))
    })
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

static RESTART_SPAWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Start a detached `nexus daemon restart` for this home, from the running binary.
fn spawn_restart() {
    use std::io::Write;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    if RESTART_SPAWNED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Ok(home) = nx_base::paths::home() else { return };
    let log = home.join("logs").join("daemon.log");
    if let Some(parent) = log.parent() {
        let _ = std::fs::DirBuilder::new().mode(0o700).recursive(true).create(parent);
    }
    let Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(&log) else { return };
    let _ = out.flush();
    let Ok(err) = out.try_clone() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let mut child = Command::new(exe);
    child
        .args(["daemon", "restart"])
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .current_dir(home);
    // SAFETY: setsid is async-signal-safe and only detaches the child.
    unsafe {
        child.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = child.spawn();
}

/// `POST /api/restart`: replace this daemon with the code on disk after answering.
pub fn restart(app: Arc<App>, mut ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let raw = ctx
            .raw_body(crate::app::body_limit(&ctx.method, &ctx.path), "request body too large")
            .await?;
        let body: Map<String, Value> = if raw.is_empty() {
            Map::new()
        } else {
            let parsed = std::str::from_utf8(raw).ok().and_then(|text| nx_base::json::loads(text).ok());
            match parsed {
                Some(Value::Object(map)) => map,
                Some(other) => {
                    let kind = match other {
                        Value::Array(_) => "list",
                        Value::String(_) => "str",
                        Value::Bool(_) => "bool",
                        Value::Number(_) => "int",
                        _ => "NoneType",
                    };
                    return Err(CoreError::Internal(format!("'{kind}' object has no attribute 'get'")));
                }
                None => Map::new(),
            }
        };
        let force = truthy(body.get("force"));
        let running = app
            .runtime
            .store
            .r(|db| db.running_turns())
            .await
            .map_err(CoreError::from)?;
        if !running.is_empty() && !force {
            let plural = if running.len() == 1 { " is" } else { "s are" };
            let them = if running.len() == 1 { "it" } else { "them" };
            let message = format!(
                "{} turn{plural} running; restarting interrupts {them}",
                running.len()
            );
            let mut payload = Map::new();
            payload.insert("turns".into(), json!(running.len()));
            return Err(CoreError::Conflict { message, code: Some("turns_running".into()), payload: Some(payload) });
        }
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            spawn_restart();
        });
        Ok(HttpResponse::json(202, &json!({"restarting": true, "interrupted": running.len()})))
    })
}
