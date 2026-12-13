"""Scheduled-send state in its own SQLite file, `<home>/scheduled_sends.db`.

A record is claimed by moving it from `pending` to `firing` in one transaction, so a due send fires once even across
a restart or a concurrent send-now. `firing` is internal: it is never returned with that state because the same
transaction that claims a record either finishes it as `sent`/`failed` or leaves it for the startup sweep to fail as
`interrupted`.
"""
from __future__ import annotations

import sqlite3
import threading
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from ..paths import home
from ..store import new_id

SCHEMA = """
create table if not exists scheduled_send (
  id text primary key,
  project text not null,
  directory text,
  agent text,
  model text,
  effort text,
  worktree integer not null default 0,
  text text not null,
  deliver_at real not null,
  created_at real not null,
  state text not null,
  firing_at real,
  session_id text,
  sent_at real,
  late integer not null default 0,
  error text,
  dismissed integer not null default 0,
  project_name text
);
create index if not exists scheduled_send_due on scheduled_send(state, deliver_at);
"""

FINISHED = ("sent", "cancelled", "failed")
RETENTION_SECONDS = 7 * 24 * 60 * 60


def default_path() -> Path:
    return home() / "scheduled_sends.db"


def _rfc3339(value: float) -> str:
    return datetime.fromtimestamp(value, UTC).isoformat().replace("+00:00", "Z")


def _row_json(row: sqlite3.Row) -> dict[str, Any]:
    return {
        "id": row["id"],
        "project": row["project"],
        "project_name": row["project_name"],
        "directory": row["directory"],
        "agent": row["agent"],
        "model": row["model"],
        "effort": row["effort"],
        "worktree": bool(row["worktree"]),
        "text": row["text"],
        "deliver_at": _rfc3339(row["deliver_at"]),
        "created_at": _rfc3339(row["created_at"]),
        "state": row["state"],
        "session_id": row["session_id"],
        "sent_at": _rfc3339(row["sent_at"]) if row["sent_at"] is not None else None,
        "late": bool(row["late"]),
        "error": row["error"],
        "dismissed": bool(row["dismissed"]),
    }


class ScheduledSendStore:
    def __init__(self, path: Path | None = None) -> None:
        self.path = path or default_path()
        self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.db = sqlite3.connect(self.path, check_same_thread=False)
        self.db.row_factory = sqlite3.Row
        self.lock = threading.RLock()
        with self.lock:
            self.db.execute("pragma journal_mode = wal")
            self.db.executescript(SCHEMA)
            columns = {row[1] for row in self.db.execute("pragma table_info(scheduled_send)")}
            if "project_name" not in columns:
                self.db.execute("alter table scheduled_send add column project_name text")
                self.db.commit()
            if "dismissed" not in columns:
                self.db.execute("alter table scheduled_send add column dismissed integer not null default 0")
                self.db.commit()

    def close(self) -> None:
        with self.lock:
            self.db.close()

    def _get(self, id_: str) -> dict[str, Any] | None:
        with self.lock:
            row = self.db.execute("select * from scheduled_send where id = ?", (id_,)).fetchone()
        return _row_json(row) if row is not None else None

    def get(self, id_: str) -> dict[str, Any] | None:
        return self._get(id_)

    def create(self, *, project: str, project_name: str | None = None, directory: str | None, agent: str | None, model: str | None,
               effort: str | None, worktree: bool, text: str, deliver_at: float, created_at: float) -> dict[str, Any]:
        ident = new_id("ss")
        with self.lock, self.db:
            self.db.execute(
                "insert into scheduled_send (id, project, project_name, directory, agent, model, effort, worktree, text, deliver_at, "
                "created_at, state) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending')",
                (ident, project, project_name, directory, agent, model, effort, int(worktree), text, deliver_at, created_at))
        record = self._get(ident)
        assert record is not None
        return record

    def listing(self, *, include_finished: bool = False, now: float) -> list[dict[str, Any]]:
        if include_finished:
            query = ("select * from scheduled_send where state = 'pending' or "
                     "(state in ('sent', 'cancelled', 'failed') and "
                     "coalesce(sent_at, firing_at, created_at) >= ?) order by deliver_at, id")
            params: tuple[Any, ...] = (now - RETENTION_SECONDS,)
        else:
            query = ("select * from scheduled_send where state = 'pending' or "
                     "(state = 'failed' and dismissed = 0) order by deliver_at, id")
            params = ()
        with self.lock:
            rows = self.db.execute(query, params).fetchall()
        return [_row_json(row) for row in rows]

    def due(self, now: float) -> list[dict[str, Any]]:
        with self.lock:
            rows = self.db.execute(
                "select * from scheduled_send where state = 'pending' and deliver_at <= ? order by deliver_at, id",
                (now,)).fetchall()
        return [_row_json(row) for row in rows]

    def claim(self, id_: str, now: float) -> dict[str, Any] | None:
        """Move a pending record to `firing`; None when another caller won or it is no longer pending."""
        with self.lock, self.db:
            cursor = self.db.execute(
                "update scheduled_send set state = 'firing', firing_at = ? where id = ? and state = 'pending'",
                (now, id_))
            if cursor.rowcount == 0:
                return None
        return self._get(id_)

    def mark_sent(self, id_: str, session_id: str, sent_at: float, late: bool) -> dict[str, Any] | None:
        with self.lock, self.db:
            self.db.execute(
                "update scheduled_send set state = 'sent', session_id = ?, sent_at = ?, late = ?, error = null "
                "where id = ? and state = 'firing'", (session_id, sent_at, int(late), id_))
        return self._get(id_)

    def mark_failed(self, id_: str, error: str) -> dict[str, Any] | None:
        with self.lock, self.db:
            self.db.execute(
                "update scheduled_send set state = 'failed', error = ? where id = ? and state = 'firing'",
                (error, id_))
        return self._get(id_)

    def cancel(self, id_: str) -> dict[str, Any] | None:
        """Cancel a pending record; None when it is no longer pending."""
        with self.lock, self.db:
            cursor = self.db.execute(
                "update scheduled_send set state = 'cancelled' where id = ? and state = 'pending'", (id_,))
            if cursor.rowcount == 0:
                return None
        return self._get(id_)

    def dismiss(self, id_: str) -> dict[str, Any] | None:
        """Dismiss a failed, not yet dismissed record; None when it is not one."""
        with self.lock, self.db:
            cursor = self.db.execute(
                "update scheduled_send set dismissed = 1 where id = ? and state = 'failed' and dismissed = 0", (id_,))
            if cursor.rowcount == 0:
                return None
        return self._get(id_)

    def fail_interrupted(self, *, now: float, older_than: float,
                         skip: set[str] | None = None) -> list[dict[str, Any]]:
        """Fail records a crash left in `firing`; never re-fire them (a session may already exist)."""
        skipped = skip or set()
        with self.lock, self.db:
            rows = self.db.execute(
                "select id from scheduled_send where state = 'firing' and coalesce(firing_at, created_at) < ?",
                (now - older_than,)).fetchall()
            rows = [row for row in rows if row["id"] not in skipped]
            self.db.executemany(
                "update scheduled_send set state = 'failed', error = 'interrupted' where id = ? and state = 'firing'",
                [(row["id"],) for row in rows])
        return [record for row in rows if (record := self._get(row["id"])) is not None]
