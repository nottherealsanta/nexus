#!/usr/bin/env python3
"""Measure Core's own milliseconds in each model step, and profile the event loop.

Runs a scratch Core (in-process uvicorn on a free port) on a clone of the real
database, with the offline mock provider only. Three scenarios, N turns each, of
about 20 quick tool calls (read, grep, bash true):

  a. a new session per turn;
  b. a session with ~400 messages / 3-5 MB inherited from a real session;
  c. four sessions running turns concurrently (new session per turn).

Per scenario it reports: request end -> first tool start, last tool end -> next
request, turn start -> first request, tool overhead beyond the tool itself,
event-loop lateness (p50/p90/p99/max), Core CPU ms per model step, and a ranked
attribution of loop samples (CPU / sync blocking) plus awaited waiting (store
writer/reader queue, bus.apublish, asyncio.to_thread).

Safety: the source database is never modified; it is cloned with `cp -c` into
`--home`. Only `~/.nexus/cache/models.dev.json` is copied besides it (never
auth files or config.toml). Startup recovery cannot act on real sessions: open
turns are marked completed and pending reports/resume markers cleared in the
clone. A scratch config disables automations, auto-archive, Manager and PWA;
the usage refresh, catalog download, push delivery and search startup are
disabled in-process. The scratch Core and `--home` are removed at the end.
"""
from __future__ import annotations

import argparse
import asyncio
import contextlib
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from collections import defaultdict
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]          # nexus-core
REPO = ROOT.parent                                   # Prime checkout
SCRIPT = Path(__file__).resolve()
TOKEN = "step-bench"
HISTORY_SESSION = "ses_1a28e7e38223540ca5c"          # 360 messages, ~4.9 MB in the clone
CALLS = ("read", "grep", "bash")


def rel(file: str, line: int | None, func: str) -> str:
    try:
        name = os.path.relpath(file, REPO)
    except ValueError:
        name = file
    if name.startswith(".."):
        name = os.path.basename(file)
    return f"{name}:{line or 0} {func}"


def pct(values: list[float], q: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    return round(ordered[min(len(ordered) - 1, int(q * len(ordered)))], 1)


def _caller_site(skip_dir: Path | None = None) -> str:
    """First frame outside this script, storeio.py, asyncio and optional skip_dir."""
    frame = sys._getframe(1)
    while frame is not None:
        filename = frame.f_code.co_filename
        path = Path(filename)
        skip = path == SCRIPT or path.name == "storeio.py"
        if skip_dir is not None and (skip_dir == path or skip_dir in path.parents):
            skip = True
        if not skip and "/asyncio/" in filename.replace("\\", "/"):
            skip = True
        if not skip:
            return rel(filename, frame.f_lineno, frame.f_code.co_name)
        frame = frame.f_back
    return "?"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def clone_db(source: Path, dest: Path) -> None:
    def copy(src: Path, dst: Path) -> None:
        try:
            subprocess.run(["cp", "-c", str(src), str(dst)], check=True, capture_output=True)
        except (OSError, subprocess.CalledProcessError):
            shutil.copyfile(src, dst)

    copy(source, dest)
    for suffix in ("-wal", "-shm"):
        if Path(str(source) + suffix).exists():
            copy(Path(str(source) + suffix), Path(str(dest) + suffix))


def sanitize_clone(db_path: Path) -> dict[str, int]:
    """Make startup recovery unable to resume or act on any session in the clone."""
    conn = sqlite3.connect(db_path, timeout=30)
    try:
        cur = conn.cursor()
        ended = '{"stop":"bench_finished","steps":0}'
        cur.execute(
            "update turn set status = 'completed', finished = coalesce(finished, started),"
            " ended = coalesce(ended, ?) where status = 'running'", (ended,))
        running = cur.rowcount
        cur.execute("update turn set recovery = 'none' where recovery = 'pending'")
        pending_recovery = cur.rowcount
        cur.execute("update session set report_pending = 0, report_to = null, resume_marker = null")
        reports = cur.rowcount
        cur.execute(
            "update pending_input set state = 'cancelled' where state = 'pending' and mode in ('queue', 'steer')")
        inputs = cur.rowcount
        conn.commit()
        return {"turns_closed": running, "recovery_cleared": pending_recovery,
                "sessions_cleared": reports, "inputs_cancelled": inputs}
    finally:
        conn.close()


class Profile:
    """In-process event-loop stack sampler plus awaited-wait channels."""

    def __init__(self, loop_ident: int) -> None:
        self.loop_ident = loop_ident
        self.collecting = False
        self.lock = threading.Lock()
        self.samples: list[tuple[float, tuple[tuple[str, int, str], ...]]] = []
        self.waits: list[dict[str, Any]] = []
        self.tool_self: dict[tuple[str | None, str], float] = {}
        self.provider_calls = 0
        self._switch_interval = sys.getswitchinterval()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._run, name="step-bench-sampler", daemon=True)
        self.cpu_seconds = 0.0
        self.thread.start()

    def _run(self) -> None:
        cpu0 = time.thread_time()
        while not self.stop.is_set():
            if not self.collecting:
                self.stop.wait(0.005)
                continue
            self.stop.wait(0.001)
            if not self.collecting or self.stop.is_set():
                continue
            now = time.time()
            frame = sys._current_frames().get(self.loop_ident)
            stack: list[tuple[str, int, str]] = []
            while frame is not None and len(stack) < 24:
                code = frame.f_code
                stack.append((code.co_filename, frame.f_lineno, code.co_name))
                frame = frame.f_back
            with self.lock:
                self.samples.append((now, tuple(stack)))
        self.cpu_seconds = time.thread_time() - cpu0

    def count_provider(self) -> None:
        if self.collecting:
            with self.lock:
                self.provider_calls += 1

    def take_provider_calls(self) -> int:
        with self.lock:
            count, self.provider_calls = self.provider_calls, 0
            return count

    def start(self) -> None:
        with self.lock:
            self.samples.clear()
            self.waits.clear()
            self.provider_calls = 0
        sys.setswitchinterval(0.001)  # let the 1 ms sampler thread observe the loop thread promptly
        self.collecting = True

    def finish(self) -> tuple[list[tuple[float, tuple[tuple[str, int, str], ...]]], list[dict[str, Any]]]:
        self.collecting = False
        sys.setswitchinterval(self._switch_interval)
        with self.lock:
            samples, waits = list(self.samples), list(self.waits)
            self.samples.clear()
            self.waits.clear()
        return samples, waits

    def record_wait(self, start: float, end: float, kind: str, name: str, caller: str, seconds: float) -> None:
        if not self.collecting:
            return
        with self.lock:
            self.waits.append({"start": start, "end": end, "kind": kind, "name": name,
                               "caller": caller, "ms": seconds * 1000.0})

    def record_tool_self(self, turn_id: str | None, call_id: str, ms: float) -> None:
        with self.lock:
            self.tool_self[(turn_id, call_id)] = ms

    def shutdown(self) -> None:
        self.stop.set()
        self.thread.join(timeout=2)


