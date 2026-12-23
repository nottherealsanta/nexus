"""Request timing and event-loop health for Core (docs/api.md#performance).

Every API handler is timed by the server's route wrapper: wall time, the CPU the
loop thread spent while the handler was open, the response size, and the client's
trace id (`x-nexus-trace`). A watcher task measures how late the event loop wakes;
a late wake means something ran on the loop without yielding (a synchronous
SQLite query, JSON encoding, a big Python loop), and the stall records which
requests were in flight. While the loop is stuck, a sampler thread also reads
the loop thread's Python stack, so a stall with no request in flight still
names the code that held the loop. When the loop is waiting for a watched lock (the store's write lock), the
holder thread's stack is read too, so a stall names what the loop waited for. Only timings, sizes, route names and code
locations are kept, never bodies, query strings, headers or variable values.
Slow turn starts (from turn start to the first `turn_request`) keep only the turn id, total
and phase timings; phases are named in `TURN_START_PHASES` and the remainder is `other`.
"""

from __future__ import annotations

import asyncio
import logging
import os
import re
import sys
import threading
import time
import traceback
from collections import deque
from dataclasses import dataclass, field
from itertools import count
from typing import Any

log = logging.getLogger("nexus.perf")

#: A request at least this slow is kept in `slow` and logged.
SLOW_MS = float(os.environ.get("NEXUS_PERF_SLOW_MS") or 250)
#: A turn start from turn start to the first `turn_request` at least this slow is kept and logged.
TURN_START_SLOW_MS = 500.0
TURN_START_PHASES = ("scheduling", "agent_build", "hooks", "prompt_persist", "image_lookup", "refresh",
                     "writer_wait", "begin_request", "other")
#: The event-loop watcher's tick, and the lateness that counts as a stall.
LAG_TICK = 0.1
STALL_MS = 100.0
#: How long the loop must be stuck before the sampler reads its stack, how often, and how many samples a stall keeps.
SAMPLE_AFTER = 0.2
SAMPLE_EVERY = 0.1
SAMPLES = 5
#: Recent durations kept per route for percentiles.
WINDOW = 512


