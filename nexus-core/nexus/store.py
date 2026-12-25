"""SQLite storage for projects, sessions and messages (`<home>/nexus.db`).

A project is a directory on disk, unique by its resolved absolute path. A
session belongs to one project and runs in a `directory`: the project path
today, a worktree later (a session property, never a tool). A session runs one
agent (`nexus/agents.py`). Its `model` and `effort` are empty unless the user
chose them, in which case they override the agent's preference.

Sessions form a tree. `launched_by` records who started a session: `user` (a
client) or `agent` (another session's agent, through the `session` control
tool). `parent_id` is the session it was started from, and `parent_call_id` is
the tool call in the parent that started it. Deleting a session deletes its
descendants.

`session_snapshot` stores the JSON configuration a session froze at creation:
the agent, rendered prompt, tool descriptions, child catalog and the
session's `AGENTS.md` record (`nexus/snapshot.py`). `event` is the durable event
log: durable events in publish order; token deltas are live-only with
checkpointed request partials. Finished diagnostics compact with an announcement.
Session events are deleted with their session; global events (`session_id` null:
projects and `session.deleted` tombstones) are not. `log` holds this database's
log generation and retention floor (`nexus/eventlog.py`). Messages are
append-only rows in session order.

`turn`, `turn_request` and `turn_tool` are the durable execution lifecycle
(`nexus/recovery.py`). A `turn` row exists from the moment a prompt is accepted
until it finishes; `turn_request` records each provider request and the parts
that completed; `turn_tool` records each tool call from saved (never started)
through started and finished (result durable, not yet in context) to inserted
(result in the conversation). Rows cascade with their session. The message row's
`event_id` links a saved message to the `message.added` event that announced it,
so recovery can publish a missing announcement exactly once.

Each `turn_request` also records the `provider/model` ref and effort it ran
with, its token usage (the sum over its `turn_attempt` rows, each of which keeps
its own) and its reasoning time; `turn.ended` records the loop's `TurnEnd`.
`session_usage` is the per-session, per-model spend ledger: it references only
the session, so it outlives pruned turns. `turn_summaries` serves all of this as
`GET /api/session/{id}/turn` (TURN_SUMMARY_PLAN.md). Unknown usage is `null`,
never zero.
"""
from __future__ import annotations

import fcntl
import json
import logging
import os
import re
import secrets
import sqlite3
import sys
import threading
import time
from collections.abc import Iterable, Iterator
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from . import artifacts, payloads
from .codec import message_from_json, message_to_json, part_from_json, to_json
from .llmhub.types import Image, Message, Text, ToolCall, ToolResult, Usage
from .paths import home
from .storeio import LockedConnection, StoreThreads, acquire

SCHEMA = """
create table if not exists project (
  id text primary key,
  path text not null unique,
  name text not null,
  created real not null,
  updated real not null,
  revision integer not null default 1,
  hidden integer not null default 0,
  position integer not null default 0,
  status text not null default 'current'
);
create table if not exists session (
  id text primary key,
  project_id text not null references project(id) on delete cascade,
  directory text not null,
  title text not null,
  model text not null,
  permission text not null default 'allow',
  created real not null,
  updated real not null,
  effort text,
  agent text not null default 'build',
  parent_id text references session(id) on delete cascade,
  parent_call_id text,
  launched_by text not null default 'user',
  disabled_tools text not null default '[]',
  archived integer not null default 0,
  revision integer not null default 1,
  continued_from text,
  kind text not null default 'user',
  topic text,
  topic_seq integer not null default 0,
  fork text,
  report_to text,
  report_pending integer not null default 0,
  carried_to text,
  resume_marker text
);
create table if not exists event (
  id integer primary key autoincrement,
  session_id text references session(id) on delete cascade,
  seq integer not null,
  time real not null,
  type text not null,
  data text not null,
  payload_bytes integer not null default -1,
  stored_bytes integer not null default 0,
  payload_state text not null default 'full',
  body_sha text,
  turn_id text,
  expires real,
  turn_link_checked integer not null default 1
);
create index if not exists event_session on event(session_id, id);
create index if not exists event_wire_expiry on event(expires, id)
  where payload_state = 'full' and payload_bytes >= 0
    and type in ('wire_request', 'wire_response', 'wire_event');
create index if not exists event_turn on event(turn_id) where turn_id is not null;
create index if not exists event_wire_order on event(id)
  where payload_state = 'full' and payload_bytes >= 0
    and type in ('wire_request', 'wire_response', 'wire_event');
create index if not exists event_lifecycle on event(session_id, type, id)
  where type in ('bash.started', 'bash.finished', 'permission.asked', 'permission.replied',
                 'question.asked', 'question.replied');
create table if not exists wait_record (
  session_id text not null references session(id) on delete cascade,
  kind text not null,
  ident text not null,
  asked text,
  replied text,
  asked_at real,
  replied_at real,
  primary key (session_id, kind, ident)
);
create table if not exists bash_job (
  session_id text not null references session(id) on delete cascade,
  ident text not null,
  started text,
  finished text,
  primary key (session_id, ident)
);
create table if not exists session_diagnostics (
  session_id text primary key references session(id) on delete cascade,
  code_used integer not null default 0,
  keep integer not null default 0,
  migrated integer not null default 0
);
create table if not exists session_compaction (
  session_id text primary key references session(id) on delete cascade,
  first_id integer not null,
  last_id integer not null,
  removed integer not null,
  time real not null
);
create table if not exists event_body (
  sha text primary key,
  encoding text not null,
  body blob not null,
  raw_bytes integer not null,
  stored_bytes integer not null,
  refs integer not null default 0,
  created real not null
);
create table if not exists event_body_child (
  parent text not null references event_body(sha) on delete cascade,
  child text not null references event_body(sha),
  primary key (parent, child)
);
create index if not exists event_body_child_child on event_body_child(child);
create trigger if not exists body_child_insert after insert on event_body_child begin
  update event_body set refs = refs + 1 where sha = new.child;
end;
create trigger if not exists body_child_delete after delete on event_body_child begin
  update event_body set refs = refs - 1 where sha = old.child;
  delete from event_body where sha = old.child and refs <= 0;
end;
create table if not exists storage_metrics (
  id integer primary key check (id = 1),
  event_count integer not null default 0,
  payload_bytes integer not null default 0,
  expired_bytes integer not null default 0,
  wire_bytes integer not null default 0,
  body_count integer not null default 0,
  body_bytes integer not null default 0,
  event_stored_bytes integer not null default 0,
  pending_events integer not null default 0,
  payload_cursor integer not null default 0,
  turn_link_cursor integer not null default 0,
  indexes_ready integer not null default 0
);
create trigger if not exists event_metrics_insert after insert on event begin
  update storage_metrics set
    event_count = event_count + 1,
    payload_bytes = payload_bytes + case when new.payload_state = 'full' then max(new.payload_bytes, 0) else 0 end,
    expired_bytes = expired_bytes + case when new.payload_state = 'expired' then max(new.payload_bytes, 0) else 0 end,
    wire_bytes = wire_bytes + case when new.payload_state = 'full'
      and new.type in ('wire_request', 'wire_response', 'wire_event') then max(new.payload_bytes, 0) else 0 end,
    event_stored_bytes = event_stored_bytes + max(new.stored_bytes, 0),
    pending_events = pending_events + case when new.payload_bytes < 0 then 1 else 0 end
  where id = 1;
end;
create trigger if not exists event_metrics_delete after delete on event begin
  update storage_metrics set
    event_count = event_count - 1,
    payload_bytes = payload_bytes - case when old.payload_state = 'full' then max(old.payload_bytes, 0) else 0 end,
    expired_bytes = expired_bytes - case when old.payload_state = 'expired' then max(old.payload_bytes, 0) else 0 end,
    wire_bytes = wire_bytes - case when old.payload_state = 'full'
      and old.type in ('wire_request', 'wire_response', 'wire_event') then max(old.payload_bytes, 0) else 0 end,
    event_stored_bytes = event_stored_bytes - max(old.stored_bytes, 0),
    pending_events = pending_events - case when old.payload_bytes < 0 then 1 else 0 end
  where id = 1;
end;
create trigger if not exists event_metrics_update after update of payload_state, payload_bytes, stored_bytes on event begin
  update storage_metrics set
    payload_bytes = payload_bytes
      - case when old.payload_state = 'full' then max(old.payload_bytes, 0) else 0 end
      + case when new.payload_state = 'full' then max(new.payload_bytes, 0) else 0 end,
    expired_bytes = expired_bytes
      - case when old.payload_state = 'expired' then max(old.payload_bytes, 0) else 0 end
      + case when new.payload_state = 'expired' then max(new.payload_bytes, 0) else 0 end,
    wire_bytes = wire_bytes
      - case when old.payload_state = 'full'
          and old.type in ('wire_request', 'wire_response', 'wire_event') then max(old.payload_bytes, 0) else 0 end
      + case when new.payload_state = 'full'
          and new.type in ('wire_request', 'wire_response', 'wire_event') then max(new.payload_bytes, 0) else 0 end,
    event_stored_bytes = event_stored_bytes - max(old.stored_bytes, 0) + max(new.stored_bytes, 0),
    pending_events = pending_events
      - case when old.payload_bytes < 0 then 1 else 0 end
      + case when new.payload_bytes < 0 then 1 else 0 end
  where id = 1;
end;
create trigger if not exists event_body_ref_insert after insert on event when new.body_sha is not null begin
  update event_body set refs = refs + 1 where sha = new.body_sha;
end;
create trigger if not exists event_body_ref_link after update of body_sha on event
  when new.body_sha is not null and old.body_sha is not new.body_sha begin
  update event_body set refs = refs + 1 where sha = new.body_sha;
end;
create trigger if not exists event_body_ref_delete after delete on event when old.body_sha is not null begin
  update event_body set refs = refs - 1 where sha = old.body_sha;
  delete from event_body where sha = old.body_sha and refs <= 0;
end;
create trigger if not exists event_body_ref_unlink after update of body_sha on event
  when old.body_sha is not null and old.body_sha is not new.body_sha begin
  update event_body set refs = refs - 1 where sha = old.body_sha;
  delete from event_body where sha = old.body_sha and refs <= 0;
end;
create trigger if not exists event_body_metrics_insert after insert on event_body begin
  update storage_metrics set body_count = body_count + 1, body_bytes = body_bytes + new.stored_bytes where id = 1;
end;
create trigger if not exists event_body_metrics_delete after delete on event_body begin
  update storage_metrics set body_count = body_count - 1, body_bytes = body_bytes - old.stored_bytes where id = 1;
end;
create table if not exists log (
  id integer primary key check (id = 1),
  generation text not null,
  created real not null,
  floor integer not null default 0,
  head_high integer not null default 0
);
create table if not exists preference (
  name text primary key,
  value text
);
create table if not exists mutation (
  key text primary key,
  fingerprint text not null,
  operation text not null,
  target text not null,
  accepted real not null,
  state text not null,
  status integer,
  body text,
  turn_id text,
  resource text,
  resolved real,
  expires real
);
create index if not exists mutation_turn on mutation(turn_id);
create index if not exists mutation_expiry on mutation(expires);
create table if not exists turn_attempt (
  id text primary key,
  turn_id text not null references turn(id) on delete cascade,
  request_id text references turn_request(id) on delete cascade,
  session_id text not null references session(id) on delete cascade,
  attempt integer not null,
  status text not null,
  delay real,
  started real,
  finished real,
  error text,
  input_tokens integer,
  cached_input_tokens integer,
  output_tokens integer,
  reasoning_tokens integer
);
create index if not exists turn_attempt_request on turn_attempt(request_id, attempt);
create index if not exists turn_attempt_session on turn_attempt(session_id);
create index if not exists turn_attempt_turn on turn_attempt(turn_id);
create table if not exists session_snapshot (
  session_id text primary key references session(id) on delete cascade,
  data text not null,
  created real not null,
  version integer not null default 0
);
create table if not exists handoff (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  reason text not null,
  status text not null,
  started_at real not null,
  stopped_at real,
  finished_at real,
  to_session_id text,
  error text
);
create index if not exists handoff_session on handoff(session_id, started_at);
create index if not exists handoff_session_status on handoff(session_id, status, started_at);
create table if not exists message (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  seq integer not null,
  role text not null,
  parts text not null,
  created real not null,
  event_id integer,
  delivery text,
  origin text,
  notices text,
  unique (session_id, seq)
);
create table if not exists prompt_history (
  id integer primary key autoincrement,
  session_id text not null references session(id) on delete cascade,
  text text not null,
  image_count integer not null default 0,
  created real not null
);
create index if not exists prompt_history_session on prompt_history(session_id, id);
create table if not exists artifact (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  sha text not null,
  mime text not null,
  name text not null,
  bytes integer not null,
  source text not null,
  created real not null
);
create index if not exists artifact_session on artifact(session_id);
create index if not exists artifact_sha on artifact(sha);
create virtual table if not exists search_index using fts5(
  text, session_id unindexed, message_id unindexed, kind unindexed, tokenize = 'unicode61 remove_diacritics 2'
);
create table if not exists search_index_row (
  rowid integer primary key,
  session_id text not null,
  kind text not null,
  message_id text
);
create index if not exists search_index_row_session on search_index_row(session_id, kind);
create table if not exists search_final_answer (
  message_id text primary key,
  session_id text not null references session(id) on delete cascade
);
create index if not exists search_final_answer_session on search_final_answer(session_id);
drop table if exists file_observation;
create table if not exists turn (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  status text not null,
  started real not null,
  finished real,
  steps integer not null default 0,
  start_seq integer not null default 0,
  error text,
  recovery text not null default 'none',
  notice_id text,
  data text not null default '{}',
  ended text,
  final_answer_message_id text
);
create index if not exists turn_session on turn(session_id, started);
create index if not exists turn_session_seq on turn(session_id, start_seq);
create index if not exists turn_open on turn(status, recovery);
create table if not exists turn_request (
  id text primary key,
  turn_id text not null references turn(id) on delete cascade,
  session_id text not null references session(id) on delete cascade,
  step integer not null,
  status text not null,
  started real not null,
  finished real,
  event_after integer not null default 0,
  message_id text,
  stop text,
  response_id text,
  error text,
  parts text not null default '[]',
  data text not null default '{}',
  model text,
  effort text,
  input_tokens integer,
  cached_input_tokens integer,
  output_tokens integer,
  reasoning_tokens integer,
  reasoning_seconds real,
  first_output_at real,
  output_tps real
);
create index if not exists turn_request_turn on turn_request(turn_id, step);
create index if not exists turn_request_session_time on turn_request(session_id, event_after);
create table if not exists session_usage (
  session_id text not null references session(id) on delete cascade,
  model text not null,
  requests integer not null default 0,
  input_tokens integer not null default 0,
  cached_input_tokens integer not null default 0,
  output_tokens integer not null default 0,
  reasoning_tokens integer not null default 0,
  since real not null,
  primary key (session_id, model)
);
create table if not exists turn_tool (
  turn_id text not null references turn(id) on delete cascade,
  session_id text not null references session(id) on delete cascade,
  call_id text not null,
  name text not null,
  message_id text,
  arguments text not null default '',
  state text not null,
  started real,
  finished real,
  output text,
  is_error integer not null default 0,
  observations text not null default '[]',
  media text,
  diff text,
  shell text,
  primary key (turn_id, call_id)
);
create index if not exists turn_tool_call on turn_tool(session_id, call_id);
create index if not exists session_continued on session(continued_from);
create index if not exists session_parent on session(parent_id);
create index if not exists session_stale on session(updated) where archived = 0 and parent_id is null;
create index if not exists message_event on message(event_id);
create index if not exists message_user_created on message(session_id, created)
  where role = 'user' and notices is null;
create table if not exists manager_handle (
  session_id text primary key references session(id) on delete cascade,
  handle text not null unique
);
create table if not exists manager_audit (
  id integer primary key autoincrement,
  time real not null,
  episode_id text,
  turn_id text,
  tool text not null,
  target text,
  heard text,
  ok integer not null,
  result text
);
"""


LIFECYCLE_TYPES_SQL = ("'bash.started', 'bash.finished', 'permission.asked', 'permission.replied',"
                      " 'question.asked', 'question.replied'")
DEFERRED_INDEXES = (
    ("event_body_child_child", "create index if not exists event_body_child_child on event_body_child(child)"),
    # Only a hint for user-message lookups; no query names it, so reads stay correct (just unaided) until built.
    ("message_user_created",
     ("create index if not exists message_user_created on message(session_id, created)"
      " where role = 'user' and notices is null")),
    ("event_wire_expiry",
     ("create index if not exists event_wire_expiry on event(expires, id)"
      " where payload_state = 'full' and payload_bytes >= 0"
      " and type in ('wire_request', 'wire_response', 'wire_event')")),
    ("event_turn",
     "create index if not exists event_turn on event(turn_id) where turn_id is not null"),
    ("event_wire_order",
     ("create index if not exists event_wire_order on event(id)"
      " where payload_state = 'full' and payload_bytes >= 0"
      " and type in ('wire_request', 'wire_response', 'wire_event')")),
    ("event_lifecycle",
     ("create index if not exists event_lifecycle on event(session_id, type, id)"
      " where type in ('bash.started', 'bash.finished', 'permission.asked', 'permission.replied',"
      " 'question.asked', 'question.replied')")),
)
_STORAGE_METRICS_DDL = """create table if not exists storage_metrics (
  id integer primary key check (id = 1),
  event_count integer not null default 0,
  payload_bytes integer not null default 0,
  expired_bytes integer not null default 0,
  wire_bytes integer not null default 0,
  body_count integer not null default 0,
  body_bytes integer not null default 0,
  pending_events integer not null default 0,
  payload_cursor integer not null default 0,
  turn_link_cursor integer not null default 0,
  indexes_ready integer not null default 0,
  search_cursor integer not null default 0,
  search_coverage_cursor integer not null default 0,
  search_dedupe_ready integer not null default 0,
  search_ready integer not null default 0,
  search_row_ready integer not null default 0,
  tool_output_cursor integer not null default 0,
  image_cursor integer not null default 0
);"""


def _migration_schema() -> str:
    """SCHEMA with the heavy partial indexes left for maintenance to build.

    Existing databases must not spend their startup opening on a table-wide
    index build. The tables, columns and triggers are still created here; the
    indexes are built one per maintenance pass by
    `Store.ensure_payload_indexes`, and their progress is reported in metrics.
    """
    names = {name for name, _ in DEFERRED_INDEXES}
    out: list[str] = []
    skipping = False
    for line in SCHEMA.splitlines():
        stripped = line.strip()
        if any(stripped.startswith(f"create index if not exists {name} ") for name in names):
            skipping = True
        if not skipping:
            out.append(line)
        if skipping and stripped.endswith(";"):
            skipping = False
    return "\n".join(out)


SCHEMA_VERSION = 1  # fresh databases get this version; additive payload storage migrates in place
EVENT_MIGRATION_BATCH = 500
SEARCH_MIGRATION_SECONDS = 0.25  # startup gets one bounded slice; search() continues the rest
SEARCH_MIGRATION_SEARCH_SECONDS = 0.025
DELETE_BUDGET_MS = 15.0
# Children before parents. Large-row tables take small sub-batches, with rows over the byte threshold deleted one
# at a time, so one statement stays bounded. Artifact rows stay for the final cascade so blob hashes cannot be lost.
DELETE_TABLES = (
    ("turn_attempt", 200, None, None),
    ("turn_tool", 100, None, None),
    ("turn_request", 100, None, None),
    ("turn", 100, None, None),
    ("message", 20, "parts", 65536),
    ("event", 50, "data", 16384),
    ("search_final_answer", 200, None, None),
    ("prompt_history", 200, None, None),
    ("search_index", 5, None, None),
    ("session_snapshot", 1, None, None),
    ("wait_record", 200, None, None),
    ("bash_job", 200, None, None),
    ("session_diagnostics", 200, None, None),
    ("session_compaction", 200, None, None),
    ("session_usage", 200, None, None),
    ("manager_handle", 200, None, None),
)

log = logging.getLogger(__name__)

# Rows one maintenance call looks through, so a scan that matches nothing still releases the writer lock soon.
TURN_LINK_WINDOW = 1000
IMAGE_SCAN_WINDOW = 200
TOOL_SCAN_WINDOW = 500


class StoreError(RuntimeError):
    """The database cannot be opened without risking its contents."""


def _sidecars(path: Path) -> list[Path]:
    return [path.with_name(path.name + suffix) for suffix in ("-wal", "-shm")]


def _stored_version(path: Path) -> int | None:
    """`user_version` of a database that holds tables; None when it is empty; raises if unreadable."""
    probe = sqlite3.connect(f"{path.resolve().as_uri()}?mode=ro", uri=True)
    try:
        tables = probe.execute("select count(*) from sqlite_master").fetchone()[0]
        return probe.execute("pragma user_version").fetchone()[0] if tables else None
    finally:
        probe.close()


def _backup_path(path: Path, version: int | str) -> Path:
    stamp = time.strftime("%Y%m%d-%H%M%S")
    candidate = path.with_name(f"{path.name}.v{version}-{stamp}.bak")
    n = 1
    while candidate.exists():
        n += 1
        candidate = path.with_name(f"{path.name}.v{version}-{stamp}-{n}.bak")
    return candidate


def _build_fresh(path: Path) -> None:
    """Create a complete, versioned database at `path` and close it (no WAL files are left)."""
    for leftover in (path, *_sidecars(path)):
        leftover.unlink(missing_ok=True)
    db = sqlite3.connect(path)
    try:
        db.execute("pragma auto_vacuum = incremental")
        db.execute("pragma journal_mode = wal")
        db.executescript(SCHEMA)
        db.execute(f"pragma user_version = {SCHEMA_VERSION}")
        db.commit()
        if db.execute("pragma quick_check").fetchone()[0] != "ok":
            raise StoreError(f"new database failed its integrity check: {path}")
    finally:
        db.close()


def prepare_database(path: Path) -> Path | None:
    """Make `path` a database of the current schema; return where the old one was kept, if any.

    A database from another schema version is never migrated or read. It is
    moved, with its WAL files, to `<name>.v<version>-<timestamp>.bak` (a rename,
    so nothing is rewritten) and a new database starts in its place. The new
    database is built and checked beside the old one first, so a failure at any
    step leaves the old database where it was. A database from a newer Nexus is
    left alone and refused.
    """
    exists = path.exists() and path.stat().st_size > 0
    try:
        version = _stored_version(path) if exists else None
        label: int | str = version if version is not None else 0
    except sqlite3.DatabaseError:
        version, label = -1, "unreadable"
    if version == SCHEMA_VERSION:
        return None
    if version is not None and version > SCHEMA_VERSION:
        raise StoreError(f"{path} has schema version {version}; this Nexus reads version {SCHEMA_VERSION}")
    building = path.with_name(path.name + ".new")
    try:
        _build_fresh(building)
        if version is None:  # missing, or empty with no tables: nothing to keep
            for leftover in _sidecars(path):
                leftover.unlink(missing_ok=True)
            os.replace(building, path)
            return None
        backup = _backup_path(path, label)
        moved: list[tuple[Path, Path]] = []
        try:
            for source in (path, *_sidecars(path)):
                if source.exists():
                    target = backup.with_name(backup.name + source.name[len(path.name):])
                    os.replace(source, target)
                    moved.append((source, target))
            os.replace(building, path)
        except BaseException:
            for source, target in reversed(moved):  # put the old database back
                os.replace(target, source)
            raise
    finally:
        for leftover in (building, *_sidecars(building)):
            leftover.unlink(missing_ok=True)
    log.warning("database schema %s is not version %s: kept it as %s and started a new database",
                label, SCHEMA_VERSION, backup)
    return backup