class LagProbe:
    """Event-loop lateness sampled by a 5 ms task on the Core loop."""

    def __init__(self) -> None:
        self.samples: list[float] = []
        self._stop = threading.Event()
        self._future: Any = None

    async def _run(self) -> None:
        loop = asyncio.get_running_loop()
        while not self._stop.is_set():
            before = loop.time()
            await asyncio.sleep(0.005)
            self.samples.append(max(0.0, (loop.time() - before - 0.005) * 1000.0))

    def start(self, loop: asyncio.AbstractEventLoop) -> None:
        self.samples = []
        self._stop.clear()
        self._future = asyncio.run_coroutine_threadsafe(self._run(), loop)

    def stop(self, loop: asyncio.AbstractEventLoop) -> list[float]:
        self._stop.set()

        async def awake() -> None:
            pass

        with contextlib.suppress(Exception):
            asyncio.run_coroutine_threadsafe(awake(), loop).result(timeout=2)
        if self._future is not None:
            with contextlib.suppress(Exception):
                self._future.result(timeout=2)
        return list(self.samples)


def _is_idle(stack: tuple[tuple[str, int, str], ...]) -> bool:
    if not stack:
        return True
    filename, _, func = stack[0]
    lowered = filename.replace("\\", "/")
    if "asyncio/base_events.py" in lowered and func in ("_run_once", "run_forever", "run_until_complete"):
        return True
    if "asyncio/selectors" in lowered or lowered.endswith("selectors.py"):
        return True
    if "asyncio/events.py" in lowered and func in ("_run", "run"):
        if all("asyncio" in f[0].replace("\\", "/") for f in stack[:4]):
            return True
    if os.path.basename(filename) in ("select.py", "poll.py", "epoll.py", "kqueue.py", "select.c") \
            and func in ("select", "poll", "kevent", "_poll"):
        return True
    return False


def _classify(stack: tuple[tuple[str, int, str], ...]) -> tuple[str, str] | None:
    """(category, site) for one loop-thread sample; None for idle/ignored."""
    if not stack:
        return None
    if stack[0][0] == str(SCRIPT) or os.path.basename(stack[0][0]) == SCRIPT.name:
        return None
    if _is_idle(stack):
        return None
    for i, (filename, line, func) in enumerate(stack):
        if os.path.basename(filename) == "storeio.py" and func == "acquire":
            for j in range(i + 1, len(stack)):
                ffile, fline, ffunc = stack[j]
                base = os.path.basename(ffile)
                if base in ("store.py", "storeio.py"):
                    continue
                if "/asyncio/" in ffile.replace("\\", "/"):
                    continue
                return "lock_wait", rel(ffile, fline, ffunc)
            return "lock_wait", rel(filename, line, func)
    for filename, line, func in stack:
        lowered = filename.replace("\\", "/")
        if "/asyncio/" in lowered or lowered.endswith("asyncio/events.py"):
            continue
        base = os.path.basename(filename)
        if base in ("storeio.py", "reprlib.py", "dataclasses.py"):
            continue
        if "/nexus/mock/" in lowered:
            continue  # the offline provider is harness, not Core
        if base == "functools.py" and "python3." in lowered:
            continue
        if base in ("sockets.py", "threading.py") and func in ("wait", "acquire", "connect"):
            continue
        return "loop", rel(filename, line, func)
    return None


