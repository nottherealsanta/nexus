"""Which sessions need the user, and why: one answer for every client, kept across restarts.

A root session's attention is null or ``{state, since, reason, session_id}``. Precedence:

1. ``waiting``: an approval, question or blocked sub agent anywhere in its tree (Runtime memory).
2. ``failed``: its latest turn failed, or stopped other than by the user's interrupt or a Core restart,
   and is unseen.
3. ``finished``: its latest turn completed after it was last seen and nothing in the tree runs.
4. ``review``: the root's folder is in a linked worktree that is dirty or ahead of the main checkout's
   branch and not merged.

A tree includes sub agents carried across a handoff, and belongs to the newest continuation.

Reading a value is a memory lookup. Bus events only note which sessions changed; a task then reads the
database on a reader thread, writes go to the writer thread and Git runs as subprocesses, so nothing here
blocks the event loop after the scan at startup. ``session.attention`` ``{id, attention}`` is published
when a value changes.
"""
from __future__ import annotations

import asyncio
import json
import logging
import time
from functools import partial
from pathlib import Path
from typing import TYPE_CHECKING, Any

from . import worktrees
from .recovery import RECOVERY_REASON

if TYPE_CHECKING:
    from .runtime import Runtime
    from .store import Session, Store

log = logging.getLogger(__name__)

STATES = ("waiting", "failed", "finished", "review")
#: States the auto-archive must not hide.
HELD = frozenset({"waiting", "failed", "finished"})
MAX_REASON = 200
#: Interruptions that are not failures: the user's own, and a restart (the turn can be continued).
NOT_FAILURES = frozenset({"interrupted by the user", RECOVERY_REASON})

_LATEST = "select session_id, id, status, finished, error, max(started) from turn"

Waits = dict[tuple[str, str], tuple[float, str]]  # (key, session) -> (since, reason)


def _clip(text: str) -> str:
    text = " ".join(str(text).split())
    return text if len(text) <= MAX_REASON else text[:MAX_REASON - 1] + "…"


def _plural(n: int, noun: str) -> str:
    return f"{n} {noun}{'' if n == 1 else 's'}"


