//! Payload migration, compaction, expiry, pruning, reclamation and protection (`store.py` maintenance).

use std::collections::{BTreeSet, HashMap, HashSet};

use nx_base::time::now;
use rusqlite::params_from_iter;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};

use crate::db::{Db, compact, lock, marks};
use crate::error::Result;
use crate::events::event_columns;
use crate::payloads;
use crate::threads::Store;

/// Rows one maintenance call looks through, so a scan that matches nothing still releases the lock soon.
const TURN_LINK_WINDOW: i64 = 1000;
const WIRE: &str = "('wire_request', 'wire_response', 'wire_event')";

fn sql(strings: impl IntoIterator<Item = String>) -> impl Iterator<Item = Sql> {
    strings.into_iter().map(Sql::Text)
}

impl Db {
    fn metric(&self, column: &str) -> Result<i64> {
        Ok(self.one(&format!("select {column} from storage_metrics where id = 1"), [], |r| r.get(0))?.unwrap_or(0))
    }

    /// Full reconciliation, reserved for a repair of an already-measured database.
    pub(crate) fn recompute_storage_metrics(&self) -> Result<()> {
        self.transaction(|| {
            self.exec(
                &format!("update storage_metrics set (event_count, payload_bytes, expired_bytes, wire_bytes, pending_events, event_stored_bytes) = (select count(*), coalesce(sum(case when payload_state = 'full' and payload_bytes >= 0 then payload_bytes else 0 end), 0), coalesce(sum(case when payload_state = 'expired' and payload_bytes >= 0 then payload_bytes else 0 end), 0), coalesce(sum(case when payload_state = 'full' and payload_bytes >= 0 and type in {WIRE} then payload_bytes else 0 end), 0), coalesce(sum(case when payload_bytes < 0 then 1 else 0 end), 0), coalesce(sum(max(stored_bytes, 0)), 0) from event), (body_count, body_bytes) = (select count(*), coalesce(sum(stored_bytes), 0) from event_body) where id = 1"),
                [],
            )?;
            Ok(())
        })
    }

    /// Build at most `limit` deferred partial indexes; progress is durable.
    pub fn ensure_payload_indexes(&self, limit: usize) -> Result<Value> {
        // Always check the catalog: an index added by a newer build must still be built on a ready database.
        let missing = self.indexes_missing()?;
        if missing.is_empty() {
            self.exec("update storage_metrics set indexes_ready = 1 where id = 1 and indexes_ready = 0", [])?;
            return Ok(json!({"built": 0, "ready": true, "remaining": 0}));
        }
        self.exec("update storage_metrics set indexes_ready = 0 where id = 1 and indexes_ready = 1", [])?;
        let built = limit.min(missing.len());
        for (_, ddl) in &missing[..built] {
            self.exec(ddl, [])?;
        }
        let remaining = missing.len() - built;
        if remaining == 0 {
            self.exec("update storage_metrics set indexes_ready = 1 where id = 1", [])?;
        }
        Ok(json!({"built": built, "ready": remaining == 0, "remaining": remaining}))
    }