def _window_at(windows: list[dict[str, Any]], timestamp: float) -> dict[str, Any] | None:
    for item in windows:
        if item["start"] <= timestamp <= item["end"]:
            return item
    return None


def attribute_profile(profile: Profile, samples: Any, waits: Any, windows: list[dict[str, Any]],
                      n_steps: int, scenario: str, t0: float, t1: float) -> dict[str, Any]:
    costs: dict[str, float] = defaultdict(float)
    phase_costs: dict[str, dict[str, float]] = defaultdict(lambda: defaultdict(float))
    ordered = sorted(samples, key=lambda item: item[0])
    for i, (timestamp, stack) in enumerate(ordered):
        if timestamp < t0 or timestamp > t1:
            continue
        nxt = ordered[i + 1][0] if i + 1 < len(ordered) else timestamp + 0.001
        weight = max(0.0, min(nxt, t1) - timestamp) * 1000.0
        if weight <= 0:
            continue
        classified = _classify(stack)
        if classified is None:
            continue
        kind, site = classified
        window = _window_at(windows, timestamp)
        if window is None:
            continue
        phase = window["phase"]
        key = f"{kind}:{site}"
        if phase != "tool":
            costs[key] += weight
        phase_costs[phase][key] += weight
    for record in waits:
        mid = (record["start"] + record["end"]) / 2.0
        if mid < t0 or mid > t1:
            continue
        window = _window_at(windows, mid)
        if window is None:
            continue
        phase = window["phase"]
        kind = record["kind"]
        name = record["name"]
        site = record["caller"]
        if kind == "store_write" and name == "steps" and site.startswith("nexus-core/nexus/bus.py"):
            continue
        key = f"{kind}:{site} [{name}]"
        ms = record["ms"]
        if phase != "tool":
            costs[key] += ms
        phase_costs[phase][key] += ms
    ranked = sorted(costs.items(), key=lambda item: -item[1])
    top = [{"cost": key, "ms_per_step": round(value / max(1, n_steps), 2)} for key, value in ranked[:40]]
    phases = {phase: sorted(((key, round(value / max(1, n_steps), 2)) for key, value in values.items()),
                            key=lambda item: -item[1])[:8]
              for phase, values in phase_costs.items()}
    return {"scenario": scenario, "steps": n_steps, "top_costs": top,
            "phase_costs": {phase: [{"cost": key, "ms_per_step": ms} for key, ms in values]
                            for phase, values in phases.items()}}


def install_safety() -> list[tuple[Any, str, Any]]:
    """Disable anything that could reach the network or act on real state; restore later."""
    import nexus.llmhub.catalog as catalog
    from nexus import searchservice
    from nexus.provider_usage import UsageCache
    from nexus.push import PushService

    patches: list[tuple[Any, str, Any]] = []

    def patch(owner: Any, name: str, value: Any) -> None:
        patches.append((owner, name, getattr(owner, name)))
        setattr(owner, name, value)

    async def never(self: Any) -> None:
        await asyncio.Event().wait()

    async def no_download() -> dict[str, Any]:
        raise OSError("step_bench: catalog download disabled")

    patch(UsageCache, "run", never)
    patch(PushService, "_submit", lambda self, notification: None)
    patch(catalog, "_download", no_download)
    patch(searchservice, "startup", lambda: None)
    return patches


def legacy_copilot_uses_responses(model: str | None) -> bool:
    """The pre-47420bb0 predicate: parses the whole 8 MB catalog on every call."""
    if not model:
        return False
    try:
        from nexus.llmhub.catalog import cache_path

        entry = json.loads(cache_path().read_text())["github-copilot"]["models"][model]
        return (entry.get("provider") or {}).get("npm") == "@ai-sdk/openai"
    except (OSError, ValueError, KeyError, TypeError):
        return model.startswith(("gpt-5.", "gpt-6", "grok-", "mai-"))