@dataclass
class _Route:
    count: int = 0
    errors: int = 0
    total_ms: float = 0.0
    max_ms: float = 0.0
    bytes: int = 0
    recent: deque[float] = field(default_factory=lambda: deque(maxlen=WINDOW))

    def json(self, name: str) -> dict[str, Any]:
        ordered = sorted(self.recent)

        def pct(q: float) -> float:
            return round(ordered[min(len(ordered) - 1, int(q * len(ordered)))], 1) if ordered else 0.0

        return {"route": name, "count": self.count, "errors": self.errors,
                "mean_ms": round(self.total_ms / self.count, 1) if self.count else 0.0,
                "p50_ms": pct(0.5), "p95_ms": pct(0.95), "max_ms": round(self.max_ms, 1),
                "mean_bytes": self.bytes // self.count if self.count else 0}


class Perf:
    def __init__(self, *, slow_ms: float = SLOW_MS, turn_start_slow_ms: float = TURN_START_SLOW_MS) -> None:
        self.slow_ms = slow_ms
        self.turn_start_slow_ms = turn_start_slow_ms
        self.started = time.time()
        self.routes: dict[str, _Route] = {}
        self.slow: deque[dict[str, Any]] = deque(maxlen=200)
        self.slow_turn_starts: deque[dict[str, Any]] = deque(maxlen=200)
        self.stalls: deque[dict[str, Any]] = deque(maxlen=200)
        self.inflight: dict[int, tuple[str, float, str | None]] = {}
        self._ids = count(1)
        self.lag_max_ms = 0.0
        self.lag_ticks = 0
        self.lag_buckets = {"100ms": 0, "250ms": 0, "1s": 0}
        self._cpu = (time.monotonic(), time.process_time())
        self.cpu_percent = 0.0
        # The stack sampler: the loop's last wake, and the stacks read since then while it was stuck.
        self._beat = time.monotonic()
        self._loop_thread: int | None = None
        self._samples: list[list[str]] = []
        self._holders: list[dict[str, Any]] = []
        self._locks: list[tuple[str, Any]] = []
        self._sample_lock = threading.Lock()

    def watch_lock(self, name: str, lock: Any) -> None:
        """Sample whoever holds `lock` (a `threading.RLock`) while the loop is stuck."""
        self._locks.append((name, lock))

    # Requests ------------------------------------------------------------

    def begin(self, name: str, trace: str | None) -> tuple[int, float, float]:
        rid = next(self._ids)
        start = time.perf_counter()
        self.inflight[rid] = (name, start, trace)
        return rid, start, time.thread_time()

    def end(self, token: tuple[int, float, float], *, method: str, status: int, size: int | None) -> dict[str, Any]:
        rid, start, cpu0 = token
        wall = (time.perf_counter() - start) * 1000
        cpu = (time.thread_time() - cpu0) * 1000
        name, _, trace = self.inflight.pop(rid, ("?", start, None))
        key = f"{method} {name}"
        stats = self.routes.setdefault(key, _Route())
        stats.count += 1
        stats.errors += status >= 500
        stats.total_ms += wall
        stats.max_ms = max(stats.max_ms, wall)
        stats.bytes += size or 0
        stats.recent.append(wall)
        entry = {"at": round(time.time(), 3), "route": key, "status": status, "ms": round(wall, 1),
                 "cpu_ms": round(cpu, 1), "bytes": size, "trace": trace}
        if wall >= self.slow_ms:
            self.slow.append(entry)
            log.warning("slow request %s %.0f ms (loop cpu %.0f ms, %s bytes, trace %s)",
                        key, wall, cpu, size, trace)
        return entry

    # Event loop ----------------------------------------------------------

    def tick(self, late_ms: float) -> None:
        self.lag_ticks += 1
        self.lag_max_ms = max(self.lag_max_ms, late_ms)
        for label, limit in (("100ms", 100), ("250ms", 250), ("1s", 1000)):
            if late_ms >= limit:
                self.lag_buckets[label] += 1
        now_m, now_cpu = time.monotonic(), time.process_time()
        then_m, then_cpu = self._cpu
        if now_m - then_m >= 1.0:
            self.cpu_percent = round(100 * (now_cpu - then_cpu) / (now_m - then_m), 1)
            self._cpu = (now_m, now_cpu)
        if late_ms < STALL_MS:
            return
        now = time.perf_counter()
        stall = {"at": round(time.time(), 3), "late_ms": round(late_ms, 1),
                 "inflight": [{"route": n, "open_ms": round((now - s) * 1000, 1), "trace": t}
                              for n, s, t in self.inflight.values()]}
        stacks, holders = self._take_samples()
        if stacks:
            stall["stacks"] = stacks
        if holders:
            stall["holders"] = holders
        self.stalls.append(stall)
        log.warning("event loop stalled %.0f ms; in flight: %s%s%s", late_ms,
                    ", ".join(r["route"] for r in stall["inflight"]) or "no request (background work)",
                    "".join("\n  stack: " + " <- ".join(reversed(s)) for s in stacks),
                    "".join(f"\n  {h['lock']} held by {h['thread']}: " + " <- ".join(reversed(h["stack"]))
                            for h in holders))

    def record_turn_start(self, turn_id: str, total_ms: float, phases: dict[str, float]) -> None:
        """Keep one slow turn start and log it; below the threshold nothing is recorded."""
        if total_ms < self.turn_start_slow_ms:
            return
        total_ms = round(total_ms, 1)
        rounded = {name: round(phases.get(name, 0.0), 1) for name in TURN_START_PHASES if name != "other"}
        other = round(total_ms - sum(rounded.values()), 1)
        if other < 0:
            largest = max(rounded, key=rounded.get) if rounded else None
            if largest is not None:
                rounded[largest] = round(rounded[largest] + other, 1)
            other = 0.0
        rounded["other"] = max(0.0, other)
        entry = {"at": round(time.time(), 3), "turn_id": turn_id, "total_ms": total_ms, "phases": rounded}
        self.slow_turn_starts.append(entry)
        log.warning("slow turn start %s %.1f ms: %s", turn_id, total_ms,
                    ", ".join(f"{name} {value:.1f} ms" for name, value in rounded.items()))

    async def watch(self) -> None:
        loop = asyncio.get_running_loop()
        self._loop_thread = threading.get_ident()
        stop = threading.Event()
        sampler = threading.Thread(target=self._sample_loop, args=(stop,), name="perf-sampler", daemon=True)
        sampler.start()
        try:
            while True:
                before = loop.time()
                self._wake()
                await asyncio.sleep(LAG_TICK)
                late = max(0.0, (loop.time() - before - LAG_TICK) * 1000)
                self.tick(late)
        finally:
            stop.set()

    # Stack sampling ------------------------------------------------------

    def _wake(self) -> None:
        with self._sample_lock:
            self._beat = time.monotonic()
            self._samples = []
            self._holders = []

    def _take_samples(self) -> tuple[list[list[str]], list[dict[str, Any]]]:
        with self._sample_lock:
            samples, self._samples = self._samples, []
            holders, self._holders = self._holders, []
        return samples, holders

    def _holder_samples(self, frames: dict[int, Any]) -> list[dict[str, Any]]:
        out = []
        for name, lock in self._locks:
            owner = _owner(lock)
            if owner is None or owner == self._loop_thread or owner not in frames:
                continue
            thread = next((t.name for t in threading.enumerate() if t.ident == owner), str(owner))
            out.append({"lock": name, "thread": thread, "stack": _stack(frames[owner])})
        return out

    def _sample_loop(self, stop: threading.Event) -> None:
        last = 0.0
        while not stop.wait(SAMPLE_EVERY / 2):
            now = time.monotonic()
            with self._sample_lock:
                stuck = now - self._beat >= SAMPLE_AFTER and len(self._samples) < SAMPLES
            if not stuck or now - last < SAMPLE_EVERY or self._loop_thread is None:
                continue
            last = now
            frames = sys._current_frames()
            frame = frames.get(self._loop_thread)
            if frame is None:
                continue
            stack = _stack(frame)
            holders = self._holder_samples(frames) if self._locks else []
            with self._sample_lock:
                if now - self._beat >= SAMPLE_AFTER and len(self._samples) < SAMPLES:
                    self._samples.append(stack)
                    for holder in holders:
                        if holder not in self._holders:
                            self._holders.append(holder)

    # Report --------------------------------------------------------------

    def json(self) -> dict[str, Any]:
        routes = sorted((s.json(k) for k, s in self.routes.items()), key=lambda r: -r["mean_ms"] * r["count"])
        return {
            "since": round(self.started, 3), "pid": os.getpid(), "slow_ms": self.slow_ms,
            "turn_start_slow_ms": self.turn_start_slow_ms,
            "cpu_percent": self.cpu_percent,
            "loop": {"ticks": self.lag_ticks, "max_late_ms": round(self.lag_max_ms, 1),
                     "late": dict(self.lag_buckets), "tasks": len(asyncio.all_tasks())
                     if _running() else None},
            "routes": routes, "slow": list(self.slow), "stalls": list(self.stalls),
            "slow_turn_starts": list(self.slow_turn_starts),
            "inflight": [{"route": n, "open_ms": round((time.perf_counter() - s) * 1000, 1), "trace": t}
                         for n, s, t in self.inflight.values()],
        }


def _stack(frame: Any, *, keep: int = 8) -> list[str]:
    """`path:line function` for the innermost frames, outermost first: Nexus code plus the innermost frame."""
    frames = traceback.extract_stack(frame)
    package = os.path.dirname(os.path.abspath(__file__)) + os.sep
    out = []
    for index, entry in enumerate(frames):
        ours = entry.filename.startswith(package)
        if ours or index == len(frames) - 1:
            path = "nexus/" + entry.filename[len(package):] if ours else os.path.basename(entry.filename)
            out.append(f"{path}:{entry.lineno} {entry.name}")
    return out[-keep:]


_OWNER = re.compile(r"^<locked .*\bowner=(\d+)")


def _owner(lock: Any) -> int | None:
    """The thread holding a `threading.RLock`, read from its repr (CPython names the owner there)."""
    match = _OWNER.match(repr(lock))
    return int(match.group(1)) if match else None


def _running() -> bool:
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return False
    return True


# `nexus perf` ------------------------------------------------------------------

def read_client_log(path: Any, *, limit: int = 2000) -> list[dict[str, Any]]:
    """The newest lines of a client's perf log (`tui-perf.jsonl`), oldest first."""
    import json
    from pathlib import Path

    path = Path(path)
    if not path.exists():
        return []
    lines = path.read_text(errors="replace").splitlines()[-limit:]
    out = []
    for line in lines:
        try:
            out.append(json.loads(line))
        except ValueError:
            continue
    return out


def render(core: dict[str, Any] | None, client: list[dict[str, Any]], *, top: int = 12) -> str:
    """A plain-text report: Core's routes, stalls and slow requests, then the TUI's view."""
    out: list[str] = []
    if core is None:
        out.append("Core: daemon not running")
    else:
        loop = core["loop"]
        out.append(f"Core pid {core['pid']} · cpu {core['cpu_percent']}% · loop late max {loop['max_late_ms']} ms "
                   f"(≥100ms {loop['late']['100ms']}, ≥250ms {loop['late']['250ms']}, ≥1s {loop['late']['1s']}) "
                   f"· tasks {loop['tasks']}")
        out.append("")
        out.append(f"{'route':<34} {'count':>6} {'p50 ms':>8} {'p95 ms':>8} {'max ms':>8} {'bytes':>9}")
        for r in core["routes"][:top]:
            out.append(f"{r['route'][:34]:<34} {r['count']:>6} {r['p50_ms']:>8} {r['p95_ms']:>8} "
                       f"{r['max_ms']:>8} {r['mean_bytes']:>9}")
        if core["stalls"]:
            out.append("")
            out.append("Event-loop stalls (newest last):")
            for s in core["stalls"][-top:]:
                names = ", ".join(f"{i['route']} ({i['open_ms']} ms)" for i in s["inflight"]) or "background work"
                out.append(f"  {_clock(s['at'])}  {s['late_ms']:>7} ms late · {names}")
                seen: list[list[str]] = []
                for stack in s.get("stacks") or []:
                    if stack not in seen:
                        seen.append(stack)
                        out.append("      at " + " <- ".join(reversed(stack[-4:])))
                for holder in s.get("holders") or []:
                    out.append(f"      {holder['lock']} held by {holder['thread']} at "
                               + " <- ".join(reversed(holder["stack"][-4:])))
        if core["slow"]:
            out.append("")
            out.append(f"Slow Core requests ≥{core['slow_ms']:.0f} ms (newest last):")
            for s in core["slow"][-top:]:
                out.append(f"  {_clock(s['at'])}  {s['route']:<30} {s['ms']:>8} ms  cpu {s['cpu_ms']:>7} ms  "
                           f"{s['bytes'] or '-':>9} B  {s['trace'] or ''}")
        if core.get("slow_turn_starts"):
            out.append("")
            out.append(f"Slow turn starts ≥{core.get('turn_start_slow_ms', TURN_START_SLOW_MS):.0f} ms (newest last):")
            for s in core["slow_turn_starts"][-top:]:
                phases = ", ".join(f"{name} {value:.1f} ms" for name, value in s["phases"].items())
                out.append(f"  {_clock(s['at'])}  {s['total_ms']:>8} ms  {s['turn_id']}  {phases}")
    loads = [e for e in client if e.get("kind") == "history"]
    slow = [e for e in client if e.get("kind") == "request"]
    out.append("")
    if not client:
        out.append("TUI: no timings yet (written to logs/tui-perf.jsonl)")
        return "\n".join(out)
    if loads:
        out.append("TUI session opens (newest last): one /open request; older loads: first parallel requests + older turn pages")
        for e in loads[-top:]:
            ph = e.get("phases") or {}
            if "open_ms" in ph:  # one /open request (since API 1.6)
                phases = f"open {ph['open_ms']} ms · {ph.get('requests', 1)} request · "
            else:  # parallel first reads, then older turn pages one by one
                phases = (f"first {ph.get('first_ms', '-')} ms · "
                          f"{ph.get('older_pages', 0)} older pages {ph.get('older_ms', '-')} ms · ")
            out.append(f"  {_clock(e['at'])}  {e['ms']:>8} ms  {phases}"
                       f"{e.get('messages')} messages, {e.get('turns')} turns  {e.get('session')}"
                       + (f"  ERROR {e['error']}" if e.get("error") else ""))
    if slow:
        out.append("")
        out.append("TUI slow requests (newest last): outside Core = queued in Core's loop, network, body read")
        for e in slow[-top:]:
            out.append(f"  {_clock(e['at'])}  {e['method']:<6} {e['route'][:40]:<40} {e['ms']:>8} ms  "
                       f"core {e.get('core_ms') if e.get('core_ms') is not None else '-':>8}  "
                       f"outside {e.get('outside_core_ms') if e.get('outside_core_ms') is not None else '-':>8}  "
                       f"{e.get('bytes') or '-':>9} B")
    return "\n".join(out)


def _clock(at: float) -> str:
    return time.strftime("%H:%M:%S", time.localtime(at))
