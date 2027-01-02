//! The FTS index over titles, topics, user messages and final answers, its backfill and prompt history.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use nx_base::time::now;
use nx_types::{Message, Part};
use rusqlite::types::Value as Sql;
use rusqlite::{ToSql, params_from_iter};
use serde_json::{Map, Value, json};

use crate::db::{Db, parse};
use crate::error::Result;
use crate::sessions::archive_clause;

pub const EVENT_MIGRATION_BATCH: usize = 500;
/// Startup gets one bounded slice of the backfill; `search` continues the rest.
const SEARCH_MIGRATION: Duration = Duration::from_millis(250);
const SEARCH_MIGRATION_SEARCH: Duration = Duration::from_millis(25);
const NOTICE_PREFIXES: [&str; 3] = ["[Nexus notice", "[Notification", "→ Background Shell"];

/// What the user typed (without image placeholders) and the number of images.
pub(crate) fn prompt_text(message: &Message) -> (String, i64) {
    let placeholder = |text: &str| {
        text.strip_prefix("[Image ")
            .and_then(|t| t.strip_suffix(']'))
            .is_some_and(|t| t.len() == 1 && t.bytes().all(|b| b.is_ascii_uppercase()))
    };
    let mut out = String::new();
    let mut images = 0;
    for part in &message.parts {
        match part {
            Part::Text(t) if !placeholder(&t.text) => out.push_str(&t.text),
            Part::Image(_) => images += 1,
            _ => {}
        }
    }
    (out, images)
}

/// The text parts of a stored message, joined; reasoning, calls and results are not indexed.
fn assistant_text(parts: &str) -> String {
    let Ok(Value::Array(values)) = parse(parts) else { return String::new() };
    values.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect()
}

impl Db {
    pub(crate) fn insert_search_index(
        &self,
        session_id: &str,
        kind: &str,
        text: &str,
        message_id: Option<&str>,
    ) -> Result<i64> {
        self.exec(
            "insert into search_index (text, session_id, message_id, kind) values (?, ?, ?, ?)",
            (text, session_id, message_id, kind),
        )?;
        let rowid = self.conn.last_insert_rowid();
        self.exec(
            "insert into search_index_row (rowid, session_id, kind, message_id) values (?, ?, ?, ?)",
            (rowid, session_id, kind, message_id),
        )?;
        Ok(rowid)
    }

    pub(crate) fn delete_search_index(&self, condition: &str, params: &[&str], limit: Option<usize>) -> Result<usize> {
        let mut sql = format!("select rowid from search_index_row where {condition}");
        let limit = limit.map(|l| l as i64);
        let mut args: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
        if let Some(limit) = &limit {
            sql.push_str(" limit ?");
            args.push(limit);
        }
        let deleted =
            self.exec(&format!("delete from search_index where rowid in ({sql})"), params_from_iter(args.iter()))?;
        self.exec(&format!("delete from search_index_row where rowid in ({sql})"), params_from_iter(args.iter()))?;
        Ok(deleted)
    }

    pub(crate) fn index_message(&self, session_id: &str, message_id: &str, message: &Message) -> Result<()> {
        let (text, _) = prompt_text(message);
        if !nx_base::compat::py_strip(&text).is_empty() && !NOTICE_PREFIXES.iter().any(|p| text.starts_with(p)) {
            self.insert_search_index(session_id, "user", &text, Some(message_id))?;
        }
        Ok(())
    }

    pub(crate) fn index_title(&self, session_id: &str, title: &str) -> Result<()> {
        self.delete_search_index("session_id = ? and kind = 'title'", &[session_id], None)?;
        if !nx_base::compat::py_strip(title).is_empty() {
            self.insert_search_index(session_id, "title", title, None)?;
        }
        Ok(())
    }

