"""The status digest the Concierge (the voice front end) answers "What's up?" from, without asking the Manager.

Same sources as the Manager's ``overview`` tool (the world rows, the column split and the pending approvals and
questions), as a few spoken sentences of at most ``MAX_CHARS``. Order: what waits for the user, running, finished
in the last day. Core has no unread-notification source (``unread`` is client-side), so none is spoken.
"""
from __future__ import annotations

import asyncio
import contextlib
import logging
import time
from collections.abc import Awaitable, Callable
from typing import TYPE_CHECKING, Any

from . import context as ctx
from .menu import build_menu
from .redact import redact
from .tools import ManagerTools

if TYPE_CHECKING:
    from .service import ManagerService

log = logging.getLogger(__name__)

MAX_CHARS = 600
MAX_TITLE = 40
FINISHED_WINDOW = 24 * 3600
LISTED = 3
INTERVAL = 2.0  # at most one send per this many seconds
#: Bus events after which the digest may have changed.
WATCHED = frozenset({
    "session.status", "session.created", "session.updated", "session.deleted",
    "permission.asked", "permission.replied", "question.asked", "question.replied",
})


def _title(text: str) -> str:
    flat = " ".join(redact(text).split()).replace("'", "").replace('"', "")
    if len(flat) > MAX_TITLE:
        flat = flat[: MAX_TITLE - 1].rstrip() + "…"
    return f"'{flat or 'untitled'}'"


def _count(n: int, noun: str) -> str:
    return f"{n} {noun}" if n == 1 else f"{n} {noun}s"


def _why(svc: ManagerService, tools: ManagerTools, row: ctx.WorldRow) -> str:
    session = svc.store.session(row.session_id)
    approvals, questions = tools._pending(session) if session is not None else ([], [])
    if approvals:
        return "is waiting for an approval"
    if questions:
        return "asked a question"
    return {"blocked": "is blocked", "failed": "failed"}.get(row.state, "needs you")


def _join(clauses: list[str], head: str, limit: int) -> str:
    """``head`` plus as many whole clauses as fit in ``limit``; the rest become "and N more"."""
    for kept in range(len(clauses), -1, -1):
        rest = len(clauses) - kept
        tail = "; ".join(clauses[:kept]) + (f"; and {rest} more" if rest and kept else (f"{rest} more" if rest else ""))
        text = f"{head}: {tail}." if kept else f"{head}."
        if len(text) <= limit:
            return text
    return ""


def build_digest(svc: ManagerService) -> str:
    rows = [r for r in svc.world() if not r.archived]
    now = svc.clock()
    by_column = ctx.columns(rows)
    tools = ManagerTools(svc)
    needs, running = by_column["needs_you"], by_column["running"]
    finished = [r for r in by_column["finished"] if now - r.updated <= FINISHED_WINDOW]
    sentences: list[str] = []
    if needs:
        clauses = [f"{_title(r.title)} {_why(svc, tools, r)}" for r in needs]
        head = f"{_count(len(needs), 'session')} need{'s' if len(needs) == 1 else ''} you"
        sentences.append(_join(clauses, head, MAX_CHARS))
    if running:
        sentences.append(f"{len(running)} running.")
    if finished:
        names = [_title(r.title) for r in finished[:LISTED]]
        more = len(finished) - len(names)
        sentences.append(f"{len(finished)} finished: {', '.join(names)}{f', and {more} more' if more else ''}.")
    if not sentences:
        return "Nothing is running and nothing needs you."
    out = ""
    for sentence in sentences:  # whole sentences only: a later one that does not fit is dropped
        if sentence and len(out) + len(sentence) + (1 if out else 0) <= MAX_CHARS:
            out = f"{out} {sentence}".strip()
    return out


class DigestWatcher:
    """Calls ``send(text)`` with the digest on start and after relevant changes: debounced, only when it changed."""

    def __init__(self, svc: ManagerService, send: Callable[[str], Awaitable[None]], *, initial: str | None = None,
                 interval: float | None = None,
                 send_menu: Callable[[dict[str, Any]], Awaitable[None]] | None = None) -> None:
        self.svc, self.send, self.send_menu = svc, send, send_menu
        self.last_menu: str | None = None
        self.last = initial
        self.interval = INTERVAL if interval is None else interval
        self._sent_at = -1e9 if initial is None else time.monotonic()
        self._task: asyncio.Task[None] | None = None
        self._subscription = svc.bus.open()  # before the first digest, so no change is missed

    def start(self) -> None:
        self._task = asyncio.ensure_future(self._run())

    async def stop(self) -> None:
        self._subscription.close()
        if self._task is not None:
            self._task.cancel()
            await asyncio.gather(self._task, return_exceptions=True)

    async def _push_menu(self) -> None:
        if self.send_menu is None:
            return
        try:
            menu = build_menu(self.svc)
        except Exception:
            log.warning("action menu failed", exc_info=True)
            return
        if menu.version != self.last_menu:
            self.last_menu = menu.version
            await self.send_menu(menu.wire())

    async def _push(self) -> None:
        try:
            text = build_digest(self.svc)
        except Exception:
            log.warning("status digest failed", exc_info=True)
            text = self.last
        if text is not None and text != self.last:
            self.last = text
            self._sent_at = time.monotonic()
            await self.send(text)
        await self._push_menu()

    async def _run(self) -> None:
        with contextlib.suppress(asyncio.CancelledError):
            if self.last is None:
                await self._push()
            while True:
                event = await self._subscription.get()
                if event is None:
                    return
                if event.get("type") not in WATCHED:
                    continue
                wait = self._sent_at + self.interval - time.monotonic()
                if wait > 0:
                    await asyncio.sleep(wait)
                while not self._subscription._queue.empty():  # events during the wait fold into this one send
                    if (await self._subscription.get()) is None:
                        return
                await self._push()
