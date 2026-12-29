import os
from pathlib import Path

import pytest

_REAL_HOME = Path.home().resolve()


@pytest.fixture(autouse=True)
def _isolated_home(tmp_path_factory, monkeypatch):
    """Tests never see or write the developer's real home or Nexus state."""
    home = tmp_path_factory.mktemp("home")
    monkeypatch.setenv("HOME", str(home))
    nexus_home = home / "nexus10"
    nexus_home.mkdir(mode=0o700)
    monkeypatch.setenv("NEXUS10_HOME", str(nexus_home))
    resolved = Path.home().resolve()
    assert resolved != _REAL_HOME and _REAL_HOME not in resolved.parents, (
        f"test resolved the real home {_REAL_HOME}; HOME must stay isolated"
    )
    scratch = Path(os.environ["NEXUS10_HOME"]).resolve()
    assert scratch != _REAL_HOME / ".nexus" and _REAL_HOME not in scratch.parents, (
        f"test resolved the real Nexus home {_REAL_HOME / '.nexus'}; NEXUS10_HOME must stay a scratch path"
    )


@pytest.fixture(autouse=True)
def _no_background_requests(monkeypatch):
    """Titles and automatic handoffs would consume a scripted provider's replies; their own tests turn them on."""
    from nexus.runtime import Runtime

    monkeypatch.setattr(Runtime, "background_requests", False)


@pytest.fixture(autouse=True)
def _no_search_container_start(monkeypatch):
    """Lifespan tests never start a real SearXNG container; startup-specific tests replace this themselves."""
    from nexus import searchservice

    monkeypatch.setattr(searchservice, "startup", lambda: None)


@pytest.fixture(autouse=True)
def _no_catalog_download(monkeypatch):
    """Catalog lookups can use a test's cache, but the offline suite never reaches models.dev."""
    from nexus.llmhub import catalog

    async def offline():
        raise OSError("catalog downloads are disabled in offline tests")

    monkeypatch.setattr(catalog, "_download", offline)


def remembering(store, model):
    """A store whose last selected model is `model`, so a new root session starts with it."""
    store.set_preference("model.last", model)
    return store


# --- Event-loop stall watchdog (plan 50, design rule R1) -------------------------------------------------------
#
# Anything that runs on an asyncio loop without yielding for STALL_MS or more fails the test that did it. Every
# unit of loop work is one `Handle._run` (a task step, a callback), so timing that call finds exactly what
# `nexus.perf` finds in the daemon (a late-waking loop), with no sampling gap and for loops in any thread.
#
#   NEXUS_TEST_STALL_MS=250    set the limit (default `nexus.perf.STALL_MS`, 100; x1.5-2.5 under xdist); 0 turns it off
#   NEXUS_TEST_STALL_REPORT=1  never fail; print every stall at the end of the run (to survey a suite)
#   @pytest.mark.blocks_loop("why")   this test blocks the loop on purpose (or the code under test still does,
#                                     tracked in plan 50, archived in git history); the reason is required
#
# Wall time is measured, so a machine under heavy load can inflate a step; the limit leaves headroom for that.
# Garbage-collection time inside a step is shown but not counted against the limit (see `_timed_run`). A step that
# runs past half the limit has its stack sampled, so a stall names the code that was blocking.
import asyncio.events as _events
import os as _os
import threading as _threading
import time as _time

from nexus.perf import STALL_MS as _DEFAULT_STALL_MS

# Under xdist, N workers share the CPUs, so a step's wall time stretches while another worker runs a subprocess or a
# heavy test (a ~100 ms child wait became 250 ms of wall at -n 8). The default limit therefore scales with the worker
# count (x1.5 at 2 workers up to x2.5 from 4), unless NEXUS_TEST_STALL_MS sets it explicitly; the serial limit is unchanged. Under xdist a stall also needs
# real CPU in the step (or a very long wall time), because starvation inflates only wall time.
_WORKERS = int(_os.environ.get("PYTEST_XDIST_WORKER_COUNT") or 1)
_STALL_SCALE = 1.0 if _WORKERS <= 1 else min(2.5, 1 + 0.5 * (_WORKERS - 1))
_STALL_MS = float(_os.environ.get("NEXUS_TEST_STALL_MS") or _DEFAULT_STALL_MS * _STALL_SCALE)
_REPORT = bool(_os.environ.get("NEXUS_TEST_STALL_REPORT"))
_stalls: list[tuple[float, float, str]] = []
_all_stalls: list[tuple[str, float, float, str]] = []
_stalls_lock = _threading.Lock()

# A stalled step's sampled stack says what was running (a callback repr like `task_wakeup` alone says nothing);
# only the latest sample is kept per running step.
_running: dict[int, list] = {}  # thread id -> [start, sampled stack or None, gc ms, gc start, gc cpu ms, gc cpu start]


def _gc_timer(phase: str, info: dict) -> None:
    slot = _running.get(_threading.get_ident())
    if slot is None:
        return
    if phase == "start":
        slot[3] = _time.perf_counter()
        slot[5] = _time.thread_time()
    elif slot[3] is not None:
        slot[2] += (_time.perf_counter() - slot[3]) * 1000
        slot[4] += (_time.thread_time() - slot[5]) * 1000
        slot[3] = None
        slot[5] = None