class Attention:
    def __init__(self, runtime: Runtime) -> None:
        self.runtime = runtime
        db = runtime.store.db
        fresh = db.execute("select 1 from sqlite_master where name = 'session_seen'").fetchone() is None
        with db:
            db.execute("begin immediate")  # a crash must not leave the table without its backfill
            db.execute(
                "create table if not exists session_seen (session_id text primary key references session(id)"
                " on delete cascade, seen_at real not null, seen_turn text)")
            db.execute(
                "create table if not exists session_review (session_id text primary key references session(id)"
                " on delete cascade, since real, reason text, merged_head text)")
            if fresh:  # the upgrade: everything that already ended counts as seen
                db.execute(
                    "insert into session_seen select id, ?, (select id from turn where turn.session_id = session.id"
                    " and finished is not null order by started desc limit 1) from session", (time.time(),))
        self._current: dict[str, dict[str, Any]] = {}
        self._review_dirs: dict[str, Path] = {}  # roots whose folder is in a linked worktree
        self._waiting_since: dict[tuple[str, str], float] = {}
        self._dirty: set[str] = set()  # session ids (any depth) to recompute
        self._turned: set[str] = set()  # sessions whose turn ended: recheck the worktree
        self._scheduled = False
        self._loop: asyncio.AbstractEventLoop | None = None
        self._flusher: asyncio.Task[None] | None = None
        self._writes: set[asyncio.Task[None]] = set()
        self._reviewing: dict[str, asyncio.Task[None]] = {}
        self._review_again: set[str] = set()
        self._git_slots = asyncio.Semaphore(4)
        # Every event passes here, however it was published.
        self._deliver = runtime.bus._deliver
        runtime.bus._deliver = self._on_event  # type: ignore[method-assign]
        self.load()

    @property
    def store(self) -> Store:
        return self.runtime.store  # inside `Runtime.read` this is the reader's view

    # -- reading -------------------------------------------------------------

    def load(self) -> None:
        """Compute every tree once, without events (startup); later changes are incremental."""
        db = self.store.db
        latest = {row["session_id"]: row for row in db.execute(f"{_LATEST} group by session_id")}
        seen = {row["session_id"]: row for row in db.execute("select * from session_seen")}
        review = {row["session_id"]: row for row in db.execute("select * from session_review")}
        roots = db.execute(
            "select id, directory, archived from session where parent_id is null and kind = 'user' and id not in"
            " (select continued_from from session where continued_from is not null)").fetchall()
        waiting, running = self._by_root(*self._live())
        self._current = {}
        self._review_dirs = {}
        self._dirty.clear()
        self._turned.clear()
        for row in roots:
            sid = row["id"]
            value = self._value(sid, bool(row["archived"]), waiting.get(sid), sid in running,
                                latest.get(sid), seen.get(sid), review.get(sid))
            if value is not None:
                self._current[sid] = value
            if sid in review:
                self._review_dirs[sid] = Path(row["directory"]).resolve()
        self._bind()

    def start(self) -> None:
        """On the serving loop: recheck the worktrees that may have changed while Core was stopped."""
        self._bind()
        for root in list(self._review_dirs):
            self.schedule_review(root)

    def peek(self, session_id: str) -> dict[str, Any] | None:
        """The current value; a memory lookup, safe from any thread."""
        return self._current.get(session_id)

    def listing(self) -> list[dict[str, Any]]:
        """Reads titles from the database: call it through `Runtime.read`."""
        out = []
        for sid, value in list(self._current.items()):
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
        return {sid for sid, value in list(self._current.items()) if value["state"] in HELD}

    def finished(self) -> set[str]:
        return {sid for sid, value in list(self._current.items()) if value["state"] == "finished"}

    def unseen_ids(self, ids: list[str] | None = None) -> list[str]:
        wanted = None if ids is None else set(ids)
        return sorted(sid for sid, value in list(self._current.items())
                      if value["state"] in ("failed", "finished") and (wanted is None or sid in wanted))

    # -- seen ----------------------------------------------------------------

    def seen(self, *roots: str) -> None:
        """Store that the user has seen these roots' results so far."""
        if not roots:
            return
        now = time.time()

        def job(store: Store) -> None:
            with store.db:
                for root in roots:
                    store.db.execute(
                        "insert into session_seen select ?, ?, (select id from turn where session_id = ?"
                        " and finished is not null order by started desc limit 1)"
                        " where exists (select 1 from session where id = ?) on conflict(session_id)"
                        " do update set seen_at = excluded.seen_at, seen_turn = excluded.seen_turn",
                        (root, now, root, root))

        self._bind()
        if self._loop is None or not self._loop.is_running():
            job(self.store)
            self._dirty.update(roots)
            return

        async def write() -> None:
            await self.runtime._store.w.run(job)
            self._dirty.update(roots)
            self._start()

        task = self._loop.create_task(write())
        self._writes.add(task)
        task.add_done_callback(self._writes.discard)

    # -- computing -----------------------------------------------------------

    def _bind(self) -> None:
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:
            return
        if loop is not self._loop:
            self._loop, self._scheduled, self._flusher = loop, False, None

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

    def _live(self) -> tuple[Waits, list[str]]:
        """What only Runtime memory knows (loop side, no database): waits and running sessions."""
        runtime = self.runtime
        causes: list[tuple[str, str, str]] = []  # (key, reason, session)
        for key, (sid, _, request) in list(runtime.approvals.items()):
            causes.append((key, f"approval: {request.get('tool') or 'tool'}", sid))
        for key, request in list(runtime.questions.items()):
            causes.append((key, "question", request.session_id))
        for sid, blocks in list(runtime.escalations.items()):
            if blocks:
                causes.append((f"blocked:{sid}", f"blocked sub agent: {blocks[0]}", sid))
        waits = {(key, sid): (self._waiting_since.get((key, sid)) or time.time(), _clip(reason))
                 for key, reason, sid in causes}
        self._waiting_since = {cause: since for cause, (since, _) in waits.items()}
        return waits, list(runtime.turns)

    def _by_root(self, waits: Waits, turns: list[str]) -> tuple[dict[str, list[tuple[float, str, str]]], set[str]]:
        waiting: dict[str, list[tuple[float, str, str]]] = {}
        for (_, sid), (since, reason) in waits.items():
            root = self._root_of(sid)
            if root is not None:
                waiting.setdefault(root, []).append((since, reason, sid))
        return waiting, {root for sid in turns if (root := self._root_of(sid))}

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
            stopped = turn["status"] == "interrupted" and error.get("message") in NOT_FAILURES
            if turn["status"] != "completed" and not stopped:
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

    def _evaluate(self, dirty: set[str], turned: set[str], live: tuple[Waits, list[str]],
                  current: set[str]) -> tuple[dict[str, dict[str, Any] | None], set[str]]:
        """Reader thread: the values of the trees these sessions belong to."""
        roots: set[str] = set()
        ended: set[str] = set()
        for sid in dirty | turned:
            root = self._root_of(sid)
            if root is None:
                continue
            roots.add(root)
            if sid in turned:
                ended.add(root)
            previous = self.store.session(root)
            chain = {root}
            while previous is not None and previous.continued_from and previous.continued_from not in chain:
                chain.add(previous.continued_from)
                if previous.continued_from in current:  # a handoff moved it on
                    roots.add(previous.continued_from)
                previous = self.store.session(previous.continued_from)
        waiting, running = self._by_root(*live)
        return {root: self._compute(root, waiting, running) for root in roots}, ended

    def _start(self) -> None:
        self._scheduled = False
        if (self._dirty or self._turned) and (self._flusher is None or self._flusher.done()):
            self._flusher = asyncio.get_running_loop().create_task(self._flush())

    async def _flush(self) -> None:
        try:
            while self._dirty or self._turned:
                dirty, self._dirty = self._dirty, set()
                turned, self._turned = self._turned, set()
                values, ended = await self.runtime.read(
                    partial(self._evaluate, dirty, turned, self._live(), set(self._current)))
                for root, value in values.items():
                    if root in self._dirty or value == self._current.get(root):
                        continue  # changed again while reading: the next round decides
                    if value is None:
                        del self._current[root]
                    else:
                        self._current[root] = value
                    await self.runtime.bus.apublish("session.attention", {"id": root, "attention": value},
                                                    session_id=root)
                for root in ended:
                    self.schedule_review(root)
        except Exception:
            log.exception("attention update failed")

    # -- events --------------------------------------------------------------

    def _on_event(self, event: dict[str, Any]) -> None:
        self._deliver(event)
        if event.get("type") == "session.attention":
            return
        try:
            self._note(event)
        except Exception:  # attention must never break event delivery
            log.exception("attention update failed for %s", event.get("type"))

    def _note(self, event: dict[str, Any]) -> None:
        # This runs inside the bus lock on the loop: memory only, and it must never publish.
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
            gone = data.get("id") or sid
            self._current.pop(gone, None)
            self._review_dirs.pop(gone, None)
            return
        if not isinstance(sid, str):
            return
        self._dirty.add(sid)
        if kind == "session.status" and data.get("turn_id") and (
                data.get("status") == "idle" or data.get("turn_finished")):
            self._turned.add(sid)
        # Without a loop (startup recovery) the ids wait; `load` then computes everything.
        loop = self._loop
        if loop is not None and loop.is_running() and not self._scheduled:
            self._scheduled = True
            loop.call_soon_threadsafe(self._start)

    async def settle(self) -> None:
        """Wait until seen marks and values are up to date (not for Git checks)."""
        while True:
            await asyncio.sleep(0)
            pending = [t for t in (*self._writes, self._flusher) if t is not None and not t.done()]
            if not pending and not self._scheduled:
                return
            await asyncio.gather(*pending, return_exceptions=True)

    async def settle_all(self) -> None:
        """`settle`, including pending worktree checks (tests)."""
        while True:
            await self.settle()
            if not (pending := [task for task in self._reviewing.values() if not task.done()]):
                return
            await asyncio.gather(*pending, return_exceptions=True)

    # -- review --------------------------------------------------------------

    def _note_git(self, kind: str, data: dict[str, Any]) -> None:
        """Recheck the review candidates working in the changed checkout."""
        keys = ("worktree",) if kind == "worktree.integrated" else ("workspace", "worktree")
        roots = [Path(data[key]).resolve() for key in keys if isinstance(data.get(key), str)]
        for sid, directory in list(self._review_dirs.items()):
            if any(directory.is_relative_to(root) for root in roots):
                self.schedule_review(sid, merged=kind == "worktree.integrated")

    def schedule_review(self, root: str, *, merged: bool = False) -> None:
        loop = self._loop
        if loop is None or not loop.is_running():
            return
        task = self._reviewing.get(root)
        if task is not None and not task.done() and not merged:
            self._review_again.add(root)
            return
        self._reviewing[root] = loop.create_task(self._review(root, merged, task))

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

    def _candidate(self, root: str) -> tuple[Session | None, str | None]:
        row = self.store.db.execute("select merged_head from session_review where session_id = ?", (root,)).fetchone()
        return self.store.session(root), row["merged_head"] if row else None

    async def _check(self, root: str, merged: bool) -> None:
        session, merged_head = await self.runtime.read(partial(self._candidate, root))
        if session is None or session.kind != "user" or session.parent_id or session.archived:
            return
        directory = Path(session.directory)
        reason = head = None
        try:
            top = Path((await worktrees._git("rev-parse", "--show-toplevel", cwd=directory)).strip()).resolve()
            main = (await worktrees._raw_entries(directory))[0]
            linked = top != Path(main["worktree"]).resolve()
            if linked:
                head = (await worktrees._git("rev-parse", "HEAD", cwd=top)).strip()
                base = main.get("branch") or main.get("HEAD")
                ahead = int(await worktrees._git("rev-list", "--count", f"{base}..HEAD", cwd=top))
                # The listing's cache: a turn may have changed files without a watch, so ask for a new read.
                # A slow one is served as last known, and `notify` brings us back when it differs.
                worktrees.invalidate(top)
                dirty, changes = (await worktrees._cached_statuses(
                    [top], (f"attention:{root}", partial(self.schedule_review, root))))[str(top)]
                # A squash merge leaves the branch ahead: remember the head that was integrated.
                merged_head = head if merged else merged_head
                parts = [_plural(changes, "uncommitted change")] if changes else []
                if ahead and head != merged_head:
                    parts.append(f"{_plural(ahead, 'commit')} ahead")
                reason = ", ".join(parts) or None
                if dirty is None and reason is None:
                    return  # not read yet
        except (worktrees.WorktreeError, OSError, ValueError):
            linked = False  # not a repository, or the worktree is gone

        def job(store: Store) -> None:
            with store.db:
                if not linked:
                    store.db.execute("delete from session_review where session_id = ?", (root,))
                    return
                store.db.execute(
                    "insert into session_review select ?, ?, ?, ? where exists (select 1 from session where id = ?)"
                    " on conflict(session_id) do update set"
                    " since = case when session_review.reason is null then excluded.since else session_review.since end,"
                    " reason = excluded.reason, merged_head = coalesce(excluded.merged_head, session_review.merged_head)",
                    (root, time.time(), reason, head if merged else None, root))

        await self.runtime._store.w.run(job)
        if linked:
            self._review_dirs[root] = directory.resolve()
        else:
            self._review_dirs.pop(root, None)
        self._dirty.add(root)
        self._start()

    async def close(self) -> None:
        for task in self._reviewing.values():
            task.cancel()
        await asyncio.gather(*self._reviewing.values(), *self._writes,
                             *([self._flusher] if self._flusher else []), return_exceptions=True)