def install_instrumentation(profile: Profile, *, copilot_routing: bool = False) -> list[tuple[Any, str, Any]]:
    """Monkeypatch measurement hooks; return originals to restore."""
    import nexus.bus as bus_mod
    import nexus.loop as loop_mod
    import nexus.runtime as runtime_mod
    import nexus.storeio as storeio
    from nexus.llmhub import providers as providers_mod

    patches: list[tuple[Any, str, Any]] = []

    def patch(owner: Any, name: str, value: Any) -> None:
        patches.append((owner, name, getattr(owner, name)))
        setattr(owner, name, value)

    original_provider_for = runtime_mod.provider_for

    def counted_provider_for(ref: str) -> Any:
        profile.count_provider()
        if copilot_routing:
            providers_mod.copilot_uses_responses("gpt-6-luna")
        return original_provider_for(ref)

    patch(runtime_mod, "provider_for", counted_provider_for)

    original_getattr = storeio._Calls.__getattr__

    def patched_getattr(self: Any, name: str) -> Any:
        fn = original_getattr(self, name)
        if name.startswith("_"):
            return fn

        async def timed(*args: Any, **kwargs: Any) -> Any:
            start_wall = time.time()
            started = time.perf_counter()
            caller = _caller_site()
            try:
                return await fn(*args, **kwargs)
            finally:
                profile.record_wait(start_wall, time.time(), "store_" + self._kind, name, caller,
                                    time.perf_counter() - started)

        return timed

    patch(storeio._Calls, "__getattr__", patched_getattr)

    original_apublish = bus_mod.Bus.apublish

    async def timed_apublish(self: Any, type_: str, data: Any = None, **kwargs: Any) -> Any:
        start_wall = time.time()
        started = time.perf_counter()
        caller = _caller_site()
        try:
            return await original_apublish(self, type_, data, **kwargs)
        finally:
            profile.record_wait(start_wall, time.time(), "bus_apublish", type_, caller,
                                time.perf_counter() - started)

    patch(bus_mod.Bus, "apublish", timed_apublish)

    original_to_thread = asyncio.to_thread

    async def timed_to_thread(func: Any, /, *args: Any, **kwargs: Any) -> Any:
        start_wall = time.time()
        started = time.perf_counter()
        caller = _caller_site()
        try:
            return await original_to_thread(func, *args, **kwargs)
        finally:
            label = getattr(func, "__qualname__", getattr(func, "__name__", str(func)))
            profile.record_wait(start_wall, time.time(), "to_thread", label, caller,
                                time.perf_counter() - started)

    patch(asyncio, "to_thread", timed_to_thread)

    original_agent_run = loop_mod.Agent._run

    async def timed_agent_run(self: Any, call: Any, args: Any, ctx: Any = None) -> Any:
        started = time.perf_counter()
        try:
            return await original_agent_run(self, call, args, ctx)
        finally:
            profile.record_tool_self(getattr(self, "turn_id", None), call.id,
                                     (time.perf_counter() - started) * 1000.0)

    patch(loop_mod.Agent, "_run", timed_agent_run)
    return patches


def register_scenario(steps_per_turn: int) -> None:
    from nexus.mock import dsl, scenarios

    def step(ctx: dsl.Ctx) -> dsl.Step:
        last_user = -1
        for i, message in enumerate(ctx.messages):
            if message.role == "user":
                last_user = i
        done = sum(1 for message in ctx.messages[last_user + 1:] if message.role == "assistant")
        if done >= steps_per_turn:
            return dsl.say("bench done")
        kind = CALLS[done % len(CALLS)]
        if kind == "read":
            return dsl.calls(dsl.call("read", path="bench_notes.txt"))
        if kind == "grep":
            return dsl.calls(dsl.call("grep", pattern="needle", path="bench_notes.txt"))
        return dsl.calls(dsl.call("bash", command="true"))

    scenario = dsl.Scenario("stepbench", "step benchmark scenario", {"main": [dsl.dyn(step)] * 6000})
    scenarios.CATALOG["stepbench"] = scenario


def read_turn_rows(conn: sqlite3.Connection, turn_id: str) -> dict[str, Any]:
    turn = conn.execute("select * from turn where id = ?", (turn_id,)).fetchone()
    requests = conn.execute(
        "select * from turn_request where turn_id = ? order by step, started, id", (turn_id,)).fetchall()
    tools = conn.execute(
        "select rowid as _rowid, * from turn_tool where turn_id = ? order by started, rowid", (turn_id,)).fetchall()
    return {"turn": dict(turn) if turn else None,
            "requests": [dict(r) for r in requests],
            "tools": [dict(t) for t in tools]}


