"""Automation state in its own SQLite file, `<home>/automations.db`: schedule state, firings, seen keys and run sessions.

A firing is claimed once per `(automation, scheduled time, trigger)`, so the same schedule point cannot run twice, even
across a restart. `seen` holds the match keys an automation has acted on, per condition fingerprint: editing the
condition starts a fresh set.
"""
from __future__ import annotations

import json
import sqlite3
import threading
import time
from pathlib import Path
from typing import Any

from ..paths import home
from ..store import new_id

SCHEMA = """
create table if not exists automation_state (
  id text primary key,
  paused integer not null default 0,
  next_due real,
  anchor real,
  last_started real,
  updated real not null
);
create table if not exists firing (
  id text primary key,
  automation_id text not null,
  scheduled real not null,
  trigger text not null,
  started real not null,
  finished real,
  status text not null,
  reason text,
  data text not null default '{}',
  sessions text not null default '[]',
  unique (automation_id, scheduled, trigger)
);
create index if not exists firing_automation on firing(automation_id, started);
create table if not exists seen (
  automation_id text not null,
  fingerprint text not null,
  key text not null,
  first_seen real not null,
  primary key (automation_id, fingerprint, key)
);
create table if not exists run_session (
  session_id text primary key,
  automation_id text not null,
  firing_id text not null,
  name text not null,
  started real not null,
  stopped text
);
create index if not exists run_session_automation on run_session(automation_id, started);
"""
MAX_FIRINGS_KEPT = 500  # per automation
MAX_SEEN_KEPT = 5000  # per automation and fingerprint


def default_path() -> Path:
    return home() / "automations.db"


