"""Bounded retention for diagnostics, without destroying recovery evidence.

Three lifetimes are independent:

* conversation messages, turn context and session snapshots are canonical and
  are deleted only with their session;
* durable execution records (`turn`, `turn_request`, `turn_tool`), lifecycle
  events used by recovery and the mutation journal are evidence; they are
  retained until resolved/checkpointed and then by their own age/keep rules;
* heavy diagnostic wire payloads are expirable. A successful terminal turn's
  payload lives for at most an hour after completion, a failed or interrupted
  turn's for 24 hours, and a soft 256 MiB budget expires the oldest eligible
  payloads sooner. Expiry replaces the body with an explicit marker while the
  event envelope, durable id, type and cursor position stay put.

Finished session diagnostics compact independently of the prefix, with an atomic
announcement and conservative cursor resync floor. Canonical context stays put.
Free pages in incremental-vacuum databases are reclaimed in bounded batches.

Whole-row prefix pruning still exists for ordinary diagnostic events after
`event_age_seconds`; it moves `floor` and is announced by `log.retention`.
Payload expiry is selective and does not move the floor, so an unfinished
session in the middle of the log cannot block unrelated expired payloads and an
expired payload is never an invisible hole.

Maintenance is bounded and resumable: each pass measures/compresses a small
migration batch, schedules deadlines, expires one payload batch, removes a few
event/turn/mutation batches, and then yields. The scheduler wakes on a terminal
turn, on storage pressure and on the periodic interval, so catch-up is not
limited to one 5,000-row batch per hour.
"""
from __future__ import annotations

import asyncio
import logging
import math
import os
import time
from dataclasses import asdict, dataclass
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from .runtime import Runtime

log = logging.getLogger(__name__)
MIB = 1024 * 1024
# Old tool rows whose output copy one pass clears; about 0.2 ms each (one lookup in the session's tool messages).
TOOL_OUTPUT_BATCH = 25
# Older user messages whose inline images one pass moves to the artifact store (each up to 8 MiB of image bytes).
IMAGE_MESSAGE_BATCH = 4
# Updating each wire event can trigger expensive body cleanup under the writer lock.
WIRE_EXPIRY_CHUNK = 10
# Rows handled per writer-lock hold by scheduling, pruning and compaction.
LOCK_CHUNK = 100
PRUNE_CHUNK = 500
# Pause between store calls: the lock is not fair, so a writer that retakes it at once can starve a waiter.
BREATHE_SECONDS = 0.002
# Cursor windows walked per pass by each of the one-time migrations.
SCAN_WINDOWS = 16
# Free pages returned per writer-lock hold.
RECLAIM_STEP_PAGES = 100