def summarize_turn(profile: Profile, row: dict[str, Any], done_at: float) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    turn = row["turn"]
    requests = row["requests"]
    tools = row["tools"]
    metrics: dict[str, list[float]] = defaultdict(list)
    windows: list[dict[str, Any]] = []
    turn_id = turn["id"]
    start = turn["started"]
    if requests:
        metrics["turn_start_to_first_request"].append((requests[0]["started"] - start) * 1000.0)
        windows.append({"start": start, "end": requests[0]["started"], "phase": "turn_start",
                        "turn_id": turn_id, "step": 0})
    for index, request in enumerate(requests):
        r_start, r_end = request["started"], request["finished"]
        if r_end is not None:
            windows.append({"start": r_start, "end": r_end, "phase": "request",
                            "turn_id": turn_id, "step": index + 1})
        tool = tools[index] if index < len(tools) else None
        if tool is not None and r_end is not None:
            t_start, t_end = tool["started"], tool["finished"]
            if t_start is not None:
                metrics["request_to_first_tool"].append((t_start - r_end) * 1000.0)
                windows.append({"start": r_end, "end": t_start, "phase": "request_to_tool",
                                "turn_id": turn_id, "step": index + 1})
            if t_start is not None and t_end is not None:
                span = (t_end - t_start) * 1000.0
                metrics["tool_span"].append(span)
                tool_self = profile.tool_self.get((turn_id, tool["call_id"]))
                if tool_self is not None:
                    metrics["tool_self"].append(tool_self)
                    metrics["tool_overhead"].append(span - tool_self)
                windows.append({"start": t_start, "end": t_end, "phase": "tool",
                                "turn_id": turn_id, "step": index + 1})
                if index + 1 < len(requests) and requests[index + 1]["started"] is not None:
                    nxt = requests[index + 1]["started"]
                    metrics["tool_end_to_next_request"].append((nxt - t_end) * 1000.0)
                    windows.append({"start": t_end, "end": nxt, "phase": "tool_to_request",
                                    "turn_id": turn_id, "step": index + 1})
    if requests:
        last_end = requests[-1]["finished"] or turn.get("finished") or done_at
        windows.append({"start": last_end, "end": max(done_at, last_end), "phase": "turn_end",
                        "turn_id": turn_id, "step": len(requests)})
    return metrics, windows


def describe(values: list[float]) -> dict[str, Any]:
    return {"n": len(values), "p50": pct(values, 0.5), "p90": pct(values, 0.9),
            "p99": pct(values, 0.99), "max": round(max(values), 1) if values else 0.0,
            "mean": round(sum(values) / len(values), 1) if values else 0.0}