def database_lock(path: Path, *, exclusive: bool = False) -> Any:
    """Cooperate with offline maintenance; held for the entire Store lifetime."""
    lock = path.with_name(path.name + ".lock").open("a+b")
    try:
        fcntl.flock(lock, (fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH) | fcntl.LOCK_NB)
    except BlockingIOError:
        lock.close()
        raise StoreError("database is in use; stop the daemon and other database users before compacting") from None
    return lock


def new_id(prefix: str) -> str:
    return f"{prefix}_{int(time.time() * 1000):x}{secrets.token_hex(4)}"


def new_generation() -> str:
    """A fresh identifier for one database's event log."""
    return f"log_{secrets.token_hex(8)}"


USAGE_COLUMNS = ("input_tokens", "cached_input_tokens", "output_tokens", "reasoning_tokens")
USAGE_KEYS = ("input", "cached", "output", "reasoning")  # their names in the API
UNKNOWN_MODEL = "unknown"  # ledger key for a request whose model was never recorded
TURN_PAGE = 50
TURN_PAGE_MAX = 200
OPEN_TURNS_MAX = 500  # turns one open or older-history page returns, at most
MUTATION_BODY_MAX = 64 * 1024  # retained response bytes; larger results replay as a bounded accepted record


def _archive_clause(mode: str) -> str:
    """SQL for a session-list archive filter (`exclude`, `only` or `include`)."""
    try:
        return {"exclude": " and archived = 0", "only": " and archived = 1", "include": ""}[mode]
    except KeyError as exc:
        raise ValueError("archived must be 'exclude', 'only' or 'include'") from exc


def _usage_values(row: sqlite3.Row) -> tuple[int, ...] | None:
    """A row's four usage columns, or `None` when it never reported usage."""
    if row["input_tokens"] is None:
        return None
    return tuple(row[c] or 0 for c in USAGE_COLUMNS)


def _usage_json(row: sqlite3.Row) -> dict[str, int] | None:
    """API usage (`input`, `cached`, `output`, `reasoning`); `None` is unknown, never zeros."""
    values = _usage_values(row)
    return dict(zip(USAGE_KEYS, values, strict=True)) if values is not None else None


REMOVED = 2  # `project.hidden` of a project the user removed from Nexus (see `Store.unregister_project`)


@dataclass(frozen=True, slots=True)
class Project:
    id: str
    path: str
    name: str
    created: float
    updated: float
    revision: int = 1
    hidden: int = 0  # 1 = the Manager's project; 2 = removed by the user (sessions kept, kind "detached")
    position: int = 0  # user-defined display order among the user's projects
    status: str = "current"  # "current" | "passive" | "inactive"


@dataclass(frozen=True, slots=True)
class Session:
    id: str
    project_id: str
    directory: str
    title: str
    model: str  # provider/model chosen by the user; "" = the agent's or the default
    permission: str  # "ask" | "allow"
    created: float
    updated: float
    effort: str | None = None  # chosen by the user; None = the agent's or the provider's default
    agent: str = "build"
    parent_id: str | None = None  # the session this one was launched from
    parent_call_id: str | None = None  # the parent's tool call that launched it
    launched_by: str = "user"  # "user" | "agent" | "automation"
    disabled_tools: str = "[]"  # JSON list of tool names turned off for this session
    archived: int = 0  # 0/1; archive/unarchive applies to the whole tree
    revision: int = 1  # monotonic configuration revision (expected-revision preconditions)
    continued_from: str | None = None  # the session whose handoff summary this one starts from
    kind: str = "user"  # "user" | "manager" | "detached" | "btw"
    topic: str | None = None  # one sentence about what the session is for, written lazily (nexus/manager/topics.py)
    topic_seq: int = 0  # the message sequence the topic was written from
    fork: str | None = None  # JSON {"parent_id", "inherited"} for a fork child (runtime `session` agent "fork")
    report_to: str | None = None  # parent waiting for this child's finished report (wait: false)
    report_pending: int = 0  # 1 until that report is delivered
    carried_to: str | None = None  # continuation session this child was carried into across a handoff
    resume_marker: str | None = None  # JSON {"with", "report_to"} for a child interrupted with an ancestor
    last_user_message_at: float | None = None  # latest persisted user message timestamp (excluding structured notices)
    run_started_at: float | None = None  # start of the latest non-notice turn; a steer does not change it

    def disabled(self) -> set[str]:
        return set(json.loads(self.disabled_tools or "[]"))

    def fork_info(self) -> dict[str, Any] | None:
        """`{"parent_id", "inherited"}` for a fork: the parent it copied and how many leading messages it copied."""
        return json.loads(self.fork) if self.fork else None


@dataclass(frozen=True, slots=True)
class StoredMessage:
    id: str
    session_id: str
    seq: int
    message: Message
    created: float
    delivery: str | None = None
    origin: str | None = None  # who put this message here when it was not the user at a client: "manager"
    notices: tuple[dict[str, Any], ...] = ()  # structured Core notices attached to this message (never sent to the model)


_LAST_USER_MESSAGE_AT_SQL = (
    "(select max(m.created) from message m"
    " where m.session_id = session.id and m.role = 'user' and m.notices is null)"
    " as last_user_message_at"
)
_RUN_STARTED_AT_SQL = (
    "(select max(t.started) from turn t"
    " where t.session_id = session.id and coalesce(json_extract(t.data, '$.notice'), 0) = 0"
    " and coalesce((select m.notices from message m"
    "  where m.session_id = t.session_id and m.seq > t.start_seq and m.role = 'user'"
    "  order by m.seq limit 1), '') = '')"
    " as run_started_at"
)


