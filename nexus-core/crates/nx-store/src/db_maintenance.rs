//! Offline database reclamation, with a verified backup and atomic replacement (`db_maintenance.py`).

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nx_base::time::{local_strftime, now};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};

use crate::db::{SCHEMA_VERSION, database_lock, sibling};
use crate::error::{Error, Result};
use crate::threads::Store;

const CANONICAL: [&str; 7] =
    ["session", "message", "session_snapshot", "turn", "turn_request", "turn_tool", "session_usage"];

fn counts(db: &Connection) -> Result<Map<String, Value>> {
    CANONICAL
        .iter()
        .map(|table| {
            let count: i64 = db.query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))?;
            Ok(((*table).to_owned(), count.into()))
        })
        .collect()
}

fn pragma(db: &Connection, name: &str) -> Result<i64> {
    Ok(db.query_row(&format!("pragma {name}"), [], |r| r.get(0))?)
}

fn check_integrity(db: &Connection, what: &str) -> Result<()> {
    let result: String = db.query_row("pragma integrity_check", [], |r| r.get(0))?;
    if result != "ok" {
        return Err(Error::Store(format!("{what} failed integrity_check")));
    }
    Ok(())
}

/// Report (`apply` false) or perform offline compaction. Blocks.
pub fn compact_database(path: &Path, apply: bool) -> Result<Value> {
    if !path.is_file() {
        return Err(Error::value(format!("no database at {}", path.display())));
    }
    // The dry run is read-only, including no additive migrations or WAL checkpoint.
    let mut result = {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if pragma(&db, "user_version")? != SCHEMA_VERSION {
            return Err(Error::Store("offline compaction requires the current Nexus database schema".into()));
        }
        json!({
            "dry_run": !apply, "path": path.to_string_lossy(), "file_bytes": std::fs::metadata(path)?.len(),
            "free_bytes": pragma(&db, "page_size")? * pragma(&db, "freelist_count")?,
            "counts": counts(&db)?,
            "note": "Finished sessions will lose diagnostic events; canonical state is retained. Requires a stopped daemon and free disk for a full backup plus the new database.",
        })
    };
    if !apply {
        return Ok(result);
    }
    let lock = database_lock(path, true)?;
    let micros = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() % 1_000_000);
    let backup = sibling(path, &format!(".bak-{}-{micros:06}", local_strftime("%Y%m%d-%H%M%S", now())));
    let building = sibling(path, ".new");
    if building.exists() {
        return Err(Error::Store(format!("{} already exists; inspect it before retrying", building.display())));
    }
    // Backup before even additive migrations touch the source.
    {
        let source = Connection::open(path)?;
        let mut saved = Connection::open(&backup)?;
        rusqlite::backup::Backup::new(&source, &mut saved)?.run_to_completion(1000, Duration::ZERO, None)?;
        check_integrity(&saved, "backup")?;
    }
    let store = Store::open_with(path.to_path_buf(), true)?;
    let rebuilt = rebuild(&store, &building);
    store.close();
    let (removed, generation) = rebuilt?;
    // Source is checkpointed and all cooperating users are excluded. Never leave stale WAL files alongside the
    // replacement database.
    for suffix in ["-wal", "-shm"] {
        match std::fs::remove_file(sibling(path, suffix)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    std::fs::File::open(&building)?.sync_all()?;
    std::fs::rename(&building, path)?;
    drop(lock);
    result["dry_run"] = false.into();
    result["backup"] = backup.to_string_lossy().into_owned().into();
    result["removed_events"] = removed.into();
    result["after_bytes"] = std::fs::metadata(path)?.len().into();
    result["integrity_check"] = "ok".into();
    result["generation"] = generation.into();
    Ok(result)
}

fn rebuild(store: &Store, building: &Path) -> Result<(i64, String)> {
    let generation = store.log_generation().to_owned();
    let before = counts(&store.db().conn)?;
    let mut removed = 0;
    let sessions: Vec<String> = store.db().rows("select id from session", [], |r| r.get(0))?;
    let none = HashSet::new();
    for session in sessions {
        store.db().migrate_session_lifecycle(&session)?;
        while let Some(info) = store.compact_session(&session, now(), 0.0, &none, 5000)? {
            removed += info["removed"].as_i64().unwrap_or(0);
        }
    }
    while store.db().deduplicate_requests(50)? > 0 {}
    {
        let db = store.db();
        db.drain("pragma wal_checkpoint(truncate)")?;
        db.drain("pragma auto_vacuum = incremental")?;
        db.exec("vacuum into ?", [building.to_string_lossy()])?;
    }
    let verified = Connection::open(building)?;
    check_integrity(&verified, "compacted database")?;
    if counts(&verified)? != before {
        return Err(Error::Store("canonical record counts changed during compaction".into()));
    }
    let kept: String = verified.query_row("select generation from log where id = 1", [], |r| r.get(0))?;
    if kept != generation {
        return Err(Error::Store("log generation changed during compaction".into()));
    }
    if pragma(&verified, "auto_vacuum")? != 2 {
        return Err(Error::Store("compacted database did not enable incremental vacuum".into()));
    }
    Ok((removed, generation))
}
