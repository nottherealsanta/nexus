"""Storage threading (plan 50, phase 1a): the event loop never waits for SQLite.

A slow read or write is held in the store while other requests are served, a large read does not stall the loop,
a caller that writes then reads sees its write, and a write queued on the writer thread survives a cancelled
caller. See docs/daemon.md § Storage threading.
"""
from __future__ import annotations

import asyncio
import sqlite3
import threading
import time

import httpx
import pytest
from conftest import remembering

from nexus import jsonenc
from nexus import store as store_module
from nexus.llmhub.types import Message, Text
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    store = Store(tmp_path / "nexus.db")
    rt = make_runtime(remembering(store, "scripted/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    project = rt.open_project(str(workspace))
    session = rt.create_session(project, title="t", model=None, permission=None, agent="build")
    yield rt, store, client, session
    store.close()


def user(text: str) -> Message:
    return Message("user", (Text(text),))


async def timed(client, path: str) -> float:
    started = time.perf_counter()
    response = await client.get(path)
    assert response.status_code == 200, response.text
    return time.perf_counter() - started


SLOW = 0.8


async def test_pending_inputs_read_off_loop(env, monkeypatch):
    rt, _, client, session = env
    original = rt.inputs.list
    entered = threading.Event()
    threads = []

    def slow(*args, **kwargs):
        threads.append(threading.get_ident())
        entered.set()
        time.sleep(SLOW)
        return original(*args, **kwargs)

    monkeypatch.setattr(rt.inputs, "list", slow)
    request = asyncio.create_task(client.get(f"/api/session/{session.id}/input"))
    assert await asyncio.to_thread(entered.wait, 2)
    assert await timed(client, "/api/info") < SLOW / 2
    response = await request
    assert response.json() == {"inputs": [], "held": False}
    assert threads and threads[0] != threading.get_ident()


async def test_a_slow_read_does_not_hold_other_requests(env, monkeypatch):
    _, store, client, session = env
    store.append_message(session.id, user("hello"))
    original = Store.messages_page

    def slow(self, *args, **kwargs):
        time.sleep(SLOW)  # a slow query inside the store
        return original(self, *args, **kwargs)

    monkeypatch.setattr(store_module.Store, "messages_page", slow)
    slow_request = asyncio.create_task(client.get(f"/api/session/{session.id}/message?limit=10"))
    await asyncio.sleep(0.1)  # the read is now in progress on a reader thread
    assert not slow_request.done()
    assert await timed(client, "/api/info") < SLOW / 2
    assert await timed(client, "/api/bash") < SLOW / 2
    assert await timed(client, f"/api/session/{session.id}") < SLOW / 2  # sessions list shape, also a read
    response = await slow_request
    assert response.status_code == 200 and len(response.json()["messages"]) == 1


async def test_a_slow_write_does_not_hold_other_requests(env):
    _rt, store, client, session = env
    store.append_message(session.id, user("hello"))
    def hold_the_write_lock(s):
        with s.db:  # the writer thread is inside a transaction for a while
            s.db.execute("insert into preference (name, value) values ('probe', '1')")
            time.sleep(SLOW)

    slow_write = asyncio.create_task(store.w.run(hold_the_write_lock))
    await asyncio.sleep(0.1)  # the writer thread holds the write connection
    assert not slow_write.done()
    assert await timed(client, "/api/info") < SLOW / 2
    assert await timed(client, "/api/bash") < SLOW / 2
    assert await timed(client, f"/api/session/{session.id}/message?limit=10") < SLOW / 2  # reads use the pool
    assert await timed(client, "/api/session") < SLOW / 2
    assert await timed(client, f"/api/session/{session.id}/turn") < SLOW / 2
    assert await timed(client, f"/api/snapshot?session={session.id}") < SLOW / 2
    await slow_write
    assert store.preference("probe") == "1"


async def test_large_reads_and_encodes_run_off_the_loop(env, monkeypatch):
    _rt, store, client, session = env
    big = "x" * 4000
    # Seeded on the writer thread: 3,000 appends in one loop step would be the stall, not the reads under test.
    await store.w.run(lambda s: [s.append_message(session.id, user(f"{n} {big}")) for n in range(3000)])
    loop_thread = threading.get_ident()
    reading, encoding = [], []
    messages, messages_page, snapshot, dumps = Store.messages, Store.messages_page, Store.state_snapshot, jsonenc.dumps

    def read_messages(*args, **kwargs):
        reading.append(threading.get_ident())
        return messages(*args, **kwargs)

    def read_page(*args, **kwargs):
        reading.append(threading.get_ident())
        return messages_page(*args, **kwargs)

    def read_snapshot(*args, **kwargs):
        reading.append(threading.get_ident())
        return snapshot(*args, **kwargs)

    def encode(value):
        body = dumps(value)
        if len(body) > 1_000_000:
            encoding.append(threading.get_ident())
        return body

    monkeypatch.setattr(Store, "messages", read_messages)
    monkeypatch.setattr(Store, "messages_page", read_page)
    monkeypatch.setattr(Store, "state_snapshot", read_snapshot)
    monkeypatch.setattr(jsonenc, "dumps", encode)
    for path in (f"/api/session/{session.id}/message",  # all 3000, ~12 MB
                 f"/api/session/{session.id}/message?limit=500",
                 f"/api/snapshot?session={session.id}&message_limit=1000"):
        reading.clear()
        encoding.clear()
        response = await client.get(path)
        assert response.status_code == 200 and len(response.content) > 1_000_000
        assert reading and loop_thread not in reading
        assert encoding and loop_thread not in encoding


async def test_writing_then_reading_sees_the_write(env):
    _rt, store, _client, session = env
    for n in range(30):
        await store.w.append_message(session.id, user(f"m{n}"))
        page = await store.r.messages_page(session.id, limit=100)
        assert len(page["messages"]) == n + 1
        assert page["messages"][-1]["parts"][0]["text"] == f"m{n}"
    await store.w.set_preference("x", "y")
    assert await store.r.preference("x") == "y"


async def test_a_unit_run_on_the_writer_is_one_transaction(env):
    _rt, store, _client, _session = env

    def two_writes_then_fail(s):
        with s.db:
            s.db.execute("insert into preference (name, value) values ('a', '1')")
            s.db.execute("insert into preference (name, value) values ('b', '2')")
            raise RuntimeError("boom")

    with pytest.raises(RuntimeError):
        await store.w.run(two_writes_then_fail)
    assert store.preference("a") is None and store.preference("b") is None


async def test_readers_are_read_only_and_one_snapshot(env):
    _rt, store, _client, session = env
    with pytest.raises(sqlite3.OperationalError):
        await store.r.run(lambda s: s.db.execute("delete from session"))
    with pytest.raises(AttributeError):
        await store.r.append_message(session.id, user("no"))  # not a read method

    def twice(s):
        first = s.db.execute("select count(*) from message").fetchone()[0]
        time.sleep(0.2)  # a write commits while this read is open
        return first, s.db.execute("select count(*) from message").fetchone()[0]

    read = asyncio.create_task(store.r.run(twice))
    await asyncio.sleep(0.05)
    await store.w.append_message(session.id, user("during"))
    first, second = await read
    assert first == second  # one snapshot for the whole call


async def test_a_cancelled_caller_does_not_drop_its_queued_write(env):
    _rt, store, _client, _session = env
    gate = asyncio.Event()
    blocker = asyncio.create_task(store.w.run(lambda s: time.sleep(0.3)))
    await asyncio.sleep(0.05)
    write = asyncio.create_task(store.w.set_preference("queued", "yes"))
    await asyncio.sleep(0.05)
    write.cancel()  # the caller goes away while its write is still queued behind the blocker
    await blocker
    gate.set()
    await asyncio.sleep(0.3)
    assert store.preference("queued") == "yes"


async def test_apublish_is_durable_on_return_and_delivered_in_id_order(env):
    rt, store, _client, session = env
    subscription = rt.bus.open()
    seen = []

    async def consume():
        while (event := await subscription.get()) is not None:
            if event["type"] == "probe":
                seen.append(event)
                if len(seen) == 60:
                    return

    consumer = asyncio.create_task(consume())

    async def writer(base):
        for n in range(20):
            event = await rt.bus.apublish("probe", {"n": base + n}, session_id=session.id)
            assert store.replay(event["id"] - 1, event["id"], 1)[0]["id"] == event["id"]  # durable on return

    async def sync_publisher():
        for n in range(20):
            rt.bus.publish("probe", {"n": 1000 + n}, session_id=session.id)
            await asyncio.sleep(0)

    await asyncio.gather(writer(0), writer(100), sync_publisher())
    await asyncio.wait_for(consumer, 5)
    ids = [e["id"] for e in seen]
    assert ids == sorted(ids) and len(set(ids)) == 60
    stored = [e["data"]["n"] for e in store.events(session.id, types=["probe"])]
    assert stored == [e["data"]["n"] for e in seen]  # delivery order is log order
    subscription.close()


async def test_retention_pass_runs_off_the_loop(env):
    rt, _store, _client, _session = env
    summary = await rt.retention.run_once_async()
    assert "events" in summary and rt.retention.last_summary is summary


async def test_a_read_route_that_writes_falls_back_to_the_loop(env):
    """A stored snapshot rebuilt for an old session is a write; the reader refuses it and the loop redoes the call."""
    _rt, store, client, session = env
    store.db.execute("delete from session_snapshot where session_id = ?", (session.id,))
    store.db.commit()
    assert store.snapshot(session.id) is None
    for _ in range(2):  # the reader connection is still usable after the refused write
        response = await client.get(f"/api/session/{session.id}")
        assert response.status_code == 200, response.text
        assert response.json()["id"] == session.id
    assert store.snapshot(session.id) is not None  # the loop wrote the rebuilt snapshot
    assert (await client.get(f"/api/session/{session.id}/message?limit=5")).status_code == 200


async def test_a_refused_write_on_a_reader_rolls_back_cleanly(env):
    _rt, store, _client, session = env

    def bad(s: Store):
        s.db.execute("insert into project(id, name, path) values ('x','x','/x')")

    with pytest.raises(sqlite3.OperationalError, match="readonly"):
        await store.r.run(bad)
    assert await store.r.run(lambda s: s.session(session.id).id) == session.id


def test_commits_never_checkpoint_and_the_checkpointer_thread_does(tmp_path):
    store = Store(tmp_path / "nexus.db")
    assert store.db.execute("pragma wal_autocheckpoint").fetchone()[0] == 0
    store.db.execute("create table filler (x blob)")
    with store.db:
        for _ in range(64):
            store.db.execute("insert into filler values (randomblob(65536))")  # ~1000 pages: SQLite's own threshold
    db = tmp_path / "nexus.db"
    before = db.stat().st_size
    deadline = time.monotonic() + 5
    while db.stat().st_size <= before + 4_000_000 and time.monotonic() < deadline:
        time.sleep(0.05)
    assert db.stat().st_size > before + 4_000_000  # the pages reached the main file without a commit checkpointing
    store.close()
    assert not store._threads.checkpointer._thread.is_alive()


@pytest.fixture
def scripted(tmp_path, monkeypatch):
    from test_archive import Scripted

    from nexus import runtime as runtime_module

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    store = Store(tmp_path / "nexus.db")
    rt = make_runtime(remembering(store, "scripted/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    yield rt, client, provider, workspace
    store.close()


async def test_a_turn_commits_its_events_and_messages_off_the_loop(scripted, monkeypatch):
    """Plan 50 R1: a turn's per-event writes and durable publishes run on the writer thread."""
    from test_archive import _create, _idle

    from nexus.llmhub.types import ToolCall

    rt, client, provider, workspace = scripted
    (workspace / "a.txt").write_text("hello\n")
    provider.replies = [[ToolCall("r1", "read", '{"path": "a.txt"}')], [Text("done")]]
    session = await _create(client, workspace)
    loop_thread = threading.get_ident()
    threads: dict[str, set[int]] = {}
    append_event, save_assistant = Store.append_event, Store.save_assistant_message

    def recording_append(self, event):
        threads.setdefault(event["type"], set()).add(threading.get_ident())
        return append_event(self, event)

    def recording_save(self, *args, **kwargs):
        threads.setdefault("save_assistant_message", set()).add(threading.get_ident())
        return save_assistant(self, *args, **kwargs)

    monkeypatch.setattr(Store, "append_event", recording_append)
    monkeypatch.setattr(Store, "save_assistant_message", recording_save)
    response = await client.post(f"/api/session/{session['id']}/prompt", json={"text": "read it"})
    assert response.status_code == 202, response.text
    await _idle(rt, session["id"])
    for name in ("message.added", "save_assistant_message", "tool_start", "tool_end"):
        assert threads.get(name), f"{name} was not recorded: {sorted(threads)}"
        assert loop_thread not in threads[name], name
    assert [p.text for m in rt.store.messages(session["id"]) for p in m.message.parts
            if isinstance(p, Text)][-1] == "done"


async def test_an_interrupt_during_an_events_bookkeeping_waits_for_it(scripted, monkeypatch):
    """The interrupt lands between events: the assistant message saved on the writer is announced before the error."""
    from test_archive import _create, _idle

    rt, client, provider, workspace = scripted
    provider.replies = [[Text("an answer")]]
    session = await _create(client, workspace)
    entered = threading.Event()
    save_assistant = Store.save_assistant_message

    def slow_save(self, *args, **kwargs):
        entered.set()
        time.sleep(0.4)  # the writer thread is still saving when the interrupt arrives
        return save_assistant(self, *args, **kwargs)

    monkeypatch.setattr(Store, "save_assistant_message", slow_save)
    response = await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    assert response.status_code == 202, response.text
    deadline = time.monotonic() + 5
    while not entered.is_set() and time.monotonic() < deadline:
        await asyncio.sleep(0.01)
    assert entered.is_set()
    assert await rt.interrupt(session["id"])
    await _idle(rt, session["id"])
    events = rt.store.events(session["id"], limit=5000)
    added = [e for e in events if e["type"] == "message.added" and e["data"]["role"] == "assistant"]
    errors = [e for e in events if e["type"] == "session.error"]
    assert added and errors and added[-1]["id"] < errors[-1]["id"]
    turn = rt.store.db.execute("select status from turn where session_id = ?", (session["id"],)).fetchone()
    assert turn["status"] == "interrupted"
    open_requests = rt.store.db.execute(
        "select count(*) from turn_request where session_id = ? and finished is null", (session["id"],)).fetchone()[0]
    assert open_requests == 0


async def test_apublish_compresses_wire_bodies_once_and_outside_the_bus_lock(env, monkeypatch):
    from nexus import payloads

    rt, store, _client, session = env
    request = {"model": "m", "input": [{"role": "user", "content": "x" * 50_000}, {"role": "user", "content": "y"}]}
    compressed: list[bool] = []
    threads = []
    loop_thread = threading.get_ident()
    encode_body = payloads.encode_body

    def recording_encode(raw):
        compressed.append(rt.bus._lock.locked())
        threads.append(threading.get_ident())
        return encode_body(raw)

    monkeypatch.setattr(payloads, "encode_body", recording_encode)
    first = await rt.bus.apublish("wire_request", request, session_id=session.id)
    assert compressed and not any(compressed)  # every component was compressed before the bus lock was taken
    assert loop_thread not in threads
    compressed.clear()
    second = await rt.bus.apublish("wire_request", request | {"model": "n"}, session_id=session.id)
    assert len(compressed) == 1  # only the new manifest: the stored history items are not compressed again
    stored = {e["id"]: e for e in store.events(session.id, types=["wire_request"])}
    assert stored[first["id"]]["data"] == request
    assert stored[second["id"]]["data"] == request | {"model": "n"}


async def test_context_body_and_draft_estimates_run_off_the_loop(scripted, monkeypatch):
    from test_archive import _create

    rt, client, provider, workspace = scripted
    session = await _create(client, workspace)
    loop_thread = threading.get_ident()
    threads = []
    body = provider.body

    def recording_body(request):
        threads.append(threading.get_ident())
        return body(request)

    monkeypatch.setattr(provider, "body", recording_body)
    response = await client.get(f"/api/session/{session['id']}/context?summary=1")
    assert response.status_code == 200, response.text
    project = rt.project(session["project_id"])
    await rt.draft_context(project, model="scripted/m")
    assert len(threads) == 2 and loop_thread not in threads
    threads.clear()
    rt.store.db.execute("delete from session_snapshot where session_id = ?", (session["id"],))
    rt.store.db.commit()
    response = await client.get(f"/api/session/{session['id']}/context?summary=1")
    assert response.status_code == 200, response.text
    assert threads and loop_thread not in threads


async def test_summary_context_skips_the_body_and_matches_the_full_budget(scripted, monkeypatch):
    from test_archive import _create

    rt, client, provider, workspace = scripted
    session = await _create(client, workspace)
    sid = session["id"]
    keys = ("used", "window", "exact", "context_complete")
    calls = []
    body = provider.body
    monkeypatch.setattr(provider, "body", lambda request: calls.append(1) or body(request))
    for measured in (None, 4321):  # estimated, then measured by the newest request
        monkeypatch.setattr(rt, "measured_input", lambda *_a, _m=measured: _m)
        calls.clear()
        quick = await rt.context_usage(sid, summary=True)
        built = len(calls)
        full = await rt.context_usage(sid)
        assert {k: quick[k] for k in keys if k in quick} == {k: full[k] for k in keys if k in full}
        assert (built == 0) == (measured is not None)


async def test_large_wire_compression_does_not_block_loop_publishers(env, monkeypatch):
    from nexus import payloads

    rt, _store, client, session = env
    entered = threading.Event()
    released = threading.Event()
    original = payloads.encode_body

    def slow(raw):
        entered.set()
        assert released.wait(5)
        return original(raw)

    monkeypatch.setattr(payloads, "encode_body", slow)
    publish = asyncio.create_task(rt.bus.apublish("wire_response", {"body": "large"}, session_id=session.id))
    try:
        deadline = time.monotonic() + 5
        while not entered.is_set() and time.monotonic() < deadline:
            await asyncio.sleep(0.01)
        assert entered.is_set() and not publish.done()
        rt.bus.publish("text_delta", {"text": "live"}, session_id=session.id, durable=False)
        assert await timed(client, "/api/bash") < 0.5
    finally:
        released.set()
        await publish


async def test_selected_steers_are_reserved_until_delivery(env):
    from nexus.inputs import InputBusy

    rt, store, _client, session = env
    item = rt.inputs.add(session.id, "steer", [{"type": "text", "text": "selected"}])
    turn_id = store.start_turn(session.id)["id"]
    rt.inputs.claim_many(session.id, [item["id"]], turn_id)
    with pytest.raises(InputBusy):
        rt.inputs.update(session.id, item["id"], parts=[{"type": "text", "text": "changed"}])
    with pytest.raises(InputBusy):
        rt.inputs.remove(session.id, item["id"])
    stored = await store.w.run(lambda _store: rt.inputs.deliver_many(session.id, [item["id"]], turn_id))
    assert stored.message.parts[0].text == "selected"


async def test_child_creation_probes_connected_providers_off_the_loop(scripted, monkeypatch):
    from test_archive import _create

    from nexus import runtime as runtime_module

    rt, client, _provider, workspace = scripted
    root = await _create(client, workspace)
    threads = []
    loop_thread = threading.get_ident()

    def connected():
        threads.append(threading.get_ident())
        return ["scripted"]

    monkeypatch.setattr(runtime_module, "connected", connected)
    await rt.create_session_ready(rt.project(root["project_id"]), parent=rt.session(root["id"]),
                                  title="child", model=None, permission="allow", agent="scout")
    assert threads and loop_thread not in threads


async def test_reads_on_the_loop_do_not_wait_for_the_writer(env):
    _rt, store, _client, session = env
    entered = threading.Event()

    def hold_the_write_lock(s):
        with s.db:  # the writer thread is inside a transaction for a while
            s.db.execute("insert into preference (name, value) values ('probe', '1')")
            entered.set()
            time.sleep(SLOW)

    slow_write = asyncio.create_task(store.w.run(hold_the_write_lock))
    while not entered.is_set():
        await asyncio.sleep(0.01)
    started = time.perf_counter()
    assert store.preference("probe") is None  # the last commit: the writer's transaction is still open
    assert store.session(session.id).id == session.id
    assert [p.id for p in store.projects()]
    assert time.perf_counter() - started < SLOW / 4
    assert not slow_write.done()
    await slow_write
    assert store.preference("probe") == "1"


async def test_a_read_inside_this_threads_transaction_sees_its_own_writes(env):
    _rt, store, _client, _session = env
    with store.db:
        store.db.execute("insert into preference (name, value) values ('own', '1')")
        assert store.preference("own") == "1"
    assert store.preference("own") == "1"


async def test_a_writer_unit_holds_the_lock_and_steps_do_not(env):
    _rt, store, _client, _session = env
    assert await store.w.run(lambda s: s._lock._is_owned())
    assert not await store.w.steps(lambda s: s._lock._is_owned())