def run_bench(opts: argparse.Namespace) -> dict[str, Any]:
    source_db = Path(opts.db).expanduser()
    home = Path(opts.home).expanduser()
    real_home = Path.home()
    if home.exists():
        shutil.rmtree(home)
    home.mkdir(parents=True)
    scratch_home = home / "user"
    scratch_home.mkdir()
    workspace = home / "workspace"
    workspace.mkdir()
    (workspace / "bench_notes.txt").write_text(
        "\n".join(f"line {i}: {'needle' if i % 7 == 0 else 'hay'} for 40 lines" for i in range(40)) + "\n")

    os.environ["NEXUS10_HOME"] = str(home)
    os.environ["HOME"] = str(scratch_home)
    os.environ["NEXUS10_DEV"] = "1"

    db_path = home / "nexus.db"
    clone_db(source_db, db_path)
    sanitized = sanitize_clone(db_path)
    cache_src = real_home / ".nexus" / "cache" / "models.dev.json"
    if cache_src.exists():
        (home / "cache").mkdir(exist_ok=True)
        cache_dst = home / "cache" / "models.dev.json"
        try:
            subprocess.run(["cp", "-c", str(cache_src), str(cache_dst)], check=True, capture_output=True)
        except (OSError, subprocess.CalledProcessError):
            shutil.copyfile(cache_src, cache_dst)
        os.utime(cache_dst, None)
    (home / "config.toml").write_text(
        "[automations]\nenabled = false\n\n[sessions]\nauto_archive_idle_seconds = 0\n\n"
        "[manager]\nenabled = false\n\n[pwa]\nenabled = false\n\n[context]\n"
        "handoff_percent = 0\nchild_handoff_tokens = 0\nchild_handoff_percent = 0\n"
    )

    source_conn = sqlite3.connect(f"file:{source_db}?mode=ro", uri=True)
    history_rows = source_conn.execute(
        "select seq, role, parts, created, delivery, origin, notices from message"
        " where session_id = ? order by seq", (HISTORY_SESSION,)).fetchall()
    source_conn.close()
    if not history_rows:
        raise RuntimeError(f"history session {HISTORY_SESSION} has no messages in {source_db}")
    history_bytes = sum(len(row[2] or "") for row in history_rows)

    port = free_port()
    os.environ["NEXUS_PORT"] = str(port)
    register_scenario(opts.steps)

    # Direct cost of the Copilot routing predicate, current (47420bb0) versus pre-commit json.loads.
    from nexus.llmhub import catalog as catalog_mod
    from nexus.llmhub import providers as providers_mod
    cache_path = catalog_mod.cache_path()
    copilot_routing: dict[str, Any] = {"cache_bytes": cache_path.stat().st_size if cache_path.exists() else 0}
    if cache_path.exists():
        catalog_mod._parsed = None
        t = time.perf_counter()
        providers_mod.copilot_uses_responses("gpt-6-luna")
        copilot_routing["current_cold_ms"] = round((time.perf_counter() - t) * 1000.0, 1)
        warm: list[float] = []
        for _ in range(5):
            t = time.perf_counter()
            providers_mod.copilot_uses_responses("gpt-6-luna")
            warm.append((time.perf_counter() - t) * 1000.0)
        copilot_routing["current_warm_ms"] = round(sorted(warm)[2], 2)
        legacy: list[float] = []
        for _ in range(3):
            t = time.perf_counter()
            legacy_copilot_uses_responses("gpt-6-luna")
            legacy.append((time.perf_counter() - t) * 1000.0)
        copilot_routing["legacy_ms"] = round(sorted(legacy)[1], 1)

    import httpx
    import uvicorn
    from nexus.runtime import Runtime
    from nexus.server import build_app, make_runtime
    from nexus.store import new_id

    safety_patches = install_safety()
    if opts.legacy_copilot:
        safety_patches.append((providers_mod, "copilot_uses_responses", providers_mod.copilot_uses_responses))
        providers_mod.copilot_uses_responses = legacy_copilot_uses_responses  # type: ignore[assignment]
    if not opts.maintenance:
        async def no_maintenance(self: Any) -> None:
            return None
        Runtime.start_maintenance = no_maintenance  # type: ignore[method-assign]

    captured: dict[str, Any] = {}

    class Capture:
        def __init__(self, inner: Any) -> None:
            self.inner = inner

        async def __call__(self, scope: Any, receive: Any, send: Any) -> None:
            if "loop" not in captured:
                captured["loop"] = asyncio.get_running_loop()
                captured["ident"] = threading.get_ident()
            await self.inner(scope, receive, send)

    runtime = make_runtime()
    app = build_app(runtime, token=TOKEN, url=f"http://127.0.0.1:{port}")
    profile: Profile | None = None
    patches: list[tuple[Any, str, Any]] = []
    server = uvicorn.Server(uvicorn.Config(Capture(app), host="127.0.0.1", port=port,
                                           log_level="critical", access_log=False,
                                           timeout_graceful_shutdown=2))
    server_thread = threading.Thread(target=server.run, name="step-bench-core", daemon=True)
    server_thread.start()
    base_url = f"http://127.0.0.1:{port}"
    headers = {"authorization": f"Bearer {TOKEN}"}
    main_client = httpx.Client(base_url=base_url, headers=headers, timeout=120)
    probe = LagProbe()
    all_read_conns: list[sqlite3.Connection] = []
    result: dict[str, Any] = {"db": str(source_db), "history_bytes": history_bytes,
                              "history_messages": len(history_rows), "sanitized": sanitized,
                              "turns": opts.turns, "steps_per_turn": opts.steps,
                              "copilot_routing": copilot_routing,
                              "copilot_routing_simulated": bool(opts.copilot_routing),
                              "legacy_copilot_routing": bool(opts.legacy_copilot), "scenarios": {}}
    try:
        deadline = time.time() + 40
        while True:
            try:
                response = main_client.get("/api/info")
                if response.status_code == 200:
                    break
            except httpx.HTTPError:
                pass
            if time.time() > deadline:
                raise TimeoutError("scratch Core did not start")
            time.sleep(0.05)
        loop = captured["loop"]
        profile = Profile(captured["ident"])
        patches = install_instrumentation(profile, copilot_routing=opts.copilot_routing)
        read_local = threading.local()

        def thread_read_conn() -> sqlite3.Connection:
            conn = getattr(read_local, "conn", None)
            if conn is None:
                conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=30)
                conn.row_factory = sqlite3.Row
                read_local.conn = conn
                all_read_conns.append(conn)
            return conn

        read_conn = thread_read_conn()
        if len(runtime.recovered) > 0:
            result["warning"] = f"recovery acted on {len(runtime.recovered)} turns despite sanitizing"

        def create_session(client: httpx.Client) -> str:
            response = client.post("/api/session", json={"directory": str(workspace),
                                                         "model": "mock/stepbench", "permission": "allow"})
            response.raise_for_status()
            return response.json()["id"]

        def fill_history(session_id: str) -> None:
            now = time.time()
            with runtime.store.db:
                runtime.store.db.execute("delete from message where session_id = ?", (session_id,))
                for seq, role, parts, created, delivery, origin, notices in history_rows:
                    runtime.store.db.execute(
                        "insert into message (id, session_id, seq, role, parts, created, event_id,"
                        " delivery, origin, notices) values (?, ?, ?, ?, ?, ?, -1, ?, ?, ?)",
                        (new_id("msg"), session_id, seq, role, parts, created, delivery, origin, notices))
                runtime.store.db.execute("update session set updated = ? where id = ?", (now, session_id))

        def wait_turn(client: httpx.Client, session_id: str, turn_id: str) -> None:
            started = time.time()
            not_seen_since = started
            seen = False
            while True:
                present = session_id in runtime.turns
                if present:
                    seen = True
                if seen and not present:
                    break
                if time.time() - started > 180:
                    raise TimeoutError(f"turn {turn_id} did not finish")
                if not seen and time.time() - not_seen_since > 0.1:
                    row = thread_read_conn().execute("select finished from turn where id = ?", (turn_id,)).fetchone()
                    if row is not None and row[0] is not None:
                        break
                    not_seen_since = time.time()
                time.sleep(0.002)
            row = thread_read_conn().execute("select finished from turn where id = ?", (turn_id,)).fetchone()
            if row is None or row[0] is None:
                raise TimeoutError(f"turn {turn_id} has no finished timestamp")

        def new_turn(client: httpx.Client, session_id: str) -> dict[str, Any]:
            response = client.post(f"/api/session/{session_id}/prompt", json={"text": "bench step"})
            response.raise_for_status()
            turn_id = response.json()["turn_id"]
            wait_turn(client, session_id, turn_id)
            return {"session_id": session_id, "turn_id": turn_id, "done_at": time.time()}

        def run_scenario(name: str, long_history: bool, concurrent: int) -> None:
            assert profile is not None and read_conn is not None
            clients = [main_client if concurrent <= 1 else httpx.Client(base_url=base_url, headers=headers, timeout=120)
                       for _ in range(max(1, concurrent))]
            # Sessions (and their slow first snapshot/search-index work) are prepared before timing.
            session_ids: list[str] = []
            for _ in range(opts.turns):
                session_id = create_session(main_client)
                if long_history:
                    fill_history(session_id)
                session_ids.append(session_id)
            profile.start()
            probe.start(loop)
            cpu0 = time.process_time()
            thread0 = time.thread_time()
            sampler0 = profile.cpu_seconds
            wall0 = time.time()
            turns_data: list[dict[str, Any]] = []
            errors: list[str] = []
            if concurrent <= 1:
                for session_id in session_ids:
                    try:
                        turns_data.append(new_turn(clients[0], session_id))
                    except Exception as exc:  # noqa: BLE001
                        errors.append(f"{type(exc).__name__}: {exc}")
                        break
            else:
                errors_lock = threading.Lock()
                queue = list(session_ids)
                qlock = threading.Lock()

                def worker(client: httpx.Client) -> None:
                    while True:
                        with qlock:
                            if not queue:
                                return
                            session_id = queue.pop(0)
                        try:
                            item = new_turn(client, session_id)
                            with errors_lock:
                                turns_data.append(item)
                        except Exception as exc:  # noqa: BLE001
                            with errors_lock:
                                errors.append(f"{type(exc).__name__}: {exc}")
                            return

                threads = [threading.Thread(target=worker, args=(client,)) for client in clients]
                for thread in threads:
                    thread.start()
                for thread in threads:
                    thread.join()
            lag_samples = probe.stop(loop)
            wall1 = time.time()
            cpu1 = time.process_time()
            thread1 = time.thread_time()
            samples, waits = profile.finish()
            provider_calls = profile.take_provider_calls()
            sampler1 = profile.cpu_seconds
            for client in clients[1:]:
                client.close()
            core_cpu_seconds = max(0.0, (cpu1 - cpu0) - (thread1 - thread0) - (sampler1 - sampler0))
            all_metrics: dict[str, list[float]] = defaultdict(list)
            all_windows: list[dict[str, Any]] = []
            for item in turns_data:
                row = read_turn_rows(read_conn, item["turn_id"])
                if row["turn"] is None:
                    errors.append(f"missing turn row {item['turn_id']}")
                    continue
                metrics, windows = summarize_turn(profile, row, item["done_at"])
                for key, values in metrics.items():
                    all_metrics[key].extend(values)
                for window in windows:
                    window["scenario"] = name
                all_windows.extend(windows)
                item["requests"] = len(row["requests"])
                item["tools"] = len(row["tools"])
            n_steps = sum(item.get("requests", 0) for item in turns_data)
            report = {
                "turns": len(turns_data),
                "model_steps": n_steps,
                "tool_calls": sum(item.get("tools", 0) for item in turns_data),
                "errors": errors,
                "wall_ms": round((wall1 - wall0) * 1000.0, 1),
                "core_cpu_ms_per_step": round(core_cpu_seconds * 1000.0 / max(1, n_steps), 2),
                "core_cpu_ms_total": round(core_cpu_seconds * 1000.0, 1),
                "provider_for_calls": provider_calls,
                "provider_for_calls_per_step": round(provider_calls / max(1, n_steps), 2),
                "metrics_ms": {key: describe(values) for key, values in all_metrics.items()},
                "loop_lag_ms": {
                    "samples": len(lag_samples), "p50": pct(lag_samples, 0.5), "p90": pct(lag_samples, 0.9),
                    "p99": pct(lag_samples, 0.99), "max": round(max(lag_samples), 1) if lag_samples else 0.0,
                },
            }
            report["profile"] = attribute_profile(profile, samples, waits, all_windows, n_steps, name,
                                                   wall0, wall1)
            result["scenarios"][name] = report

        run_scenario("a_new_session", False, 1)
        run_scenario("b_long_history", True, 1)
        run_scenario("c_four_concurrent", False, 4)
    finally:
        for conn in all_read_conns:
            with contextlib.suppress(Exception):
                conn.close()
        main_client.close()
        server.should_exit = True
        server_thread.join(timeout=10)
        if server_thread.is_alive():
            server.force_exit = True
            server_thread.join(timeout=5)
        for owner, name, original in reversed(patches):
            setattr(owner, name, original)
        for owner, name, original in reversed(safety_patches):
            setattr(owner, name, original)
        if profile is not None:
            profile.shutdown()
        with contextlib.suppress(Exception):
            runtime.store.close()
        if not opts.keep:
            shutil.rmtree(home, ignore_errors=True)
    return result