class Store:
    def __init__(self, path: Path | None = None, *, _locked: bool = False) -> None:
        self.path = path or home() / "nexus.db"
        self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        self._database_lock = None if _locked else database_lock(self.path)
        self.backup: Path | None = prepare_database(self.path)
        self._lock = threading.RLock()  # whoever holds it is the one thread using the write connection
        self._is_reader = False
        self.db = LockedConnection(sqlite3.connect(self.path, check_same_thread=False), self._lock)
        self.db.row_factory = sqlite3.Row
        self.db.execute("pragma journal_mode = wal")
        self.db.execute("pragma foreign_keys = on")
        self.db.execute("pragma recursive_triggers = on")
        self.db.execute("pragma synchronous = normal")  # WAL + normal: safe across crashes, fast per-event commits
        self.db.execute("pragma wal_autocheckpoint = 0")  # storeio.WalCheckpointer checkpoints off the loop
        self.db.execute("pragma cache_size = -65536")  # 64 MB writer cache: small delete batches touch many cold pages
        self.db.execute("pragma temp_store = memory")  # statement journals in RAM: a full temp volume must not read as "unable to open database file"
        self._pins: dict[int, tuple[int, int]] = {}
        self._pin_seq = 0
        self._delete_progress: dict[tuple[str, ...], tuple[int, int, int]] = {}
        self.pressure_bytes: int | None = None
        self.on_pressure: Any = None
        self._pressure_notified = False
        self._migrate_payload_storage()
        self._migrate_search_rows()
        self._migrate_search_index()
        self._generation = self._ensure_log()
        # Detached and btw sessions are kept in memory so streams can filter them without a query per event.
        self._hidden: set[str] = {r["id"] for r in self.db.execute("select id from session where kind not in ('user', 'manager')")}
        # The async facade (docs/daemon.md § Storage threading): `await store.w.x(...)` runs a method on the
        # writer thread, `await store.r.x(...)` runs a read method in a snapshot on a read-only connection.
        self._threads = StoreThreads(self, READ_METHODS)
        self.w = self._threads.w
        self.r = self._threads.r

    def _open_reader(self) -> Store:
        """A read-only view of this database for one reader thread: same methods, its own connection and lock."""
        reader = object.__new__(Store)
        reader.path = self.path
        reader._lock = threading.RLock()
        reader._is_reader = True
        raw = sqlite3.connect(f"{self.path.as_uri()}?mode=ro", uri=True, check_same_thread=False)
        reader.db = LockedConnection(raw, reader._lock)
        reader.db.row_factory = sqlite3.Row
        reader.db.execute("pragma query_only = on")
        reader._generation = self._generation
        reader._hidden = self._hidden
        reader._pins = self._pins
        reader.backup = None
        reader._database_lock = None
        reader.pressure_bytes = None
        reader.on_pressure = None
        reader._pressure_notified = False
        reader._pin_seq = 0
        return reader

    # -- additive payload storage -------------------------------------------

    def _migrate_payload_storage(self) -> None:
        """Add the payload lifecycle and search columns/tables to an existing database in place.

        The schema version deliberately does not change: an older 0.10 database
        keeps its projects, sessions, messages, snapshots and event ids instead
        of being renamed and replaced. Added columns are defaulted. Existing
        rows start as `payload_bytes = -1` (unmeasured); the resumable backfill
        measures them later. `turn.final_answer_message_id` lets the search
        backfill skip turns already indexed when they closed. Heavy partial
        indexes are deliberately *not* built during this startup method.
        """
        event_columns = {row["name"] for row in self.db.execute("pragma table_info(event)")}
        added_payload = "payload_bytes" not in event_columns
        additions = {
            "payload_bytes": "integer not null default -1",
            "stored_bytes": "integer not null default 0",
            "payload_state": "text not null default 'full'",
            "body_sha": "text",
            "turn_id": "text",
            "expires": "real",
            "turn_link_checked": "integer not null default 0",
        }
        with self.db:
            for name, definition in additions.items():
                if name not in event_columns:
                    self.db.execute(f"alter table event add column {name} {definition}")
        # Create the metric table with its current columns, then add any that an
        # earlier payload-storage build lacked. Triggers must not reference a
        # missing column when SCHEMA is applied below.
        self.db.execute(_STORAGE_METRICS_DDL)
        metric_columns = {row["name"] for row in self.db.execute("pragma table_info(storage_metrics)")}
        intermediate_search = "search_legacy_cursor" in metric_columns
        metric_additions = {
            "event_stored_bytes": "integer not null default 0",
            "pending_events": "integer not null default 0",
            "payload_cursor": "integer not null default 0",
            "turn_link_cursor": "integer not null default 0",
            "indexes_ready": "integer not null default 0",
            "search_cursor": "integer not null default 0",
            "search_coverage_cursor": "integer not null default 0",
            "search_dedupe_ready": "integer not null default 0",
            "search_ready": "integer not null default 0",
            "search_row_ready": "integer not null default 0",
            "tool_output_cursor": "integer not null default 0",
            "image_cursor": "integer not null default 0",
        }
        with self.db:
            for name, definition in metric_additions.items():
                if name not in metric_columns:
                    self.db.execute(f"alter table storage_metrics add column {name} {definition}")
        self._migrate_manager_columns()
        self.db.executescript("drop trigger if exists event_body_ref_link; drop trigger if exists event_body_ref_unlink;")
        self.db.executescript(_migration_schema())
        request_columns = {row["name"] for row in self.db.execute("pragma table_info(turn_request)")}
        for name, definition in {"partial": "text", "http_status": "integer", "ttfb": "real", "wire_started": "real",
                                "first_output_at": "real", "output_tps": "real"}.items():
            if name not in request_columns:
                self.db.execute(f"alter table turn_request add column {name} {definition}")
        if "version" not in {row["name"] for row in self.db.execute("pragma table_info(session_snapshot)")}:
            with self.db:
                self.db.execute("alter table session_snapshot add column version integer not null default 0")
        turn_columns = {row["name"] for row in self.db.execute("pragma table_info(turn)")}
        if "final_answer_message_id" not in turn_columns:
            with self.db:
                self.db.execute("alter table turn add column final_answer_message_id text")
        with self.db:
            row = self.db.execute("select 1 from storage_metrics where id = 1").fetchone()
            if row is None:
                # All pre-payload rows are unmeasured. Counting rows is a
                # metadata scan, not a payload read; do not run the full SUM
                # reconciliation unless a partial payload build already left
                # measured rows behind (a development/repair case only).
                total = self.db.execute("select count(*) from event").fetchone()[0]
                # If this migration just added payload_bytes, every row is
                # unmeasured by definition; do not probe the payload column.
                measured = None if added_payload else self.db.execute(
                    "select 1 from event where payload_bytes >= 0 limit 1").fetchone()
                self.db.execute(
                    "insert into storage_metrics (id, event_count, pending_events) values (1, ?, ?)",
                    (total, total if measured is None else 0))
                if measured is not None:
                    self._recompute_storage_metrics()
            existing = {row["name"] for row in self.db.execute(
                "select name from sqlite_master where type = 'index'")}
            ready = all(name in existing for name, _ in DEFERRED_INDEXES)
            self.db.execute("update storage_metrics set indexes_ready = ? where id = 1", (1 if ready else 0,))
        if intermediate_search:
            # A development build indexed final answers before the dedupe table
            # existed: adopt those rows once, then run the wider coverage pass.
            # The marker and reset commit together, so a crash retries cleanly.
            dedupe_ready = self.db.execute(
                "select search_dedupe_ready from storage_metrics where id = 1").fetchone()[0]
            if not dedupe_ready:
                with self.db:
                    self.db.execute(
                        "insert or ignore into search_final_answer (message_id, session_id)"
                        " select message_id, session_id from search_index"
                        " where kind = 'final_answer' and message_id is not null"
                        " and session_id in (select id from session)")
                    self.db.execute(
                        "update storage_metrics set search_cursor = 0, search_coverage_cursor = 0,"
                        " search_dedupe_ready = 1, search_ready = 0 where id = 1")

    def _migrate_manager_columns(self) -> None:
        """Add the Manager's columns to an existing 0.10 database in place (schema version unchanged)."""
        wanted = {
            "project": {"hidden": "integer not null default 0"},
            "session": {"kind": "text not null default 'user'", "topic": "text",
                        "topic_seq": "integer not null default 0", "fork": "text",
                        "report_to": "text", "report_pending": "integer not null default 0",
                        "carried_to": "text", "resume_marker": "text"},
            "message": {"origin": "text", "notices": "text"},
            "turn_tool": {"diff": "text", "shell": "text"},
        }
        project_columns = {row["name"] for row in self.db.execute("pragma table_info(project)")}
        added_order = "position" not in project_columns
        with self.db:
            for table, columns in wanted.items():
                present = {row["name"] for row in self.db.execute(f"pragma table_info({table})")}
                for name, definition in columns.items():
                    if name not in present:
                        self.db.execute(f"alter table {table} add column {name} {definition}")
            project_columns = {row["name"] for row in self.db.execute("pragma table_info(project)")}
            for name, definition in {
                "position": "integer not null default 0",
                "status": "text not null default 'current'",
            }.items():
                if name not in project_columns:
                    self.db.execute(f"alter table project add column {name} {definition}")
            if added_order:
                # Existing projects keep their creation order as the initial order.
                rows = self.db.execute(
                    "select id from project where hidden = 0 order by created, id").fetchall()
                for index, row in enumerate(rows):
                    self.db.execute("update project set position = ? where id = ?", (index, row["id"]))

    def _recompute_storage_metrics(self) -> None:
        """Full reconciliation, reserved for a repair of an already-measured database."""
        row = self.db.execute(
            "select count(*),"
            " coalesce(sum(case when payload_state = 'full' and payload_bytes >= 0 then payload_bytes else 0 end), 0),"
            " coalesce(sum(case when payload_state = 'expired' and payload_bytes >= 0 then payload_bytes else 0 end), 0),"
            " coalesce(sum(case when payload_state = 'full' and payload_bytes >= 0"
            "   and type in ('wire_request', 'wire_response', 'wire_event') then payload_bytes else 0 end), 0),"
            " coalesce(sum(case when payload_bytes < 0 then 1 else 0 end), 0),"
            " coalesce(sum(max(stored_bytes, 0)), 0)"
            " from event").fetchone()
        body = self.db.execute(
            "select count(*), coalesce(sum(stored_bytes), 0) from event_body").fetchone()
        with self.db:
            self.db.execute(
                "update storage_metrics set event_count = ?, payload_bytes = ?, expired_bytes = ?,"
                " wire_bytes = ?, pending_events = ?, event_stored_bytes = ?,"
                " body_count = ?, body_bytes = ? where id = 1",
                (row[0], row[1], row[2], row[3], row[4], row[5], body[0], body[1]),
            )

    def ensure_payload_indexes(self, *, limit: int = 1) -> dict[str, Any]:
        """Build at most `limit` deferred partial indexes; progress is durable."""
        # Always check the catalog (a few rows): an index added to DEFERRED_INDEXES by a newer build must still
        # be built on a database already marked ready.
        existing = {item["name"] for item in self.db.execute(
            "select name from sqlite_master where type = 'index'")}
        if all(name in existing for name, _ in DEFERRED_INDEXES):
            self.db.execute("update storage_metrics set indexes_ready = 1 where id = 1 and indexes_ready = 0")
            self.db.commit()
            return {"built": 0, "ready": True, "remaining": 0}
        self.db.execute("update storage_metrics set indexes_ready = 0 where id = 1 and indexes_ready = 1")
        self.db.commit()
        built = 0
        for name, ddl in DEFERRED_INDEXES:
            if name in existing:
                continue
            if built >= max(0, limit):
                break
            with self.db:
                self.db.execute(ddl)
            existing.add(name)
            built += 1
        remaining = sum(1 for name, _ in DEFERRED_INDEXES if name not in existing)
        if remaining == 0:
            with self.db:
                self.db.execute("update storage_metrics set indexes_ready = 1 where id = 1")
        return {"built": built, "ready": remaining == 0, "remaining": remaining}

    def backfill_event_payloads(self, *, limit: int = EVENT_MIGRATION_BATCH) -> dict[str, int]:
        """Measure and compress a bounded batch of legacy event rows.

        Work is selected after a durable rowid cursor and stopped by LIMIT, so
        a measured region is not rescanned. The remaining count comes from the
        trigger-maintained `pending_events` counter, never from `count(*)`.
        """
        metric = self.db.execute(
            "select payload_cursor, pending_events from storage_metrics where id = 1").fetchone()
        cursor = metric["payload_cursor"] if metric else 0
        pending = metric["pending_events"] if metric else 0
        if pending == 0:
            # Nothing anywhere is unmeasured (the trigger-maintained counter says
            # so), and the scan below has no index on `payload_bytes`: it would
            # walk every row after the cursor to find out it has nothing to do.
            # Retention runs on the event loop, so that scan is a client stall.
            return {"rows": 0, "remaining": 0}
        rows = self.db.execute(
            "select id, time, type, data from event where id > ? and payload_bytes < 0"
            " order by id limit ?", (cursor, max(0, limit))).fetchall()
        if not rows:
            if cursor == 0:
                with self.db:
                    self.db.execute(
                        "update storage_metrics set payload_cursor ="
                        " (select coalesce(max(id), 0) from event) where id = 1")
            return {"rows": 0, "remaining": pending}
        with self.db:
            for row in rows:
                raw = row["data"].encode("utf-8")
                if row["type"] in payloads.WIRE_TYPES:
                    sha = payloads.body_sha(raw)
                    encoding, body = payloads.encode_body(raw)
                    self.db.execute(
                        "insert or ignore into event_body"
                        " (sha, encoding, body, raw_bytes, stored_bytes, refs, created)"
                        " values (?, ?, ?, ?, ?, 0, ?)",
                        (sha, encoding, body, len(raw), len(body), time.time()))
                    marker = payloads.stored_marker(sha)
                    self.db.execute(
                        "update event set payload_bytes = ?, stored_bytes = ?, body_sha = ?, data = ?"
                        " where id = ?",
                        (len(raw), len(marker.encode("utf-8")), sha, marker, row["id"]))
                else:
                    self.db.execute(
                        "update event set payload_bytes = ?, stored_bytes = ? where id = ?",
                        (len(raw), len(raw), row["id"]))
            self.db.execute("update storage_metrics set payload_cursor = ? where id = 1", (rows[-1]["id"],))
        remaining = self.db.execute(
            "select pending_events from storage_metrics where id = 1").fetchone()[0]
        return {"rows": len(rows), "remaining": remaining}

    def deduplicate_requests(self, *, limit: int = 50) -> int:
        """Upgrade retained whole-body requests in bounded, resumable batches."""
        cursor = int(self.preference("storage.request_cursor") or 0)
        rows = self.db.execute(
            "select * from event where id > ? and type = 'wire_request' order by id limit ?",
            (cursor, max(0, limit))).fetchall()
        with self.db:
            for row in rows:
                if row["payload_state"] != payloads.FULL:
                    continue
                data = payloads.event_data(self.db, row)
                if payloads.is_expired(data):
                    continue
                sha = payloads.store_body(self.db, data, request=True)
                marker = payloads.stored_marker(sha)
                self.db.execute("update event set body_sha = ?, data = ?, stored_bytes = ?, payload_bytes = ? where id = ?",
                                (sha, marker, len(marker.encode()), payloads.payload_bytes(data), row["id"]))
            if rows:
                self.db.execute("insert into preference values ('storage.request_cursor', ?)"
                                " on conflict(name) do update set value = excluded.value", (str(rows[-1]["id"]),))
        return len(rows)

    def backfill_wire_turn_ids(self, *, limit: int = EVENT_MIGRATION_BATCH,
                               window: int = TURN_LINK_WINDOW) -> int:
        """Attach old diagnostic events to a request turn, resumably and once each.

        A durable rowid cursor and `turn_link_checked` marker mean rows that do
        not match any request are retired instead of being selected forever.
        The request match is bounded by its start/finish times and by the next
        request's watermark, so an event is not attributed across a turn gap.
        """
        metric = self.db.execute(
            "select turn_link_cursor from storage_metrics where id = 1").fetchone()
        cursor = metric["turn_link_cursor"] if metric else 0
        rows = self.db.execute(
            "select id, session_id, time from event where id > ? and turn_link_checked = 0"
            " and turn_id is null and type in ('wire_request', 'wire_response', 'wire_event')"
            " and id <= ? order by id limit ?", (cursor, cursor + window, max(0, limit))).fetchall()
        if not rows:
            # Nothing left in the range: remember the head so the next pass starts
            # from it instead of re-walking the whole suffix every minute.
            with self.db:
                self.db.execute(
                    "update storage_metrics set turn_link_cursor ="
                    " min(?, (select coalesce(max(id), 0) from event)) where id = 1", (cursor + window,))
            return 0
        checked = 0
        with self.db:
            for row in rows:
                request = self.db.execute(
                    "select r.turn_id from turn_request r left join turn t on t.id = r.turn_id"
                    " where r.session_id = ? and r.event_after < ?"
                    " and ? >= r.started - 5"
                    " and ? <= coalesce(r.finished, t.finished, 9e18) + 5"
                    " and ? <= coalesce((select min(r2.event_after) from turn_request r2"
                    "   where r2.session_id = r.session_id and r2.event_after > r.event_after), 9e18)"
                    " order by r.event_after desc limit 1",
                    (row["session_id"], row["id"], row["time"], row["time"], row["id"])).fetchone()
                self.db.execute(
                    "update event set turn_id = ?, turn_link_checked = 1 where id = ?",
                    (request["turn_id"] if request is not None else None, row["id"]))
                checked += 1
            self.db.execute(
                "update storage_metrics set turn_link_cursor = ? where id = 1", (rows[-1]["id"],))
        return checked

    def storage_inventory(self) -> dict[str, Any]:
        """O(1) counters from storage_metrics; never scans event payloads."""
        metrics = self.db.execute("select * from storage_metrics where id = 1").fetchone()
        page = self.db.execute("pragma page_size").fetchone()[0]
        pages = self.db.execute("pragma page_count").fetchone()[0]
        free = self.db.execute("pragma freelist_count").fetchone()[0]
        auto = self.db.execute("pragma auto_vacuum").fetchone()[0]
        return {
            "events": metrics["event_count"] if metrics else 0,
            "payload_bytes": metrics["payload_bytes"] if metrics else 0,
            "expired_bytes": metrics["expired_bytes"] if metrics else 0,
            "wire_bytes": metrics["wire_bytes"] if metrics else 0,
            "bodies": metrics["body_count"] if metrics else 0,
            "body_bytes": metrics["body_bytes"] if metrics else 0,
            "stored_event_bytes": metrics["event_stored_bytes"] if metrics else 0,
            "unmeasured_events": metrics["pending_events"] if metrics else 0,
            "payload_cursor": metrics["payload_cursor"] if metrics else 0,
            "turn_link_cursor": metrics["turn_link_cursor"] if metrics else 0,
            "indexes_ready": bool(metrics["indexes_ready"]) if metrics else False,
            "page_size": page,
            "page_count": pages,
            "freelist_pages": free,
            "free_bytes": free * page,
            "file_bytes": self.path.stat().st_size if self.path.exists() else 0,
            "auto_vacuum": auto,
        }

    def _ensure_log(self) -> str:
        """This database's log generation; created once and kept across restarts."""
        with self.db:
            self.db.execute(
                "update log set head_high = max(head_high, (select coalesce(max(id), 0) from event))"
                " where id = 1")
        row = self.db.execute("select generation from log where id = 1").fetchone()
        if row is None:
            highest = self.db.execute("select coalesce(max(id), 0) from event").fetchone()[0]
            with self.db:
                self.db.execute(
                    "insert into log (id, generation, created, floor, head_high) values (1, ?, ?, 0, ?)",
                    (new_generation(), time.time(), highest))
            row = self.db.execute("select generation from log where id = 1").fetchone()
        return row["generation"]

    def set_wal_truncate(self, threshold: int | None) -> None:
        """Maintenance is idle (threshold bytes) or busy (None): the checkpointer truncates a WAL above it."""
        threads = getattr(self, "_threads", None)
        if threads is not None:
            threads.checkpointer.truncate_above = threshold

    def close(self) -> None:
        if not self._is_reader and hasattr(self, "_threads"):
            self._threads.shutdown()
        self.db.close()
        if self._database_lock is not None:
            self._database_lock.close()

    # -- projects ------------------------------------------------------------

    def project_for_path(self, path: str, name: str | None = None, *, hidden: bool = False) -> tuple[Project, bool]:
        """The project at `path`, created if missing. Returns (project, created).

        An existing row is returned unchanged, including a project whose status is `inactive`.
        """
        resolved = str(Path(path).expanduser().resolve())
        if not Path(resolved).is_dir():
            raise ValueError(f"{resolved} is not a directory")
        row = self.db.execute("select * from project where path = ?", (resolved,)).fetchone()
        if row and row["hidden"] == REMOVED:
            return self._restore_project(row["id"], name), True
        if row:
            return Project(**row), False
        now = time.time()
        position = self.db.execute(
            "select coalesce(max(position), -1) + 1 from project where hidden = 0").fetchone()[0]
        project = Project(new_id("prj"), resolved, name or Path(resolved).name or resolved, now, now, 1,
                          int(hidden), position, "current")
        with self.db:
            self.db.execute(
                "insert into project (id, path, name, created, updated, revision, hidden, position, status)"
                " values (?, ?, ?, ?, ?, 1, ?, ?, ?)",
                (project.id, project.path, project.name, now, now, int(hidden), position, "current"))
        return project, True

    def _restore_project(self, project_id: str, name: str | None) -> Project:
        """Register a removed project's path again: it returns at the end of the rail, current, with its sessions."""
        position = self.db.execute(
            "select coalesce(max(position), -1) + 1 from project where hidden = 0").fetchone()[0]
        with self.db:
            self.db.execute(
                "update project set hidden = 0, status = 'current', position = ?, updated = ?,"
                " revision = revision + 1" + (", name = ?" if name else "") + " where id = ?",
                (position, time.time(), *([name] if name else []), project_id))
            self.db.execute("update session set kind = 'user' where project_id = ? and kind = 'detached'",
                            (project_id,))
        self._hidden.difference_update(
            {r["id"] for r in self.db.execute("select id from session where project_id = ?", (project_id,))})
        return self.project(project_id)  # type: ignore[return-value]

    def unregister_project(self, project_id: str) -> list[str]:
        """Take a project out of Nexus's lists without deleting anything.

        The project row and every session stay in the database; the sessions become kind `detached`, which every
        default list, search, snapshot and event stream already excludes. Opening the same path again restores
        them. Returns the ids of the sessions that left the lists.
        """
        with self.db:
            ids = [r["id"] for r in self.db.execute(
                "select id from session where project_id = ? and kind = 'user'", (project_id,))]
            if self.db.execute("update project set hidden = ?, updated = ?, revision = revision + 1"
                               " where id = ? and hidden = 0", (REMOVED, time.time(), project_id)).rowcount == 0:
                raise ValueError(f"no project {project_id}")
            self.db.execute("update session set kind = 'detached' where project_id = ? and kind = 'user'",
                            (project_id,))
        self._hidden.update(ids)
        return ids

    def projects(self, *, hidden: bool = False) -> list[Project]:
        """The user's projects in their saved order. `hidden=True` also returns the Manager's own project."""
        clause = "" if hidden else " where hidden = 0"
        return [Project(**r) for r in self.db.execute(
            f"select * from project{clause} order by position, created, id")]

    def project(self, project_id: str) -> Project | None:
        row = self.db.execute("select * from project where id = ?", (project_id,)).fetchone()
        return Project(**row) if row else None

    def update_project(self, project_id: str, *, name: str | None = None, status: str | None = None,
                       expected_revision: int | None = None) -> Project | None:
        if name is None and status is None:
            return self.project(project_id)
        if status is not None and status not in ("current", "passive", "inactive"):
            raise ValueError("project status must be 'current', 'passive' or 'inactive'")
        fields, values = [], []
        if name is not None:
            fields.append("name = ?")
            values.append(name)
        if status is not None:
            fields.append("status = ?")
            values.append(status)
        fields.append("updated = ?")
        values.append(time.time())
        fields.append("revision = revision + 1")
        with self.db:
            if expected_revision is not None:
                row = self.db.execute(
                    f"update project set {', '.join(fields)} where id = ? and revision = ?",
                    (*values, project_id, expected_revision))
            else:
                row = self.db.execute(
                    f"update project set {', '.join(fields)} where id = ?", (*values, project_id))
            if row.rowcount == 0:
                return None
        return self.project(project_id)

    def reorder_project(self, project_id: str, *, before: str | None = None, after: str | None = None,
                        use_before: bool = True) -> list[Project]:
        """Move one visible project before or after another, or to an end.

        `use_before` says which key the caller supplied: `before=None` means the
        end and `after=None` means the start. The order is applied against the
        current rows, never a stale list from a client, and every visible project
        is renumbered in one transaction.
        """
        with self.db:
            rows = self.db.execute(
                "select id from project where hidden = 0 order by position, created, id").fetchall()
            ids = [row["id"] for row in rows]
            if project_id not in ids:
                raise ValueError(f"no project {project_id}")
            neighbour = before if use_before else after
            if neighbour is not None and neighbour not in ids:
                raise ValueError(f"no project {neighbour}")
            ids.remove(project_id)
            if use_before:
                index = len(ids) if before is None else ids.index(before)
            else:
                index = 0 if after is None else ids.index(after) + 1
            ids.insert(index, project_id)
            for position, id in enumerate(ids):
                self.db.execute("update project set position = ? where id = ?", (position, id))
        return self.projects()

    def delete_project(self, project_id: str) -> bool:
        with self.db:
            return self.db.execute("delete from project where id = ?", (project_id,)).rowcount > 0

    # -- sessions ------------------------------------------------------------

    def create_session(self, project: Project, *, title: str, agent: str, model: str = "", permission: str = "allow",
                       effort: str | None = None, parent: Session | None = None, parent_call_id: str | None = None,
                       launched_by: str = "user", disabled_tools: list[str] | None = None,
                       snapshot: dict[str, Any] | None = None, directory: str | None = None,
                       continued_from: str | None = None, kind: str = "user",
                       fork: dict[str, Any] | None = None,
                       inherit: list[StoredMessage] | None = None) -> Session:
        """`inherit`: a fork's copy of its parent's messages, stored as its first messages in the same transaction
        (original `created`, `delivery` and `origin` kept; not search-indexed again, the parent's copy is)."""
        now = time.time()
        directory = parent.directory if parent else (directory or project.path)
        disabled = json.dumps(sorted(set(disabled_tools or [])))
        if kind not in ("user", "manager", "btw"):
            raise ValueError("kind must be 'user', 'manager' or 'btw'")
        last_user = max((item.created for item in (inherit or ())
                         if item.message.role == "user" and not item.notices), default=None)
        session = Session(new_id("ses"), project.id, directory, title, model, permission, now, now, effort, agent,
                          parent.id if parent else None, parent_call_id, launched_by, disabled, 0, 1, continued_from,
                          kind, fork=json.dumps(fork) if fork is not None else None,
                          last_user_message_at=last_user)
        with self.db:
            self.db.execute(
                "insert into session (id, project_id, directory, title, model, permission, created, updated, effort, agent,"
                " parent_id, parent_call_id, launched_by, disabled_tools, continued_from, kind, fork)"
                " values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (session.id, session.project_id, directory, session.title, model, permission, now, now, effort, agent,
                 session.parent_id, parent_call_id, launched_by, disabled, continued_from, kind, session.fork),
            )
            if snapshot is not None:
                self.db.execute(
                    "insert into session_snapshot (session_id, data, created, version) values (?, ?, ?, ?)",
                    (session.id, json.dumps(snapshot), now, time.time_ns()))
            for seq, item in enumerate(inherit or (), 1):
                self.db.execute(
                    "insert into message (id, session_id, seq, role, parts, created, event_id, origin, delivery, notices)"
                    " values (?, ?, ?, ?, ?, ?, null, ?, ?, ?)",
                    (new_id("msg"), session.id, seq, item.message.role,
                     json.dumps(message_to_json(item.message)["parts"]), item.created, item.origin, item.delivery,
                     json.dumps(list(item.notices)) if item.notices else None))
            self.db.execute("update project set updated = ? where id = ?", (now, project.id))
            self.db.execute("insert into session_diagnostics (session_id, migrated) values (?, 1)", (session.id,))
            self._index_title(session.id, session.title)
        if kind not in ("user", "manager"):
            self._hidden.add(session.id)
        return session

    def is_hidden(self, session_id: str | None) -> bool:
        """Whether a session's events are excluded from the default stream."""
        return session_id is not None and session_id in self._hidden

    def snapshot(self, session_id: str) -> dict[str, Any] | None:
        row = self.db.execute("select data from session_snapshot where session_id = ?", (session_id,)).fetchone()
        return json.loads(row["data"]) if row else None

    @property
    def _cache_key(self) -> str:
        return str(self.path)

    def snapshots_shared(self, session_ids: list[str]) -> dict[str, dict[str, Any]]:
        """Parsed snapshots by session id (sessions without one are absent), for list views.

        Each snapshot's `version` (new on every write; Core is the only writer) says whether the parsed copy kept
        from an earlier call is still current, so unchanged snapshots are neither read nor parsed again. The parsed
        dicts are shared: callers must not mutate them.
        """
        out: dict[str, dict[str, Any]] = {}
        for i in range(0, len(session_ids), 500):
            chunk = session_ids[i:i + 500]
            marks = ",".join("?" * len(chunk))
            stale: list[str] = []
            for r in self.db.execute(
                    f"select session_id, version from session_snapshot where session_id in ({marks})", chunk):
                hit = _SNAPSHOT_PARSED.get((self._cache_key, r["session_id"]))
                if hit is not None and hit[0] == r["version"]:
                    out[r["session_id"]] = hit[1]
                else:
                    stale.append(r["session_id"])
            for j in range(0, len(stale), 500):
                part = stale[j:j + 500]
                for r in self.db.execute(
                        f"select session_id, data, version from session_snapshot"
                        f" where session_id in ({','.join('?' * len(part))})", part):
                    try:
                        parsed = json.loads(r["data"])
                    except ValueError:
                        continue  # absent: the per-session path raises the same error where it is handled
                    if len(_SNAPSHOT_PARSED) >= _SNAPSHOT_PARSED_MAX:
                        _SNAPSHOT_PARSED.clear()
                    _SNAPSHOT_PARSED[(self._cache_key, r["session_id"])] = (r["version"], parsed)
                    out[r["session_id"]] = parsed
        return out

    def session_links(self) -> tuple[dict[str, list[str]], dict[str, str]]:
        """Every session's child ids (by `created`, as `children`) and its newest continuation (as `continuation_of`)."""
        children: dict[str, list[str]] = {}
        continued: dict[str, str] = {}
        for r in self.db.execute(
                "select id, parent_id, continued_from from session order by created, rowid"):
            if r["parent_id"] is not None:
                children.setdefault(r["parent_id"], []).append(r["id"])
            if r["continued_from"] is not None:
                continued[r["continued_from"]] = r["id"]
        return children, continued

    def set_snapshot(self, session_id: str, snapshot: dict[str, Any]) -> None:
        with self.db:
            self.db.execute(
                "insert into session_snapshot (session_id, data, created, version) values (?, ?, ?, ?)"
                " on conflict(session_id) do update set data = excluded.data, version = excluded.version",
                (session_id, json.dumps(snapshot), time.time(), time.time_ns()),
            )

    def sessions(self, project_id: str | None = None, *, archived: str = "include",
                 kind: str | None = "user") -> list[Session]:
        """Sessions of one project or all, filtered by archive state.

        `archived` is `include` (the storage default, all sessions), `exclude` or
        `only`. The HTTP API applies `exclude` by default. Archive state is
        stored on every session of a tree, so filtering rows filters trees.
        `kind` defaults to user sessions; `manager` lists episodes and `None` means every kind.
        """
        clause = _archive_clause(archived)
        if kind is not None:
            if kind not in ("user", "manager", "detached", "btw"):
                raise ValueError("invalid session kind")
            clause += f" and kind = '{kind}'"
        if project_id:
            rows = self.db.execute(
                f"select session.*, {_LAST_USER_MESSAGE_AT_SQL}, {_RUN_STARTED_AT_SQL} from session"
                f" where project_id = ?{clause} order by updated desc", (project_id,))
        else:
            rows = self.db.execute(
                f"select session.*, {_LAST_USER_MESSAGE_AT_SQL}, {_RUN_STARTED_AT_SQL} from session where 1{clause} order by updated desc")
        return [Session(**r) for r in rows]

    def session(self, session_id: str) -> Session | None:
        row = self.db.execute(
            f"select session.*, {_LAST_USER_MESSAGE_AT_SQL}, {_RUN_STARTED_AT_SQL} from session where id = ?",
            (session_id,)).fetchone()
        return Session(**row) if row else None

    def children(self, session_id: str, *, archived: str = "include") -> list[Session]:
        clause = _archive_clause(archived)
        rows = self.db.execute(
            f"select session.*, {_LAST_USER_MESSAGE_AT_SQL}, {_RUN_STARTED_AT_SQL} from session"
            f" where parent_id = ?{clause} order by created", (session_id,))
        return [Session(**r) for r in rows]

    def tree_ids(self, session_id: str) -> list[str]:
        """The session and all of its descendants, root first."""
        rows = self.db.execute(
            "with recursive tree(id, depth) as (select id, 0 from session where id = ?"
            " union all select s.id, tree.depth + 1 from session s join tree on s.parent_id = tree.id)"
            " select id from tree order by depth, id",
            (session_id,),
        )
        return [r["id"] for r in rows]

    def stale_root_sessions(self, *, before: float, limit: int = 500,
                            exclude: Iterable[str] = ()) -> list[str]:
        """Unarchived root ids whose whole tree last changed before `before`, oldest first.

        Activity is the `updated` column: message inserts and configuration
        changes set it, while reads, listings and status polls never do. A tree
        is stale only when no session in it changed after `before`, so work in a
        child session keeps its root out of the result. `exclude` names roots a
        caller already knows are busy; excluding them in SQL keeps a sweep from
        repeatedly spending its limit on trees it cannot archive.
        """
        # Stay below SQLite builds that cap host parameters at 999. A caller's
        # own busy check still skips any excluded root left out of this clause.
        skip = sorted(set(exclude))[:900]
        clause = f" and id not in ({', '.join('?' * len(skip))})" if skip else ""
        rows = self.db.execute(
            "with recursive candidates(id) as ("
            f" select id from session where parent_id is null and archived = 0 and kind in ('user', 'manager') and updated < ?{clause}"
            " order by updated limit ?),"
            " tree(root, id, updated) as ("
            " select c.id, c.id, s.updated from candidates c join session s on s.id = c.id"
            " union all"
            " select tree.root, s.id, s.updated from session s join tree on s.parent_id = tree.id)"
            " select root from tree group by root having max(updated) < ?"
            " order by max(updated), root",
            (before, *skip, limit, before),
        )
        return [row["root"] for row in rows]

    def tree_members(self, session_id: str) -> list[tuple[str, str | None]]:
        """`(id, parent_id)` for the session and its descendants (for stream filtering)."""
        rows = self.db.execute(
            "with recursive tree(id, parent_id) as (select id, parent_id from session where id = ?"
            " union all select s.id, s.parent_id from session s join tree on s.parent_id = tree.id)"
            " select id, parent_id from tree",
            (session_id,),
        )
        return [(r["id"], r["parent_id"]) for r in rows]

    def set_tree_archived(self, session_id: str, archived: bool) -> tuple[list[str], bool]:
        """Atomically set archive state for `session_id`'s whole tree.

        Returns (tree ids, changed). Repeating the same state changes nothing and
        reports `changed: False`, so callers can avoid duplicate transition events.
        Unarchiving counts as activity: it refreshes `updated`, so an explicitly
        restored tree is not immediately picked up by the idle archive sweep.
        """
        ids = self.tree_ids(session_id)
        if not ids:
            return [], False
        marks = ", ".join("?" * len(ids))
        with self.db:
            rows = self.db.execute(f"select id, archived from session where id in ({marks})", ids).fetchall()
            changed = any(bool(row["archived"]) != archived for row in rows)
            if changed and archived:
                self.db.execute(
                    f"update session set archived = 1, revision = revision + 1 where id in ({marks})", ids)
            elif changed:
                self.db.execute(
                    f"update session set archived = 0, updated = ?, revision = revision + 1"
                    f" where id in ({marks})",
                    (time.time(), *ids),
                )
        return ids, changed

    def ancestors(self, session_id: str) -> list[str]:
        """Ids from the parent up to the root (empty for a root session)."""
        rows = self.db.execute(
            "with recursive up(id, parent_id, depth) as ("
            " select id, parent_id, 0 from session where id = ?"
            " union all select s.id, s.parent_id, up.depth + 1 from session s join up on s.id = up.parent_id)"
            " select id from up where depth > 0 order by depth",
            (session_id,),
        )
        return [r["id"] for r in rows]

    def descendants(self, session_id: str) -> list[Session]:
        rows = self.db.execute(
            "with recursive down(id) as (select id from session where parent_id = ?"
            " union all select s.id from session s join down on s.parent_id = down.id)"
            f" select session.*, {_LAST_USER_MESSAGE_AT_SQL}, {_RUN_STARTED_AT_SQL} from session join down using (id) order by created",
            (session_id,),
        )
        return [Session(**r) for r in rows]

    def set_report_pending(self, session_id: str, parent_id: str | None) -> None:
        """Record (or clear, with `parent_id=None`) a child's pending finished-report route."""
        with self.db:
            self.db.execute(
                "update session set report_to = ?, report_pending = ? where id = ?",
                (parent_id, 1 if parent_id is not None else 0, session_id))

    def pending_reports(self) -> list[tuple[str, str]]:
        """`(child_id, parent_id)` for children whose finished report has not been delivered."""
        rows = self.db.execute(
            "select id, report_to from session where report_pending = 1 and report_to is not null order by created, rowid")
        return [(row["id"], row["report_to"]) for row in rows]

    def set_resume_marker(self, session_id: str, with_id: str, report_to: str | None) -> None:
        """Record that `session_id` was interrupted with ancestor `with_id` and should report to `report_to`."""
        marker = json.dumps({"with": with_id, "report_to": report_to})
        with self.db:
            self.db.execute("update session set resume_marker = ? where id = ?", (marker, session_id))

    def clear_resume_marker(self, session_id: str) -> None:
        with self.db:
            self.db.execute("update session set resume_marker = null where id = ?", (session_id,))

    def clear_resume_markers(self, session_id: str) -> None:
        """Clear resume markers on `session_id` and its descendants."""
        with self.db:
            self.db.execute(
                "with recursive tree(id) as (select id from session where id = ?"
                " union all select s.id from session s join tree on s.parent_id = tree.id)"
                " update session set resume_marker = null where id in (select id from tree)",
                (session_id,))

    def update_session(self, session_id: str, **fields: Any) -> Session | None:
        expected_revision = fields.pop("expected_revision", None)
        allowed = {k: v for k, v in fields.items() if k in ("title", "model", "permission", "effort", "agent")
                   and v is not None}
        if fields.get("directory") is not None:
            allowed["directory"] = str(Path(fields["directory"]).expanduser().resolve())
        if fields.get("effort") == "":
            allowed["effort"] = None  # "" clears it back to the agent's or provider's default
        if fields.get("disabled_tools") is not None:
            allowed["disabled_tools"] = json.dumps(sorted(set(fields["disabled_tools"])))
        if allowed:
            sets = ", ".join(f"{k} = ?" for k in allowed)
            with self.db:
                if expected_revision is not None:
                    changed = self.db.execute(
                        f"update session set {sets}, updated = ?, revision = revision + 1"
                        " where id = ? and revision = ?",
                        (*allowed.values(), time.time(), session_id, expected_revision)).rowcount
                else:
                    changed = self.db.execute(
                        f"update session set {sets}, updated = ?, revision = revision + 1 where id = ?",
                        (*allowed.values(), time.time(), session_id)).rowcount
                if not changed:
                    return None
                if "title" in allowed:
                    self._index_title(session_id, allowed["title"])
        return self.session(session_id)

    def add_artifact(self, session_id: str, *, sha: str, mime: str, name: str, size: int, source: str) -> dict[str, Any]:
        record = {"id": new_id("art"), "session_id": session_id, "sha": sha, "mime": mime, "name": name,
                  "bytes": size, "source": source, "created": time.time()}
        with self.db:
            self.db.execute("insert into artifact (id, session_id, sha, mime, name, bytes, source, created)"
                            " values (:id, :session_id, :sha, :mime, :name, :bytes, :source, :created)", record)
        return record

    def artifact(self, artifact_id: str) -> dict[str, Any] | None:
        row = self.db.execute("select * from artifact where id = ?", (artifact_id,)).fetchone()
        return dict(row) if row else None

    def artifacts(self, session_id: str) -> list[dict[str, Any]]:
        return [dict(r) for r in self.db.execute("select * from artifact where session_id = ? order by created, rowid",
                                                 (session_id,))]

    def orphan_blobs(self, shas: set[str]) -> set[str]:
        """Those of `shas` that no artifact record names any more."""
        return {sha for sha in shas
                if not self.db.execute("select 1 from artifact where sha = ? limit 1", (sha,)).fetchone()}

    def delete_session_rows(self, session_ids: list[str], budget_ms: float = DELETE_BUDGET_MS) -> bool:
        """Delete per-session rows for one writer job, stopping after `budget_ms`; return whether any are left.

        Each call is one writer job, so `delete_project` and `delete_session` can loop over it and let other
        sessions' writes run between jobs; the session rows stay until the final cascade. Sessions are walked one
        at a time, and for each session the tables are walked child-before-parent with small row sub-batches, so
        no parent delete needs a `NOT EXISTS` scan over its children. Artifacts stay for the final cascade so a
        crash cannot lose their blob hashes. Progress through sessions and tables is kept per session set and
        advances only after the transaction commits.
        """
        if budget_ms < 0:
            raise ValueError("budget_ms must not be negative")
        ids = tuple(sorted(set(session_ids)))
        if not ids:
            return False
        threads = getattr(self, "_threads", None)
        if threads is not None:
            threads.checkpointer.defer()
        index, table_index, phase = self._delete_progress.get(ids, (0, 0, 0))
        deadline = time.monotonic() + budget_ms / 1000.0
        worked = False
        with self.db:
            while index < len(ids):
                if worked and time.monotonic() >= deadline:
                    break
                if table_index >= len(DELETE_TABLES):
                    index += 1
                    table_index = 0
                    phase = 0
                    continue
                table, batch, column, threshold = DELETE_TABLES[table_index]
                session_id = ids[index]
                if table == "search_index":
                    deleted = self._delete_search_index("session_id = ?", (session_id,), limit=batch)
                elif column is None:
                    deleted = self.db.execute(
                        f"delete from {table} where rowid in"
                        f" (select rowid from {table} where session_id = ? limit ?)",
                        (session_id, batch)).rowcount
                elif phase == 0:
                    deleted = self.db.execute(
                        f"delete from {table} where rowid in"
                        f" (select rowid from {table} where session_id = ?"
                        f" and length({column}) <= ? limit ?)",
                        (session_id, threshold, batch)).rowcount
                else:
                    deleted = self.db.execute(
                        f"delete from {table} where rowid in"
                        f" (select rowid from {table} where session_id = ?"
                        f" and length({column}) > ? limit 1)",
                        (session_id, threshold)).rowcount
                worked = True
                if table == "session_snapshot":
                    table_index += 1
                elif column is not None:
                    if phase == 0:
                        if deleted < batch:
                            phase = 1
                    elif deleted == 0:
                        table_index += 1
                        phase = 0
                elif deleted < batch:
                    table_index += 1
        if index < len(ids):
            self._delete_progress[ids] = (index, table_index, phase)
            return True
        self._delete_progress.pop(ids, None)
        return False

    def delete_session(self, session_id: str) -> bool:
        with self.db:
            self.db.execute("update session set continued_from = null where continued_from = ?", (session_id,))
            self.db.execute("update handoff set to_session_id = null where to_session_id = ?", (session_id,))
            self.db.execute("delete from handoff where session_id = ?", (session_id,))
            self._delete_search_index("session_id = ?", (session_id,))
            self.db.execute("delete from search_final_answer where session_id = ?", (session_id,))
            deleted = self.db.execute("delete from session where id = ?", (session_id,)).rowcount > 0
        self._hidden.discard(session_id)
        return deleted

    # -- topic lines, spoken handles and the Manager's audit (nexus/manager) --------

    def set_topic(self, session_id: str, topic: str, seq: int) -> bool:
        """Store a session's one-sentence topic and index it for search; does not touch `updated`.

        `seq` is the message sequence the sentence was written from, so a later
        pass can tell whether the topic is stale. Returns False for an unknown session.
        """
        topic = " ".join(topic.split())
        with self.db:
            changed = self.db.execute(
                "update session set topic = ?, topic_seq = ? where id = ?",
                (topic or None, seq, session_id)).rowcount
            if not changed:
                return False
            self._delete_search_index("session_id = ? and kind = 'topic'", (session_id,))
            if topic:
                self._insert_search_index(session_id, "topic", topic)
        return True

    def last_message_seq(self, session_id: str) -> int:
        return self.db.execute("select coalesce(max(seq), 0) from message where session_id = ?",
                               (session_id,)).fetchone()[0]

    def has_messages(self, session_id: str) -> bool:
        """Whether the session stores any message; an index probe, not a load of the whole conversation."""
        return self.db.execute("select 1 from message where session_id = ? limit 1", (session_id,)).fetchone() is not None

    def handles(self) -> dict[str, str]:
        """Persisted spoken handles, `{session_id: handle}`."""
        return {r["session_id"]: r["handle"] for r in self.db.execute("select session_id, handle from manager_handle")}

    def save_handle(self, session_id: str, handle: str) -> None:
        with self.db:
            self.db.execute("insert or ignore into manager_handle (session_id, handle) values (?, ?)", (session_id, handle))

    def add_audit(self, *, tool: str, target: str | None, heard: str | None, ok: bool, result: str,
                  episode_id: str | None = None, turn_id: str | None = None) -> int:
        """One row for every Manager act: the heard words, the tool, the target and the outcome."""
        with self.db:
            return self.db.execute(
                "insert into manager_audit (time, episode_id, turn_id, tool, target, heard, ok, result)"
                " values (?, ?, ?, ?, ?, ?, ?, ?)",
                (time.time(), episode_id, turn_id, tool, target, heard, int(ok), result[:2000])).lastrowid

    def audit(self, *, limit: int = 100, tool: str | None = None) -> list[dict[str, Any]]:
        sql, params = "select * from manager_audit", []
        if tool:
            sql += " where tool = ?"
            params.append(tool)
        rows = self.db.execute(sql + " order by id desc limit ?", (*params, limit))
        return [{**dict(r), "ok": bool(r["ok"])} for r in rows]

    def continuation_of(self, session_id: str) -> str | None:
        """The newest session that started from this one's handoff."""
        row = self.db.execute(
            "select id from session where continued_from = ? order by created desc, rowid desc limit 1",
            (session_id,)).fetchone()
        return row["id"] if row else None

    # -- preferences ---------------------------------------------------------

    def preference(self, name: str) -> str | None:
        """A machine-wide value, or `None` when it was never set."""
        row = self.db.execute("select value from preference where name = ?", (name,)).fetchone()
        return row["value"] if row else None

    def set_preference(self, name: str, value: str | None) -> None:
        """Set a value, or remove it when `value` is `None`."""
        with self.db:
            if value is None:
                self.db.execute("delete from preference where name = ?", (name,))
            else:
                self.db.execute(
                    "insert into preference (name, value) values (?, ?)"
                    " on conflict(name) do update set value = excluded.value",
                    (name, value),
                )

    # -- events --------------------------------------------------------------

    def append_event(self, event: dict[str, Any]) -> int | None:
        """Commit one event and return its durable id.

        Returns `None` when the event names a session that no longer exists: its
        history was deleted with the session, so there is nothing to resume from.
        Any other storage failure is raised; the caller must not publish an event
        that was not stored.

        A wire event's body is stored once in `event_body`, keyed by its SHA-256,
        and compressed when that is smaller. A caller may pass the body already
        split (`event["_body"]`, a `payloads.PreparedBody` built off the loop);
        only components not stored yet are compressed. For any other event `_body`
        may be its `data` already encoded as compact JSON text. The event row itself keeps the
        durable envelope; `turn_id` is internal metadata (the bus removes it
        before delivery) and lets retention schedule the payload lifetime.
        """
        turn_id = event.pop("_turn_id", None)
        prepared = event.pop("_body", None)
        wire = event["type"] in payloads.WIRE_TYPES
        if wire and prepared is None:
            prepared = payloads.prepare_body(event["data"], request=event["type"] == "wire_request")
        if wire:
            size = prepared.raw_bytes
            data = ""
        else:
            data = prepared if isinstance(prepared, str) else json.dumps(event["data"], separators=(",", ":"))
            size = len(data.encode("utf-8"))
        body_sha = None
        stored_bytes = size
        try:
            with self.db:
                if wire:
                    body_sha = payloads.write_body(self.db, prepared)
                    data = payloads.stored_marker(body_sha)
                    stored_bytes = len(data.encode("utf-8"))
                row = self.db.execute(
                    "insert into event (session_id, seq, time, type, data, payload_bytes,"
                    " stored_bytes, payload_state, body_sha, turn_id, turn_link_checked)"
                    " values (?, ?, ?, ?, ?, ?, ?, 'full', ?, ?, ?)",
                    (event["session_id"], event["seq"], event["time"], event["type"], data,
                     size, stored_bytes, body_sha, turn_id, 1 if turn_id is not None else 0),
                )
                event_id = row.lastrowid
                self._record_lifecycle(event["session_id"], event["type"], event["data"], event["time"])
                self.db.execute("update log set head_high = max(head_high, ?) where id = 1", (event_id,))
                if body_sha is not None and self.pressure_bytes is not None:
                    wire_bytes = self.db.execute(
                        "select wire_bytes from storage_metrics where id = 1").fetchone()[0]
                    if wire_bytes > self.pressure_bytes:
                        if not self._pressure_notified and callable(self.on_pressure):
                            self.on_pressure()
                        self._pressure_notified = True
                    else:
                        self._pressure_notified = False
                return event_id
        except sqlite3.IntegrityError:
            session_id = event["session_id"]
            if session_id is not None and self.db.execute(
                "select 1 from session where id = ?", (session_id,)
            ).fetchone() is None:
                return None
            raise

    def replay(self, after: int, upto: int, limit: int) -> list[dict[str, Any]]:
        """Stored events with `after < id <= upto`, in order, at most `limit`."""
        rows = self.db.execute(
            "select * from event where id > ? and id <= ? order by id limit ?", (after, upto, limit))
        return [self._event_row(r) for r in rows]

    def _event_row(self, row: sqlite3.Row) -> dict[str, Any]:
        state = row["payload_state"]
        event = {"id": row["id"], "seq": row["seq"], "time": row["time"], "type": row["type"],
                 "session_id": row["session_id"], "data": payloads.event_data(self.db, row),
                 "payload_state": state}
        if state == payloads.EXPIRED:
            event["expired"] = True
            event["original_bytes"] = row["payload_bytes"]
        return event

    def log_generation(self) -> str:
        return self._generation

    def log_head(self) -> int:
        """The highest durable event id ever committed, even after retention removed it."""
        row = self.db.execute("select max(head_high, (select coalesce(max(id), 0) from event)) from log where id = 1").fetchone()
        return row[0] if row and row[0] is not None else 0

    def log_floor(self) -> int:
        """The last event id removed by retention; `0` means nothing was removed."""
        row = self.db.execute("select floor from log where id = 1").fetchone()
        return row["floor"] if row else 0

    def _record_lifecycle(self, sid: str | None, kind: str, data: Any, at: float) -> None:
        if sid is None:
            return
        if kind in ("code.cell", "code.call", "kernel.deleted"):
            self.db.execute("insert into session_diagnostics (session_id, code_used) values (?, 1)"
                            " on conflict(session_id) do update set code_used = 1", (sid,))
        if not isinstance(data, dict) or not data.get("id"):
            return
        raw = json.dumps(data, separators=(",", ":"))
        if kind in ("question.asked", "question.replied", "permission.asked", "permission.replied"):
            category, action = kind.split(".")
            self.db.execute(f"insert into wait_record (session_id, kind, ident, {action}, {action}_at)"
                            f" values (?, ?, ?, ?, ?) on conflict(session_id, kind, ident) do update set"
                            f" {action} = excluded.{action}, {action}_at = excluded.{action}_at",
                            (sid, category, data["id"], raw, at))
        elif kind in ("bash.started", "bash.finished"):
            action = kind.split(".")[1]
            self.db.execute(f"insert into bash_job (session_id, ident, {action}) values (?, ?, ?)"
                            f" on conflict(session_id, ident) do update set {action} = excluded.{action}",
                            (sid, data["id"], raw))

    def _migrate_session_lifecycle(self, sid: str) -> None:
        row = self.db.execute("select migrated from session_diagnostics where session_id = ?", (sid,)).fetchone()
        if row and row[0]:
            return
        # Only a legacy session is scanned, once. Subsequent startup/recovery
        # reads the small state tables, even after the event log is flushed.
        with self.db:
            for event in self.db.execute(
                    "select type, data, time from event where session_id = ? and type in"
                    " ('question.asked', 'question.replied', 'permission.asked', 'permission.replied',"
                    " 'bash.started', 'bash.finished', 'code.cell', 'code.call', 'kernel.deleted') order by id", (sid,)):
                self._record_lifecycle(sid, event["type"], json.loads(event["data"]), event["time"])
            self.db.execute("insert into session_diagnostics (session_id, migrated) values (?, 1)"
                            " on conflict(session_id) do update set migrated = 1", (sid,))

    def _lifecycle_index(self) -> str:
        row = self.db.execute("select indexes_ready from storage_metrics where id = 1").fetchone()
        return " indexed by event_lifecycle" if row is not None and row[0] else ""

    def protected_sessions(self) -> set[str]:
        """Unfinished execution and open lifecycle state protect diagnostics."""
        # Incremental adoption: one legacy session per maintenance/startup call.
        row = self.db.execute("select s.id from session s left join session_diagnostics d on s.id = d.session_id"
                              " where coalesce(d.migrated, 0) = 0 limit 1").fetchone()
        if row:
            self._migrate_session_lifecycle(row[0])
        out = {row[0] for row in self.db.execute(
            "select session_id from turn_tool where state != 'inserted' union"
            " select session_id from turn where status = 'running' or recovery = 'pending' union"
            " select session_id from turn_request where status = 'started' union"
            " select session_id from wait_record where asked is not null and replied is null union"
            " select session_id from bash_job where started is not null and finished is null union"
            " select session_id from session_diagnostics where keep = 1")}
        # Until adopted, legacy logs cannot be touched by retention.
        out.update(row[0] for row in self.db.execute(
            "select s.id from session s left join session_diagnostics d on s.id = d.session_id"
            " where coalesce(d.migrated, 0) = 0"))
        return out

    def protected_sessions_snapshot(self) -> set[str]:
        """`protected_sessions` for maintenance, scanned on this thread's read connection: the scans take
        hundreds of milliseconds on a large database and must not hold the writer lock. The writer is used
        only while legacy sessions still await adoption."""
        def read(reader: Store) -> set[str] | None:
            if reader.db.execute("select 1 from session s left join session_diagnostics d on s.id = d.session_id"
                                 " where coalesce(d.migrated, 0) = 0 limit 1").fetchone():
                return None
            return reader.protected_sessions()

        out = self._threads.read_job(read)
        return self.protected_sessions() if out is None else out

    def scan(self, sql: str, params: tuple[Any, ...] = ()) -> list[sqlite3.Row]:
        """A maintenance scan on this thread's read connection, so it never holds the writer lock. It sees
        the last commit: callers must recheck in their write whatever may have changed since."""
        return self._threads.read_job(lambda reader: reader.db.execute(sql, params).fetchall())

    def _session_protected(self, session_id: str) -> bool:
        """Whether `protected_sessions` would hold this one session: indexed lookups, not table scans."""
        self._migrate_session_lifecycle(session_id)
        return self.db.execute(
            "select exists (select 1 from turn_tool where session_id = ?1 and state != 'inserted')"
            " or exists (select 1 from turn where session_id = ?1 and (status = 'running' or recovery = 'pending'))"
            " or exists (select 1 from turn_request where session_id = ?1 and status = 'started')"
            " or exists (select 1 from wait_record where session_id = ?1 and asked is not null and replied is null)"
            " or exists (select 1 from bash_job where session_id = ?1 and started is not null and finished is null)"
            " or exists (select 1 from session_diagnostics where session_id = ?1 and keep = 1)",
            (session_id,)).fetchone()[0] == 1

    def _has_open_lifecycle(self, session_id: str) -> bool:
        self._migrate_session_lifecycle(session_id)
        return bool(self.unfinished_bash_jobs(session_id) or self.db.execute(
            "select 1 from wait_record where session_id = ? and asked is not null and replied is null limit 1",
            (session_id,)).fetchone())

    def keep_diagnostics(self, session_id: str, keep: bool) -> None:
        with self.db:
            self.db.execute("insert into session_diagnostics (session_id, keep) values (?, ?)"
                            " on conflict(session_id) do update set keep = excluded.keep", (session_id, int(keep)))

    def code_used(self, session_id: str) -> bool:
        self._migrate_session_lifecycle(session_id)
        row = self.db.execute("select code_used from session_diagnostics where session_id = ?", (session_id,)).fetchone()
        return bool(row and row[0])

    def compaction(self, session_id: str) -> dict[str, Any] | None:
        row = self.db.execute("select * from session_compaction where session_id = ?", (session_id,)).fetchone()
        return dict(row) if row else None

    def compact_session(self, session_id: str, *, now: float, idle_seconds: float = 86400,
                        protect_sessions: set[str] | None = None, batch_size: int = 2000) -> dict[str, Any] | None:
        """`_compact_session`, after looking for unannounced messages without the writer lock.

        `event_id` is stored after `parts`, so that look reads every large message's overflow pages
        (seconds on a cold cache). A link is never removed, so under the lock only newer messages are left
        to check."""
        seen = self.scan("select coalesce(max(seq), 0) from message where session_id = ?", (session_id,))[0][0]
        if self.scan("select 1 from message where session_id = ? and seq <= ? and event_id is null limit 1",
                     (session_id, seen)):
            return None
        return self._compact_session(session_id, seen_seq=seen, now=now, idle_seconds=idle_seconds,
                                     protect_sessions=protect_sessions, batch_size=batch_size)

    def _compact_session(self, session_id: str, *, seen_seq: int, now: float, idle_seconds: float,
                         protect_sessions: set[str] | None, batch_size: int) -> dict[str, Any] | None:
        """Flush a bounded finished-session batch and announce it in the same transaction.

        The global resync floor advances to the last removed id, conservatively
        invalidating every older cursor even when retained ids are interleaved.
        Canonical messages, snapshots and execution records are never rewritten.
        """
        self._migrate_session_lifecycle(session_id)
        if session_id in (protect_sessions or ()) or self._session_protected(session_id):
            return None
        if self.db.execute("select 1 from message where session_id = ? and seq > ? and event_id is null limit 1",
                           (session_id, seen_seq)).fetchone():
            return None
        session = self.session(session_id)
        if session is None or (not session.archived and session.updated > now - idle_seconds):
            return None
        # Include event times: a resumed session's new diagnostics get a full window.
        # Events are appended in time order, so the newest id carries the latest time (an index step, not a scan).
        newest = self.db.execute("select time from event where session_id = ? and type != 'session.compacted'"
                                 " order by id desc limit 1", (session_id,)).fetchone()
        latest = newest[0] if newest else None
        if latest is None or (not session.archived and latest > now - idle_seconds):
            return None
        ids = [r[0] for r in self.db.execute(
            "select id from event where session_id = ? and type != 'session.compacted' order by id limit ?",
            (session_id, max(1, batch_size)))]
        bounds = self.db.execute("select (select min(id) from event where session_id = ?1),"
                                 " (select max(id) from event where session_id = ?1)", (session_id,)).fetchone()
        if not ids or any(start <= bounds[1] and end >= bounds[0] for start, end in self._pins.values()):
            return None
        info = {"session_id": session_id, "first_id": ids[0], "last_id": ids[-1], "removed": len(ids), "time": now}
        with self.db:
            self.db.execute("delete from event where session_id = ? and (id <= ? or type = 'session.compacted')",
                            (session_id, ids[-1]))
            self.db.execute("update log set floor = max(floor, ?) where id = 1", (ids[-1],))
            self.db.execute("insert into session_compaction values (?, ?, ?, ?, ?) on conflict(session_id) do update set"
                            " first_id = min(first_id, excluded.first_id), last_id = excluded.last_id,"
                            " removed = removed + excluded.removed, time = excluded.time",
                            (session_id, ids[0], ids[-1], len(ids), now))
            # append_event normally commits its own transaction. The compaction
            # marker is inserted here directly to keep deletion + announcement atomic.
            raw = json.dumps(info, separators=(",", ":"))
            row = self.db.execute("insert into event (session_id, seq, time, type, data, payload_bytes, stored_bytes)"
                                  " values (?, 0, ?, 'session.compacted', ?, ?, ?)",
                                  (session_id, now, raw, len(raw.encode()), len(raw.encode())))
            self.db.execute("update log set head_high = max(head_high, ?) where id = 1", (row.lastrowid,))
        info["event"] = self.events(session_id, after=ids[-1], types=["session.compacted"])[-1]
        return info

    def schedule_wire_expiry(self, *, success_seconds: float, failure_seconds: float,
                             debug_seconds: float = 0.0, limit: int = EVENT_MIGRATION_BATCH) -> dict[str, int]:
        """Give terminal turns' wire payloads their first expiry deadline.

        Deadlines are derived from durable `turn.status`/`turn.finished`, not
        from the wall clock at maintenance time, so a slow daemon cannot extend
        a payload's life. A pending recovery blocks the schedule: it is the
        durable evidence a restart still needs.
        """
        success = max(0.0, success_seconds, debug_seconds)
        failure = max(0.0, failure_seconds, debug_seconds)
        rows = self.scan(
            "select e.id, e.session_id, e.time, t.status, t.finished from event e"
            " cross join turn t on t.id = e.turn_id"
            " where e.payload_state = 'full' and e.payload_bytes >= 0 and e.expires is null"
            " and e.type in ('wire_request', 'wire_response', 'wire_event')"
            " and t.status in ('completed', 'failed', 'interrupted')"
            " and t.recovery != 'pending' and t.finished is not null"
            " order by e.id limit ?", (max(0, limit),))
        with self.db:
            for row in rows:
                ttl = success if row["status"] == "completed" else failure
                self.db.execute("update event set expires = ? where id = ? and expires is null",
                                (row["finished"] + ttl, row["id"]))
        # Events written before turn ids existed, or by an older daemon, have no
        # turn link. They remain eligible after the conservative (failure)
        # lifetime, but expiry still skips a protected session.
        unlinked = self.scan(
            "select id, time from event where turn_id is null and expires is null"
            " and payload_state = 'full' and payload_bytes >= 0"
            " and type in ('wire_request', 'wire_response', 'wire_event')"
            " and time < ? order by id limit ?",
            (time.time() - failure, max(0, limit),))
        with self.db:
            for row in unlinked:
                self.db.execute("update event set expires = ? where id = ? and expires is null",
                                (row["time"] + failure, row["id"]))
        return {"scheduled": len(rows), "unlinked": len(unlinked)}

    def expire_wire_payloads(self, *, now: float, byte_budget: int | None,
                             protect_sessions: set[str] | None = None,
                             batch_size: int = EVENT_MIGRATION_BATCH) -> dict[str, Any]:
        """Expire eligible diagnostic payloads oldest-first, keeping their envelopes.

        Eligibility requires a terminal, non-pending turn (or an unlinked row
        older than the conservative lifetime) and no active replay pin. The SQL
        applies those exclusions *before* LIMIT, so a large protected or pinned
        prefix cannot starve later eligible payloads. A soft byte budget may
        expire older eligible payloads before their deadline; it never touches
        an unfinished turn or recovery-pending session.
        """
        protecting = set(protect_sessions or ())
        pinned = list(self._pins.values())
        conditions = [
            "e.payload_state = 'full'",
            "e.payload_bytes >= 0",
            "e.type in ('wire_request', 'wire_response', 'wire_event')",
            ("(e.turn_id is not null and (t.id is null or"
             " (t.status in ('completed', 'failed', 'interrupted') and t.recovery != 'pending'))"
             " or (e.turn_id is null and {session_filter}))"),
        ]
        params: list[Any] = []
        if protecting:
            marks = ", ".join("?" * len(protecting))
            session_filter = f"(e.session_id is null or e.session_id not in ({marks}))"
            params.extend(sorted(protecting))
        else:
            session_filter = "1"
        conditions[3] = conditions[3].format(session_filter=session_filter)
        for start, end in pinned:
            conditions.append("not (e.id between ? and ?)")
            params.extend([start, end])
        conditions.append("not exists (select 1 from session_diagnostics d where d.session_id = e.session_id and d.keep = 1)")
        base = (
            "select e.id, e.session_id, e.turn_id, e.type, e.payload_bytes, e.expires"
            " from event e left join turn t on t.id = e.turn_id"
            " where " + " and ".join(conditions)
        )
        due = self.db.execute(
            base + " and e.expires is not null and e.expires <= ? order by e.expires, e.id limit ?",
            (*params, now, max(0, batch_size))).fetchall()
        metric = self.db.execute("select wire_bytes from storage_metrics where id = 1").fetchone()
        started_over = bool(byte_budget is not None and metric and metric[0] > byte_budget)
        expired_rows: list[sqlite3.Row] = []
        expired_bytes = 0

        with self.db:
            def expire(row: sqlite3.Row) -> bool:
                nonlocal expired_bytes
                marker = payloads.compact_expired_marker(
                    row["type"], row["payload_bytes"], expired_at=now, deadline=row["expires"])
                encoded = json.dumps(marker, separators=(",", ":"))
                changed = self.db.execute(
                    "update event set payload_state = 'expired', data = ?, stored_bytes = ?,"
                    " body_sha = null, expires = ? where id = ? and payload_state = 'full'",
                    (encoded, len(encoded.encode("utf-8")), now, row["id"])).rowcount
                if changed:
                    expired_bytes += max(0, row["payload_bytes"])
                return bool(changed)

            # First honour deadlines. Then, while over the soft budget, expire
            # the oldest eligible payloads only until it fits. This is selective,
            # not a prefix delete: an unfinished session or pinned range in the
            # middle does not hold every later payload.
            for row in due:
                if expire(row):
                    expired_rows.append(row)
            remaining = (metric[0] if metric else 0) - expired_bytes
            if byte_budget is not None and remaining > byte_budget:
                more = self.db.execute(
                    base + " order by e.id limit ?",
                    (*params, max(0, batch_size))).fetchall()
                for row in more:
                    if remaining <= byte_budget:
                        break
                    if expire(row):
                        expired_rows.append(row)
                        remaining -= max(0, row["payload_bytes"])
        remaining = self.db.execute("select wire_bytes from storage_metrics where id = 1").fetchone()
        return {
            "expired": len(expired_rows), "expired_bytes": expired_bytes,
            "wire_bytes": remaining[0] if remaining else 0,
            "over_budget": bool(started_over or (byte_budget is not None and remaining
                                                 and remaining[0] > byte_budget)),
            "blocked": bool(protecting or pinned), "batches": 1 if expired_rows else 0,
        }

    def reclaim_space(self, *, dry_run: bool = True, max_pages: int = 1000) -> dict[str, Any]:
        """Report, and only explicitly perform, bounded SQLite free-page reclamation.

        A full `VACUUM` rewrites the
        whole file and needs free disk equal to the database, so it stays an
        operator decision; this method only uses `incremental_vacuum` when the
        database was created with auto_vacuum, and always reports inventory first.
        """
        before = self.storage_inventory()
        plan = {
            "dry_run": dry_run,
            "before": before,
            "free_bytes": before["free_bytes"],
            "bounded_pages": min(max(0, max_pages), before["freelist_pages"]),
            "strategy": (
                "incremental_vacuum" if before["auto_vacuum"] == 2
                else "full vacuum is required but is never automatic; run it offline when free disk allows"
            ),
        }
        if dry_run or before["free_bytes"] == 0:
            return {**plan, "performed": False}
        if before["auto_vacuum"] != 2:
            return {**plan, "performed": False}
        pages = plan["bounded_pages"]
        if pages:
            self.db.execute(f"pragma incremental_vacuum({int(pages)})").fetchall()
            # Publish the smaller page count into the main file when readers
            # allow it; PASSIVE never waits for readers to release snapshots.
            self.db.execute("pragma wal_checkpoint(passive)").fetchall()
        after = self.storage_inventory()
        # Progress, not mere attempt: an unchanged freelist (pages pinned, nothing reclaimable) is not work.
        return {**plan, "performed": bool(pages) and after["freelist_pages"] < before["freelist_pages"],
                "after": after}

    def prune_turns(self, *, now: float, age_seconds: float, keep_per_session: int = 200) -> dict[str, int]:
        """Remove old terminal execution rows, keeping recovery evidence and recent turns."""
        cutoff = now - age_seconds
        removed = 0
        with self.db:
            turns = self.db.execute(
                "select id, session_id from turn where status != 'running' and recovery != 'pending'"
                " and coalesce(finished, started) < ? order by started", (cutoff,)).fetchall()
            keep: dict[str, int] = {}
            for row in self.db.execute(
                    "select id, session_id from turn where status != 'running' and recovery != 'pending'"
                    " order by started desc"):
                keep[row["session_id"]] = keep.get(row["session_id"], 0) + 1
            protected = {sid for sid in {row["session_id"] for row in turns} if self._session_protected(sid)}
            for row in turns:
                if row["session_id"] in protected:
                    continue
                if self.db.execute(
                        "select 1 from mutation where turn_id = ? and (expires is null or expires >= ?)",
                        (row["id"], now)).fetchone():
                    continue
                if keep.get(row["session_id"], 0) <= keep_per_session:
                    continue
                removed += self.db.execute("delete from turn where id = ?", (row["id"],)).rowcount
                keep[row["session_id"]] -= 1
        return {"turns_removed": removed}

    def pin_events(self, start: int, end: int) -> int:
        """Keep events `start..end` alive for an in-flight replay or export.

        Returns a pin token for `unpin_events`. Pins are in-process; a crash
        discards them together with the replay that needed them.
        """
        token = self._pin_seq = getattr(self, "_pin_seq", 0) + 1
        self._pins[token] = (start, end)
        return token

    def unpin_events(self, token: int) -> None:
        self._pins.pop(token, None)

    def _pinned_cutoff(self) -> int | None:
        """The largest id retention may remove, or `None` when a pin blocks it."""
        if not self._pins:
            return None
        return min(start for start, _ in self._pins.values()) - 1

    def prune_events(self, *, now: float, age_seconds: float | None, byte_budget: int | None,
                     protect_sessions: set[str] | None = None, batch_size: int = 5000) -> dict[str, Any]:
        """Remove one bounded oldest prefix of diagnostic events and advance `floor`.

        The pass reads at most one batch of the oldest surviving rows. It never
        walks the whole retained suffix to find an exact byte boundary: when the
        measured payload is over budget it deletes the oldest rows until enough
        bytes are gone (or the batch ends), and the next pass continues. Age
        uses the same bounded oldest-prefix scan, so no table-wide `max(id)`
        query or heavy time index is required.
        """
        floor = self.log_floor()
        head = self.log_head()
        protecting = set(protect_sessions or ())
        limit = head
        if protecting:
            marks = ", ".join("?" * len(protecting))
            row = self.db.execute(
                f"select min(id) from event where session_id in ({marks})", tuple(protecting)).fetchone()
            if row and row[0] is not None:
                limit = min(limit, row[0] - 1)
        pinned = self._pinned_cutoff()
        if pinned is not None:
            limit = min(limit, pinned)
        if limit <= 0:
            return self._retention_pressure(floor, head, protecting, byte_budget)
        rows = self.db.execute(
            "select id, time, payload_state, payload_bytes from event"
            " where id <= ? order by id limit ?",
            (limit, max(1, batch_size))).fetchall()
        if not rows:
            return self._retention_pressure(floor, head, protecting, byte_budget)
        chosen: int | None = None
        if age_seconds is not None:
            age_limit = now - age_seconds
            for row in rows:
                if row["time"] < age_limit:
                    chosen = row["id"]
        measured = self.db.execute("select payload_bytes from storage_metrics where id = 1").fetchone()
        if byte_budget is not None and measured is not None and measured[0] > byte_budget:
            overflow = measured[0] - byte_budget
            used = 0
            for row in rows:
                if row["payload_state"] == "full":
                    used += max(0, row["payload_bytes"])
                if used >= overflow:
                    chosen = max(chosen or 0, row["id"])
                    break
            else:
                chosen = max(chosen or 0, rows[-1]["id"])
        if chosen is None:
            return self._retention_pressure(floor, head, protecting, byte_budget)
        cutoff = min(chosen, limit)
        with self.db:
            removed = self.db.execute(
                "delete from event where id <= ?", (cutoff,)).rowcount
            self.db.execute("update log set floor = max(floor, ?) where id = 1", (cutoff,))
        retained_bytes = self.db.execute(
            "select payload_bytes from storage_metrics where id = 1").fetchone()[0]
        return {"removed": removed, "floor": max(floor, cutoff), "head": head, "protected": sorted(protecting),
                "pinned": bool(self._pins), "batches": 1,
                "retained_bytes": retained_bytes,
                "over_budget": (retained_bytes > byte_budget) if byte_budget is not None else False}

    def _retention_pressure(self, floor: int, head: int, protecting: set[str], budget: int | None) -> dict[str, Any]:
        used = self.db.execute("select payload_bytes from storage_metrics where id = 1").fetchone()[0]
        return {"removed": 0, "floor": floor, "head": head, "protected": sorted(protecting),
                "pinned": bool(self._pins), "batches": 0, "retained_bytes": used,
                "over_budget": budget is not None and used > budget}

    def events(self, session_id: str, *, after: int = 0, limit: int = 1000, types: list[str] | None = None) -> list[dict[str, Any]]:
        sql = "select * from event where session_id = ? and id > ?"
        params: list[Any] = [session_id, after]
        if types:
            sql += f" and type in ({', '.join('?' * len(types))})"
            params += types
        rows = self.db.execute(sql + " order by id limit ?", (*params, limit))
        return [self._event_row(r) for r in rows]

    def event_counts(self, session_id: str) -> dict[str, int]:
        rows = self.db.execute("select type, count(*) n from event where session_id = ? group by type", (session_id,))
        return {r["type"]: r["n"] for r in rows}

    # -- messages ------------------------------------------------------------

    def _insert_message(self, session_id: str, message: Message, now: float,
                        origin: str | None = None, notices: tuple[dict[str, Any], ...] = ()) -> StoredMessage:
        seq = self.db.execute("select coalesce(max(seq), 0) + 1 from message where session_id = ?", (session_id,)).fetchone()[0]
        message = self._store_images(session_id, message, now)
        stored = StoredMessage(new_id("msg"), session_id, seq, message, now, None, origin, notices)
        self.db.execute(
            "insert into message (id, session_id, seq, role, parts, created, event_id, origin, notices)"
            " values (?, ?, ?, ?, ?, ?, null, ?, ?)",
            (stored.id, session_id, seq, message.role, json.dumps(message_to_json(message)["parts"]), now, origin,
             json.dumps(list(notices)) if notices else None),
        )
        self.db.execute("update session set updated = ? where id = ?", (now, session_id))
        if message.role == "user":
            self._index_message(session_id, stored.id, message)
        return stored

    def _store_images(self, session_id: str, message: Message, now: float) -> Message:
        """The message with each inline image moved to the artifact store, as a reference (`Image.artifact`).

        Runs inside the caller's transaction (the artifact row commits with the message). An image whose bytes
        cannot be stored stays inline rather than being lost.
        """
        if not any(isinstance(p, Image) and p.artifact is None and p.data_url for p in message.parts):
            return message
        parts: list[Any] = []
        for part in message.parts:
            if isinstance(part, Image) and part.artifact is None and part.data_url:
                header = part.data_url.partition(",")[0]
                mime = artifacts.clean_mime(header.removeprefix("data:").removesuffix(";base64"))
                try:
                    raw = artifacts.decode(part.data_url)
                    sha = artifacts.write_blob(raw)
                except (ValueError, OSError):
                    parts.append(part)
                    continue
                artifact = new_id("art")
                self.db.execute("insert into artifact (id, session_id, sha, mime, name, bytes, source, created)"
                                " values (?, ?, ?, ?, ?, ?, 'user', ?)",
                                (artifact, session_id, sha, mime, part.name[:120], len(raw), now))
                part = Image(None, part.name, artifact=artifact, mime=mime)
            parts.append(part)
        return Message(message.role, tuple(parts))

    def externalize_message_images(self, *, limit: int = 20, window: int = IMAGE_SCAN_WINDOW) -> int:
        """Move inline images of older stored user messages to the artifact store, a few messages per call.

        Messages saved before images were stored by reference keep their bytes in `message.parts`; this rewrites
        them in place (same id and seq). A message whose images cannot be stored is left as it is and not retried
        (the cursor moves past it). Returns the messages rewritten.
        """
        metric = self.db.execute("select image_cursor from storage_metrics where id = 1").fetchone()
        cursor = metric["image_cursor"] if metric else 0
        rows = self.db.execute(
            "select rowid, id, session_id, parts, created from message where rowid > ? and role = 'user'"
            " and instr(parts, '\"data_url\": \"data:') > 0 and rowid <= ? order by rowid limit ?",
            (cursor, cursor + window, max(0, limit))).fetchall()
        if not rows:
            # New messages are stored by reference, so later passes start from the newest message.
            with self.db:
                self.db.execute("update storage_metrics set image_cursor = min(?, (select coalesce(max(rowid), 0)"
                                " from message)) where id = 1", (cursor + window,))
            return 0
        rewritten = 0
        with self.db:
            for row in rows:
                before = message_from_json({"role": "user", "parts": json.loads(row["parts"])})
                after = self._store_images(row["session_id"], before, row["created"])
                if after != before:
                    self.db.execute("update message set parts = ? where rowid = ?",
                                    (json.dumps(message_to_json(after)["parts"]), row["rowid"]))
                    rewritten += 1
            self.db.execute("update storage_metrics set image_cursor = ? where id = 1", (rows[-1]["rowid"],))
        return rewritten

    NOTICE_PREFIXES = ("[Nexus notice", "[Notification", "→ Background Shell")

    def _insert_search_index(self, session_id: str, kind: str, text: str,
                             message_id: str | None = None) -> int:
        cursor = self.db.execute(
            "insert into search_index (text, session_id, message_id, kind) values (?, ?, ?, ?)",
            (text, session_id, message_id, kind))
        rowid = cursor.lastrowid
        self.db.execute(
            "insert into search_index_row (rowid, session_id, kind, message_id) values (?, ?, ?, ?)",
            (rowid, session_id, kind, message_id))
        return rowid

    def _delete_search_index(self, where: str, params: tuple[Any, ...] | list[Any] = (), *,
                             limit: int | None = None) -> int:
        sql = f"select rowid from search_index_row where {where}"
        args = list(params)
        if limit is not None:
            sql += " limit ?"
            args.append(limit)
        deleted = self.db.execute(
            f"delete from search_index where rowid in ({sql})", args).rowcount
        self.db.execute(f"delete from search_index_row where rowid in ({sql})", args)
        return deleted

    def _index_message(self, session_id: str, message_id: str, message: Message) -> None:
        text, _ = self._prompt_text(message)
        if text.strip() and not text.startswith(self.NOTICE_PREFIXES):
            self._insert_search_index(session_id, "user", text, message_id)

    def _index_title(self, session_id: str, title: str) -> None:
        self._delete_search_index("session_id = ? and kind = 'title'", (session_id,))
        if title.strip():
            self._insert_search_index(session_id, "title", title)

    @staticmethod
    def _assistant_text(parts: str) -> str:
        """The text parts of a stored message, joined; reasoning, calls and results are not indexed."""
        try:
            values = json.loads(parts)
        except (TypeError, ValueError):
            return ""
        if not isinstance(values, list):
            return ""
        return "".join(part["text"] for part in values
                       if isinstance(part, dict) and part.get("type") == "text"
                       and isinstance(part.get("text"), str))

    def _turn_messages(self, turn_id: str) -> tuple[str, int, int | None] | None:
        """`(session_id, after_seq, through_seq)` for a turn's own messages.

        A turn owns the messages after its `start_seq` up to the next turn's
        `start_seq` (which is the sequence of the last message before that turn).
        """
        turn = self.db.execute(
            "select session_id, start_seq, started from turn where id = ?", (turn_id,)).fetchone()
        if turn is None:
            return None
        following = self.db.execute(
            "select start_seq from turn where session_id = ?"
            " and (started > ? or (started = ? and id > ?)) order by started, id limit 1",
            (turn["session_id"], turn["started"], turn["started"], turn_id)).fetchone()
        through = None
        if following is not None:
            if following["start_seq"] <= turn["start_seq"]:
                return None
            through = following["start_seq"]
        return turn["session_id"], turn["start_seq"], through

    def _final_answer(self, turn_id: str) -> tuple[str, str, str] | None:
        """The turn's last assistant text: `(session_id, message_id, text)`, or None."""
        bounds = self._turn_messages(turn_id)
        if bounds is None:
            return None
        session_id, after, through = bounds
        sql = "select id, parts from message where session_id = ? and role = 'assistant' and seq > ?"
        params: list[Any] = [session_id, after]
        if through is not None:
            sql += " and seq <= ?"
            params.append(through)
        for row in self.db.execute(sql + " order by seq desc", params):
            text = self._assistant_text(row["parts"])
            if text.strip():
                return session_id, row["id"], text
        return None

    def _index_final_answer(self, turn_id: str, *, replace: bool = False, once: bool = False) -> None:
        """Index the turn's last assistant text as `final_answer`; tool output never enters.

        Recovery can restore an assistant message after the turn was closed, so
        its final pass replaces the turn's earlier row instead of adding one.
        `once` skips a turn that already has a marker, so a deferred backfill
        never adds a second row for a turn indexed live at its end.
        """
        turn = self.db.execute(
            "select final_answer_message_id from turn where id = ?", (turn_id,)).fetchone()
        if turn is None or (once and turn["final_answer_message_id"] is not None):
            return
        if replace:
            bounds = self._turn_messages(turn_id)
            if bounds is not None:
                session_id, after, through = bounds
                sql = ("select id from message where session_id = ?"
                       " and role = 'assistant' and seq > ?")
                params: list[Any] = [session_id, after]
                if through is not None:
                    sql += " and seq <= ?"
                    params.append(through)
                self._delete_search_index(
                    "session_id = ? and kind = 'final_answer'"
                    f" and message_id in ({sql})", [session_id, *params])
                self.db.execute(f"delete from search_final_answer where message_id in ({sql})", params)
        found = self._final_answer(turn_id)
        if found is None:
            self.db.execute("update turn set final_answer_message_id = '' where id = ?", (turn_id,))
            return
        session_id, message_id, text = found
        self._insert_final_answer(session_id, message_id, text)
        self.db.execute("update turn set final_answer_message_id = ? where id = ?", (message_id, turn_id))

    def _insert_final_answer(self, session_id: str, message_id: str, text: str) -> bool:
        """Add one final answer unless that message already has a row.

        Titles and user messages are indexed when their sessions and messages
        are written; the backfill only adds assistant final answers.
        """
        if self.db.execute(
                "select 1 from search_final_answer where message_id = ?", (message_id,)).fetchone():
            return False
        self._insert_search_index(session_id, "final_answer", text, message_id)
        self.db.execute(
            "insert into search_final_answer (message_id, session_id) values (?, ?)",
            (message_id, session_id))
        return True

    def _index_session_gaps(self, session_id: str) -> None:
        """Index assistant history before the earliest surviving turn.

        Turn rows are pruned as an oldest prefix, so messages after the first
        surviving turn's `start_seq` are covered by the turn pass. The prefix
        before it contains pruned turns and turnless history: each user message
        starts a segment and the last assistant text before the next user
        message is that segment's final answer. Notices are user messages too,
        so they can split a segment, which only adds searchable text.
        """
        row = self.db.execute(
            "select min(start_seq) from turn where session_id = ?", (session_id,)).fetchone()
        through = row[0] if row is not None else None
        sql = "select id, seq, role, parts from message where session_id = ?"
        params: list[Any] = [session_id]
        if through is not None:
            sql += " and seq <= ?"
            params.append(through)
        candidate: tuple[int, str, str] | None = None

        def flush() -> None:
            nonlocal candidate
            if candidate is None:
                return
            seq, message_id, text = candidate
            candidate = None
            # A turn may have been created while this session was being scanned;
            # messages at or before its start are still the uncovered prefix.
            row = self.db.execute(
                "select min(start_seq) from turn where session_id = ?", (session_id,)).fetchone()
            covered_from = row[0] if row is not None else None
            if covered_from is None or seq <= covered_from:
                self._insert_final_answer(session_id, message_id, text)

        for row in self.db.execute(sql + " order by seq", params):
            if row["role"] == "user":
                flush()
            elif row["role"] == "assistant":
                text = self._assistant_text(row["parts"])
                if text.strip():
                    candidate = (row["seq"], row["id"], text)
        flush()

    def _migrate_search_rows(self) -> None:
        """Build `search_index_row` for an existing FTS index once; fresh databases skip the scan."""
        marker = self.db.execute("select search_row_ready from storage_metrics where id = 1").fetchone()
        if marker is None or marker[0]:
            return
        started = time.monotonic()
        with self.db:
            has_rows = self.db.execute("select 1 from search_index limit 1").fetchone() is not None
            if has_rows:
                self.db.execute(
                    "insert or ignore into search_index_row (rowid, session_id, kind, message_id)"
                    " select rowid, session_id, kind, message_id from search_index")
            self.db.execute("update storage_metrics set search_row_ready = 1 where id = 1")
        if has_rows:
            count = self.db.execute("select count(*) from search_index_row").fetchone()[0]
            log.info("migrated search_index_row: %d rows in %.0f ms", count,
                     (time.monotonic() - started) * 1000)

    def _migrate_search_index(self) -> None:
        """Advance the final-answer backfill by one bounded slice at startup.

        A large database must not hold up startup. The rest continues on
        `search()` calls, or eagerly through `backfill_final_answers`.
        """
        row = self.db.execute("select search_ready from storage_metrics where id = 1").fetchone()
        if row is None or row[0]:
            return
        self.backfill_final_answers(budget=SEARCH_MIGRATION_SECONDS)

    def backfill_final_answers(self, *, limit: int = EVENT_MIGRATION_BATCH,
                               budget: float | None = None) -> int:
        """Index one batch of pre-index turn answers, then uncovered session history.

        Returns how many turns or sessions it examined. Durable rowid cursors
        (`search_cursor` for turns, `search_coverage_cursor` for sessions) keep
        each table to one pass, and `search_ready` marks completion. Coverage
        looks only at messages before each session's earliest surviving turn,
        so pruned and turnless history is indexed without touching turn rows.
        Titles and user messages keep their write-time index rows; this pass
        only adds assistant final answers.
        `budget` bounds one call's wall-clock work; when rows exist it still
        examines at least one. Running turns are left to `finish_turn`, which
        indexes them when they close.
        """
        metric = self.db.execute(
            "select search_cursor, search_coverage_cursor, search_ready"
            " from storage_metrics where id = 1").fetchone()
        if metric is None or metric["search_ready"]:
            return 0
        limit = max(0, limit)
        if limit == 0:
            return 0
        deadline = None if budget is None else time.monotonic() + max(0.0, budget)
        processed = 0
        with self.db:
            turn_cursor = metric["search_cursor"]
            rows = self.db.execute(
                "select rowid, id from turn where rowid > ? and status != 'running'"
                " and final_answer_message_id is null order by rowid limit ?",
                (turn_cursor, limit)).fetchall()
            turns_done = len(rows) < limit
            for row in rows:
                if processed and deadline is not None and time.monotonic() >= deadline:
                    turns_done = False
                    break
                self._index_final_answer(row["id"], once=True)
                turn_cursor = row["rowid"]
                processed += 1
            if turns_done:  # no unindexed terminal turns remain; skip marked and running rows
                head = self.db.execute("select coalesce(max(rowid), 0) from turn").fetchone()[0]
                turn_cursor = max(turn_cursor, head)
            if turn_cursor != metric["search_cursor"]:
                self.db.execute("update storage_metrics set search_cursor = ? where id = 1", (turn_cursor,))
            coverage_done = False
            if turns_done:
                remaining = limit - processed
                coverage_cursor = metric["search_coverage_cursor"]
                sessions = self.db.execute(
                    "select rowid, id from session where rowid > ?"
                    " order by rowid limit ?", (coverage_cursor, remaining)).fetchall()
                coverage_done = len(sessions) < remaining
                for row in sessions:
                    if processed and deadline is not None and time.monotonic() >= deadline:
                        coverage_done = False
                        break
                    self._index_session_gaps(row["id"])
                    coverage_cursor = row["rowid"]
                    processed += 1
                if coverage_cursor != metric["search_coverage_cursor"]:
                    self.db.execute("update storage_metrics set search_coverage_cursor = ? where id = 1",
                                    (coverage_cursor,))
            if turns_done and coverage_done:
                self.db.execute("update storage_metrics set search_ready = 1 where id = 1")
        return processed

    def search(self, q: str, *, project_id: str | None = None, archived: str = "include",
               limit: int = 30, kind: str = "user") -> list[dict[str, Any]]:
        """Sessions whose title, topic, user messages or final answers match every word of `q`, best first.

        `kind` is the session kind searched: the user's own sessions by default, or
        `"manager"` for the Manager's past episodes. The two are never mixed.

        Words match as prefixes. One hit per session, chosen before `limit` is
        applied so a session with many matching rows cannot crowd out others:
        the title when it matches, else the best-ranked message, with a snippet.
        """
        words = re.findall(r"\w+", q, flags=re.UNICODE)
        if not words:
            return []
        self._continue_search_migration()
        match = " ".join(f'"{w}"*' for w in words)
        sql = ("with matched as ("
               " select i.session_id session_id, i.kind kind, i.message_id message_id,"
               " i.rowid rid, bm25(search_index) score from search_index i"
               " join session s on s.id = i.session_id where search_index match ? and s.kind = ?")
        params: list[Any] = [match, kind]
        if project_id:
            sql += " and s.project_id = ?"
            params.append(project_id)
        sql += _archive_clause(archived).replace(" archived", " s.archived")
        sql += ("), ranked as ("
                " select session_id, kind, message_id, rid, score,"
                " min(score) over (partition by session_id) session_rank,"
                " row_number() over (partition by session_id order by"
                " case when kind = 'title' then 0 else 1 end, score) pick"
                " from matched)"
                " select session_id, kind, message_id, session_rank as rank,"
                " (select snippet(search_index, 0, '[', ']', '…', 12)"
                " from search_index where search_index.rowid = ranked.rid"
                " and search_index match ?) snippet"
                " from ranked where pick = 1"
                " order by session_rank, session_id limit ?")
        params.extend([match, limit])
        return [dict(row) for row in self.db.execute(sql, params)]

    def _continue_search_migration(self) -> None:
        """Spend a small bounded slice on the deferred final-answer backfill."""
        row = self.db.execute("select search_ready from storage_metrics where id = 1").fetchone()
        if row is None or row[0] or self.db.in_transaction:
            return
        self.backfill_final_answers(budget=SEARCH_MIGRATION_SEARCH_SECONDS)

    @staticmethod
    def _prompt_text(message: Message) -> tuple[str, int]:
        text = "".join(p.text for p in message.parts
                       if isinstance(p, Text) and not re.fullmatch(r"\[Image [A-Z]\]", p.text))
        return text, sum(isinstance(p, Image) for p in message.parts)

    def record_prompt(self, session_id: str, message: Message) -> None:
        """Remember what the user sent, for Up-arrow recall in every client."""
        text, images = self._prompt_text(message)
        if text.strip() or images:
            with self.db:
                self.db.execute("insert into prompt_history (session_id, text, image_count, created) values (?, ?, ?, ?)",
                                (session_id, text, images, time.time()))

    def prompt_history(self, project_id: str, *, q: str = "", limit: int = 50, before: int | None = None) -> list[dict[str, Any]]:
        """The project's prompts, newest first, each distinct text once (at its newest use)."""
        sql = ("select max(h.id) id, h.text, h.image_count, h.session_id, h.created from prompt_history h"
               " join session s on s.id = h.session_id where s.project_id = ?")
        params: list[Any] = [project_id]
        if q:
            sql += " and h.text like ? escape '\\'"
            params.append("%" + q.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_") + "%")
        sql += " group by h.text, h.image_count"
        if before is not None:
            sql += " having max(h.id) < ?"
            params.append(before)
        sql += " order by id desc limit ?"
        params.append(limit)
        return [{"id": r["id"], "text": r["text"], "image_count": r["image_count"],
                 "session_id": r["session_id"], "created": r["created"]} for r in self.db.execute(sql, params)]

    def append_message(self, session_id: str, message: Message, *, origin: str | None = None,
                       notices: tuple[dict[str, Any], ...] = ()) -> StoredMessage:
        now = time.time()
        with self.db:
            return self._insert_message(session_id, message, now, origin, notices)

    def append_handoff(self, session_id: str, message: Message, *,
                       notices: tuple[dict[str, Any], ...] = ()) -> StoredMessage:
        """The first message of a continued session: the summary, tagged `handoff`."""
        from dataclasses import replace
        with self.db:
            stored = self._insert_message(session_id, message, time.time(), notices=notices)
            self.db.execute("update message set delivery = 'handoff' where id = ?", (stored.id,))
        return replace(stored, delivery="handoff")

    # -- handoff attempts ------------------------------------------------------

    def start_handoff(self, handoff_id: str, session_id: str, reason: str, started_at: float) -> None:
        with self.db:
            self.db.execute(
                "insert into handoff (id, session_id, reason, status, started_at) values (?, ?, ?, 'running', ?)",
                (handoff_id, session_id, reason, started_at))

    def handoff(self, handoff_id: str) -> dict[str, Any] | None:
        row = self.db.execute("select * from handoff where id = ?", (handoff_id,)).fetchone()
        return dict(row) if row else None

    def active_handoff(self, session_id: str) -> dict[str, Any] | None:
        row = self.db.execute(
            "select * from handoff where session_id = ? and status in ('running', 'stopping')"
            " order by started_at desc, rowid desc limit 1", (session_id,)).fetchone()
        return dict(row) if row else None

    def handoffs_shared(self, session_ids: list[str]) -> tuple[dict[str, dict[str, Any]],
                                                              dict[str, list[dict[str, Any]]]]:
        """Running/stopping attempts and non-removed stopped ones for many sessions, in one query per chunk."""
        active: dict[str, dict[str, Any]] = {}
        stopped: dict[str, list[dict[str, Any]]] = {}
        for i in range(0, len(session_ids), 500):
            chunk = session_ids[i:i + 500]
            marks = ",".join("?" * len(chunk))
            rows = self.db.execute(
                f"select id, session_id, reason, status, started_at, stopped_at from handoff"
                f" where session_id in ({marks}) and status in ('running', 'stopping', 'stopped')"
                " order by started_at, rowid", chunk)
            for r in rows:
                if r["status"] == "stopped":
                    stopped.setdefault(r["session_id"], []).append(
                        {"id": r["id"], "started_at": r["started_at"], "stopped_at": r["stopped_at"]})
                else:
                    active[r["session_id"]] = dict(r)
        return active, stopped

    def stopped_handoffs(self, session_id: str) -> list[dict[str, Any]]:
        rows = self.db.execute(
            "select id, started_at, stopped_at from handoff where session_id = ? and status = 'stopped'"
            " order by started_at, rowid", (session_id,)).fetchall()
        return [{"id": r["id"], "started_at": r["started_at"], "stopped_at": r["stopped_at"]} for r in rows]

    def unfinished_handoffs(self) -> list[dict[str, Any]]:
        rows = self.db.execute(
            "select * from handoff where status in ('running', 'stopping') order by started_at, rowid").fetchall()
        return [dict(r) for r in rows]

    def update_handoff(self, handoff_id: str, status: str, *, stopped_at: float | None = None,
                       finished_at: float | None = None, to_session_id: str | None = None,
                       error: str | None = None) -> None:
        fields: dict[str, Any] = {"status": status}
        if stopped_at is not None:
            fields["stopped_at"] = stopped_at
        if finished_at is not None:
            fields["finished_at"] = finished_at
        if to_session_id is not None:
            fields["to_session_id"] = to_session_id
        if error is not None:
            fields["error"] = error
        with self.db:
            self.db.execute(
                "update handoff set " + ", ".join(f"{name} = ?" for name in fields) + " where id = ?",
                (*fields.values(), handoff_id))

    @staticmethod
    def _stored_message(row: Any) -> StoredMessage:
        return StoredMessage(
            row["id"], row["session_id"], row["seq"],
            message_from_json({"role": row["role"], "parts": json.loads(row["parts"])}),
            row["created"], row["delivery"], row["origin"],
            tuple(json.loads(row["notices"])) if row["notices"] else (),
        )

    def messages(self, session_id: str) -> list[StoredMessage]:
        rows = self.db.execute("select * from message where session_id = ? order by seq", (session_id,))
        return [self._stored_message(r) for r in rows]

    def messages_page(self, session_id: str, *, before: int | None = None, limit: int = 100) -> dict[str, Any]:
        """The `limit` messages just before sequence `before` (the newest when None), oldest first.

        `more` says older ones exist; pass `oldest_seq` as the next `before`.
        """
        sql, params = "select * from message where session_id = ?", [session_id]
        if before is not None:
            sql += " and seq < ?"
            params.append(before)
        rows = self.db.execute(sql + " order by seq desc limit ?", (*params, limit + 1)).fetchall()
        more = len(rows) > limit
        rows = list(reversed(rows[:limit]))
        return {"messages": [{"id": r["id"], "session_id": r["session_id"], "seq": r["seq"], "created": r["created"],
                              "role": r["role"], "parts": json.loads(r["parts"]),
                              **({"delivery": r["delivery"]} if r["delivery"] else {}),
                              **({"origin": r["origin"]} if r["origin"] else {}),
                              **({"notices": json.loads(r["notices"])} if r["notices"] else {})} for r in rows],
                "more": more, "oldest_seq": rows[0]["seq"] if rows else None}

    def messages_after_seq(self, session_id: str, seq: int) -> list[StoredMessage]:
        """Messages after a turn's starting sequence; recovery uses this, not a clock."""
        rows = self.db.execute(
            "select * from message where session_id = ? and seq > ? order by seq", (session_id, seq))
        return [self._stored_message(r) for r in rows]

    def message_event_id(self, message_id: str) -> int | None:
        row = self.db.execute("select event_id from message where id = ?", (message_id,)).fetchone()
        return row["event_id"] if row else None

    def messages_missing_events(self) -> list[StoredMessage]:
        """New messages whose `message.added` event was not linked before a crash.

        Pre-recovery history carries `event_id = -1` and is never selected.
        """
        rows = self.db.execute(
            "select * from message where event_id is null order by created, session_id, seq")
        return [self._stored_message(r) for r in rows]

    def link_message_event(self, message_id: str, event_id: int) -> None:
        with self.db:
            self.db.execute("update message set event_id = ? where id = ?", (event_id, message_id))

    def link_message_events(self, links: Iterable[tuple[str, int]]) -> None:
        """Link many saved messages to their announced events in one transaction."""
        rows = [(event_id, message_id) for message_id, event_id in links]
        if not rows:
            return
        with self.db:
            self.db.executemany("update message set event_id = ? where id = ?", rows)

    def event_for_message(self, session_id: str, message_id: str) -> int | None:
        """The stored `message.added` event for one message, if it was published."""
        row = self.db.execute(
            "select id from event where type = 'message.added' and session_id = ? and json_extract(data, '$.id') = ?"
            " order by id limit 1",
            (session_id, message_id),
        ).fetchone()
        return row["id"] if row else None

    def message_events(self, session_id: str) -> dict[str, int]:
        """Every announced message id in one session mapped to its first `message.added` event.

        Recovery links a whole session's missing messages from this one indexed read
        instead of running `event_for_message` (a JSON scan) once per message.
        """
        rows = self.db.execute(
            "select id, json_extract(data, '$.id') as message_id from event"
            " where type = 'message.added' and session_id = ? order by id",
            (session_id,))
        found: dict[str, int] = {}
        for row in rows:
            message_id = row["message_id"]
            if message_id is not None:
                found.setdefault(message_id, row["id"])
        return found

    def event_key_set(self, session_id: str, type_: str,
                      fields: tuple[str, ...]) -> set[tuple[Any, ...]]:
        """The `fields` values of a session's events of one type, read once.

        Recovery uses this to check that it has already published a per-turn event
        without rescanning a growing session log for every turn.
        """
        values = ", ".join(f"json_extract(data, '$.{field}')" for field in fields)
        rows = self.db.execute(
            f"select {values} from event where session_id = ? and type = ?", (session_id, type_))
        return {tuple(row) for row in rows}

    # -- mutation journal ------------------------------------------------------

    def mutation(self, key: str) -> dict[str, Any] | None:
        """One accepted mutation by client key, including its replayed response."""
        row = self.db.execute("select * from mutation where key = ?", (key,)).fetchone()
        if row is None:
            return None
        return {
            "key": row["key"], "fingerprint": row["fingerprint"], "operation": row["operation"],
            "target": row["target"], "accepted": row["accepted"], "state": row["state"],
            "status": row["status"], "body": json.loads(row["body"]) if row["body"] else None,
            "turn_id": row["turn_id"], "resource": row["resource"], "resolved": row["resolved"],
            "expires": row["expires"],
        }

    def _encode_body(self, mutation: dict[str, Any], body: Any) -> str | None:
        encoded = None if body is None else json.dumps(body, separators=(",", ":"))
        if encoded is not None and len(encoded) > MUTATION_BODY_MAX:
            bounded = {
                "replayed": True, "bounded": True, "key": mutation["key"],
                "operation": mutation["operation"], "target": mutation["target"],
                "note": "the original response exceeded the retained size; inspect the resource for its current state",
                "resource": mutation.get("resource"), "turn_id": mutation.get("turn_id"),
            }
            if isinstance(body, dict) and "id" in body:
                bounded["id"] = body["id"]
            encoded = json.dumps(bounded)
        return encoded

    def _insert_mutation(self, mutation: dict[str, Any], *, now: float) -> None:
        """Insert a journal row inside the caller's transaction."""
        encoded = self._encode_body(mutation, mutation.get("body"))
        resolved = mutation.get("resolved")
        expires = mutation.get("expires")
        self.db.execute(
            "insert into mutation (key, fingerprint, operation, target, accepted, state, status, body,"
            " turn_id, resource, resolved, expires) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (mutation["key"], mutation["fingerprint"], mutation["operation"], mutation["target"], now,
             mutation.get("state") or "resolved", mutation.get("status"), encoded, mutation.get("turn_id"),
             mutation.get("resource"), resolved, expires),
        )

    def begin_mutation(self, key: str, fingerprint: str, operation: str, target: str,
                       *, resource: str | None = None) -> dict[str, Any]:
        """Persist intent for a keyed external effect before it runs."""
        now = time.time()
        with self.db:
            self._insert_mutation({
                "key": key, "fingerprint": fingerprint, "operation": operation, "target": target,
                "state": "pending", "status": None, "body": None, "resource": resource,
            }, now=now)
        entry = self.mutation(key)
        assert entry is not None
        return entry

    def finish_mutation(self, key: str, *, status: int, body: Any = None, resource: str | None = None,
                        lifetime: float = 7 * 24 * 3600) -> dict[str, Any]:
        """Record durable evidence that a keyed external effect returned."""
        now = time.time()
        entry = self.mutation(key)
        if entry is None:
            raise KeyError(f"no pending mutation {key}")
        encoded = self._encode_body(entry, body)
        with self.db:
            self.db.execute(
                "update mutation set state = 'resolved', status = ?, body = ?, resource = coalesce(?, resource),"
                " resolved = ?, expires = ? where key = ?",
                (status, encoded, resource, now, now + lifetime, key))
        finished = self.mutation(key)
        assert finished is not None
        return finished

    def discard_mutation(self, key: str) -> None:
        """Forget a pending intent whose request was refused before it took effect."""
        with self.db:
            self.db.execute("delete from mutation where key = ? and state = 'pending'", (key,))

    def resolve_pending_mutations(self, *, lifetime: float = 7 * 24 * 3600,
                                  now: float | None = None) -> int:
        """Turn an interrupted external effect into a stable, expiring unknown outcome."""
        moment = time.time() if now is None else now
        body = json.dumps({
            "error": "the daemon stopped before this operation's result was recorded; its outcome is unknown. "
                     "Inspect the target before trying again.",
            "code": "mutation_outcome_unknown", "replayed": True, "bounded": True,
        })
        with self.db:
            return self.db.execute(
                "update mutation set state = 'resolved', status = 409, body = ?, resolved = ?, expires = ?"
                " where state = 'pending'",
                (body, moment, moment + lifetime)).rowcount

    def record_mutation(self, key: str, fingerprint: str, operation: str, target: str, *,
                        status: int | None, body: Any = None, turn_id: str | None = None,
                        resource: str | None = None, lifetime: float = 7 * 24 * 3600) -> dict[str, Any]:
        """Record a completed mutation (keyed requests without their own transaction)."""
        now = time.time()
        with self.db:
            self._insert_mutation({
                "key": key, "fingerprint": fingerprint, "operation": operation, "target": target,
                "state": "resolved", "status": status, "body": body, "turn_id": turn_id,
                "resource": resource, "resolved": now, "expires": now + lifetime,
            }, now=now)
        entry = self.mutation(key)
        assert entry is not None
        return entry

    def resolve_mutations_for_turn(self, turn_id: str, *, lifetime: float = 7 * 24 * 3600) -> int:
        """Start the deduplication lifetime once a keyed turn reaches a terminal state."""
        now = time.time()
        with self.db:
            return self.db.execute(
                "update mutation set state = 'resolved', resolved = ?, expires = ?"
                " where turn_id = ? and state != 'resolved'",
                (now, now + lifetime, turn_id)).rowcount

    def prune_mutations(self, now: float | None = None) -> int:
        """Remove expired resolved entries; unresolved entries never expire."""
        cutoff = time.time() if now is None else now
        with self.db:
            return self.db.execute(
                "delete from mutation where state = 'resolved' and expires is not null and expires < ?",
                (cutoff,)).rowcount

    def delete_mutation(self, key: str) -> None:
        with self.db:
            self.db.execute("delete from mutation where key = ?", (key,))

    # -- provider retry attempts ----------------------------------------------

    def start_attempt(self, turn_id: str, session_id: str, request_id: str | None, attempt_id: str,
                      attempt: int, *, delay: float | None = None, error: str | None = None,
                      commit: bool = True) -> None:
        with self.db if commit else nullcontext():
            self.db.execute(
                "insert into turn_attempt (id, turn_id, request_id, session_id, attempt, status, delay,"
                " started, error) values (?, ?, ?, ?, ?, 'scheduled', ?, ?, ?)"
                " on conflict(id) do update set delay = excluded.delay, error = excluded.error",
                (attempt_id, turn_id, request_id, session_id, attempt, delay, time.time(), error),
            )

    def mark_attempt_started(self, attempt_id: str, *, commit: bool = True) -> None:
        with self.db if commit else nullcontext():
            self.db.execute(
                "update turn_attempt set status = 'started', started = ? where id = ?",
                (time.time(), attempt_id))

    def finish_attempt(self, attempt_id: str, status: str, *, error: str | None = None) -> None:
        with self.db:
            self.db.execute(
                "update turn_attempt set status = ?, finished = ?, error = coalesce(?, error) where id = ?",
                (status, time.time(), error, attempt_id))

    def attempts_for_turn(self, turn_id: str) -> list[dict[str, Any]]:
        rows = self.db.execute(
            "select * from turn_attempt where turn_id = ? order by started, attempt, id", (turn_id,))
        return [dict(row) for row in rows]

    # -- turn execution lifecycle ---------------------------------------------

    def start_turn(self, session_id: str, *, start_seq: int | None = None, started: float | None = None,
                   data: dict[str, Any] | None = None, mutation: dict[str, Any] | None = None,
                   input_id: str | None = None) -> dict[str, Any]:
        """Record an accepted turn. The row is durable before the task starts.

        `start_seq` is the last message sequence before the turn; recovery uses it
        instead of a clock. The explicit form also creates a legacy turn for an
        older session whose saved context ends in an unfinished tool call.

        `mutation` records an idempotent request acceptance in the same
        transaction as the turn, so a crash cannot leave one without the other.
        """
        now = time.time()
        if start_seq is None:
            start_seq = self.db.execute("select coalesce(max(seq), 0) from message where session_id = ?",
                                        (session_id,)).fetchone()[0]
        turn = {"id": new_id("trn"), "session_id": session_id, "status": "running",
                "started": started if started is not None else now,
                "finished": None, "steps": 0, "start_seq": start_seq, "error": None, "recovery": "none",
                "notice_id": None, "data": dict(data or {})}
        with self.db:
            self.db.execute(
                "insert into turn (id, session_id, status, started, steps, start_seq, recovery, data)"
                " values (?, ?, 'running', ?, 0, ?, 'none', ?)",
                (turn["id"], session_id, turn["started"], start_seq, json.dumps(turn["data"])),
            )
            if input_id is not None:
                claimed = self.db.execute("update pending_input set turn_id = ? where id = ? and session_id = ? and state = 'pending' and turn_id is null", (turn["id"], input_id, session_id))
                if claimed.rowcount != 1:
                    raise ValueError("input is no longer available")
            if mutation is not None:
                mutation = dict(mutation)
                body = mutation.get("body")
                if isinstance(body, dict):
                    mutation["body"] = {**body, "status": "busy", "turn_id": turn["id"],
                                        "origin": turn["data"].get("origin")}
                mutation.setdefault("resource", session_id)
                self._insert_mutation({**mutation, "turn_id": turn["id"]}, now=now)
        return turn

    def legacy_dangling_sessions(self) -> list[tuple[str, StoredMessage]]:
        """Sessions from before execution records whose last saved message ends in tool calls.

        There is no turn row, so this cannot be a turn running now: it is the state
        an older daemon left when it crashed. Recovery labels it unknown rather than
        guessing whether the calls ran.
        """
        rows = self.db.execute(
            "select s.id from session s where not exists (select 1 from turn t where t.session_id = s.id)")
        out: list[tuple[str, StoredMessage]] = []
        for session_id in [row["id"] for row in rows]:
            last = self.db.execute(
                "select * from message where session_id = ? order by seq desc limit 1", (session_id,)).fetchone()
            if last is None or last["role"] != "assistant":
                continue
            try:
                parts = [part_from_json(part) for part in json.loads(last["parts"])]
            except (KeyError, TypeError):
                continue
            if not any(isinstance(part, ToolCall) for part in parts):
                continue
            out.append((session_id, StoredMessage(
                last["id"], session_id, last["seq"],
                Message("assistant", tuple(parts)), last["created"])))
        return out

    @staticmethod
    def _turn_row(row: sqlite3.Row) -> dict[str, Any]:
        data = json.loads(row["data"] or "{}")
        return {
            "id": row["id"], "session_id": row["session_id"], "status": row["status"],
            "started": row["started"], "finished": row["finished"], "steps": row["steps"],
            "start_seq": row["start_seq"],
            "error": json.loads(row["error"]) if row["error"] else None,
            "recovery": row["recovery"], "notice_id": row["notice_id"], "data": data,
            "ended": json.loads(row["ended"]) if row["ended"] else None,
        }

    def turn(self, turn_id: str) -> dict[str, Any] | None:
        row = self.db.execute("select * from turn where id = ?", (turn_id,)).fetchone()
        return self._turn_row(row) if row else None

    def unfinished_turns(self) -> list[dict[str, Any]]:
        """Turns a restart must reconcile: still running, or recovery did not finish."""
        rows = self.db.execute(
            "select * from turn where status = 'running' or recovery = 'pending' order by started, id")
        return [self._turn_row(row) for row in rows]

    def pending_steers(self, sid: str) -> list[tuple[str, str]]:
        """(input id, parts JSON) of the session's pending steers in queue order; a read method, so it never waits for the writer."""
        return [(row["id"], row["parts"]) for row in self.db.execute(
            "select id, parts from pending_input where session_id = ? and mode = 'steer' and state = 'pending'"
            " order by position, created, id", (sid,))]

    def pending_inputs(self, sid: str | None = None, mode: str | None = None) -> tuple[list[dict[str, Any]], set[str]]:
        """Pending input rows in queue order and the ids of held sessions, in one snapshot; a read method (see `Inputs.list`)."""
        sql = "select * from pending_input where state = 'pending'"
        params: list[Any] = []
        if sid is not None:
            sql += " and session_id = ?"
            params.append(sid)
        if mode is not None:
            sql += " and mode = ?"
            params.append(mode)
        rows = [dict(row) for row in self.db.execute(sql + " order by position, created, id", params)]
        held = {row["session_id"] for row in self.db.execute("select session_id from input_hold")} if rows else set()
        return rows, held

    def has_pending_input(self, sid: str, mode: str | None = None) -> bool:
        """Whether the session has a pending input (of `mode`); a read method, no JSON built."""
        sql = "select 1 from pending_input where session_id = ? and state = 'pending'"
        params: list[Any] = [sid]
        if mode is not None:
            sql += " and mode = ?"
            params.append(mode)
        return self.db.execute(sql + " limit 1", params).fetchone() is not None

    def queued_inputs(self, sid: str) -> tuple[list[dict[str, Any]], set[str]]:
        """Pending queue-mode rows, empty while the session's queue is held; a read method."""
        rows, held = self.pending_inputs(sid, "queue")
        return ([], held) if sid in held else (rows, held)

    def running_turns(self) -> list[dict[str, Any]]:
        rows = self.db.execute("select * from turn where status = 'running' order by started, id")
        return [self._turn_row(row) for row in rows]

    def turns_for_session(self, session_id: str) -> list[dict[str, Any]]:
        rows = self.db.execute("select * from turn where session_id = ? order by started, id", (session_id,))
        return [self._turn_row(row) for row in rows]

    def finish_turn(self, turn_id: str, status: str, *, steps: int = 0,
                    error: dict[str, Any] | None = None) -> bool:
        """Close a running turn once. Returns whether a row changed."""
        if status not in ("completed", "interrupted", "failed"):
            raise ValueError("status must be 'completed', 'interrupted' or 'failed'")
        with self.db:
            changed = self.db.execute(
                "update turn set status = ?, finished = ?, steps = ?, error = ?, recovery = 'pending'"
                " where id = ? and status = 'running'",
                (status, time.time(), steps, json.dumps(error) if error else None, turn_id),
            ).rowcount > 0
            if changed:
                self._index_final_answer(turn_id)
        return changed

    def mark_turn_ended(self, turn_id: str, stop: str, steps: int) -> None:
        """Record that the loop ended the turn (its `TurnEnd`), before the turn is closed."""
        with self.db:
            self.db.execute("update turn set ended = ? where id = ?",
                            (json.dumps({"stop": stop, "steps": steps}), turn_id))

    def set_turn_recovery(self, turn_id: str, state: str, *, reindex: bool = True) -> None:
        if state not in ("none", "pending", "done"):
            raise ValueError("recovery must be 'none', 'pending' or 'done'")
        with self.db:
            self.db.execute("update turn set recovery = ? where id = ?", (state, turn_id))
            if state == "done" and reindex:
                # Recovery may have restored the assistant message after the turn closed.
                self._index_final_answer(turn_id, replace=True)

    def set_recovery_notice(self, turn_id: str, message: Message) -> StoredMessage | None:
        """Insert a turn's recovery notice once, atomically with its marker."""
        now = time.time()
        with self.db:
            row = self.db.execute("select session_id, notice_id from turn where id = ?", (turn_id,)).fetchone()
            if row is None or row["notice_id"] is not None:
                return None
            stored = self._insert_message(row["session_id"], message, now)
            self.db.execute("update turn set notice_id = ? where id = ?", (stored.id, turn_id))
        return stored

    def start_request(self, turn_id: str, session_id: str, step: int, *, model: str | None = None,
                      effort: str | None = None, commit: bool = True) -> dict[str, Any]:
        """Record one provider request before it is sent, with the log watermark.

        `model` is the `provider/model` ref this step runs with and `effort` its
        reasoning effort; both are read after the loop re-binds the agent, so a
        model change between steps is recorded per request.
        """
        now = time.time()
        request = {"id": new_id("req"), "turn_id": turn_id, "session_id": session_id, "step": step,
                   "status": "started", "started": now, "finished": None,
                   "event_after": self.log_head(), "message_id": None, "stop": None,
                   "response_id": None, "error": None, "parts": [], "data": {},
                   "model": model, "effort": effort, "usage": None, "reasoning_seconds": None,
                   "first_output_at": None, "output_tps": None}
        with self.db if commit else nullcontext():
            self.db.execute(
                "insert into turn_request (id, turn_id, session_id, step, status, started, event_after, model, effort)"
                " values (?, ?, ?, ?, 'started', ?, ?, ?, ?)",
                (request["id"], turn_id, session_id, step, now, request["event_after"], model, effort),
            )
        return request

    def note_wire(self, request_id: str, data: dict[str, Any]) -> None:
        with self.db:
            if data["type"] == "wire_request":
                self.db.execute("update turn_request set wire_started = ?, http_status = null, ttfb = null where id = ?",
                                (time.time(), request_id))
            elif data["type"] == "wire_response":
                self.db.execute("update turn_request set http_status = ? where id = ?", (data.get("status"), request_id))
            elif data["type"] == "wire_event":
                self.db.execute("update turn_request set ttfb = max(0, ? - coalesce(wire_started, started))"
                                " where id = ? and ttfb is null", (time.time(), request_id))

    def save_partial(self, request_id: str, partial: dict[str, Any]) -> None:
        with self.db:
            self.db.execute("update turn_request set partial = ? where id = ? and message_id is null",
                            (json.dumps(partial, separators=(",", ":")), request_id))

    def partial_summary(self, request: dict[str, Any]) -> dict[str, Any]:
        from .live import partial_summary
        partial = request.get("partial")
        return partial_summary(partial) if partial is not None else {"counts": {}, "parts": {}, "tool_calls": []}

    def record_usage(self, request_id: str, attempt_id: str | None, usage: Usage) -> None:
        """Store one attempt's reported usage, re-sum its request and update the ledger.

        A provider reports one cumulative `Usage` per response, so the attempt's
        columns are replaced (the last report wins). The request holds the sum
        over its attempts that reported usage, and `session_usage` gains the
        difference for the request's model. Repeating the same `Usage` changes
        nothing.
        """
        new = tuple(int(getattr(usage, c) or 0) for c in USAGE_COLUMNS)
        sets = ", ".join(f"{c} = ?" for c in USAGE_COLUMNS)
        with self.db:
            request = self.db.execute(
                "select session_id, model, " + ", ".join(USAGE_COLUMNS) + " from turn_request where id = ?",
                (request_id,)).fetchone()
            if request is None:
                return
            counted = request["input_tokens"] is not None  # an earlier attempt already counted this request
            attempt = None if attempt_id is None else self.db.execute(
                "select " + ", ".join(USAGE_COLUMNS) + " from turn_attempt where id = ? and request_id = ?",
                (attempt_id, request_id)).fetchone()
            if attempt is not None:
                old = _usage_values(attempt)
                self.db.execute(f"update turn_attempt set {sets} where id = ?", (*new, attempt_id))
                self.db.execute(
                    f"update turn_request set {sets} where id = ?",
                    (*self.db.execute(
                        "select " + ", ".join(f"sum({c})" for c in USAGE_COLUMNS)
                        + " from turn_attempt where request_id = ? and input_tokens is not null",
                        (request_id,)).fetchone(), request_id))
            else:  # no attempt row to hold it: the request's own report is replaced
                old = _usage_values(request)
                self.db.execute(f"update turn_request set {sets} where id = ?", (*new, request_id))
            delta = [n - o for n, o in zip(new, old or (0, 0, 0, 0), strict=True)]
            if counted and not any(delta):
                return
            model = request["model"] or UNKNOWN_MODEL
            self.db.execute(
                "insert into session_usage (session_id, model, since) values (?, ?, ?)"
                " on conflict(session_id, model) do nothing", (request["session_id"], model, time.time()))
            self.db.execute(
                "update session_usage set requests = requests + ?, "
                + ", ".join(f"{c} = {c} + ?" for c in USAGE_COLUMNS) + " where session_id = ? and model = ?",
                (0 if counted else 1, *delta, request["session_id"], model))

    def record_cache_refresh_usage(self, session_id: str, model: str, usage: Usage) -> None:
        """Add one cache refresh to the session ledger, without a turn or request."""
        values = tuple(int(getattr(usage, c) or 0) for c in USAGE_COLUMNS)
        with self.db:
            self.db.execute(
                "insert into session_usage (session_id, model, since) values (?, ?, ?)"
                " on conflict(session_id, model) do nothing", (session_id, model, time.time()))
            self.db.execute(
                "update session_usage set requests = requests + 1, "
                + ", ".join(f"{c} = {c} + ?" for c in USAGE_COLUMNS) + " where session_id = ? and model = ?",
                (*values, session_id, model))

    def session_counts(self, session_id: str) -> dict[str, int]:
        """Retained turns and tool calls for a session, in two indexed counts.

        `prune_turns` removes old terminal turns (and their requests and tool calls) once a session holds more than
        its keep count, so these are session-wide over what is retained, not lifetime totals. Spend is the durable
        lifetime figure (`session_usage`).
        """
        row = self.db.execute(
            "select (select count(*) from turn where session_id = ?) as turns,"
            " (select count(*) from turn_tool where session_id = ?) as tool_calls",
            (session_id, session_id)).fetchone()
        return {"turns": row["turns"], "tool_calls": row["tool_calls"]}

    def session_usage(self, session_id: str) -> dict[str, Any]:
        """The session's spend ledger, which outlives pruned turns."""
        rows = self.db.execute(
            "select * from session_usage where session_id = ? order by model", (session_id,)).fetchall()
        return {
            "since": min((row["since"] for row in rows), default=None),
            "models": {row["model"]: {"requests": row["requests"],
                                      **dict(zip(USAGE_KEYS, (row[c] for c in USAGE_COLUMNS), strict=True))}
                       for row in rows},
        }

    @staticmethod
    def _request_row(row: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": row["id"], "turn_id": row["turn_id"], "session_id": row["session_id"],
            "step": row["step"], "status": row["status"], "started": row["started"],
            "finished": row["finished"], "event_after": row["event_after"],
            "message_id": row["message_id"], "stop": row["stop"], "response_id": row["response_id"],
            "error": json.loads(row["error"]) if row["error"] else None,
            "parts": json.loads(row["parts"] or "[]"), "data": json.loads(row["data"] or "{}"),
            "model": row["model"], "effort": row["effort"], "usage": _usage_json(row),
            "reasoning_seconds": row["reasoning_seconds"],
            "first_output_at": row["first_output_at"], "output_tps": row["output_tps"],
            "partial": json.loads(row["partial"]) if row["partial"] else None,
            "http_status": row["http_status"], "ttfb": row["ttfb"],
        }

    def request(self, request_id: str) -> dict[str, Any] | None:
        row = self.db.execute("select * from turn_request where id = ?", (request_id,)).fetchone()
        return self._request_row(row) if row else None

    def requests_for_turn(self, turn_id: str) -> list[dict[str, Any]]:
        rows = self.db.execute("select * from turn_request where turn_id = ? order by step, started", (turn_id,))
        return [self._request_row(row) for row in rows]

    def finish_request(self, request_id: str, *, stop: str | None, response_id: str | None,
                       parts: list[dict[str, Any]], reasoning_seconds: float | None = None,
                       first_output_at: float | None = None, output_tps: float | None = None) -> None:
        with self.db:
            self.db.execute(
                "update turn_request set status = 'completed', finished = ?, stop = ?, response_id = ?, parts = ?,"
                " reasoning_seconds = coalesce(?, reasoning_seconds), first_output_at = ?, output_tps = ?"
                " where id = ? and status = 'started'",
                (time.time(), stop, response_id, json.dumps(parts), reasoning_seconds, first_output_at,
                 output_tps, request_id),
            )

    def interrupt_request(self, request_id: str, error: dict[str, Any] | None = None,
                          reason: str | None = None, *, reasoning_seconds: float | None = None) -> None:
        """Close an unfinished provider request; its streamed output stays in the event log."""
        with self.db:
            self.db.execute(
                "update turn_request set status = 'interrupted', finished = ?, error = ?, data = ?,"
                " reasoning_seconds = coalesce(?, reasoning_seconds) where id = ? and status = 'started'",
                (time.time(), json.dumps(error) if error else None,
                 json.dumps({"reason": reason} if reason else {}), reasoning_seconds, request_id),
            )

    def fail_request(self, request_id: str, error: dict[str, Any], *,
                     reasoning_seconds: float | None = None) -> None:
        with self.db:
            self.db.execute(
                "update turn_request set status = 'failed', finished = ?, error = ?,"
                " reasoning_seconds = coalesce(?, reasoning_seconds) where id = ? and status = 'started'",
                (time.time(), json.dumps(error), reasoning_seconds, request_id),
            )

    def _tool_row(self, row: sqlite3.Row, *,
                  outputs: dict[str, str | None] | None = None) -> dict[str, Any]:
        output = row["output"]
        if output is None and row["state"] == "inserted":
            output = (outputs.get(row["call_id"]) if outputs is not None
                      else self._result_output(row["session_id"], row["call_id"]))
        return {
            "turn_id": row["turn_id"], "session_id": row["session_id"], "call_id": row["call_id"],
            "name": row["name"], "arguments": row["arguments"], "state": row["state"],
            "started": row["started"], "finished": row["finished"], "output": output,
            "is_error": bool(row["is_error"]), "observations": json.loads(row["observations"] or "[]"),
            "media": json.loads(row["media"] or "[]"), "diff": row["diff"],
            "shell": json.loads(row["shell"]) if row["shell"] else None,
        }

    def _result_outputs(self, session_id: str, call_ids: Iterable[str]) -> dict[str, str | None]:
        """`_result_output` for many call ids in one pass over the session's tool messages."""
        wanted = list(dict.fromkeys(call_ids))
        if not wanted:
            return {}
        conditions = " or ".join("instr(parts, ?) > 0" for _ in wanted)
        rows = self.db.execute(
            "select parts from message where session_id = ? and role = 'tool'"
            f" and ({conditions}) order by seq desc",
            (session_id, *(json.dumps(call_id) for call_id in wanted)))
        found: dict[str, str | None] = {}
        for row in rows:
            for part in json.loads(row["parts"]):
                if part.get("type") == "tool_result" and part.get("call_id") in wanted:
                    found.setdefault(part["call_id"], part.get("output"))
        return found

    def _result_output(self, session_id: str, call_id: str) -> str | None:
        """The output of `call_id`'s result in the session's tool messages (the newest, if a call was answered twice).

        An `inserted` tool row keeps no output of its own: the tool message is its single copy.
        """
        rows = self.db.execute(
            "select parts from message where session_id = ? and role = 'tool' and instr(parts, ?) > 0"
            " order by seq desc", (session_id, json.dumps(call_id)))
        for row in rows:
            for part in json.loads(row["parts"]):
                if part.get("type") == "tool_result" and part.get("call_id") == call_id:
                    return part.get("output")
        return None

    def dedupe_tool_outputs(self, *, limit: int = EVENT_MIGRATION_BATCH, window: int = TOOL_SCAN_WINDOW) -> int:
        """Drop the second copy of old tool outputs, resumably: an `inserted` row whose output equals its result
        in the tool message keeps none (`_tool_row` reads it from there). Returns the rows cleared."""
        metric = self.db.execute("select tool_output_cursor from storage_metrics where id = 1").fetchone()
        cursor = metric["tool_output_cursor"] if metric else 0
        rows = self.db.execute(
            "select rowid, session_id, call_id, output from turn_tool where rowid > ? and state = 'inserted'"
            " and output is not null and rowid <= ? order by rowid limit ?",
            (cursor, cursor + window, max(0, limit))).fetchall()
        if not rows:
            # Step over a window with nothing to clear, but never past the newest rows: they may still finish.
            last = self.db.execute("select coalesce(max(rowid), 0) from turn_tool").fetchone()[0]
            if cursor + window < last:
                with self.db:
                    self.db.execute("update storage_metrics set tool_output_cursor = ? where id = 1", (cursor + window,))
            return 0
        cleared = 0
        with self.db:
            for row in rows:
                if self._result_output(row["session_id"], row["call_id"]) == row["output"]:
                    self.db.execute("update turn_tool set output = null where rowid = ?", (row["rowid"],))
                    cleared += 1
            self.db.execute("update storage_metrics set tool_output_cursor = ? where id = 1", (rows[-1]["rowid"],))
        return cleared

    def tools_for_turn(self, turn_id: str) -> list[dict[str, Any]]:
        rows = self.db.execute("select * from turn_tool where turn_id = ? order by started, call_id",
                               (turn_id,)).fetchall()
        missing = [row["call_id"] for row in rows if row["output"] is None and row["state"] == "inserted"]
        outputs = self._result_outputs(rows[0]["session_id"], missing) if rows else {}
        return [self._tool_row(row, outputs=outputs) for row in rows]

    def recent_tools(self, session_id: str, limit: int) -> list[dict[str, Any]]:
        """A session's latest tool calls across retained turns, newest first."""
        rows = self.db.execute(
            "select * from turn_tool where session_id = ?"
            " order by coalesce(started, 0) desc, rowid desc limit ?", (session_id, limit)).fetchall()
        missing = [row["call_id"] for row in rows if row["output"] is None and row["state"] == "inserted"]
        outputs = self._result_outputs(session_id, missing)
        return [self._tool_row(row, outputs=outputs) for row in rows]

    def running_tool(self, session_id: str) -> dict[str, Any] | None:
        """The newest tool call of a session still marked started, if any."""
        row = self.db.execute(
            "select * from turn_tool where session_id = ? and state = 'started'"
            " order by coalesce(started, 0) desc, rowid desc limit 1", (session_id,)).fetchone()
        return self._tool_row(row) if row else None

    def last_activity(self, session_id: str) -> float | None:
        """The latest recorded activity time for a session, if it has any."""
        row = self.db.execute(
            "select max(t) from ("
            " select max(coalesce(finished, started)) t from turn_tool where session_id = ?1"
            " union all select max(coalesce(finished, started)) t from turn_request where session_id = ?1"
            " union all select max(created) t from message where session_id = ?1"
            " union all select max(finished) t from turn where session_id = ?1"
            " union all select max(started) t from turn where session_id = ?1)", (session_id,)).fetchone()
        return row[0] if row else None

    def turn_used_code(self, turn_id: str) -> bool:
        """Whether a turn recorded a `code` call that was not merely saved, without reading its output."""
        return self.db.execute(
            "select 1 from turn_tool where turn_id = ? and name = 'code' and state != 'saved' limit 1",
            (turn_id,)).fetchone() is not None

    def latest_tool_rows(self, session_id: str, call_ids: list[str], *, message_id: str) -> dict[str, dict[str, Any]]:
        """Execution evidence for calls in a particular saved assistant message.

        A saved assistant message and its call rows are one transaction, so this
        is the evidence a continuation uses to close a dangling call: `started`
        means unknown, `finished` preserves a completed result, and `saved` means
        it never ran. Rows are ordered by their turn's start, newest first.
        """
        if not call_ids:
            return {}
        marks = ", ".join("?" * len(call_ids))
        rows = self.db.execute(
            "select tt.* from turn_tool tt join turn t on t.id = tt.turn_id"
            f" where tt.session_id = ? and tt.call_id in ({marks})"
            " and (tt.message_id = ? or (tt.message_id is null and exists"
            " (select 1 from turn_request r where r.turn_id = tt.turn_id and r.message_id = ?)))"
            " order by t.started desc, t.id desc",
            (session_id, *call_ids, message_id, message_id),
        )
        out: dict[str, dict[str, Any]] = {}
        for row in rows:
            out.setdefault(row["call_id"], self._tool_row(row))
        return out

    def mark_tool_started(self, turn_id: str, session_id: str, call: ToolCall) -> None:
        """Record that a call is about to run, before the tool is invoked."""
        with self.db:
            self.db.execute(
                "insert into turn_tool (turn_id, session_id, call_id, name, arguments, state, started)"
                " values (?, ?, ?, ?, ?, 'started', ?)"
                " on conflict(turn_id, call_id) do update set"
                " name = excluded.name, arguments = excluded.arguments,"
                " state = case when turn_tool.state = 'saved' then 'started' else turn_tool.state end,"
                " started = coalesce(turn_tool.started, excluded.started)",
                (turn_id, session_id, call.id, call.name, call.arguments, time.time()),
            )

    def mark_tool_finished(self, turn_id: str, session_id: str, call: ToolCall, result: ToolResult,
                           observations: list[dict[str, Any]] | None = None) -> None:
        """Keep a completed result durable before it enters the conversation."""
        now = time.time()
        shell = json.dumps(result.raw["shell"]) if result.raw and "shell" in result.raw else None
        with self.db:
            changed = self.db.execute(
                "update turn_tool set state = 'finished', finished = ?, output = ?, is_error = ?, observations = ?,"
                " media = ?, diff = ?, shell = ? where turn_id = ? and call_id = ? and state in ('started', 'saved', 'finished')",
                (now, result.output, 1 if result.is_error else 0, json.dumps(observations or []),
                 self._media_json(result), result.diff, shell, turn_id, result.call_id),
            ).rowcount
            if not changed:
                self.db.execute(
                    "insert into turn_tool (turn_id, session_id, call_id, name, arguments, state, started,"
                    " finished, output, is_error, observations, media, diff, shell)"
                    " values (?, ?, ?, ?, ?, 'finished', ?, ?, ?, ?, ?, ?, ?, ?)",
                    (turn_id, session_id, result.call_id, call.name, call.arguments, now, now,
                     result.output, 1 if result.is_error else 0, json.dumps(observations or []),
                     self._media_json(result), result.diff, shell),
                )

    @staticmethod
    def _media_json(result: ToolResult) -> str | None:
        return json.dumps(to_json(result.media)) if result.media else None

    def save_assistant_message(self, session_id: str, message: Message, *, turn_id: str,
                               request_id: str | None = None) -> StoredMessage:
        """Save one assistant message, its request link and its calls as one transaction."""
        now = time.time()
        with self.db:
            stored = self._insert_message(session_id, message, now)
            if request_id is not None:
                self.db.execute(
                    "update turn_request set message_id = ?, parts = '[]', partial = null where id = ? and message_id is null",
                    (stored.id, request_id),
                )
            for part in message.parts:
                if isinstance(part, ToolCall):
                    self.db.execute(
                        "insert into turn_tool (turn_id, session_id, call_id, name, arguments, message_id, state)"
                        " values (?, ?, ?, ?, ?, ?, 'saved')"
                        " on conflict(turn_id, call_id) do update set name = excluded.name,"
                        " arguments = excluded.arguments, message_id = excluded.message_id, state = 'saved',"
                        " started = null, finished = null, output = null, is_error = 0, observations = '[]', diff = null, shell = null",
                        (turn_id, session_id, part.id, part.name, part.arguments, stored.id),
                    )
        return stored

    def _apply_tool_results(self, session_id: str, message: Message, *, turn_id: str | None,
                            now: float) -> None:
        """Mark one message's results inserted, or record a result with no known turn."""
        if turn_id is None:
            return
        for part in message.parts:
            if not isinstance(part, ToolResult):
                continue
            # The tool message now holds the output: the row drops its copy (`_tool_row` reads it from there).
            changed = self.db.execute(
                "update turn_tool set state = 'inserted', output = null, is_error = ?, finished = coalesce(finished, ?),"
                " media = ? where turn_id = ? and call_id = ?",
                (1 if part.is_error else 0, now, self._media_json(part), turn_id, part.call_id),
            ).rowcount
            if not changed:  # a result whose call predates the lifecycle record still closes visibly
                self.db.execute(
                    "insert into turn_tool (turn_id, session_id, call_id, name, arguments, state,"
                    " finished, output, is_error, media) values (?, ?, ?, '', '', 'inserted', ?, null, ?, ?)",
                    (turn_id, session_id, part.call_id, now, 1 if part.is_error else 0,
                     self._media_json(part)),
                )

    def save_tool_message(self, session_id: str, message: Message, *, turn_id: str | None) -> StoredMessage:
        """Save a tool message and mark its results inserted, as one transaction."""
        now = time.time()
        with self.db:
            stored = self._insert_message(session_id, message, now)
            self._apply_tool_results(session_id, message, turn_id=turn_id, now=now)
        return stored

    def save_tool_message_with_notice(self, session_id: str, message: Message, notice: Message, *,
                                      turn_id: str | None) -> tuple[StoredMessage, StoredMessage]:
        """Insert one tool message and one follow-up context message atomically.

        Continuation reconciliation uses this so a crash cannot leave closed tool
        calls without their labelled explanation, or a notice that a later
        continuation would append again.
        """
        now = time.time()
        with self.db:
            stored = self._insert_message(session_id, message, now)
            self._apply_tool_results(session_id, message, turn_id=turn_id, now=now)
            explained = self._insert_message(session_id, notice, now)
        return stored, explained

    def has_event(self, type_: str, fields: dict[str, Any], *, session_id: str | None = None) -> bool:
        """Whether a stored event of `type_` carries every field value (exact JSON match)."""
        if session_id is not None and type_ in ("question.asked", "question.replied", "permission.asked",
                                                 "permission.replied", "bash.started", "bash.finished"):
            self._migrate_session_lifecycle(session_id)
            if type_.startswith("bash."):
                action = type_.split(".")[1]
                rows = self.db.execute(f"select {action} as data from bash_job where session_id = ?", (session_id,))
            else:
                category, action = type_.split(".")
                rows = self.db.execute(f"select {action} as data from wait_record where session_id = ? and kind = ?",
                                       (session_id, category))
            return any(row["data"] and all(json.loads(row["data"]).get(k) == v for k, v in fields.items()) for row in rows)
        conditions = ["type = ?"]
        params: list[Any] = [type_]
        if session_id is not None:
            conditions.append("session_id = ?")
            params.append(session_id)
        for key, value in fields.items():
            conditions.append("json_extract(data, ?) = ?")
            params += [f"$.{key}", value]
        row = self.db.execute(
            "select 1 from event where " + " and ".join(conditions) + " limit 1", params).fetchone()
        return row is not None

    def unfinished_bash_jobs(self, session_id: str) -> list[str]:
        self._migrate_session_lifecycle(session_id)
        return [r[0] for r in self.db.execute(
            "select ident from bash_job where session_id = ? and started is not null and finished is null order by rowid",
            (session_id,))]

    def open_bash_jobs(self) -> list[tuple[str, str]]:
        # Legacy adoption is one time; no cold-start scan of the global event log.
        for row in self.db.execute("select id from session").fetchall():
            self._migrate_session_lifecycle(row[0])
        return [(r[0], r[1]) for r in self.db.execute(
            "select session_id, ident from bash_job where started is not null and finished is null")]

    def wait_lifecycle(self, session_id: str, *, since: float | None = None) -> dict[str, Any]:
        self._migrate_session_lifecycle(session_id)
        out: dict[str, Any] = {"questions_asked": [], "questions_replied": [],
                               "approvals_asked": [], "approvals_replied": []}
        for action in ("asked", "replied"):
            for row in self.db.execute(
                    f"select kind, {action} as data from wait_record where session_id = ? and {action} is not null"
                    f" and (? is null or {action}_at >= ?) order by {action}_at, rowid", (session_id, since, since)):
                category = "questions" if row["kind"] == "question" else "approvals"
                out[f"{category}_{action}"].append(json.loads(row["data"]))
        return out

    # -- consistent reads ------------------------------------------------------

    @contextmanager
    def read_transaction(self) -> Iterator[None]:
        """Hold one SQLite read snapshot across several selects."""
        with self._lock:
            if self.db.in_transaction:
                yield
                return
            self.db.execute("begin")
            try:
                yield
            finally:
                # SQLite may already have ended the transaction (a failed write on a read-only connection rolls
                # it back); end ours without masking the error that is propagating.
                if self.db.in_transaction:
                    self.db.rollback() if sys.exc_info()[0] else self.db.commit()

    def state_snapshot(self, *, session_id: str | None = None, message_limit: int = 200) -> dict[str, Any]:
        """Projects, sessions, pending state and an optional bounded session view at one log head."""
        with self.read_transaction():
            head = self.log_head()
            floor = self.log_floor()
            generation = self.log_generation()
            projects = [dict(row) for row in self.db.execute(
                "select * from project where hidden = 0 order by position, created, id")]
            # `worker` (an external worker child's launch facts, frozen in its snapshot) rides on the row so a
            # client that rebuilds from this snapshot labels the child and shows its card exactly as
            # `session.updated` does. Old labels are normalized for display; the stored snapshot is untouched.
            from .worker_labels import display_worker

            sessions = []
            for row in self.db.execute(
                    "select s.*, json_extract(ss.data, '$.worker') as worker,"
                    " (select max(m.created) from message m"
                    "  where m.session_id = s.id and m.role = 'user' and m.notices is null)"
                    " as last_user_message_at,"
                    " (select max(t.started) from turn t"
                    "  where t.session_id = s.id and coalesce(json_extract(t.data, '$.notice'), 0) = 0"
                    "  and coalesce((select m.notices from message m"
                    "   where m.session_id = t.session_id and m.seq > t.start_seq and m.role = 'user'"
                    "   order by m.seq limit 1), '') = '')"
                    " as run_started_at"
                    " from session s"
                    " left join session_snapshot ss on ss.session_id = s.id"
                    " where s.kind in ('user', 'manager') order by s.updated desc"):
                item = dict(row)
                if item["kind"] == "manager":
                    item["project_id"] = None
                worker = json.loads(item["worker"]) if item["worker"] else None
                item["worker"] = display_worker(worker)
                sessions.append(item)
            out: dict[str, Any] = {
                "watermark": {"generation": generation, "head": head, "floor": floor,
                              "head_cursor": f"{generation}:{head}"},
                "projects": projects,
                "sessions": sessions,
                "selected": None,
            }
            if session_id is not None:
                rows = self.db.execute(
                    "select * from message where session_id = ? order by seq desc limit ?",
                    (session_id, message_limit + 1)).fetchall()
                more = len(rows) > message_limit
                rows = list(reversed(rows[:message_limit]))
                out["selected"] = {
                    "session_id": session_id,
                    "messages": [
                        {"id": row["id"], "session_id": row["session_id"], "seq": row["seq"],
                         "created": row["created"], "role": row["role"],
                         "parts": json.loads(row["parts"]),
                         **({"delivery": row["delivery"]} if row["delivery"] else {}),
                         **({"origin": row["origin"]} if row["origin"] else {}),
                         **({"notices": json.loads(row["notices"])} if row["notices"] else {})}
                        for row in rows
                    ],
                    "messages_limit": message_limit,
                    "messages_more": more,
                    "oldest_seq": rows[0]["seq"] if rows else None,
                }
            return out

    # -- turn summaries ----------------------------------------------------------

    def turn_summaries(self, session_id: str, *, after: str | None = None, before: str | None = None,
                       limit: int = TURN_PAGE) -> dict[str, Any]:
        """One page of turn summaries, oldest to newest, with the session's ledger.

        No cursor: the newest `limit` turns. `after`: the oldest `limit` turns
        started after that turn. `before`: the newest `limit` turns started
        before it. Requests, attempts and tools are read in one query each for
        the whole page. `floor.seq` is the first message seq a summary covers;
        messages below it (pruned turns, history from before turns were
        recorded) have none. It is `None` when every message is covered.
        """
        if after is not None and before is not None:
            raise ValueError("give after or before, not both")
        if not 1 <= limit <= TURN_PAGE_MAX:
            raise ValueError(f"limit must be 1..{TURN_PAGE_MAX}")
        with self.read_transaction():
            anchor = None
            if after is not None or before is not None:
                anchor = self.db.execute(
                    "select started, id from turn where id = ? and session_id = ?",
                    (after or before, session_id)).fetchone()
                if anchor is None:
                    raise ValueError(f"unknown turn {after or before} in session {session_id}")
            if after is not None:
                rows = self.db.execute(
                    "select * from turn where session_id = ? and (started, id) > (?, ?)"
                    " order by started, id limit ?",
                    (session_id, anchor["started"], anchor["id"], limit + 1)).fetchall()
                more_after, more_before = len(rows) > limit, True
                rows = rows[:limit]
            else:
                if before is not None:
                    rows = self.db.execute(
                        "select * from turn where session_id = ? and (started, id) < (?, ?)"
                        " order by started desc, id desc limit ?",
                        (session_id, anchor["started"], anchor["id"], limit + 1)).fetchall()
                else:
                    rows = self.db.execute(
                        "select * from turn where session_id = ? order by started desc, id desc limit ?",
                        (session_id, limit + 1)).fetchall()
                more_before, more_after = len(rows) > limit, before is not None
                rows = list(reversed(rows[:limit]))
            turns = self._summaries(rows)
            floor = self._floor(session_id)
            return {"turns": turns, "more_before": more_before, "more_after": more_after,
                    "floor": floor, "usage": self.session_usage(session_id)}

    def _floor(self, session_id: str) -> dict[str, int] | None:
        """`{"seq": n}`: messages below `n` have no turn summary; `None` when every message has one."""
        covered = self.db.execute(
            "select min(start_seq) from turn where session_id = ?", (session_id,)).fetchone()[0]
        if covered is None:  # no turn rows: no message has a summary
            covered = self.db.execute(
                "select coalesce(max(seq), 0) from message where session_id = ?", (session_id,)).fetchone()[0]
        if covered > 0 and not self.db.execute(
                "select 1 from message where session_id = ? and seq <= ? and coalesce(delivery, '') != 'handoff'"
                " and coalesce(origin, '') != 'handoff_tail' limit 1",
                (session_id, covered)).fetchone():
            covered = 0  # only the handoff summary and its carried tail precede the first turn: they never had one
        return {"seq": covered + 1} if covered > 0 else None

    # -- open bundle: messages with the turns that cover them (plan 50 D) ---------
    # Kept apart from the rest of the store: these are read-only and take no state.

    def turns_for_messages(self, session_id: str, *, min_seq: int | None, before: int | None = None,
                           limit: int = OPEN_TURNS_MAX) -> dict[str, Any]:
        """Summaries of the turns that cover messages from `min_seq` up, oldest first.

        A turn owns the messages after its `start_seq`, so the turn holding message
        `min_seq` is the newest one with a smaller `start_seq`; every turn from it on
        is included (the running one too). `before` (a message seq) leaves out turns
        that started at or after it: an older page of messages needs no newer turns.
        With no messages (`min_seq` None) the newest `limit` turns are returned. At
        most `limit` turns are returned, the newest ones; `more_before` says older
        turns exist (their messages, if any, are loaded with the next older page).
        """
        where, params = "session_id = ?", [session_id]
        if min_seq is not None:
            lower = self.db.execute(
                "select max(start_seq) from turn where session_id = ? and start_seq < ?",
                (session_id, min_seq)).fetchone()[0]
            if lower is not None:
                where += " and start_seq >= ?"
                params.append(lower)
        if before is not None:
            where += " and start_seq < ?"
            params.append(before)
        rows = self.db.execute(
            f"select * from turn where {where} order by started desc, id desc limit ?",
            (*params, limit + 1)).fetchall()
        cut = len(rows) > limit
        rows = list(reversed(rows[:limit]))
        more_before = cut or bool(rows and self.db.execute(
            "select 1 from turn where session_id = ? and (started, id) < (?, ?) limit 1",
            (session_id, rows[0]["started"], rows[0]["id"])).fetchone())
        return {"turns": self._summaries(rows), "more_before": more_before}

    def open_bundle(self, session_id: str, *, limit: int = 200) -> dict[str, Any]:
        """The newest `limit` messages, the turn summaries covering them, the floor and the ledger."""
        with self.read_transaction():
            page = self.messages_page(session_id, limit=limit)
            turns = self.turns_for_messages(session_id, min_seq=page["oldest_seq"])
            return {"messages": page["messages"], "messages_more": page["more"], "oldest_seq": page["oldest_seq"],
                    "turns": turns["turns"], "turns_more_before": turns["more_before"],
                    "floor": self._floor(session_id), "usage": self.session_usage(session_id)}

    def older_bundle(self, session_id: str, *, before: int, limit: int = 100) -> dict[str, Any]:
        """A page of messages before `before` with the turns covering them (older history on scroll)."""
        with self.read_transaction():
            page = self.messages_page(session_id, before=before, limit=limit)
            if page["messages"]:
                turns = self.turns_for_messages(session_id, min_seq=page["oldest_seq"], before=before)
            else:
                turns = {"turns": [], "more_before": False}
            return {**page, "turns": turns["turns"], "turns_more_before": turns["more_before"],
                    "floor": self._floor(session_id)}

    def turn_summary(self, turn_id: str) -> dict[str, Any] | None:
        """One turn's summary, the same entry `turn_summaries` returns."""
        with self.read_transaction():
            rows = self.db.execute("select * from turn where id = ?", (turn_id,)).fetchall()
            summaries = self._summaries(rows)
        return summaries[0] if summaries else None

    def _summaries(self, rows: list[sqlite3.Row]) -> list[dict[str, Any]]:
        """Summaries for turn rows, in their order, with three queries for all of them."""
        if not rows:
            return []
        ids = [row["id"] for row in rows]
        marks = ", ".join("?" * len(ids))
        requests: dict[str, list[dict[str, Any]]] = {turn_id: [] for turn_id in ids}
        by_request: dict[str, list[dict[str, Any]]] = {}
        for row in self.db.execute(
                f"select * from turn_request where turn_id in ({marks}) order by step, started, id", ids):
            attempts: list[dict[str, Any]] = []
            by_request[row["id"]] = attempts
            requests[row["turn_id"]].append({
                "id": row["id"], "step": row["step"], "status": row["status"],
                "model": row["model"], "effort": row["effort"],
                "started": row["started"], "finished": row["finished"], "stop": row["stop"],
                "error": json.loads(row["error"]) if row["error"] else None,
                "message_id": row["message_id"], "usage": _usage_json(row),
                "reasoning_seconds": row["reasoning_seconds"], "attempts": attempts,
                "first_output_at": row["first_output_at"], "output_tps": row["output_tps"],
                "partial": json.loads(row["partial"]) if row["partial"] else None,
                "http_status": row["http_status"], "ttfb": row["ttfb"],
            })
        for row in self.db.execute(
                f"select * from turn_attempt where turn_id in ({marks}) order by attempt, started, id", ids):
            if row["request_id"] in by_request:
                by_request[row["request_id"]].append({
                    "n": row["attempt"], "status": row["status"], "delay": row["delay"],
                    "started": row["started"], "finished": row["finished"], "error": row["error"],
                    "usage": _usage_json(row),
                })
        tools: dict[str, list[dict[str, Any]]] = {turn_id: [] for turn_id in ids}
        for row in self.db.execute(
                "select turn_id, call_id, name, state, started, finished, is_error from turn_tool"
                f" where turn_id in ({marks}) order by rowid", ids):
            tools[row["turn_id"]].append({
                "call_id": row["call_id"], "name": row["name"], "state": row["state"],
                "started": row["started"], "finished": row["finished"], "is_error": bool(row["is_error"]),
            })
        out = []
        for row in rows:
            ended = json.loads(row["ended"]) if row["ended"] else None
            turn_requests = requests[row["id"]]
            stop = ended["stop"] if ended else (turn_requests[-1]["stop"] if turn_requests else None)
            out.append({
                "id": row["id"], "status": row["status"], "started": row["started"], "finished": row["finished"],
                "start_seq": row["start_seq"], "steps": row["steps"], "stop": stop, "ended": ended,
                "error": json.loads(row["error"]) if row["error"] else None, "recovery": row["recovery"],
                "requests": turn_requests, "tools": tools[row["id"]],
            })
        return out


