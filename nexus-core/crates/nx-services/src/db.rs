//! The services' own SQLite connections.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nx_types::CoreError;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value};

use crate::util::lock;

pub(crate) fn error(e: rusqlite::Error) -> CoreError {
    CoreError::Internal(format!("sqlite3: {e}"))
}

#[derive(Clone)]
pub(crate) struct Sqlite(Arc<Mutex<Connection>>);

impl Sqlite {
    pub fn open(path: &Path, schema: &str) -> Result<Self, CoreError> {
        if let Some(parent) = path.parent() {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|e| CoreError::Internal(e.to_string()))?;
        }
        let conn = Connection::open(path).map_err(error)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(error)?;
        conn.query_row("pragma journal_mode = wal", [], |_| Ok(())).map_err(error)?;
        conn.execute_batch(schema).map_err(error)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    /// A connection to an existing database other code owns (the main store), without touching its schema.
    pub fn open_raw(path: &Path) -> Result<Self, CoreError> {
        let conn = Connection::open(path).map_err(error)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(error)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, CoreError> {
        f(&lock(&self.0)).map_err(error)
    }

    /// Python's `with db:`.
    pub fn transaction<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, CoreError> {
        let conn = lock(&self.0);
        let tx =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate).map_err(error)?;
        let out = f(&tx).map_err(error)?;
        tx.commit().map_err(error)?;
        Ok(out)
    }
}

/// A row as Python's `dict(row)`.
pub(crate) fn row_map(row: &Row<'_>) -> rusqlite::Result<Map<String, Value>> {
    use rusqlite::types::ValueRef;
    let mut out = Map::new();
    for (i, name) in row.as_ref().column_names().into_iter().enumerate() {
        let value = match row.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => n.into(),
            ValueRef::Real(f) => f.into(),
            ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned().into(),
        };
        out.insert(name.to_owned(), value);
    }
    Ok(out)
}

pub(crate) fn rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Vec<Map<String, Value>>> {
    let mut statement = conn.prepare(sql)?;
    statement.query_map(params, row_map)?.collect()
}