    /// `(session_id, after_seq, through_seq)` for a turn's own messages: those after its `start_seq` up to the
    /// next turn's.
    fn turn_message_bounds(&self, turn_id: &str) -> Result<Option<(String, i64, Option<i64>)>> {
        let Some((session, start, started)) =
            self.one("select session_id, start_seq, started from turn where id = ?", [turn_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?))
            })?
        else {
            return Ok(None);
        };
        let following: Option<i64> = self.one(
            "select start_seq from turn where session_id = ? and (started > ? or (started = ? and id > ?)) order by started, id limit 1",
            (&session, started, started, turn_id),
            |r| r.get(0),
        )?;
        if following.is_some_and(|next| next <= start) {
            return Ok(None);
        }
        Ok(Some((session, start, following)))
    }

    /// The turn's last assistant text: `(session_id, message_id, text)`.
    fn final_answer(&self, turn_id: &str) -> Result<Option<(String, String, String)>> {
        let Some((session, after, through)) = self.turn_message_bounds(turn_id)? else { return Ok(None) };
        let rows: Vec<(String, String)> = self.rows(
            "select id, parts from message where session_id = ? and role = 'assistant' and seq > ? and (?3 is null or seq <= ?3) order by seq desc",
            (&session, after, through),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (id, parts) in rows {
            let text = assistant_text(&parts);
            if !nx_base::compat::py_strip(&text).is_empty() {
                return Ok(Some((session, id, text)));
            }
        }
        Ok(None)
    }

    /// Index the turn's last assistant text as `final_answer`. `replace` drops the turn's earlier row (recovery
    /// can restore a message after the turn closed); `once` skips a turn that already has a marker.
    pub(crate) fn index_final_answer(&self, turn_id: &str, replace: bool, once: bool) -> Result<()> {
        let Some(marker) = self.one("select final_answer_message_id from turn where id = ?", [turn_id], |r| {
            r.get::<_, Option<String>>(0)
        })?
        else {
            return Ok(());
        };
        if once && marker.is_some() {
            return Ok(());
        }
        if replace && let Some((session, after, through)) = self.turn_message_bounds(turn_id)? {
            let ids = "select id from message where session_id = ? and role = 'assistant' and seq > ? and seq <= ?";
            let through = through.unwrap_or(i64::MAX);
            let mut condition = self.rows(ids, (&session, after, through), |r| r.get::<_, String>(0))?;
            condition.sort();
            for id in &condition {
                self.delete_search_index(
                    "session_id = ? and kind = 'final_answer' and message_id = ?",
                    &[&session, id],
                    None,
                )?;
                self.exec("delete from search_final_answer where message_id = ?", [id])?;
            }
        }
        match self.final_answer(turn_id)? {
            None => {
                self.exec("update turn set final_answer_message_id = '' where id = ?", [turn_id])?;
            }
            Some((session, message, text)) => {
                self.insert_final_answer(&session, &message, &text)?;
                self.exec("update turn set final_answer_message_id = ? where id = ?", (&message, turn_id))?;
            }
        }
        Ok(())
    }

    /// Add one final answer unless that message already has a row.
    fn insert_final_answer(&self, session_id: &str, message_id: &str, text: &str) -> Result<()> {
        if !self.exists("select 1 from search_final_answer where message_id = ?", [message_id])? {
            self.insert_search_index(session_id, "final_answer", text, Some(message_id))?;
            self.exec(
                "insert into search_final_answer (message_id, session_id) values (?, ?)",
                (message_id, session_id),
            )?;
        }
        Ok(())
    }

    /// Index assistant history before the earliest surviving turn: each user message starts a segment whose
    /// last assistant text is that segment's final answer.
    fn index_session_gaps(&self, session_id: &str) -> Result<()> {
        let first_turn = || -> Result<Option<i64>> {
            self.scalar("select min(start_seq) from turn where session_id = ?", [session_id])
        };
        let through = first_turn()?;
        let rows: Vec<(String, i64, String, String)> = self.rows(
            "select id, seq, role, parts from message where session_id = ?1 and (?2 is null or seq <= ?2) order by seq",
            (session_id, through),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let flush = |candidate: &mut Option<(i64, String, String)>| -> Result<()> {
            if let Some((seq, id, text)) = candidate.take() {
                // A turn may have been created meanwhile; messages at or before its start are still uncovered.
                if first_turn()?.is_none_or(|from| seq <= from) {
                    self.insert_final_answer(session_id, &id, &text)?;
                }
            }
            Ok(())
        };
        let mut candidate = None;
        for (id, seq, role, parts) in rows {
            if role == "user" {
                flush(&mut candidate)?;
            } else if role == "assistant" {
                let text = assistant_text(&parts);
                if !nx_base::compat::py_strip(&text).is_empty() {
                    candidate = Some((seq, id, text));
                }
            }
        }
        flush(&mut candidate)
    }

    /// Build `search_index_row` for an existing FTS index once.
    pub(crate) fn migrate_search_rows(&self) -> Result<()> {
        let ready: Option<i64> =
            self.one("select search_row_ready from storage_metrics where id = 1", [], |r| r.get(0))?;
        if ready != Some(0) {
            return Ok(());
        }
        let started = Instant::now();
        let has_rows = self.transaction(|| {
            let has_rows = self.exists("select 1 from search_index limit 1", [])?;
            if has_rows {
                self.exec(
                    "insert or ignore into search_index_row (rowid, session_id, kind, message_id) select rowid, session_id, kind, message_id from search_index",
                    [],
                )?;
            }
            self.exec("update storage_metrics set search_row_ready = 1 where id = 1", [])?;
            Ok(has_rows)
        })?;
        if has_rows {
            let count: i64 = self.scalar("select count(*) from search_index_row", [])?;
            tracing::info!("migrated search_index_row: {count} rows in {} ms", started.elapsed().as_millis());
        }
        Ok(())
    }

    fn search_ready(&self) -> Result<Option<i64>> {
        self.one("select search_ready from storage_metrics where id = 1", [], |r| r.get(0))
    }

    pub(crate) fn migrate_search_index(&self) -> Result<()> {
        if self.search_ready()? == Some(0) {
            self.backfill_final_answers(EVENT_MIGRATION_BATCH, Some(SEARCH_MIGRATION))?;
        }
        Ok(())
    }

    /// Index one batch of pre-index turn answers, then uncovered session history. Returns how many turns or
    /// sessions it examined. `budget` bounds one call's work; when rows exist it still examines at least one.
    pub fn backfill_final_answers(&self, limit: usize, budget: Option<Duration>) -> Result<usize> {
        let Some((turn_start, coverage_start, ready)) = self.one(
            "select search_cursor, search_coverage_cursor, search_ready from storage_metrics where id = 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )?
        else {
            return Ok(0);
        };
        if ready != 0 || limit == 0 {
            return Ok(0);
        }
        let deadline = budget.map(|b| Instant::now() + b);
        let spent = |processed: usize| processed > 0 && deadline.is_some_and(|d| Instant::now() >= d);
        let mut processed = 0;
        self.transaction(|| {
            let mut turn_cursor = turn_start;
            let turns: Vec<(i64, String)> = self.rows(
                "select rowid, id from turn where rowid > ? and status != 'running' and final_answer_message_id is null order by rowid limit ?",
                (turn_cursor, limit as i64),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut turns_done = turns.len() < limit;
            for (rowid, id) in turns {
                if spent(processed) {
                    turns_done = false;
                    break;
                }
                self.index_final_answer(&id, false, true)?;
                turn_cursor = rowid;
                processed += 1;
            }
            if turns_done {
                // no unindexed terminal turns remain; skip marked and running rows
                let head: i64 = self.scalar("select coalesce(max(rowid), 0) from turn", [])?;
                turn_cursor = turn_cursor.max(head);
            }
            if turn_cursor != turn_start {
                self.exec("update storage_metrics set search_cursor = ? where id = 1", [turn_cursor])?;
            }
            let mut coverage_done = false;
            if turns_done {
                let remaining = limit.saturating_sub(processed);
                let mut cursor = coverage_start;
                let sessions: Vec<(i64, String)> = self.rows(
                    "select rowid, id from session where rowid > ? order by rowid limit ?",
                    (cursor, remaining as i64),
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                coverage_done = sessions.len() < remaining;
                for (rowid, id) in sessions {
                    if spent(processed) {
                        coverage_done = false;
                        break;
                    }
                    self.index_session_gaps(&id)?;
                    cursor = rowid;
                    processed += 1;
                }
                if cursor != coverage_start {
                    self.exec("update storage_metrics set search_coverage_cursor = ? where id = 1", [cursor])?;
                }
            }
            if turns_done && coverage_done {
                self.exec("update storage_metrics set search_ready = 1 where id = 1", [])?;
            }
            Ok(())
        })?;
        Ok(processed)
    }

    /// Sessions whose title, topic, user messages or final answers match every word of `q`, best first. One hit
    /// per session: the title when it matches, else the best-ranked message, with a snippet. A write method: it
    /// spends a slice of the deferred backfill.
    pub fn search(
        &self,
        q: &str,
        project_id: Option<&str>,
        archived: &str,
        limit: usize,
        kind: &str,
    ) -> Result<Vec<Map<String, Value>>> {
        self.search_scoped(q, project_id, archived, limit, kind, None)
    }

    /// Like [`Db::search`], but only Manager sessions owned by `agent` (legacy sessions without an owner are Nex's).
    pub fn search_agent(
        &self,
        q: &str,
        project_id: Option<&str>,
        archived: &str,
        limit: usize,
        kind: &str,
        agent: &str,
    ) -> Result<Vec<Map<String, Value>>> {
        self.search_scoped(q, project_id, archived, limit, kind, Some(agent))
    }

    fn search_scoped(
        &self,
        q: &str,
        project_id: Option<&str>,
        archived: &str,
        limit: usize,
        kind: &str,
        agent: Option<&str>,
    ) -> Result<Vec<Map<String, Value>>> {
        static WORD: LazyLock<Option<regex::Regex>> = LazyLock::new(|| regex::Regex::new(r"[\p{L}\p{N}_]+").ok());
        let words: Vec<&str> = WORD.as_ref().map(|w| w.find_iter(q).map(|m| m.as_str()).collect()).unwrap_or_default();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        if self.search_ready()? == Some(0) && self.conn.is_autocommit() {
            self.backfill_final_answers(EVENT_MIGRATION_BATCH, Some(SEARCH_MIGRATION_SEARCH))?;
        }
        let matching = words.iter().map(|w| format!("\"{w}\"*")).collect::<Vec<_>>().join(" ");
        let mut sql = "with matched as ( select i.session_id session_id, i.kind kind, i.message_id message_id, i.rowid rid, bm25(search_index) score from search_index i join session s on s.id = i.session_id left join session_snapshot ss on ss.session_id = s.id where search_index match ? and s.kind = ?".to_owned();
        let mut params = vec![Sql::from(matching.clone()), Sql::from(kind.to_owned())];
        if let Some(agent) = agent {
            sql.push_str(" and coalesce(nullif(json_extract(ss.data, '$.agent.id'), ''), 'nex') = ?");
            params.push(agent.to_owned().into());
        }
        if let Some(project) = project_id.filter(|p| !p.is_empty()) {
            sql.push_str(" and s.project_id = ?");
            params.push(project.to_owned().into());
        }
        sql.push_str(&archive_clause(archived)?.replace(" archived", " s.archived"));
        sql.push_str("), ranked as ( select session_id, kind, message_id, rid, score, min(score) over (partition by session_id) session_rank, row_number() over (partition by session_id order by case when kind = 'title' then 0 else 1 end, score) pick from matched) select session_id, kind, message_id, session_rank as rank, (select snippet(search_index, 0, '[', ']', '…', 12) from search_index where search_index.rowid = ranked.rid and search_index match ?) snippet from ranked where pick = 1 order by session_rank, session_id limit ?");
        params.push(matching.into());
        params.push((limit as i64).into());
        self.maps(&sql, params_from_iter(params))
    }

    /// Remember what the user sent, for Up-arrow recall in every client.
    pub fn record_prompt(&self, session_id: &str, message: &Message) -> Result<()> {
        let (text, images) = prompt_text(message);
        if !nx_base::compat::py_strip(&text).is_empty() || images > 0 {
            self.exec(
                "insert into prompt_history (session_id, text, image_count, created) values (?, ?, ?, ?)",
                (session_id, text, images, now()),
            )?;
        }
        Ok(())
    }

    /// The project's prompts, newest first, each distinct text once (at its newest use).
    pub fn prompt_history(&self, project_id: &str, q: &str, limit: usize, before: Option<i64>) -> Result<Vec<Value>> {
        let mut sql = "select max(h.id) id, h.text, h.image_count, h.session_id, h.created from prompt_history h join session s on s.id = h.session_id where s.project_id = ?".to_owned();
        let mut params = vec![Sql::from(project_id.to_owned())];
        if !q.is_empty() {
            sql.push_str(" and h.text like ? escape '\\'");
            let escaped = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            params.push(format!("%{escaped}%").into());
        }
        sql.push_str(" group by h.text, h.image_count");
        if let Some(before) = before {
            sql.push_str(" having max(h.id) < ?");
            params.push(before.into());
        }
        sql.push_str(" order by id desc limit ?");
        params.push((limit as i64).into());
        self.rows(&sql, params_from_iter(params), |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "text": r.get::<_, String>(1)?, "image_count": r.get::<_, i64>(2)?,
                      "session_id": r.get::<_, String>(3)?, "created": r.get::<_, f64>(4)?}))
        })
    }
}