    /// Measure and compress a bounded batch of legacy event rows; returns `{"rows", "remaining"}`.
    pub fn backfill_event_payloads(&self, limit: usize) -> Result<Value> {
        let cursor = self.metric("payload_cursor")?;
        let pending = self.metric("pending_events")?;
        if pending == 0 {
            // The scan below has no index on `payload_bytes`: it would walk every row to find nothing to do.
            return Ok(json!({"rows": 0, "remaining": 0}));
        }
        let rows: Vec<(i64, String, String)> = self.rows(
            "select id, type, data from event where id > ? and payload_bytes < 0 order by id limit ?",
            (cursor, limit as i64),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let Some(last) = rows.last().map(|r| r.0) else {
            if cursor == 0 {
                self.exec(
                    "update storage_metrics set payload_cursor = (select coalesce(max(id), 0) from event) where id = 1",
                    [],
                )?;
            }
            return Ok(json!({"rows": 0, "remaining": pending}));
        };
        self.transaction(|| {
            for (id, kind, data) in &rows {
                let raw = data.as_bytes();
                if payloads::is_wire(kind) {
                    let sha = payloads::body_sha(raw);
                    let (encoding, body) = payloads::encode_body(raw)?;
                    self.exec(
                        "insert or ignore into event_body (sha, encoding, body, raw_bytes, stored_bytes, refs, created) values (?, ?, ?, ?, ?, 0, ?)",
                        (&sha, encoding, &body, raw.len() as i64, body.len() as i64, now()),
                    )?;
                    let marker = payloads::stored_marker(&sha);
                    self.exec(
                        "update event set payload_bytes = ?, stored_bytes = ?, body_sha = ?, data = ? where id = ?",
                        (raw.len() as i64, marker.len() as i64, &sha, &marker, id),
                    )?;
                } else {
                    let size = raw.len() as i64;
                    self.exec("update event set payload_bytes = ?, stored_bytes = ? where id = ?", (size, size, id))?;
                }
            }
            self.exec("update storage_metrics set payload_cursor = ? where id = 1", [last])?;
            Ok(())
        })?;
        Ok(json!({"rows": rows.len(), "remaining": self.metric("pending_events")?}))
    }

    /// Upgrade retained whole-body requests in bounded, resumable batches.
    pub fn deduplicate_requests(&self, limit: usize) -> Result<usize> {
        let cursor: i64 = self.preference("storage.request_cursor")?.and_then(|c| c.parse().ok()).unwrap_or(0);
        let rows = self.rows(
            "select * from event where id > ? and type = 'wire_request' order by id limit ?",
            (cursor, limit as i64),
            event_columns,
        )?;
        let last = rows.last().map(|r| r.id);
        let count = rows.len();
        self.transaction(|| {
            for row in rows {
                if row.payload_state != payloads::FULL {
                    continue;
                }
                let data = self.event_data(&row)?;
                if payloads::is_expired(&data) {
                    continue;
                }
                let sha = payloads::store_body(&self.conn, &data, true)?;
                let marker = payloads::stored_marker(&sha);
                self.exec(
                    "update event set body_sha = ?, data = ?, stored_bytes = ?, payload_bytes = ? where id = ?",
                    (&sha, &marker, marker.len() as i64, payloads::payload_bytes(&data) as i64, row.id),
                )?;
            }
            if let Some(last) = last {
                self.set_preference("storage.request_cursor", Some(&last.to_string()))?;
            }
            Ok(())
        })?;
        Ok(count)
    }

    /// Attach old diagnostic events to a request turn, resumably and once each.
    pub fn backfill_wire_turn_ids(&self, limit: usize, window: Option<i64>) -> Result<usize> {
        let window = window.unwrap_or(TURN_LINK_WINDOW);
        let cursor = self.metric("turn_link_cursor")?;
        let rows: Vec<(i64, Option<String>, f64)> = self.rows(
            &format!("select id, session_id, time from event where id > ? and turn_link_checked = 0 and turn_id is null and type in {WIRE} and id <= ? order by id limit ?"),
            (cursor, cursor + window, limit as i64),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let Some(last) = rows.last().map(|r| r.0) else {
            // Remember the head so the next pass starts from it instead of re-walking the suffix.
            self.exec(
                "update storage_metrics set turn_link_cursor = min(?, (select coalesce(max(id), 0) from event)) where id = 1",
                [cursor + window],
            )?;
            return Ok(0);
        };
        self.transaction(|| {
            for (id, session, at) in &rows {
                let turn: Option<String> = self.one(
                    "select r.turn_id from turn_request r left join turn t on t.id = r.turn_id where r.session_id = ?1 and r.event_after < ?2 and ?3 >= r.started - 5 and ?3 <= coalesce(r.finished, t.finished, 9e18) + 5 and ?2 <= coalesce((select min(r2.event_after) from turn_request r2   where r2.session_id = r.session_id and r2.event_after > r.event_after), 9e18) order by r.event_after desc limit 1",
                    (session, id, at),
                    |r| r.get(0),
                )?;
                self.exec("update event set turn_id = ?, turn_link_checked = 1 where id = ?", (turn, id))?;
            }
            self.exec("update storage_metrics set turn_link_cursor = ? where id = 1", [last])?;
            Ok(rows.len())
        })
    }

    /// O(1) counters from `storage_metrics`; never scans event payloads.
    pub fn storage_inventory(&self) -> Result<Value> {
        let metrics = self.map("select * from storage_metrics where id = 1", [])?.unwrap_or_default();
        let get = |k: &str| metrics.get(k).and_then(Value::as_i64).unwrap_or(0);
        let pragma = |name: &str| self.scalar::<i64>(&format!("pragma {name}"), []);
        let (page, free) = (pragma("page_size")?, pragma("freelist_count")?);
        Ok(json!({
            "events": get("event_count"), "payload_bytes": get("payload_bytes"),
            "expired_bytes": get("expired_bytes"), "wire_bytes": get("wire_bytes"),
            "bodies": get("body_count"), "body_bytes": get("body_bytes"),
            "stored_event_bytes": get("event_stored_bytes"), "unmeasured_events": get("pending_events"),
            "payload_cursor": get("payload_cursor"), "turn_link_cursor": get("turn_link_cursor"),
            "indexes_ready": get("indexes_ready") != 0,
            "page_size": page, "page_count": pragma("page_count")?, "freelist_pages": free,
            "free_bytes": free * page,
            "file_bytes": std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0),
            "auto_vacuum": pragma("auto_vacuum")?,
        }))
    }

    pub fn compaction(&self, session_id: &str) -> Result<Option<Map<String, Value>>> {
        self.map("select * from session_compaction where session_id = ?", [session_id])
    }

    fn pinned_ranges(&self) -> Vec<(i64, i64)> {
        lock(&self.shared.pins).ranges.values().copied().collect()
    }

    /// Flush a bounded finished-session batch and announce it in the same transaction. The resync floor advances
    /// to the last removed id. Canonical messages, snapshots and execution records are never rewritten.
    fn compact_batch(
        &self,
        session_id: &str,
        seen_seq: i64,
        at: f64,
        idle_seconds: f64,
        protect: &HashSet<String>,
        batch: usize,
    ) -> Result<Option<Value>> {
        self.migrate_session_lifecycle(session_id)?;
        if protect.contains(session_id) || self.session_protected(session_id)? {
            return Ok(None);
        }
        if self.exists(
            "select 1 from message where session_id = ? and seq > ? and event_id is null limit 1",
            (session_id, seen_seq),
        )? {
            return Ok(None);
        }
        let Some(session) = self.session(session_id)? else { return Ok(None) };
        let archived = session.archived != 0;
        if !archived && session.updated > at - idle_seconds {
            return Ok(None);
        }
        // Events are appended in time order, so the newest id carries the latest time.
        let latest: Option<f64> = self.one(
            "select time from event where session_id = ? and type != 'session.compacted' order by id desc limit 1",
            [session_id],
            |r| r.get(0),
        )?;
        match latest {
            None => return Ok(None),
            Some(latest) if !archived && latest > at - idle_seconds => return Ok(None),
            Some(_) => {}
        }
        let ids: Vec<i64> = self.rows(
            "select id from event where session_id = ? and type != 'session.compacted' order by id limit ?",
            (session_id, batch.max(1) as i64),
            |r| r.get(0),
        )?;
        let (Some(&first), Some(&last)) = (ids.first(), ids.last()) else { return Ok(None) };
        let (low, high): (i64, i64) = (
            self.scalar("select min(id) from event where session_id = ?", [session_id])?,
            self.scalar("select max(id) from event where session_id = ?", [session_id])?,
        );
        if self.pinned_ranges().iter().any(|(start, end)| *start <= high && *end >= low) {
            return Ok(None);
        }
        let mut info =
            json!({"session_id": session_id, "first_id": first, "last_id": last, "removed": ids.len(), "time": at});
        self.transaction(|| {
            self.exec(
                "delete from event where session_id = ? and (id <= ? or type = 'session.compacted')",
                (session_id, last),
            )?;
            self.exec("update log set floor = max(floor, ?) where id = 1", [last])?;
            self.exec(
                "insert into session_compaction values (?, ?, ?, ?, ?) on conflict(session_id) do update set first_id = min(first_id, excluded.first_id), last_id = excluded.last_id, removed = removed + excluded.removed, time = excluded.time",
                (session_id, first, last, ids.len() as i64, at),
            )?;
            // Inserted directly to keep deletion and announcement atomic.
            let raw = compact(&info);
            self.exec(
                "insert into event (session_id, seq, time, type, data, payload_bytes, stored_bytes) values (?, 0, ?, 'session.compacted', ?, ?, ?)",
                (session_id, at, &raw, raw.len() as i64, raw.len() as i64),
            )?;
            self.exec("update log set head_high = max(head_high, ?) where id = 1", [self.conn.last_insert_rowid()])?;
            Ok(())
        })?;
        info["event"] = self.events(session_id, last, 1000, Some(&["session.compacted"]))?.pop().unwrap_or(Value::Null);
        Ok(Some(info))
    }

    /// Expire eligible diagnostic payloads oldest-first, keeping their envelopes. Exclusions apply before
    /// LIMIT, so a protected or pinned prefix cannot starve later payloads.
    pub fn expire_wire_payloads(
        &self,
        at: f64,
        byte_budget: Option<i64>,
        protect: &HashSet<String>,
        batch: usize,
    ) -> Result<Value> {
        let pinned = self.pinned_ranges();
        let mut params: Vec<Sql> = Vec::new();
        let session_filter = if protect.is_empty() {
            "1".to_owned()
        } else {
            params.extend(sql(protect.iter().cloned().collect::<BTreeSet<_>>()));
            format!("(e.session_id is null or e.session_id not in ({}))", marks(protect.len()))
        };
        let mut conditions = vec![
            "e.payload_state = 'full'".to_owned(),
            "e.payload_bytes >= 0".to_owned(),
            format!("e.type in {WIRE}"),
            format!(
                "(e.turn_id is not null and (t.id is null or (t.status in ('completed', 'failed', 'interrupted') and t.recovery != 'pending')) or (e.turn_id is null and {session_filter}))"
            ),
        ];
        for (start, end) in &pinned {
            conditions.push("not (e.id between ? and ?)".into());
            params.extend([Sql::from(*start), Sql::from(*end)]);
        }
        conditions.push(
            "not exists (select 1 from session_diagnostics d where d.session_id = e.session_id and d.keep = 1)".into(),
        );
        let base = format!(
            "select e.id, e.type, e.payload_bytes, e.expires from event e left join turn t on t.id = e.turn_id where {}",
            conditions.join(" and ")
        );
        type Due = (i64, String, i64, Option<f64>);
        let row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Due> { Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)) };
        let mut due_params = params.clone();
        due_params.extend([Sql::from(at), Sql::from(batch as i64)]);
        let due = self.rows(
            &format!("{base} and e.expires is not null and e.expires <= ? order by e.expires, e.id limit ?"),
            params_from_iter(due_params),
            row,
        )?;
        let metric = self.metric("wire_bytes")?;
        let started_over = byte_budget.is_some_and(|b| metric > b);
        let (mut expired, mut expired_bytes) = (0, 0_i64);
        self.transaction(|| {
            let mut expire = |(id, kind, size, deadline): &Due| -> Result<bool> {
                let encoded = compact(&payloads::compact_expired_marker(kind, *size, at, *deadline));
                let changed = self.exec(
                    "update event set payload_state = 'expired', data = ?, stored_bytes = ?, body_sha = null, expires = ? where id = ? and payload_state = 'full'",
                    (&encoded, encoded.len() as i64, at, id),
                )? > 0;
                if changed {
                    expired_bytes += (*size).max(0);
                    expired += 1;
                }
                Ok(changed)
            };
            // First honour deadlines, then expire the oldest eligible payloads only until it fits the budget.
            let mut done = 0;
            for item in &due {
                if expire(item)? {
                    done += item.2.max(0);
                }
            }
            let mut remaining = metric - done;
            if let Some(budget) = byte_budget.filter(|b| remaining > *b) {
                let mut more_params = params.clone();
                more_params.push(Sql::from(batch as i64));
                for item in self.rows(&format!("{base} order by e.id limit ?"), params_from_iter(more_params), row)? {
                    if remaining <= budget {
                        break;
                    }
                    if expire(&item)? {
                        remaining -= item.2.max(0);
                    }
                }
            }
            Ok(())
        })?;
        let remaining = self.metric("wire_bytes")?;
        Ok(json!({
            "expired": expired, "expired_bytes": expired_bytes, "wire_bytes": remaining,
            "over_budget": started_over || byte_budget.is_some_and(|b| remaining > b),
            "blocked": !protect.is_empty() || !pinned.is_empty(), "batches": i64::from(expired > 0),
        }))
    }

    /// Report, and only explicitly perform, bounded free-page reclamation. A full `VACUUM` is never automatic.
    pub fn reclaim_space(&self, dry_run: bool, max_pages: i64) -> Result<Value> {
        let before = self.storage_inventory()?;
        let (free, pages, auto) = (
            before["free_bytes"].as_i64().unwrap_or(0),
            before["freelist_pages"].as_i64().unwrap_or(0),
            before["auto_vacuum"].as_i64().unwrap_or(0),
        );
        let bounded = max_pages.max(0).min(pages);
        let mut plan = json!({
            "dry_run": dry_run, "before": before, "free_bytes": free, "bounded_pages": bounded,
            "strategy": if auto == 2 { "incremental_vacuum" } else {
                "full vacuum is required but is never automatic; run it offline when free disk allows"
            },
        });
        if dry_run || free == 0 || auto != 2 {
            plan["performed"] = false.into();
            return Ok(plan);
        }
        if bounded > 0 {
            self.drain(&format!("pragma incremental_vacuum({bounded})"))?;
            // Publish the smaller page count into the main file when readers allow it; PASSIVE never waits.
            self.drain("pragma wal_checkpoint(passive)")?;
        }
        let after = self.storage_inventory()?;
        // Progress, not mere attempt: an unchanged freelist is not work.
        plan["performed"] = (bounded > 0 && after["freelist_pages"].as_i64().unwrap_or(0) < pages).into();
        plan["after"] = after;
        Ok(plan)
    }

    /// Remove old terminal execution rows, keeping recovery evidence and recent turns.
    pub fn prune_turns(&self, at: f64, age_seconds: f64, keep_per_session: usize) -> Result<Value> {
        let cutoff = at - age_seconds;
        let removed = self.transaction(|| {
            let turns: Vec<(String, String)> = self.rows(
                "select id, session_id from turn where status != 'running' and recovery != 'pending' and coalesce(finished, started) < ? order by started",
                [cutoff],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut keep: HashMap<String, usize> = self
                .rows(
                    "select session_id, count(*) from turn where status != 'running' and recovery != 'pending' group by session_id",
                    [],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)),
                )?
                .into_iter()
                .collect();
            let mut protected = HashMap::new();
            let mut removed = 0;
            for (id, session) in &turns {
                if !protected.contains_key(session) {
                    protected.insert(session.clone(), self.session_protected(session)?);
                }
                if protected[session]
                    || self.exists(
                        "select 1 from mutation where turn_id = ? and (expires is null or expires >= ?)",
                        (id, at),
                    )?
                    || keep.get(session).copied().unwrap_or(0) <= keep_per_session
                {
                    continue;
                }
                removed += self.exec("delete from turn where id = ?", [id])?;
                if let Some(count) = keep.get_mut(session) {
                    *count -= 1;
                }
            }
            Ok(removed)
        })?;
        Ok(json!({"turns_removed": removed}))
    }

    /// Remove one bounded oldest prefix of diagnostic events and advance `floor`.
    pub fn prune_events(
        &self,
        at: f64,
        age_seconds: Option<f64>,
        byte_budget: Option<i64>,
        protect: &HashSet<String>,
        batch: usize,
    ) -> Result<Value> {
        let floor = self.log_floor()?;
        let head = self.log_head()?;
        let pins = self.pinned_ranges();
        let mut limit = head;
        let protected: BTreeSet<String> = protect.iter().cloned().collect();
        if !protected.is_empty() {
            let first: Option<i64> = self.scalar(
                &format!("select min(id) from event where session_id in ({})", marks(protected.len())),
                params_from_iter(&protected),
            )?;
            if let Some(first) = first {
                limit = limit.min(first - 1);
            }
        }
        if let Some(pinned) = pins.iter().map(|(start, _)| *start).min() {
            limit = limit.min(pinned - 1);
        }
        let pressure = || -> Result<Value> {
            let used = self.metric("payload_bytes")?;
            Ok(json!({"removed": 0, "floor": floor, "head": head, "protected": protected, "pinned": !pins.is_empty(),
                      "batches": 0, "retained_bytes": used, "over_budget": byte_budget.is_some_and(|b| used > b)}))
        };
        if limit <= 0 {
            return pressure();
        }
        let rows: Vec<(i64, f64, String, i64)> = self.rows(
            "select id, time, payload_state, payload_bytes from event where id <= ? order by id limit ?",
            (limit, batch.max(1) as i64),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let Some(newest) = rows.last().map(|r| r.0) else { return pressure() };
        let mut chosen: Option<i64> =
            age_seconds.and_then(|age| rows.iter().rev().find(|r| r.1 < at - age).map(|r| r.0));
        let measured = self.metric("payload_bytes")?;
        if let Some(budget) = byte_budget.filter(|b| measured > *b) {
            let overflow = measured - budget;
            let mut used = 0;
            let enough = rows.iter().find(|row| {
                if row.2 == "full" {
                    used += row.3.max(0);
                }
                used >= overflow
            });
            chosen = Some(chosen.unwrap_or(0).max(enough.map_or(newest, |r| r.0)));
        }
        let Some(chosen) = chosen else { return pressure() };
        let cutoff = chosen.min(limit);
        let removed = self.transaction(|| {
            let removed = self.exec("delete from event where id <= ?", [cutoff])?;
            self.exec("update log set floor = max(floor, ?) where id = 1", [cutoff])?;
            Ok(removed)
        })?;
        let retained = self.metric("payload_bytes")?;
        Ok(json!({"removed": removed, "floor": floor.max(cutoff), "head": head, "protected": protected,
                  "pinned": !pins.is_empty(), "batches": 1, "retained_bytes": retained,
                  "over_budget": byte_budget.is_some_and(|b| retained > b)}))
    }

    /// Unfinished execution and open lifecycle state protect diagnostics.
    pub fn protected_sessions(&self) -> Result<HashSet<String>> {
        // Incremental adoption: one legacy session per maintenance or startup call.
        let legacy =
            "from session s left join session_diagnostics d on s.id = d.session_id where coalesce(d.migrated, 0) = 0";
        if let Some(id) = self.one(&format!("select s.id {legacy} limit 1"), [], |r| r.get::<_, String>(0))? {
            self.migrate_session_lifecycle(&id)?;
        }
        let mut out: HashSet<String> = self
            .rows(
                "select session_id from turn_tool where state != 'inserted' union select session_id from turn where status = 'running' or recovery = 'pending' union select session_id from turn_request where status = 'started' union select session_id from wait_record where asked is not null and replied is null union select session_id from bash_job where started is not null and finished is null union select session_id from session_diagnostics where keep = 1",
                [],
                |r| r.get(0),
            )?
            .into_iter()
            .collect();
        // Until adopted, legacy logs cannot be touched by retention.
        out.extend(self.rows(&format!("select s.id {legacy}"), [], |r| r.get::<_, String>(0))?);
        Ok(out)
    }

    /// Whether `protected_sessions` would hold this one session: indexed lookups, not table scans.
    pub(crate) fn session_protected(&self, session_id: &str) -> Result<bool> {
        self.migrate_session_lifecycle(session_id)?;
        Ok(self.scalar::<i64>(
            "select exists (select 1 from turn_tool where session_id = ?1 and state != 'inserted') or exists (select 1 from turn where session_id = ?1 and (status = 'running' or recovery = 'pending')) or exists (select 1 from turn_request where session_id = ?1 and status = 'started') or exists (select 1 from wait_record where session_id = ?1 and asked is not null and replied is null) or exists (select 1 from bash_job where session_id = ?1 and started is not null and finished is null) or exists (select 1 from session_diagnostics where session_id = ?1 and keep = 1)",
            [session_id],
        )? == 1)
    }
}