def _sample_stacks() -> None:
    import sys
    import traceback

    while True:
        _time.sleep(_STALL_MS / 4000)
        now = _time.perf_counter()
        frames = None
        for tid, slot in list(_running.items()):
            if now - slot[0] < _STALL_MS / 2000:
                continue
            frames = frames or sys._current_frames()
            frame = frames.get(tid)
            if frame is not None:
                slot[1] = traceback.extract_stack(frame)


def _format_stack(stack) -> str:
    keep = [f for f in stack if "/asyncio/" not in f.filename and "/_pytest/" not in f.filename
            and "/pluggy/" not in f.filename and "conftest.py" not in f.filename]
    return "".join(f"      {f.filename.rsplit('/site-packages/', 1)[-1]}:{f.lineno} {f.name}\n" for f in keep[-12:])


if _STALL_MS > 0:
    _original_run = _events.Handle._run

    def _timed_run(self):
        tid = _threading.get_ident()
        outer = _running.get(tid)
        slot = [_time.perf_counter(), None, 0.0, None, 0.0, None]
        _running[tid] = slot
        wall, cpu = slot[0], _time.thread_time()
        try:
            return _original_run(self)
        finally:
            if outer is None:
                _running.pop(tid, None)
            else:
                _running[tid] = outer
            took = (_time.perf_counter() - wall) * 1000
            used = (_time.thread_time() - cpu) * 1000
            # A full collection scans the whole test process's heap (1,700+ tests' worth), so its pause depends on
            # where in the run a step lands, not on the code under test; only the step's own time counts.
            own_took = max(0.0, took - slot[2])
            own_cpu = max(0.0, used - slot[4])
            if own_took >= _STALL_MS:
                what = repr(self._callback)[:240]
                if slot[2] >= 1:
                    what += f" (garbage collection: {slot[2]:.0f} ms)"
                if slot[1] is not None:
                    what += "\n    sampled while blocked:\n" + _format_stack(slot[1]).rstrip()
                with _stalls_lock:
                    _stalls.append((own_took, own_cpu, what))

    _events.Handle._run = _timed_run
    import gc as _gc

    _gc.callbacks.append(_gc_timer)
    _threading.Thread(target=_sample_stacks, name="loop-stall-sampler", daemon=True).start()


def pytest_configure(config):
    config.addinivalue_line("markers", "slow(reason): a test that is run but takes seconds; it is scheduled first so parallel runs finish sooner")
    config.addinivalue_line(
        "markers", "blocks_loop(reason): the test (or code it exercises) blocks the event loop for the stall limit; a reason is required")


def pytest_collection_modifyitems(items):
    # Manager tests seed and read the SQLite store synchronously on the loop. With B's store threading merged,
    # 12 of 245 still stall >= 100 ms (seeding and teardown in test_manager_store/stage/redteam/live/context/
    # authority/attention, 11-17); drop this once those tests seed off the loop.
    # Under xdist, tests are handed out in collection order: start the known-slow ones first so none is left to
    # run alone at the end.
    items.sort(key=lambda item: item.get_closest_marker("slow") is None)
    for item in items:
        if item.path.name.startswith("test_manager_"):
            item.add_marker(pytest.mark.blocks_loop("Manager tests: synchronous SQLite seeding and store work on the loop; workstream B (store threading) owns the fix"))


@pytest.fixture(autouse=True)
def _loop_stall_watchdog(request):
    marker = request.node.get_closest_marker("blocks_loop")
    if marker is not None and not (marker.args or marker.kwargs.get("reason")):
        pytest.fail("blocks_loop needs a reason: @pytest.mark.blocks_loop('why')")
    with _stalls_lock:
        _stalls.clear()
    yield
    with _stalls_lock:
        found = list(_stalls)
        _stalls.clear()
    if _WORKERS > 1:
        # A starved worker (descheduled by its siblings) shows a long wall time with little CPU. Keep a stall when the
        # step really computed (>= 40% of the limit in CPU) or blocked far past the limit (5x the serial limit).
        found = [s for s in found if s[1] >= _STALL_MS * 0.4 or s[0] >= _DEFAULT_STALL_MS * 5]
    if not found or _STALL_MS <= 0:
        return
    _all_stalls.extend((request.node.nodeid, *s) for s in found)
    if marker is not None or _REPORT:
        return
    lines = "\n".join(f"  {took:.0f} ms wall, {cpu:.0f} ms cpu: {what}" for took, cpu, what in found)
    pytest.fail(
        f"the event loop was blocked >= {_STALL_MS:.0f} ms (plan 50 R1): move the work off the loop "
        f"(asyncio.to_thread), or mark a deliberate case with @pytest.mark.blocks_loop('reason')\n{lines}",
        pytrace=False)


def pytest_terminal_summary(terminalreporter):
    if _REPORT and _all_stalls:
        terminalreporter.section(f"event-loop stalls >= {_STALL_MS:.0f} ms")
        for node, took, cpu, what in sorted(_all_stalls, key=lambda s: -s[1]):
            terminalreporter.write_line(f"{took:7.0f} ms wall {cpu:7.0f} cpu  {node}  {what}")
