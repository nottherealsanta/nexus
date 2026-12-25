"""Which sessions need the user, and why: one answer for every client, kept across restarts.

A root session's attention is null or ``{state, since, reason, session_id}``. Precedence:

1. ``waiting``: an approval, question or blocked sub agent anywhere in its tree (Runtime memory).
2. ``failed``: its latest turn failed, or stopped other than by the user's interrupt, and is unseen.
3. ``finished``: its latest turn completed after it was last seen and nothing in the tree runs.
4. ``review``: its linked worktree is dirty or ahead of the main checkout's branch and not merged.

A tree includes sub agents carried across a handoff, and belongs to the newest continuation.
Values are cached and recomputed only for the trees named by bus events, so reading them never scans.
``session.attention`` ``{id, attention}`` is published when a value changes.
"""
from __future__ import annotations

import asyncio
import json
import logging
import threading
import time
from pathlib import Path
from typing import TYPE_CHECKING, Any

from . import worktrees

if TYPE_CHECKING:
    from .runtime import Runtime
    from .store import Session

log = logging.getLogger(__name__)

STATES = ("waiting", "failed", "finished", "review")
#: States the auto-archive must not hide.
HELD = frozenset({"waiting", "failed", "finished"})
MAX_REASON = 200

_LATEST = "select session_id, id, status, finished, error, max(started) from turn"


def _clip(text: str) -> str:
    text = " ".join(str(text).split())
    return text if len(text) <= MAX_REASON else text[:MAX_REASON - 1] + "…"


def _plural(n: int, noun: str) -> str:
    return f"{n} {noun}{'' if n == 1 else 's'}"