// The methods below scan on a reader thread, so they never hold the writer lock while reading. They block:
// call them from a store job (`Store::steps`) or another thread that may wait.
impl Store {
    /// `protected_sessions` scanned on a read connection; the writer is used only while legacy sessions still
    /// await adoption.
    pub fn protected_sessions_snapshot(&self) -> Result<HashSet<String>> {
        let found = self.read_blocking(|db| {
            if db.exists(
                "select 1 from session s left join session_diagnostics d on s.id = d.session_id where coalesce(d.migrated, 0) = 0 limit 1",
                [],
            )? {
                return Ok(None);
            }
            db.protected_sessions().map(Some)
        })?;
        match found {
            Some(out) => Ok(out),
            None => self.db().protected_sessions(),
        }
    }

    /// Compact one finished session, after looking for unannounced messages without the writer lock: that look
    /// reads large messages' overflow pages, and a link is never removed.
    pub fn compact_session(
        &self,
        session_id: &str,
        at: f64,
        idle_seconds: f64,
        protect: &HashSet<String>,
        batch: usize,
    ) -> Result<Option<Value>> {
        let session = session_id.to_owned();
        let (seen, unlinked) = self.read_blocking(move |db| {
            let seen = db.last_message_seq(&session)?;
            let unlinked = db.exists(
                "select 1 from message where session_id = ? and seq <= ? and event_id is null limit 1",
                (&session, seen),
            )?;
            Ok((seen, unlinked))
        })?;
        if unlinked {
            return Ok(None);
        }
        self.db().compact_batch(session_id, seen, at, idle_seconds, protect, batch)
    }