# Read-only methods that may run on a reader thread (`await store.r.name(...)`). A reader connection is
# `query_only`, so a method that writes fails loudly instead of corrupting anything. `search` is not here:
# it spends a slice of the deferred index backfill (a write), so it goes through the writer.
READ_METHODS = frozenset({
    "messages", "messages_page", "messages_after_seq", "events", "event_counts", "replay", "turn_summaries",
    "turn_summary", "state_snapshot", "sessions", "session", "children", "session_usage", "session_counts",
    "prompt_history", "pending_steers", "pending_inputs", "has_pending_input", "queued_inputs",
    "artifacts", "artifact", "audit", "compaction", "wait_lifecycle", "projects", "project", "turns_for_session",
    "requests_for_turn", "tools_for_turn", "log_head", "log_floor", "snapshot", "continuation_of", "running_turns",
    "descendants", "tree_ids", "handles", "preference", "mutation", "snapshots_shared", "session_links",
})

# Parsed snapshots by (database, session id), valid while the stored `version` is unchanged. Shared and read-only: for list views.
_SNAPSHOT_PARSED: dict[tuple[str, str], tuple[int, dict[str, Any]]] = {}
_SNAPSHOT_PARSED_MAX = 20000


def _serialize_methods(cls: type[Store]) -> None:
    """Hold the store lock for the whole of every public and private method (reads and writes alike).

    The lock is re-entrant, so methods call each other freely. It guarantees that a synchronous call site
    on the loop thread and a job on the writer thread never interleave statements of one transaction.

    A read method (`READ_METHODS`) called on the event loop while another thread holds the lock does not
    wait for it: it reads the last commit on the loop's own read-only connection, in one snapshot. The
    writer's open transaction is uncommitted, and the loop was not waiting for it, so that is the state the
    read would have seen had it come first. Uncontended (or re-entered: inside a write or `with store.db:`
    on this thread), it reads on the write connection as before.
    """
    import functools
    import inspect

    skip = {"read_transaction", "close", "_open_reader", "protected_sessions_snapshot", "scan", "schedule_wire_expiry", "compact_session", "log_generation", "is_hidden", "set_wal_truncate"}
    for name, fn in list(vars(cls).items()):
        if name.startswith("__") or name in skip or not inspect.isfunction(fn) or inspect.isgeneratorfunction(fn):
            continue

        def make(fn: Any) -> Any:
            @functools.wraps(fn)
            def locked(self: Store, *args: Any, **kwargs: Any) -> Any:
                acquire(self._lock)
                try:
                    return fn(self, *args, **kwargs)
                finally:
                    self._lock.release()
            return locked

        def make_read(fn: Any, name: str) -> Any:
            @functools.wraps(fn)
            def read(self: Store, *args: Any, **kwargs: Any) -> Any:
                if self._lock.acquire(blocking=False):
                    try:
                        return fn(self, *args, **kwargs)
                    finally:
                        self._lock.release()
                reader = None if self._is_reader else self._threads.side_reader()
                if reader is not None:
                    try:
                        with reader.read_transaction():
                            return getattr(reader, name)(*args, **kwargs)
                    except sqlite3.OperationalError as exc:
                        if "readonly" not in str(exc):
                            raise
                acquire(self._lock)
                try:
                    return fn(self, *args, **kwargs)
                finally:
                    self._lock.release()
            return read
        setattr(cls, name, make_read(fn, name) if name in READ_METHODS else make(fn))


_serialize_methods(Store)
