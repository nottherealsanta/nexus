"""Durable pending session input, adapted from old Nexus session/session.py.

Inputs stay outside model context until a safe boundary commits their message.
"""
from __future__ import annotations

import json
import time
from typing import Any

from .codec import message_from_json
from .llmhub.types import Message
from .store import Store, new_id
from .storeio import READER


class InputNotFound(Exception):
    """No matching pending input in the requested session."""


class InputBusy(Exception):
    """An input is already starting a turn."""


class Inputs:
    @property
    def store(self) -> Store:
        """The store; inside `Runtime.read()` it is that call's read-only view."""
        return READER.get() or self._store

    def __init__(self, store: Store) -> None:
        self._store = store
        # Inputs an interrupt is about to start: nothing else may take or change them. In memory only.
        self.reserved: set[str] = set()
        store.db.executescript("""
        create table if not exists pending_input (
          id text primary key, session_id text not null references session(id) on delete cascade,
          mode text not null, parts text not null, created real not null,
          position integer not null, state text not null, message_id text, turn_id text, event_id integer
        );
        create index if not exists pending_input_session on pending_input(session_id, state, position);
        create table if not exists input_hold (
          session_id text primary key references session(id) on delete cascade
        );
        """)
        columns = {row["name"] for row in store.db.execute("pragma table_info(pending_input)")}
        if "event_id" not in columns:
            store.db.execute("alter table pending_input add column event_id integer")
        if "origin" not in columns:
            store.db.execute("alter table pending_input add column origin text")

    def held(self, sid: str) -> bool:
        return self.store.db.execute("select 1 from input_hold where session_id = ?", (sid,)).fetchone() is not None

    def hold(self, sid: str, held: bool) -> None:
        with self.store.db:
            if held:
                self.store.db.execute("insert or ignore into input_hold values (?)", (sid,))
            else:
                self.store.db.execute("delete from input_hold where session_id = ?", (sid,))

    def _json(self, row: Any, held: bool | None = None) -> dict[str, Any]:
        if held is None:
            held = self.held(row["session_id"])
        return {"id": row["id"], "session_id": row["session_id"], "mode": row["mode"],
                "parts": json.loads(row["parts"]), "created": row["created"], "position": row["position"],
                "state": row["state"], "held": held,
                **({"origin": row["origin"]} if row["origin"] else {})}

    def _items(self, rows: list[Any], held: set[str]) -> list[dict[str, Any]]:
        return [self._json(row, row["session_id"] in held) for row in rows]

    def list(self, sid: str | None = None, mode: str | None = None) -> list[dict[str, Any]]:
        """Pending inputs on the write connection (waits for the writer lock), for a caller that must see its own writes."""
        with self.store._lock:
            return self._items(*self.store.pending_inputs(sid, mode))

    def list_read(self, sid: str | None = None, mode: str | None = None) -> list[dict[str, Any]]:
        """Pending inputs without waiting for the writer: on the loop, contended, the last commit on a side reader."""
        return self._items(*self.store.pending_inputs(sid, mode))

    def has_pending(self, sid: str, mode: str | None = None) -> bool:
        return self.store.has_pending_input(sid, mode)

    def queued(self, sid: str) -> list[dict[str, Any]]:
        """Queue-mode inputs ready to start (none while held), read without waiting for the writer."""
        return self._items(*self.store.queued_inputs(sid))

    def add(self, sid: str, mode: str, parts: list[dict[str, Any]], mutation: dict[str, Any] | None = None,
            origin: str | None = None) -> dict[str, Any]:
        iid, now = new_id("inp"), time.time()
        with self.store.db:
            pos = self.store.db.execute("select coalesce(max(position), 0) + 1 from pending_input where session_id = ?", (sid,)).fetchone()[0]
            self.store.db.execute("insert into pending_input (id,session_id,mode,parts,created,position,state,origin) values (?,?,?,?,?,?,'pending',?)",
                                  (iid, sid, mode, json.dumps(parts), now, pos, origin))
            if mutation is not None:
                record = {**mutation, "state": "resolved", "status": 202, "resource": sid,
                          "resolved": now, "expires": now + 7 * 24 * 3600,
                          "body": {"input_id": iid, "mode": mode, "state": "pending", "idempotency_key": mutation["key"]}}
                self.store._insert_mutation(record, now=now)
        return self.get(sid, iid)

    def get(self, sid: str, iid: str) -> dict[str, Any]:
        row = self.store.db.execute("select * from pending_input where session_id = ? and id = ? and state = 'pending'", (sid, iid)).fetchone()
        if row is None:
            raise InputNotFound(f"no pending input {iid}")
        return self._json(row)

    def _check_unclaimed(self, iid: str) -> None:
        row = self.store.db.execute("select turn_id from pending_input where id = ?", (iid,)).fetchone()
        if iid in self.reserved or row and row["turn_id"]:
            raise InputBusy("input is already starting a turn")

    def reserve(self, sid: str, iid: str) -> dict[str, Any]:
        item = self.get(sid, iid)
        self._check_unclaimed(iid)
        self.reserved.add(iid)
        return item

    def update(self, sid: str, iid: str, *, mode: str | None = None, parts: list[dict[str, Any]] | None = None) -> dict[str, Any]:
        item = self.get(sid, iid)
        self._check_unclaimed(iid)
        if mode is not None and (mode != "steer" or item["mode"] != "queue"):
            raise ValueError("mode can only be changed from queue to steer")
        with self.store.db:
            self.store.db.execute("update pending_input set mode = ?, parts = ? where id = ?",
                                  (mode or item["mode"], json.dumps(parts if parts is not None else item["parts"]), iid))
        return self.get(sid, iid)

    def remove(self, sid: str, iid: str) -> dict[str, Any]:
        item = self.get(sid, iid)
        self._check_unclaimed(iid)
        with self.store.db:
            self.store.db.execute("update pending_input set state = 'removed' where id = ?", (iid,))
            # A hold only says "do not start queued work"; with nothing left to start
            # it would strand the next message queued after an interrupt.
            if not self.store.db.execute(
                    "select 1 from pending_input where session_id = ? and state = 'pending'", (sid,)).fetchone():
                self.store.db.execute("delete from input_hold where session_id = ?", (sid,))
        return item

    def transfer(self, sid: str, to: str) -> None:
        """Move every pending input to the end of another session's queue, in order (a handoff)."""
        with self.store.db:
            last = self.store.db.execute(
                "select coalesce(max(position), 0) from pending_input where session_id = ?", (to,)).fetchone()[0]
            rows = self.store.db.execute(
                "select id from pending_input where session_id = ? and state = 'pending' order by position", (sid,)).fetchall()
            for offset, row in enumerate(rows, start=1):
                self.store.db.execute(
                    "update pending_input set session_id = ?, position = ?, turn_id = null, mode = 'queue' where id = ?",
                    (to, last + offset, row["id"]))
            self.store.db.execute("delete from input_hold where session_id = ?", (sid,))

    def move(self, sid: str, iid: str, before: str) -> dict[str, Any]:
        items = self.list(sid)
        order = [item["id"] for item in items]
        if iid not in order or before not in order:
            raise InputNotFound("input or destination not pending")
        self._check_unclaimed(iid)
        if iid != before:
            order.remove(iid)
            order.insert(order.index(before), iid)
            with self.store.db:
                for pos, item_id in enumerate(order, 1):
                    self.store.db.execute("update pending_input set position = ? where id = ?", (pos, item_id))
        return self.get(sid, iid)

    def message(self, item: dict[str, Any]) -> Message:
        return message_from_json({"role": "user", "parts": item["parts"]})

    def claim_many(self, sid: str, iids: list[str], turn_id: str) -> None:
        """Reserve selected steers before the loop yields to their asynchronous delivery."""
        with self.store.db:
            for iid in iids:
                self.get(sid, iid)
                self.store.db.execute(
                    "update pending_input set turn_id = ? where session_id = ? and id = ? and state = 'pending'",
                    (turn_id, sid, iid))

    def link_event(self, iid: str, event_id: int) -> None:
        with self.store.db:
            self.store.db.execute("update pending_input set event_id = ? where id = ?", (event_id, iid))

    def deliver(self, sid: str, iid: str, turn_id: str) -> Any:
        return self.deliver_many(sid, [iid], turn_id)

    def deliver_many(self, sid: str, iids: list[str], turn_id: str, message: Message | None = None) -> Any:
        """Commit steers delivered together as one user message, each input pointing at it."""
        items = [self.get(sid, iid) for iid in iids]
        if message is None:
            message = self.message(items[0])
        delivery = "steer" if items[0]["mode"] == "steer" else "queued"
        origins = {item.get("origin") for item in items}
        origin = origins.pop() if len(origins) == 1 else None  # a merged steer is "via" only if every part was
        with self.store.db:
            stored = self.store._insert_message(sid, message, time.time(), origin)
            text, images = self.store._prompt_text(stored.message)
            if text.strip() or images:
                self.store.db.execute("insert into prompt_history (session_id, text, image_count, created) values (?, ?, ?, ?)",
                                      (sid, text, images, time.time()))
            self.store.db.execute("update message set delivery = ? where id = ?", (delivery, stored.id))
            for iid in iids:
                self.store.db.execute("update pending_input set state = 'delivered', message_id = ?, turn_id = ? where id = ?",
                                      (stored.id, turn_id, iid))
        from dataclasses import replace
        return replace(stored, delivery=delivery)