class AutomationStore:
    def __init__(self, path: Path | None = None) -> None:
        self.path = path or default_path()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.db = sqlite3.connect(self.path, check_same_thread=False)
        self.db.row_factory = sqlite3.Row
        self.lock = threading.RLock()
        with self.lock:
            self.db.execute("pragma journal_mode = wal")
            self.db.executescript(SCHEMA)

    def close(self) -> None:
        with self.lock:
            self.db.close()

    # -- state ---------------------------------------------------------------------------------------------------

    def state(self, automation_id: str) -> dict[str, Any]:
        with self.lock:
            row = self.db.execute("select * from automation_state where id = ?", (automation_id,)).fetchone()
        if row is None:
            return {"paused": False, "next_due": None, "anchor": None, "last_started": None}
        return {"paused": bool(row["paused"]), "next_due": row["next_due"], "anchor": row["anchor"],
                "last_started": row["last_started"]}

    def set_state(self, automation_id: str, **fields: Any) -> None:
        allowed = {"paused", "next_due", "anchor", "last_started"}
        if set(fields) - allowed:
            raise ValueError(f"unknown state fields: {sorted(set(fields) - allowed)}")
        with self.lock, self.db:
            self.db.execute("insert or ignore into automation_state (id, updated) values (?, ?)", (automation_id, time.time()))
            for key, value in fields.items():
                self.db.execute(f"update automation_state set {key} = ?, updated = ? where id = ?",
                                (int(value) if key == "paused" else value, time.time(), automation_id))

    def forget(self, automation_id: str) -> None:
        """Drop the state, firings and seen keys of a deleted automation (run sessions stay as sessions)."""
        with self.lock, self.db:
            for table in ("automation_state", "firing", "seen"):
                column = "id" if table == "automation_state" else "automation_id"
                self.db.execute(f"delete from {table} where {column} = ?", (automation_id,))

    # -- firings -------------------------------------------------------------------------------------------------

    def claim(self, automation_id: str, scheduled: float, trigger: str) -> str | None:
        """A new firing id, or None when this schedule point was already claimed."""
        firing_id = new_id("fir")
        with self.lock, self.db:
            cursor = self.db.execute(
                "insert or ignore into firing (id, automation_id, scheduled, trigger, started, status) "
                "values (?, ?, ?, ?, ?, 'checking')", (firing_id, automation_id, scheduled, trigger, time.time()))
            if cursor.rowcount == 0:
                return None
            self.db.execute(
                "delete from firing where automation_id = ? and id not in (select id from firing where automation_id = ? "
                "order by started desc limit ?)", (automation_id, automation_id, MAX_FIRINGS_KEPT))
        return firing_id

    def finish(self, firing_id: str, status: str, reason: str | None = None, *, data: dict[str, Any] | None = None,
               sessions: list[str] | None = None) -> None:
        with self.lock, self.db:
            row = self.db.execute("select data from firing where id = ?", (firing_id,)).fetchone()
            sent = json.loads(row["data"] or "{}").get("notifications") if row else None
            data = {**(data or {}), **({"notifications": sent} if sent else {})}  # a run may notify before this
            self.db.execute("update firing set status = ?, reason = ?, finished = ?, data = ?, sessions = ? where id = ?",
                            (status, reason, time.time(), json.dumps(data, default=str),
                             json.dumps(sessions or []), firing_id))

    def add_notification(self, firing_id: str, record: dict[str, Any]) -> None:
        """Keep a notification on its firing's record (`data.notifications`), so the history shows it."""
        with self.lock, self.db:
            row = self.db.execute("select data from firing where id = ?", (firing_id,)).fetchone()
            if row is None:
                return
            data = json.loads(row["data"] or "{}")
            data.setdefault("notifications", []).append(record)
            self.db.execute("update firing set data = ? where id = ?", (json.dumps(data, default=str), firing_id))

    def recover(self) -> int:
        """Firings left `checking` by a crash become errors; nothing is retried blindly."""
        with self.lock, self.db:
            cursor = self.db.execute(
                "update firing set status = 'error', reason = 'Nexus stopped while this check ran', finished = ? "
                "where status = 'checking'", (time.time(),))
        return cursor.rowcount

    @staticmethod
    def _firing(row: sqlite3.Row) -> dict[str, Any]:
        return {"id": row["id"], "automation_id": row["automation_id"], "scheduled": row["scheduled"],
                "trigger": row["trigger"], "started": row["started"], "finished": row["finished"],
                "status": row["status"], "reason": row["reason"], "data": json.loads(row["data"] or "{}"),
                "sessions": json.loads(row["sessions"] or "[]")}

    def firing(self, firing_id: str) -> dict[str, Any] | None:
        with self.lock:
            row = self.db.execute("select * from firing where id = ?", (firing_id,)).fetchone()
        return self._firing(row) if row else None

    def firings(self, automation_id: str, limit: int = 50) -> list[dict[str, Any]]:
        with self.lock:
            rows = self.db.execute("select * from firing where automation_id = ? order by started desc, rowid desc limit ?",
                                   (automation_id, limit)).fetchall()
        return [self._firing(row) for row in rows]

    def last_firing(self, automation_id: str) -> dict[str, Any] | None:
        found = self.firings(automation_id, 1)
        return found[0] if found else None

    # -- seen keys -----------------------------------------------------------------------------------------------

    def unseen(self, automation_id: str, fingerprint: str, keys: list[str]) -> set[str]:
        if not keys:
            return set()
        with self.lock:
            known = {row["key"] for start in range(0, len(keys), 500) for row in self.db.execute(
                "select key from seen where automation_id = ? and fingerprint = ? and key in "
                f"({','.join('?' * len(keys[start:start + 500]))})",
                (automation_id, fingerprint, *keys[start:start + 500]))}
        return {key for key in keys if key not in known}

    def mark_seen(self, automation_id: str, fingerprint: str, keys: list[str]) -> None:
        now = time.time()
        with self.lock, self.db:
            self.db.executemany("insert or ignore into seen values (?, ?, ?, ?)",
                                [(automation_id, fingerprint, key, now) for key in keys])
            self.db.execute(
                "delete from seen where automation_id = ? and fingerprint = ? and key not in (select key from seen "
                "where automation_id = ? and fingerprint = ? order by first_seen desc limit ?)",
                (automation_id, fingerprint, automation_id, fingerprint, MAX_SEEN_KEPT))

    # -- run sessions --------------------------------------------------------------------------------------------

    def add_run(self, session_id: str, automation_id: str, firing_id: str, name: str, *,
                started: float | None = None) -> None:
        with self.lock, self.db:
            self.db.execute("insert or replace into run_session values (?, ?, ?, ?, ?, null)",
                            (session_id, automation_id, firing_id, name, time.time() if started is None else started))

    def run(self, session_id: str) -> dict[str, Any] | None:
        with self.lock:
            row = self.db.execute("select * from run_session where session_id = ?", (session_id,)).fetchone()
        return dict(row) if row else None

    def runs(self, automation_id: str | None = None, *, active_since: float | None = None) -> list[dict[str, Any]]:
        sql, args = "select * from run_session where 1 = 1", []
        if automation_id is not None:
            sql, args = sql + " and automation_id = ?", [automation_id]
        if active_since is not None:
            sql += " and stopped is null and started >= ?"
            args.append(active_since)
        with self.lock:
            return [dict(row) for row in self.db.execute(sql + " order by started", args)]

    def stop_run(self, session_id: str, why: str) -> None:
        with self.lock, self.db:
            self.db.execute("update run_session set stopped = ? where session_id = ? and stopped is null", (why, session_id))