@dataclass(frozen=True, slots=True)
class Settings:
    event_age_seconds: float = 14 * 24 * 3600
    event_bytes: int = 256 * MIB
    wire_success_seconds: float = 3600
    wire_failure_seconds: float = 24 * 3600
    wire_bytes: int = 256 * MIB
    wire_debug_seconds: float = 0.0
    turn_age_seconds: float = 30 * 24 * 3600
    keep_turns_per_session: int = 200
    mutation_lifetime: float = 7 * 24 * 3600
    interval_seconds: float = 60.0
    batch_size: int = 2000
    event_batches: int = 4
    catchup_delay_seconds: float = 0.05
    announce_seconds: float = 60.0
    session_idle_seconds: float = 86400
    reclaim_threshold_bytes: int = 8 * MIB
    reclaim_pages: int = 1000
    # First pass waits this long after start so launch is not contended; the pass loops in chunks of
    # `chunk_rows` rows so no single store call holds the writer lock for long.
    startup_delay_seconds: float = 5.0
    chunk_rows: int = 200
    wal_truncate_bytes: int = 32 * MIB

    @classmethod
    def from_env(cls) -> Settings:
        def number(name: str, default: float, *, floor: float = 0.0) -> float:
            try:
                value = float(os.environ.get(name, default))
            except (TypeError, ValueError):
                return default
            return max(floor, value) if math.isfinite(value) else default

        return cls(
            event_age_seconds=number("NEXUS10_EVENT_RETENTION_DAYS", 14, floor=0) * 24 * 3600,
            event_bytes=int(number("NEXUS10_EVENT_RETENTION_BYTES", 256 * MIB, floor=0)),
            wire_success_seconds=number("NEXUS10_WIRE_SUCCESS_RETENTION_SECONDS", 3600, floor=0),
            wire_failure_seconds=number("NEXUS10_WIRE_FAILURE_RETENTION_SECONDS", 24 * 3600, floor=0),
            wire_bytes=int(number("NEXUS10_WIRE_PAYLOAD_BYTES", 256 * MIB, floor=0)),
            wire_debug_seconds=number("NEXUS10_WIRE_DEBUG_RETENTION_DAYS", 0, floor=0) * 24 * 3600,
            turn_age_seconds=number("NEXUS10_TURN_RETENTION_DAYS", 30, floor=0) * 24 * 3600,
            keep_turns_per_session=int(number("NEXUS10_KEEP_TURNS", 200, floor=0)),
            mutation_lifetime=number("NEXUS10_MUTATION_RETENTION_DAYS", 7, floor=0) * 24 * 3600,
            interval_seconds=min(60.0, number("NEXUS10_RETENTION_INTERVAL_SECONDS", 60, floor=1)),
            batch_size=int(number("NEXUS10_RETENTION_BATCH_SIZE", 2000, floor=1)),
            event_batches=int(number("NEXUS10_RETENTION_EVENT_BATCHES", 4, floor=1)),
            catchup_delay_seconds=number("NEXUS10_RETENTION_CATCHUP_DELAY_SECONDS", 0.05, floor=0),
            session_idle_seconds=number("NEXUS10_SESSION_EVENT_IDLE_SECONDS", 86400),
            reclaim_threshold_bytes=int(number("NEXUS10_RECLAIM_THRESHOLD_BYTES", 8 * MIB)),
            reclaim_pages=int(number("NEXUS10_RECLAIM_PAGES", 1000)),
            startup_delay_seconds=number("NEXUS10_RETENTION_STARTUP_DELAY_SECONDS", 5.0),
            chunk_rows=int(number("NEXUS10_RETENTION_CHUNK_ROWS", 200, floor=1)),
            wal_truncate_bytes=int(number("NEXUS10_WAL_TRUNCATE_BYTES", 32 * MIB)),
            announce_seconds=number("NEXUS10_RETENTION_ANNOUNCE_SECONDS", 60, floor=0),
        )


