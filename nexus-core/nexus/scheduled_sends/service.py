"""Scheduled sends: user messages saved now and delivered to a new session at a future time.

One loop in the daemon, like `autoarchive.py`. It is deliberately separate from automations: a scheduled send is a
user's message, not a scheduled agent run, and it must still fire when automations are disabled. A due record is
claimed atomically before any session is created, so it can never fire twice.
"""
from __future__ import annotations

import asyncio
import logging
import time
from datetime import datetime
from typing import TYPE_CHECKING, Any

from .store import ScheduledSendStore

if TYPE_CHECKING:
    from ..runtime import Runtime

log = logging.getLogger(__name__)

TICK_SECONDS = 5.0
LATE_SECONDS = 60.0
INTERRUPTED_SECONDS = 120.0


class SendRefused(Exception):
    """A send that cannot start; the message is shown to the user as the record's error."""


class ScheduledSendService:
    def __init__(self, runtime: Runtime, *, store: ScheduledSendStore | None = None,
                 tick_seconds: float = TICK_SECONDS, clock: Any = time.time) -> None:
        self.runtime = runtime
        self.store = store or ScheduledSendStore()
        self.tick_seconds = max(1.0, tick_seconds)
        self.clock = clock
        self.provider_for: Any = None  # replaced in tests; defaults to llmhub's provider_for
        self.last_error: str | None = None
        self._task: asyncio.Task[None] | None = None
        self._inflight: set[str] = set()  # records this process is firing; never swept as interrupted

    def _publish(self, record: dict[str, Any]) -> None:
        self.runtime.bus.publish("scheduled_send.updated", {"scheduled_send": record})

    # -- API -----------------------------------------------------------------------------------------------------

    def create(self, *, project: str | None = None, directory: str | None = None, agent: str | None = None,
               model: str | None = None, effort: str | None = None, worktree: bool = False, text: Any = None,
               deliver_at: Any = None) -> dict[str, Any]:
        if not isinstance(text, str) or not text.strip():
            raise ValueError("text must be a non-empty string")
        if not isinstance(worktree, bool):
            raise TypeError("worktree must be true or false")
        for name, value in (("project", project), ("directory", directory), ("agent", agent),
                            ("model", model), ("effort", effort)):
            if value is not None and not isinstance(value, str):
                raise TypeError(f"{name} must be a string")
        now = self.clock()
        deliver = _parse_time(deliver_at)
        if deliver < now - 60:
            raise ValueError("deliver_at is more than 60 seconds in the past")
        if project is not None:
            target = _project(self.runtime, project)
        elif directory is not None:
            target = self.runtime.open_project(directory)
        else:
            raise ValueError("project or directory is required")
        if agent is not None:
            self.runtime.agents(target.path).get(agent, child=False)
        if model is None or not model.strip():
            raise ValueError("choose a model first")
        self._check_model(model)
        record = self.store.create(
            project=target.id, project_name=target.name, directory=directory, agent=agent, model=model, effort=effort, worktree=worktree,
            text=text, deliver_at=deliver, created_at=now)
        self._publish(record)
        return record

    def listing(self, include_finished: bool = False) -> list[dict[str, Any]]:
        return self.store.listing(include_finished=include_finished, now=self.clock())

    def cancel(self, id_: str) -> dict[str, Any]:
        """Pending: cancel. Failed and not dismissed: dismiss. Anything else is a conflict."""
        from ..runtime import Conflict
        if self.store.get(id_) is None:
            raise KeyError(f"no scheduled send {id_}")
        record = self.store.cancel(id_) or self.store.dismiss(id_)
        if record is None:
            raise Conflict("only a pending or an undismissed failed scheduled send can be removed")
        self._publish(record)
        return record

    async def send_now(self, id_: str) -> dict[str, Any]:
        from ..runtime import Conflict
        if self.store.get(id_) is None:
            raise KeyError(f"no scheduled send {id_}")
        record = self.store.claim(id_, self.clock())
        if record is None:
            raise Conflict("only a pending scheduled send can be sent now")
        return await self._fire_and_record(record)

    # -- firing --------------------------------------------------------------------------------------------------

    def _check_model(self, model: str) -> None:
        check = self.provider_for
        if check is None:
            from ..llmhub.hub import provider_for
            check = provider_for
        check(model)

    async def _fire(self, record: dict[str, Any]) -> str:
        runtime = self.runtime
        from ..runtime import NotFound
        try:
            project = runtime.project(record["project"])
        except NotFound:
            raise SendRefused("project no longer exists") from None
        self._preflight(project, record)
        session = await runtime.create_session_ready(
            project, title=None, permission=None, model=record["model"], effort=record["effort"],
            agent=record["agent"], worktree=record["worktree"], directory=record["directory"],
            launched_by="scheduled")
        try:
            runtime.prompt(session.id, record["text"], via="scheduled")
        except Exception as exc:
            try:
                await runtime.delete_session(session.id)
            except Exception:
                log.exception("scheduled send %s could not remove its session %s", record["id"], session.id)
            raise SendRefused(str(exc) or type(exc).__name__) from exc
        return session.id

    def _preflight(self, project: Any, record: dict[str, Any]) -> None:
        """The runtime's own session validation, with no session stored."""
        runtime = self.runtime
        agent, model = record["agent"], record["model"]
        if agent:
            try:
                runtime.agents(project.path).get(agent, child=False)
            except Exception as exc:
                raise SendRefused(f"agent {agent} is no longer valid: {exc}") from exc
        if model:
            try:
                self._check_model(model)
            except Exception as exc:
                raise SendRefused(f"model {model} is no longer valid: {exc}") from exc
        try:
            runtime._plan_session(
                project, model=model, permission=None, effort=record["effort"], agent=agent, parent=None,
                disabled_tools=None, directory=record["directory"], worktree=record["worktree"])
        except Exception as exc:
            raise SendRefused(str(exc) or type(exc).__name__) from exc

    async def _fire_and_record(self, record: dict[str, Any]) -> dict[str, Any]:
        self._inflight.add(record["id"])
        try:
            return await self._fire_claimed(record)
        finally:
            self._inflight.discard(record["id"])

    async def _fire_claimed(self, record: dict[str, Any]) -> dict[str, Any]:
        try:
            session_id = await self._fire(record)
        except Exception as exc:
            log.exception("scheduled send %s failed", record["id"])
            message = str(exc) if isinstance(exc, SendRefused) else f"{type(exc).__name__}: {exc}"
            failed = self.store.mark_failed(record["id"], message)
            if failed is not None:
                self._publish(failed)
                return failed
            return record
        sent_at = self.clock()
        deliver_at = _parse_time(record["deliver_at"])
        sent = self.store.mark_sent(record["id"], session_id, sent_at, sent_at - deliver_at > LATE_SECONDS)
        if sent is None:
            return record
        self._publish(sent)
        return sent

    async def tick(self, *, now: float | None = None) -> list[dict[str, Any]]:
        now = self.clock() if now is None else now
        self._sweep_interrupted(now)
        fired: list[dict[str, Any]] = []
        for record in self.store.due(now):
            claimed = self.store.claim(record["id"], now)
            if claimed is not None:
                fired.append(await self._fire_and_record(claimed))
        return fired

    def _sweep_interrupted(self, now: float) -> None:
        for record in self.store.fail_interrupted(now=now, older_than=INTERRUPTED_SECONDS, skip=self._inflight):
            self._publish(record)

    async def run_forever(self) -> None:
        while True:
            try:
                await self.tick()
                self.last_error = None
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # a scheduled send must never block the daemon
                self.last_error = f"{type(exc).__name__}: {exc}"
                log.exception("scheduled-send sweep failed")
            await asyncio.sleep(self.tick_seconds)

    def start(self) -> None:
        self._sweep_interrupted(self.clock())
        if self._task is None or self._task.done():
            self._task = asyncio.create_task(self.run_forever(), name="nexus-scheduled-sends")

    async def stop(self) -> None:
        if self._task is not None:
            self._task.cancel()
            try:
                await self._task
            except asyncio.CancelledError:
                pass
            self._task = None


def _parse_time(value: Any) -> float:
    if not isinstance(value, str) or not value.strip():
        raise ValueError("deliver_at must be an RFC3339 timestamp")
    text = value.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        raise ValueError("deliver_at must be an RFC3339 timestamp") from None
    if parsed.tzinfo is None:
        raise ValueError("deliver_at must include a timezone offset")
    return parsed.timestamp()


def _project(runtime: Runtime, project_id: str) -> Any:
    from ..runtime import NotFound
    try:
        return runtime.project(project_id)
    except NotFound:
        raise ValueError(f"unknown project {project_id}") from None