class Attention:
    def __init__(self, runtime: Runtime) -> None:
        self.runtime = runtime
        self.store = runtime.store
        fresh = self.store.db.execute("select 1 from sqlite_master where name = 'session_seen'").fetchone() is None
        with self.store.db:
            self.store.db.execute(
                "create table if not exists session_seen (session_id text primary key references session(id)"
                " on delete cascade, seen_at real not null, seen_turn text)")
            self.store.db.execute(
                "create table if not exists session_review (session_id text primary key references session(id)"
                " on delete cascade, since real, reason text, merged_head text)")
            if fresh:  # the upgrade: everything that already happened counts as seen
                self.store.db.execute(
                    "insert into session_seen select id, ?, (select id from turn where turn.session_id = session.id"
                    " and finished is not null order by started desc limit 1) from session", (time.time(),))
        self._current: dict[str, dict[str, Any]] = {}
        self._waiting_since: dict[tuple[str, str], float] = {}
        self._dirty: set[str] = set()
        self._scheduled = False
        self._loaded = False
        self._loop: asyncio.AbstractEventLoop | None = None
        self._loop_thread: int | None = None
        self._reviewing: dict[str, asyncio.Task[None]] = {}
        self._review_again: set[str] = set()
        self._git_slots = asyncio.Semaphore(4)
        # Every event passes here, however it was published.
        self._deliver = runtime.bus._deliver
        runtime.bus._deliver = self._on_event  # type: ignore[method-assign]
        self.load()

    # -- reading -------------------------------------------------------------

    def load(self) -> None:
        """Compute every tree once, without events; later changes are incremental."""
        db = self.store.db
        latest = {row["session_id"]: row for row in db.execute(f"{_LATEST} group by session_id")}
        seen = {row["session_id"]: row for row in db.execute("select * from session_seen")}
        review = {row["session_id"]: row for row in db.execute("select * from session_review")}
        roots = db.execute(
            "select id, archived from session where parent_id is null and kind = 'user' and id not in"
            " (select continued_from from session where continued_from is not null)").fetchall()
        waiting, running = self._live()
        self._current = {}
        self._dirty.clear()
        for row in roots:
            sid = row["id"]
            value = self._value(sid, bool(row["archived"]), waiting.get(sid), sid in running,
                                latest.get(sid), seen.get(sid), review.get(sid))
            if value is not None:
                self._current[sid] = value
        self._loaded = True
        self._bind()
        if self._loop is not None:
            for row in roots:
                if row["id"] in review and not row["archived"]:
                    self.schedule_review(row["id"])

    def peek(self, session_id: str) -> dict[str, Any] | None:
        """The current value; safe from a reader thread."""
        if not self._loaded:
            self.load()
        elif session_id in self._dirty and self._loop_thread in (None, threading.get_ident()):
            return self._compute(session_id, *self._live())
        return self._current.get(session_id)

    def listing(self) -> list[dict[str, Any]]:
        self._ready()
        out = []
        for sid, value in self._current.items():
            session = self.store.session(sid)
            if session is not None:
                out.append({"session_id": sid, "project_id": session.project_id, "title": session.title,
                            "agent": session.agent, "attention": value})
        out.sort(key=lambda item: (
            STATES.index(item["attention"]["state"]),
            item["attention"]["since"] * (1 if item["attention"]["state"] == "waiting" else -1),
            item["session_id"]))
        return out

    def held(self) -> set[str]:
        self._ready()
        return {sid for sid, value in self._current.items() if value["state"] in HELD}

    def finished(self) -> set[str]:
        self._ready()
        return {sid for sid, value in self._current.items() if value["state"] == "finished"}

    # -- seen ----------------------------------------------------------------

    def seen(self, session_id: str) -> None:
        """Store that the user has seen this root's results so far."""
        self._ready()
        with self.store.db:
            self.store.db.execute(
                "insert into session_seen values (?, ?, (select id from turn where session_id = ?"
                " and finished is not null order by started desc limit 1)) on conflict(session_id)"
                " do update set seen_at = excluded.seen_at, seen_turn = excluded.seen_turn",
                (session_id, time.time(), session_id))
        self._dirty.add(self._root_of(session_id) or session_id)
        self.flush()

    def unseen_ids(self, ids: list[str] | None = None) -> list[str]:
        self._ready()
        wanted = None if ids is None else set(ids)
        return [sid for sid, value in self._current.items()
                if value["state"] in ("failed", "finished") and (wanted is None or sid in wanted)]

    # -- computing -----------------------------------------------------------

    def _ready(self) -> None:
        if not self._loaded:
            self.load()
        if self._loop is None or threading.get_ident() == self._loop_thread:
            self.flush()

    def _bind(self) -> None:
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:
            return
        if loop is not self._loop:
            self._loop, self._loop_thread, self._scheduled = loop, threading.get_ident(), False

    def _root_of(self, session_id: str) -> str | None:
        """The root that answers for this session: up the tree (a carried child to its
        continuation), then forward along the handoff chain."""
        session: Session | None = self.store.session(session_id)
        visited: set[str] = set()
        while session is not None and session.id not in visited:
            visited.add(session.id)
            up = session.carried_to or session.parent_id or self.store.continuation_of(session.id)
            if not up:
                return session.id
            session = self.store.session(up)
        return None

    def _live(self) -> tuple[dict[str, list[tuple[float, str, str]]], set[str]]:
        """Waits `(since, reason, session_id)` and running trees, by root."""
        runtime = self.runtime
        causes: list[tuple[str, str, str]] = []  # (key, reason, session)
        for key, (sid, _, request) in list(runtime.approvals.items()):
            causes.append((key, f"approval: {request.get('tool') or 'tool'}", sid))
        for key, request in list(runtime.questions.items()):
            causes.append((key, "question", request.session_id))
        for sid, blocks in list(runtime.escalations.items()):
            if blocks:
                causes.append((f"blocked:{sid}", f"blocked sub agent: {blocks[0]}", sid))
        since: dict[tuple[str, str], float] = {}
        waiting: dict[str, list[tuple[float, str, str]]] = {}
        for key, reason, sid in causes:
            at = since[(key, sid)] = self._waiting_since.get((key, sid)) or time.time()
            root = self._root_of(sid)
            if root is not None:
                waiting.setdefault(root, []).append((at, _clip(reason), sid))
        self._waiting_since = since
        running = {root for sid in list(runtime.turns) if (root := self._root_of(sid))}
        return waiting, running

    def _value(self, sid: str, archived: bool, waits: list[tuple[float, str, str]] | None, running: bool,
               turn: Any, seen: Any, review: Any) -> dict[str, Any] | None:
        def result(state: str, since: float, reason: str, cause: str = sid) -> dict[str, Any]:
            return {"state": state, "since": since, "reason": reason, "session_id": cause}

        if waits:
            since, reason, cause = min(waits)
            return result("waiting", since, reason, cause)
        if turn is not None and turn["finished"] is not None and (
                seen is None or (turn["finished"] > seen["seen_at"] and turn["id"] != seen["seen_turn"])):
            error = json.loads(turn["error"]) if turn["error"] else {}
            by_user = turn["status"] == "interrupted" and error.get("message") == "interrupted by the user"
            if turn["status"] != "completed" and not by_user:
                return result("failed", turn["finished"], _clip(error.get("message") or "the turn failed"))
            if turn["status"] == "completed" and not running:
                return result("finished", turn["finished"], "finished")
        if not archived and not running and review is not None and review["reason"]:
            return result("review", review["since"], review["reason"])
        return None

    def _compute(self, root: str, waiting: dict[str, list[tuple[float, str, str]]],
                 running: set[str]) -> dict[str, Any] | None:
        session = self.store.session(root)
        if session is None or session.kind != "user" or session.parent_id or self.store.continuation_of(root):
            return None
        db = self.store.db
        turn = db.execute("select session_id, id, status, finished, error from turn where session_id = ?"
                          " order by started desc, rowid desc limit 1", (root,)).fetchone()
        return self._value(
            root, bool(session.archived), waiting.get(root), root in running, turn,
            db.execute("select * from session_seen where session_id = ?", (root,)).fetchone(),
            db.execute("select * from session_review where session_id = ?", (root,)).fetchone())

    def flush(self) -> None:
        self._scheduled = False
        if not self._loaded or not self._dirty:
            return
        dirty, self._dirty = self._dirty, set()
        waiting, running = self._live()
        for root in dirty:
            value = self._compute(root, waiting, running)
            if value == self._current.get(root):
                continue
            if value is None:
                del self._current[root]
            else:
                self._current[root] = value
            if self.store.session(root) is not None:
                self.runtime.bus.publish("session.attention", {"id": root, "attention": value}, session_id=root)

    # -- events --------------------------------------------------------------

    def _on_event(self, event: dict[str, Any]) -> None:
        self._deliver(event)
        if not self._loaded or event.get("type") == "session.attention":
            return
        try:
            self._note(event)
        except Exception:  # attention must never break event delivery
            log.exception("attention update failed for %s", event.get("type"))

    def _note(self, event: dict[str, Any]) -> None:
        kind = str(event.get("type"))
        data = event.get("data") if isinstance(event.get("data"), dict) else {}
        self._bind()
        if kind in ("git.changed", "worktree.integrated"):
            self._note_git(kind, data)
            return
        if not kind.startswith(("session.", "permission.", "question.")):
            return
        sid = event.get("session_id") or data.get("root") or data.get("id")
        if kind == "session.deleted":
            for gone in [s for s in self._current if self.store.session(s) is None]:
                del self._current[gone]
        if not isinstance(sid, str) or self.store.session(sid) is None:
            return
        root = self._root_of(sid)
        if root is None:
            return
        self._dirty.add(root)
        previous = self.store.session(root)
        chain = {root}
        while previous is not None and previous.continued_from and previous.continued_from not in chain:
            chain.add(previous.continued_from)
            if previous.continued_from in self._current:  # a handoff moved it on
                self._dirty.add(previous.continued_from)
            previous = self.store.session(previous.continued_from)
        if kind == "session.status" and data.get("turn_id") and (
                data.get("status") == "idle" or data.get("turn_finished")):
            self.schedule_review(root)
        self._schedule()

    def _schedule(self) -> None:
        # This runs inside the bus lock, so it must never publish here. Without a loop (startup
        # recovery) the trees stay dirty until the next read or `load`.
        loop = self._loop
        if loop is not None and loop.is_running() and not self._scheduled:
            self._scheduled = True
            loop.call_soon_threadsafe(self.flush)

    # -- review --------------------------------------------------------------

    def _note_git(self, kind: str, data: dict[str, Any]) -> None:
        """Recheck the review candidates working in the changed checkout."""
        keys = ("worktree",) if kind == "worktree.integrated" else ("workspace", "worktree")
        roots = [Path(data[key]).resolve() for key in keys if isinstance(data.get(key), str)]
        rows = self.store.db.execute(
            "select session_id, directory from session_review join session on session.id = session_id"
            " where archived = 0").fetchall()
        for row in rows:
            directory = Path(row["directory"]).resolve()
            if any(directory.is_relative_to(root) for root in roots):
                self.schedule_review(row["session_id"], merged=kind == "worktree.integrated")

    def schedule_review(self, root: str, *, merged: bool = False) -> None:
        loop = self._loop
        if loop is None or not loop.is_running():
            return
        task = self._reviewing.get(root)
        if task is not None and not task.done() and not merged:
            self._review_again.add(root)
            return
        self._reviewing[root] = loop.create_task(self._review(root, merged, task))

    async def settle(self) -> None:
        """Wait for pending review checks (tests)."""
        while pending := [task for task in self._reviewing.values() if not task.done()]:
            await asyncio.gather(*pending, return_exceptions=True)
        self.flush()

    async def _review(self, root: str, merged: bool, previous: asyncio.Task[None] | None) -> None:
        if previous is not None:
            await asyncio.gather(previous, return_exceptions=True)
        try:
            while True:
                self._review_again.discard(root)
                async with self._git_slots:
                    await self._check(root, merged)
                if root not in self._review_again:
                    break
        except Exception:
            log.exception("review check failed for %s", root)

    async def _check(self, root: str, merged: bool) -> None:
        session = self.store.session(root)
        if session is None or session.kind != "user" or session.parent_id:
            return
        directory = Path(session.directory)
        reason = head = None
        try:
            top = Path((await worktrees._git("rev-parse", "--show-toplevel", cwd=directory)).strip()).resolve()
            main = (await worktrees._raw_entries(directory))[0]
            if top != Path(main["worktree"]).resolve():
                head = (await worktrees._git("rev-parse", "HEAD", cwd=top)).strip()
                base = main.get("branch") or main.get("HEAD")
                ahead = int(await worktrees._git("rev-list", "--count", f"{base}..HEAD", cwd=top))
                worktrees.invalidate(top)
                _, changes = (await worktrees._cached_statuses([top]))[str(top)]
                row = self.store.db.execute(
                    "select merged_head from session_review where session_id = ?", (root,)).fetchone()
                # A squash merge leaves the branch ahead: remember the head that was integrated.
                merged_head = head if merged else row["merged_head"] if row else None
                parts = [_plural(changes, "uncommitted change")] if changes else []
                if ahead and head != merged_head:
                    parts.append(f"{_plural(ahead, 'commit')} ahead")
                reason = ", ".join(parts) or None
                linked = True
            else:
                linked = False
        except (worktrees.WorktreeError, OSError, ValueError):
            linked = False  # not a repository, or the worktree is gone
        if self.store.session(root) is None:
            return
        with self.store.db:
            if not linked:
                self.store.db.execute("delete from session_review where session_id = ?", (root,))
            else:
                self.store.db.execute(
                    "insert into session_review values (?, ?, ?, ?) on conflict(session_id) do update set"
                    " since = case when session_review.reason is null then excluded.since else session_review.since end,"
                    " reason = excluded.reason, merged_head = coalesce(excluded.merged_head, session_review.merged_head)",
                    (root, time.time(), reason, head if merged else None))
        self._dirty.add(root)
        self.flush()

    async def close(self) -> None:
        for task in self._reviewing.values():
            task.cancel()
        await asyncio.gather(*self._reviewing.values(), return_exceptions=True)
