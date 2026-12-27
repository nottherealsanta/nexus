//! Helpers shared by the sections of `runtime.py`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use nx_config::ConfigFile;
use nx_store::Db;
use nx_types::{CoreError, EventSink, Project, Publish, StoredMessage};

use crate::Runtime;

pub(crate) type CoreResult<T> = Result<T, CoreError>;

pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

pub(crate) fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::Internal(error.to_string())
}

pub(crate) fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// `ConfigFile().read()["values"]`.
pub(crate) fn config_values() -> CoreResult<Value> {
    let read = ConfigFile::user().and_then(|file| file.read()).map_err(|e| invalid(e.to_string()))?;
    Ok(read["values"].clone())
}

/// `Path(path).resolve()`.
pub(crate) fn resolve(path: impl AsRef<Path>) -> PathBuf {
    nx_types::resolve_path(path.as_ref())
}

pub(crate) fn resolved(path: impl AsRef<Path>) -> String {
    resolve(path).to_string_lossy().into_owned()
}

/// The strings of a JSON list.
pub(crate) fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

pub fn project_json(p: &Project) -> Value {
    json!({"id": p.id, "path": p.path, "name": p.name, "created": p.created, "updated": p.updated,
           "revision": p.revision, "position": p.position, "status": p.status})
}

pub fn message_json(m: &StoredMessage) -> Value {
    let mut out = json!({"id": m.id, "session_id": m.session_id, "seq": m.seq, "created": m.created});
    if let Value::Object(message) = m.message.to_json() {
        for (key, value) in message {
            out[key.as_str()] = value;
        }
    }
    for (key, value) in [("delivery", &m.delivery), ("origin", &m.origin)] {
        if let Some(value) = value.as_deref().filter(|v| !v.is_empty()) {
            out[key] = value.into();
        }
    }
    if !m.notices.is_empty() {
        out["notices"] = Value::Array(m.notices.clone());
    }
    out
}

impl Runtime {
    /// A short synchronous read; does not wait for the writer.
    pub(crate) fn read_db<T>(&self, f: impl Fn(&Db) -> nx_store::Result<T>) -> CoreResult<T> {
        self.store.peek(f).map_err(CoreError::from)
    }

    /// A short synchronous write, for the callers Python runs synchronously.
    pub(crate) fn write_db<T>(&self, f: impl FnOnce(&Db) -> nx_store::Result<T>) -> CoreResult<T> {
        f(&self.store.db()).map_err(CoreError::from)
    }

    pub(crate) fn emit(&self, kind: &str, data: Value, session_id: Option<&str>) -> CoreResult<Value> {
        let to = Publish { session_id: session_id.map(str::to_owned), ..Publish::default() };
        self.bus.publish(kind, data, to)
    }
}