def render(result: dict[str, Any]) -> str:
    lines = [
        "step_bench: N turns x ~20 quick tools (read, grep, bash true) on a cloned database",
        f"db {result['db']}; history {result['history_messages']} messages /"
        f" {result['history_bytes'] / 2**20:.1f} MiB; clone sanitize {result['sanitized']}",
    ]
    if "warning" in result:
        lines.append("WARNING: " + result["warning"])
    cr = result.get("copilot_routing") or {}
    if cr:
        lines.append(
            f"copilot routing predicate: legacy {cr.get('legacy_ms')} ms/call,"
            f" current warm {cr.get('current_warm_ms')} ms, current cold {cr.get('current_cold_ms')} ms"
            f" (catalog {cr.get('cache_bytes', 0) / 2**20:.1f} MiB)")
    labels = [
        ("request_to_first_tool", "request end -> first tool"),
        ("tool_end_to_next_request", "last tool end -> next request"),
        ("turn_start_to_first_request", "turn start -> first request"),
        ("tool_overhead", "tool overhead beyond tool itself"),
        ("tool_self", "tool itself"),
    ]
    for name, report in result["scenarios"].items():
        lines.append("")
        lines.append(f"== {name}: {report['turns']} turns, {report['model_steps']} model steps,"
                     f" {report['tool_calls']} tools, wall {report['wall_ms']:.0f} ms,"
                     f" Core CPU {report['core_cpu_ms_per_step']:.2f} ms/step"
                     f" ({report['core_cpu_ms_total']:.0f} ms total)")
        if report["errors"]:
            lines.append("  errors: " + "; ".join(report["errors"]))
        lines.append(f"  {'metric (ms)':<34} {'n':>5} {'p50':>8} {'p90':>8} {'p99':>8} {'max':>8}")
        for key, label in labels:
            data = report["metrics_ms"].get(key)
            if not data:
                continue
            lines.append(f"  {label:<34} {data['n']:>5} {data['p50']:>8} {data['p90']:>8}"
                         f" {data['p99']:>8} {data['max']:>8}")
        lag = report["loop_lag_ms"]
        lines.append(f"  loop lateness (5 ms probe, {lag['samples']} samples):"
                     f" p50 {lag['p50']} p90 {lag['p90']} p99 {lag['p99']} max {lag['max']} ms")
        lines.append("  top Core costs per step (excludes tool-phase samples; sampled loop + awaited waits):")
        lines.append(f"    {'ms/step':>8}  cost")
        for item in report["profile"]["top_costs"][:10]:
            lines.append(f"    {item['ms_per_step']:>8.2f}  {item['cost']}")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Measure Core per-model-step overhead and event-loop profile.")
    parser.add_argument("--db", default="/tmp/nxverify/nexus.db", help="source database clone (never modified)")
    parser.add_argument("--home", default="/tmp/nxverify/profile-home", help="scratch NEXUS10_HOME (removed at end)")
    parser.add_argument("--turns", type=int, default=4, help="turns per scenario")
    parser.add_argument("--steps", type=int, default=20, help="tool calls per turn")
    parser.add_argument("--maintenance", action="store_true", help="keep retention/auto-archive/automations running")
    parser.add_argument("--copilot-routing", action="store_true",
                        help="simulate Copilot routing predicate at each provider_for call on the loop")
    parser.add_argument("--legacy-copilot", action="store_true",
                        help="use the pre-47420bb0 predicate (json.loads of the whole catalog per call)")
    parser.add_argument("--keep", action="store_true", help="keep the scratch home after the run")
    parser.add_argument("--json", action="store_true", help="print the report as JSON")
    args = parser.parse_args(argv)
    if not Path(args.db).exists():
        print(f"database not found: {args.db}", file=sys.stderr)
        return 2
    result = run_bench(args)
    print(json.dumps(result, indent=2) if args.json else render(result))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
