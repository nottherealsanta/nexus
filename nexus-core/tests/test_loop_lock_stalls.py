"""Plan 71: the loop lock-wait detector and the writer-lock-free steering enumeration."""
import asyncio
import logging
import threading
import time

import pytest

from nexus import storeio
from nexus.inputs import Inputs
from nexus.llmhub.types import Done, PartDone, Text
from nexus.store import Store

LOGGER = "nexus.storeio"


def hold_in_thread(lock: threading.RLock, seconds: float) -> threading.Thread:
    held = threading.Event()

    def run() -> None:
        with lock:
            held.set()
            time.sleep(seconds)

    thread = threading.Thread(target=run, name="test-holder")
    thread.start()
    assert held.wait(5)
    return thread


@pytest.fixture
def store(tmp_path):
    store = Store(tmp_path / "nexus.db")
    yield store
    store.close()


def test_warns_when_loop_waits_for_the_writer_lock(store, caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    holder = hold_in_thread(store._lock, 0.3)

    async def go() -> None:
        store.db.execute("select 1")

    asyncio.run(go())
    holder.join()
    records = [r for r in caplog.records if r.name == LOGGER]
    assert len(records) == 1
    message = records[0].getMessage()
    assert "event loop waited" in message and "test_loop_lock_stalls.py" in message
    assert "test-holder" in message


def test_no_warning_off_loop_or_under_threshold(store, caplog, monkeypatch):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    holder = hold_in_thread(store._lock, 0.2)
    store.db.execute("select 1")  # not on a loop: waits silently
    holder.join()

    monkeypatch.setattr(storeio, "LOOP_LOCK_WAIT_WARN", 5.0)
    holder = hold_in_thread(store._lock, 0.1)

    async def go() -> None:
        store.db.execute("select 1")

    asyncio.run(go())
    holder.join()
    store.db.execute("select 1")
    assert not [r for r in caplog.records if r.name == LOGGER]


def test_steering_enumeration_does_not_wait_for_the_writer(store):
    Inputs(store)
    store.db.execute("pragma foreign_keys = off")
    with store.db:
        for n, mode in enumerate(["steer", "queue", "steer"]):
            store.db.execute(
                "insert into pending_input (id,session_id,mode,parts,created,position,state)"
                " values (?,?,?,?,?,?,'pending')", (f"i{n}", "s1", mode, "[]", float(n), n))
    holder = hold_in_thread(store._lock, 1.0)

    async def go() -> list:
        start = time.perf_counter()
        rows = store.pending_steers("s1")
        assert time.perf_counter() - start < 0.5
        return rows

    rows = asyncio.run(go())
    holder.join()
    assert [iid for iid, _ in rows] == ["i0", "i2"]


def seed_inputs(store):
    store.db.execute("pragma foreign_keys = off")
    with store.db:
        for n, (sid, mode) in enumerate([("s1", "steer"), ("s1", "queue"), ("s2", "queue")]):
            store.db.execute(
                "insert into pending_input (id,session_id,mode,parts,created,position,state)"
                " values (?,?,?,?,?,?,'pending')", (f"i{n}", sid, mode, "[]", float(n), n))
        store.db.execute("insert into input_hold values ('s2')")


def test_input_reads_do_not_wait_for_the_writer(store):
    inputs = Inputs(store)
    seed_inputs(store)
    expected_all = inputs.list()
    holder = hold_in_thread(store._lock, 1.5)

    async def go():
        start = time.perf_counter()
        out = (inputs.list_read(), inputs.list_read("s1", "steer"), inputs.has_pending("s1", "steer"),
               inputs.has_pending("s3"), inputs.queued("s1"), inputs.queued("s2"))
        assert time.perf_counter() - start < 0.5
        return out

    everything, steers, has, none, queued, held_queue = asyncio.run(go())
    holder.join()
    assert everything == expected_all
    assert [i["id"] for i in steers] == ["i0"]
    assert has and not none
    assert [i["id"] for i in queued] == ["i1"] and held_queue == []


def test_input_list_shape_and_held_flag(store):
    inputs = Inputs(store)
    seed_inputs(store)
    items = inputs.list()
    assert [i["id"] for i in items] == ["i0", "i1", "i2"]
    assert [i["held"] for i in items] == [False, False, True]
    assert set(items[0]) == {"id", "session_id", "mode", "parts", "created", "position", "state", "held"}
    assert items[2] == inputs.get("s2", "i2")


def test_input_queued_on_the_loop_is_seen_by_a_contended_read(store):
    """The turn-end queue pick reads on a side reader while the writer is busy; loop-side adds are already committed."""
    inputs = Inputs(store)
    store.db.execute("pragma foreign_keys = off")

    async def go():
        item = inputs.add("s1", "queue", [{"type": "text", "text": "late"}])
        inputs.hold("s1", True)
        inputs.hold("s1", False)
        holder = hold_in_thread(store._lock, 0.5)
        return item, inputs.queued("s1"), holder

    item, queued, holder = asyncio.run(go())
    holder.join()
    assert [i["id"] for i in queued] == [item["id"]]


def _runtime_with_turn(store, tmp_path):
    from nexus.bus import Bus
    from nexus.runtime import Runtime

    runtime = Runtime(store, Bus())
    runtime.bus.attach(store)
    project, _ = store.project_for_path(str(tmp_path))
    session = store.create_session(project, title="stall", agent="build", model="")
    turn = store.start_turn(session.id)
    store.finish_turn(turn["id"], "completed")
    return runtime, session.id, turn["id"]


def test_turn_summary_publish_does_not_wait_on_the_loop(store, tmp_path):
    runtime, session_id, turn_id = _runtime_with_turn(store, tmp_path)
    holder = hold_in_thread(store._lock, 0.35)

    async def go():
        task = asyncio.create_task(runtime.publish_turn_summary(session_id, turn_id))
        started = time.perf_counter()
        await asyncio.sleep(0.05)
        assert time.perf_counter() - started < 0.2
        assert not task.done()
        await task
        return time.perf_counter() - started

    elapsed = asyncio.run(go())
    holder.join()
    assert elapsed >= 0.25
    assert any(e["type"] == "turn.summary" for e in store.events(session_id))


def test_job_finished_publish_does_not_wait_on_the_loop(store, tmp_path):
    from nexus.bash_jobs import Job

    runtime, session_id, _ = _runtime_with_turn(store, tmp_path)
    runtime.turns[session_id] = object()  # an active turn: the notice goes to its inbox without a write
    job = Job("job_1", session_id, session_id, "true", str(tmp_path), None, time.time(),
              finished=time.time(), exit_code=0)
    holder = hold_in_thread(store._lock, 0.35)

    async def go():
        task = asyncio.create_task(runtime._job_finished(job))
        started = time.perf_counter()
        await asyncio.sleep(0.05)
        assert time.perf_counter() - started < 0.2
        assert not task.done()
        await task
        return time.perf_counter() - started

    elapsed = asyncio.run(go())
    holder.join()
    assert elapsed >= 0.25
    assert any(e["type"] == "bash.finished" for e in store.events(session_id))
    assert len(runtime.inboxes[session_id]) == 1


def test_set_wal_truncate_does_not_wait_for_the_writer(store):
    holder = hold_in_thread(store._lock, 0.35)

    async def go():
        started = time.perf_counter()
        store.set_wal_truncate(10_000)
        elapsed = time.perf_counter() - started
        await asyncio.sleep(0.05)
        return elapsed

    elapsed = asyncio.run(go())
    holder.join()
    assert elapsed < 0.1
    assert store._threads.checkpointer.truncate_above == 10_000


def test_usage_refresh_write_does_not_wait_on_the_loop(tmp_path, monkeypatch):
    from nexus import provider_usage

    store = Store(tmp_path / "usage.db")
    try:
        async def fetch():
            return {"fetched": 123, "providers": []}

        monkeypatch.setattr(provider_usage, "providers_usage", fetch)
        cache = provider_usage.UsageCache(store, lambda: 10)
        holder = hold_in_thread(store._lock, 0.35)

        async def go():
            task = asyncio.create_task(cache.refresh())
            started = time.perf_counter()
            await asyncio.sleep(0.05)
            assert time.perf_counter() - started < 0.2
            assert not task.done()
            await task
            return time.perf_counter() - started

        elapsed = asyncio.run(go())
        holder.join()
        assert elapsed >= 0.25
        assert cache.snapshot()["fetched"] == 123
    finally:
        store.close()


def test_config_watcher_project_paths_does_not_wait_for_the_writer(store, tmp_path):
    from nexus.bus import Bus
    from nexus.runtime import Runtime
    from nexus.server import project_paths

    project, _ = store.project_for_path(str(tmp_path))
    runtime = Runtime(store, Bus())
    holder = hold_in_thread(store._lock, 0.35)

    async def go():
        started = time.perf_counter()
        paths = await project_paths(runtime)
        elapsed = time.perf_counter() - started
        await asyncio.sleep(0.05)
        return paths, elapsed

    paths, elapsed = asyncio.run(go())
    holder.join()
    assert paths == [project.path]
    assert elapsed < 0.1


class _TurnProvider:
    name = "scripted"

    async def stream(self, req):
        yield PartDone(Text("ok"))
        yield Done("end_turn")


def _turn_runtime(store, tmp_path, monkeypatch):
    from conftest import remembering

    from nexus.server import make_runtime

    monkeypatch.setattr("nexus.runtime.provider_for", lambda ref: (_TurnProvider(), ref.partition("/")[2]))
    runtime = make_runtime(remembering(store, "scripted/m"))
    workspace = tmp_path / "proj"
    workspace.mkdir(exist_ok=True)
    project = runtime.open_project(str(workspace))
    session = runtime.create_session(project, title=None, model=None, permission=None)
    return runtime, session


async def test_double_interrupt_during_summary_publish_still_ends_idle(store, tmp_path, monkeypatch):
    runtime, session = _turn_runtime(store, tmp_path, monkeypatch)
    started, release = asyncio.Event(), asyncio.Event()
    original = runtime.publish_turn_summary

    async def paused(session_id, turn_id, **kwargs):
        started.set()
        await release.wait()
        await original(session_id, turn_id, **kwargs)

    monkeypatch.setattr(runtime, "publish_turn_summary", paused)
    runtime.prompt(session.id, "hello")
    turn_task = runtime.turns[session.id]
    await asyncio.wait_for(started.wait(), timeout=3)
    holder = hold_in_thread(store._lock, 1.0)
    release.set()
    await asyncio.sleep(0.05)
    first = asyncio.create_task(runtime.interrupt(session.id))
    await asyncio.sleep(0.05)
    second = asyncio.create_task(runtime.interrupt(session.id))
    while holder.is_alive() or not first.done() or not second.done():
        await asyncio.sleep(0.05)
    await first
    await second
    assert turn_task.done()
    assert session.id not in runtime.turns
    assert not runtime._session_busy(runtime.session(session.id))
    runtime.prompt(session.id, "again")
    next_task = runtime.turns[session.id]
    await asyncio.wait_for(next_task, timeout=3)
    assert session.id not in runtime.turns


async def test_summary_failure_still_ends_idle(store, tmp_path, monkeypatch):
    runtime, session = _turn_runtime(store, tmp_path, monkeypatch)

    async def fail(*args, **kwargs):
        raise RuntimeError("summary failed")

    monkeypatch.setattr(runtime, "publish_turn_summary", fail)
    runtime.prompt(session.id, "hello")
    task = runtime.turns[session.id]
    await asyncio.wait_for(task, timeout=3)
    assert session.id not in runtime.turns
    assert not runtime._session_busy(runtime.session(session.id))
    statuses = [e for e in store.events(session.id, limit=200) if e["type"] == "session.status"]
    assert statuses and statuses[-1]["data"]["status"] == "idle"


async def test_killing_job_under_lock_keeps_finish_event_and_notice(store, tmp_path):
    runtime, session_id, _ = _runtime_with_turn(store, tmp_path)
    runtime.turns[session_id] = object()
    job = await runtime.jobs.start(session_id=session_id, root=session_id, command="sleep 30",
                                   directory=tmp_path, timeout=None, on_finish=runtime._job_finished)
    holder = hold_in_thread(store._lock, 1.6)
    started = time.perf_counter()
    await runtime.jobs.kill(job.id)
    assert time.perf_counter() - started >= 0.9
    # A process slow to exit under load makes kill wait past the lock; the finish may then be done already.
    assert runtime.jobs.finish_tasks or not holder.is_alive()
    while holder.is_alive():
        await asyncio.sleep(0.05)
    if runtime.jobs.finish_tasks:
        await asyncio.gather(*list(runtime.jobs.finish_tasks), return_exceptions=True)
    assert not runtime.jobs.finish_tasks
    events = [e for e in store.events(session_id, limit=500) if e["type"] == "bash.finished"]
    assert len(events) == 1 and events[0]["data"]["id"] == job.id
    assert len(runtime.inboxes[session_id]) == 1
    runtime.turns.pop(session_id, None)
    await runtime.jobs.shutdown()


def test_async_functions_do_not_publish_durably_on_the_loop():
    """A durable publish inside an async function must go through the writer thread (`apublish`)."""
    import ast
    from pathlib import Path

    root = Path(__file__).resolve().parents[1] / "nexus"
    found = []
    for name in ("runtime.py", "server.py"):
        path = root / name
        tree = ast.parse(path.read_text())

        def visit(node, stack, in_lambda=False):
            if isinstance(node, ast.Lambda):
                in_lambda = True
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                stack = stack + [node]
            if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and node.func.attr == "publish" and not in_lambda):
                asyncs = [f for f in stack if isinstance(f, ast.AsyncFunctionDef)]
                if asyncs:
                    syncs = [f for f in stack[stack.index(asyncs[-1]) + 1:] if isinstance(f, ast.FunctionDef)]
                    durable = not any(k.arg == "durable" and isinstance(k.value, ast.Constant) and k.value.value is False
                                      for k in node.keywords)
                    # Events that report current state stay synchronous: queued on the writer they could commit
                    # after a later synchronous publish of the same state.
                    first = node.args[0].value if node.args and isinstance(node.args[0], ast.Constant) else ""
                    state = first.startswith(("session.status", "session.updated", "input.", "permission.",
                                              "question.")) or first == "provider.login"
                    if durable and not syncs and not state:
                        found.append(f"{name}:{node.lineno}")
            for child in ast.iter_child_nodes(node):
                visit(child, stack, in_lambda)

        visit(tree, [])
    assert not found, f"loop-side durable bus.publish calls: {found}"


async def test_create_session_ready_does_not_wait_on_the_loop(store, tmp_path, monkeypatch):
    runtime, first = _turn_runtime(store, tmp_path, monkeypatch)
    project = runtime.project(first.project_id)
    holder = hold_in_thread(store._lock, 0.6)
    task = asyncio.create_task(runtime.create_session_ready(project, title=None, model=None, permission=None))
    started = time.perf_counter()
    await asyncio.sleep(0.2)
    assert time.perf_counter() - started < 0.45
    assert not task.done()
    session = await task
    holder.join()
    assert any(e["type"] == "session.created" for e in store.events(session.id))


async def test_file_watch_events_do_not_wait_on_the_loop(store, tmp_path):
    from nexus.bus import Bus
    from nexus.file_watch import FileWatches

    bus = Bus()
    bus.attach(store)
    watches = FileWatches(bus.apublish)
    holder = hold_in_thread(store._lock, 0.6)
    task = asyncio.create_task(watches._event(("p", str(tmp_path)), "git.changed"))
    started = time.perf_counter()
    await asyncio.sleep(0.2)
    assert time.perf_counter() - started < 0.45
    assert not task.done()
    await task
    holder.join()