    /// Give terminal turns' wire payloads their first expiry deadline, derived from durable `turn` state. A
    /// pending recovery blocks the schedule.
    pub fn schedule_wire_expiry(&self, success: f64, failure: f64, debug: f64, limit: usize) -> Result<Value> {
        let success = 0.0_f64.max(success).max(debug);
        let failure = 0.0_f64.max(failure).max(debug);
        let rows: Vec<(i64, String, f64)> = self.read_blocking(move |db| {
            db.rows(
                &format!("select e.id, t.status, t.finished from event e cross join turn t on t.id = e.turn_id where e.payload_state = 'full' and e.payload_bytes >= 0 and e.expires is null and e.type in {WIRE} and t.status in ('completed', 'failed', 'interrupted') and t.recovery != 'pending' and t.finished is not null order by e.id limit ?"),
                [limit as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })?;
        let set = "update event set expires = ? where id = ? and expires is null";
        {
            let db = self.db();
            db.transaction(|| {
                for (id, status, finished) in &rows {
                    let ttl = if status == "completed" { success } else { failure };
                    db.exec(set, (finished + ttl, id))?;
                }
                Ok(())
            })?;
        }
        // Events without a turn link remain eligible after the conservative lifetime.
        let cutoff = now() - failure;
        let unlinked: Vec<(i64, f64)> = self.read_blocking(move |db| {
            db.rows(
                &format!("select id, time from event where turn_id is null and expires is null and payload_state = 'full' and payload_bytes >= 0 and type in {WIRE} and time < ? order by id limit ?"),
                (cutoff, limit as i64),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })?;
        let db = self.db();
        db.transaction(|| {
            for (id, at) in &unlinked {
                db.exec(set, (at + failure, id))?;
            }
            Ok(())
        })?;
        Ok(json!({"scheduled": rows.len(), "unlinked": unlinked.len()}))
    }
}