class Retention:
    def __init__(self, runtime: Runtime, settings: Settings | None = None) -> None:
        self.runtime = runtime
        self.settings = settings or Settings.from_env()
        self._task: asyncio.Task[None] | None = None
        self._wake = asyncio.Event()
        self.last_run: float | None = None
        self.last_duration_ms: float = 0.0
        self.last_summary: dict[str, Any] | None = None
        self.last_error: str | None = None
        self.last_announce: float | None = None

    def note_terminal(self) -> None:
        """A turn reached a terminal state; schedule its payload deadline soon."""
        self._wake.set()

    def note_pressure(self) -> None:
        """Storage crossed a soft budget; run a bounded pass without waiting."""
        self._wake.set()

    def metrics(self) -> dict[str, Any]:
        return {
            "last_run": self.last_run,
            "last_duration_ms": round(self.last_duration_ms, 1),
            "last_error": self.last_error,
            "last": self.last_summary,
            "storage": self.runtime.store.storage_inventory(),
        }

    def run_once(self) -> dict[str, Any]:
        """Run one bounded, resumable maintenance pass on the calling thread; safe to call from tests."""
        started = time.monotonic()
        extra = self._busy_sessions()
        summary, deliveries = self._pass(extra)
        return self._finish(summary, deliveries, started)

    async def run_once_async(self) -> dict[str, Any]:
        """The same pass with its SQLite work on the store's writer thread, so the loop keeps serving.

        Loop-owned state (running turns, pending questions, the bus) is read and written here on the loop;
        the thread only runs store calls, and the announcements it committed are delivered afterwards, in order.
        """
        started = time.monotonic()
        extra = self._busy_sessions()
        # `steps`: each store call of the pass is its own unit, so the loop's synchronous calls never wait for
        # the whole pass.
        summary, deliveries = await self.runtime.store.w.steps(lambda _store: self._pass(extra))
        for info in summary.get("compacted", []):
            # Compaction ends this session's diagnostic history; disarm its scheduled refresh.
            await self.runtime._stop_cache_warmer(info["session_id"])
        return self._finish(summary, deliveries, started)

    def _busy_sessions(self) -> set[str]:
        busy = {sid for sid in self.runtime.turns}
        busy |= {request.session_id for request in self.runtime.questions.values()}
        return busy

    def _finish(self, summary: dict[str, Any], deliveries: list[dict[str, Any]], started: float) -> dict[str, Any]:
        for event in deliveries:
            self.runtime.bus.deliver_stored(event)
        now = summary["at"]
        settings = self.settings
        wire, events = summary["wire"], summary["events"]
        summary["elapsed_ms"] = round((time.monotonic() - started) * 1000, 1)
        self.last_run = now
        self.last_duration_ms = summary["elapsed_ms"]
        self.last_summary = summary
        announce = summary["worked"] or wire["over_budget"] or events["over_budget"]
        if announce and (self.last_announce is None
                         or now - self.last_announce >= settings.announce_seconds):
            # A global record, so any resyncing client can see why the floor
            # moved or a diagnostic payload became an explicit marker. It is
            # rate-limited: maintenance must not create an endless stream of
            # its own log events when a configured budget is impossible.
            self.runtime.bus.publish("log.retention", summary)
            self.last_announce = now
        return summary

    def _pass(self, extra_protected: set[str]) -> tuple[dict[str, Any], list[dict[str, Any]]]:
        """The store work of one pass. Touches no loop state; returns the summary and events to deliver."""
        settings = self.settings
        now = time.time()
        store = self.runtime.store
        deliveries: list[dict[str, Any]] = []

        breathed = time.monotonic()

        def breathe() -> None:
            nonlocal breathed
            if time.monotonic() - breathed >= BREATHE_SECONDS * 2:
                time.sleep(BREATHE_SECONDS)
                breathed = time.monotonic()

        def walk(step: Any) -> int:
            """Run a windowed migration until it finds work or the pass's window budget is spent."""
            for _ in range(SCAN_WINDOWS):
                done = step()
                breathe()
                if done:
                    return done
            return 0

        indexes = store.ensure_payload_indexes(limit=1)
        migration = store.backfill_event_payloads(limit=min(500, settings.batch_size))
        breathe()
        deduplicated = store.deduplicate_requests(limit=min(10, settings.batch_size))
        breathe()
        turn_links = walk(lambda: store.backfill_wire_turn_ids(limit=min(LOCK_CHUNK, settings.batch_size)))
        tool_outputs = walk(lambda: store.dedupe_tool_outputs(limit=min(TOOL_OUTPUT_BATCH, settings.batch_size)))
        images = walk(lambda: store.externalize_message_images(limit=IMAGE_MESSAGE_BATCH))
        chunk = min(settings.chunk_rows, settings.batch_size, LOCK_CHUNK)
        scheduled = {"scheduled": 0, "unlinked": 0}
        for _ in range(max(1, settings.batch_size // chunk)):
            one = store.schedule_wire_expiry(
                success_seconds=settings.wire_success_seconds,
                failure_seconds=settings.wire_failure_seconds,
                debug_seconds=settings.wire_debug_seconds,
                limit=chunk,
            )
            scheduled["scheduled"] += one["scheduled"]
            scheduled["unlinked"] += one["unlinked"]
            breathe()
            if one["scheduled"] < chunk and one["unlinked"] < chunk:
                break
        protected = store.protected_sessions_snapshot()
        protected |= extra_protected
        wire = {"expired": 0, "expired_bytes": 0, "wire_bytes": 0, "over_budget": False,
                "blocked": False, "batches": 0}
        expiry_chunk = min(chunk, WIRE_EXPIRY_CHUNK)
        for _ in range(max(1, settings.batch_size // expiry_chunk)):
            one = store.expire_wire_payloads(
                now=now, byte_budget=settings.wire_bytes, protect_sessions=protected, batch_size=expiry_chunk)
            for key in ("expired", "expired_bytes", "batches"):
                wire[key] += one[key]
            wire.update(wire_bytes=one["wire_bytes"], over_budget=one["over_budget"], blocked=one["blocked"])
            breathe()
            if one["expired"] < expiry_chunk:
                break
        if not wire["over_budget"]:
            store._pressure_notified = False

        compacted = []
        # LIMIT bounds candidate work; exclude protected sessions in SQL so a
        # busy old session cannot starve unrelated finished sessions.
        marks = ",".join("?" for _ in protected)
        candidates = store.scan(
            "select s.id from session s where (s.archived = 1 or s.updated <= ?)"
            + (f" and s.id not in ({marks})" if protected else "") +
            " and exists (select 1 from event e where e.session_id = s.id and e.type != 'session.compacted')"
            " order by s.updated limit ?", (now - settings.session_idle_seconds, *protected, settings.event_batches))
        for row in candidates:
            info = store.compact_session(row[0], now=now, idle_seconds=settings.session_idle_seconds,
                                         protect_sessions=protected,
                                         batch_size=min(LOCK_CHUNK, settings.batch_size))
            breathe()
            if info:
                deliveries.append(info.pop("event"))
                compacted.append(info)

        events = {"removed": 0, "floor": store.log_floor(), "head": store.log_head(),
                  "protected": sorted(protected), "pinned": bool(store._pins),
                  "batches": 0, "retained_bytes": 0, "over_budget": False}
        prune_batch = min(PRUNE_CHUNK, settings.batch_size)
        for _ in range(settings.event_batches * max(1, settings.batch_size // prune_batch)):
            breathe()
            one = store.prune_events(
                now=now, age_seconds=settings.event_age_seconds, byte_budget=settings.event_bytes,
                protect_sessions=protected, batch_size=prune_batch)
            events["removed"] += one["removed"]
            events["floor"] = one["floor"]
            events["head"] = one["head"]
            events["pinned"] = one["pinned"]
            events["batches"] += one["batches"]
            events["retained_bytes"] = one["retained_bytes"]
            events["over_budget"] = one["over_budget"]
            if not one["removed"]:
                break
        turns = store.prune_turns(
            now=now, age_seconds=settings.turn_age_seconds, keep_per_session=settings.keep_turns_per_session)
        mutations = store.prune_mutations(now)
        before_reclaim = store.storage_inventory()
        step = max(1, min(RECLAIM_STEP_PAGES, settings.reclaim_pages))
        reclaim = store.reclaim_space(dry_run=before_reclaim["free_bytes"] < settings.reclaim_threshold_bytes,
                                      max_pages=step)
        pages = reclaim["bounded_pages"]
        while reclaim["performed"] and pages + step <= settings.reclaim_pages:
            breathe()
            more = store.reclaim_space(dry_run=False, max_pages=step)
            if not more["performed"]:
                break
            pages += more["bounded_pages"]
            reclaim = {**more, "before": reclaim["before"], "bounded_pages": pages}
        inventory = store.storage_inventory()
        worked = bool(compacted or deduplicated or reclaim["performed"] or indexes["built"] or migration["rows"] or turn_links
                      or tool_outputs or images
                      or scheduled["scheduled"] or scheduled["unlinked"]
                      or wire["expired"] or events["removed"] or turns["turns_removed"] or mutations)
        summary = {
            "at": now, "elapsed_ms": 0.0,
            "events": events, "wire": wire, "indexes": indexes, "migration": migration,
            "turn_links": turn_links, "deduplicated_requests": deduplicated, "tool_outputs": tool_outputs,
            "message_images": images,
            "compacted": compacted, "reclaim": reclaim,
            "scheduled": scheduled, "turns": turns, "mutations": mutations,
            "storage": inventory,
            "blockers": {
                "protected_sessions": len(protected),
                "pinned_ranges": len(store._pins),
                "unmeasured_events": inventory["unmeasured_events"],
                "wire_over_budget": wire["over_budget"],
            },
            "worked": worked,
            "settings": asdict(settings),
        }
        return summary, deliveries

    def _wal_idle(self, idle: bool) -> None:
        mark = getattr(self.runtime.store, "set_wal_truncate", None)
        if mark is not None:
            mark(self.settings.wal_truncate_bytes if idle else None)

    async def run_forever(self) -> None:
        if self.settings.startup_delay_seconds > 0:
            await asyncio.sleep(self.settings.startup_delay_seconds)
        while True:
            try:
                while True:
                    self._wal_idle(False)
                    summary = await self.run_once_async()
                    self.last_error = None
                    if not summary["worked"]:
                        if not (summary["wire"]["over_budget"] or summary["events"]["over_budget"]):
                            break
                        # Pressure with nothing eligible this pass: retry on a
                        # short bounded backoff instead of spinning or waiting
                        # the whole periodic interval.
                        await asyncio.sleep(min(60.0, self.settings.interval_seconds))
                        continue
                    # Short batches with an explicit yield: catch-up can remove
                    # many batches per minute without blocking the event loop,
                    # and an impossible budget cannot busy-spin at sleep(0).
                    await asyncio.sleep(max(0.0, self.settings.catchup_delay_seconds))
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                self.last_error = f"{type(exc).__name__}: {exc}"
                log.exception("retention pass failed")
            self._wake.clear()
            self._wal_idle(True)
            try:
                await asyncio.wait_for(self._wake.wait(), timeout=self.settings.interval_seconds)
            except TimeoutError:
                pass

    def start(self) -> None:
        if self._task is None or self._task.done():
            self._task = asyncio.create_task(self.run_forever(), name="nexus-retention")

    async def stop(self) -> None:
        if self._task is not None:
            self._task.cancel()
            try:
                await self._task
            except asyncio.CancelledError:
                pass
            self._task = None
