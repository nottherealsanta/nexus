"""Project and session deletion delete heavy rows in bounded writer jobs, off the event loop (plan 22.1)."""
from __future__ import annotations

import asyncio
import hashlib
import threading
import time
from types import SimpleNamespace

import pytest
from conftest import remembering

from nexus.runtime import Conflict
from nexus.server import make_runtime
from nexus.store import Store

BODY_TABLES = ("event", "message", "turn", "turn_request", "turn_attempt", "turn_tool", "search_index",
               "search_final_answer", "prompt_history", "artifact", "session_snapshot")


@pytest.fixture
def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    store = Store(tmp_path / "nexus.db")
    rt = make_runtime(remembering(store, "scripted/m"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    project = rt.open_project(str(workspace))
    yield SimpleNamespace(rt=rt, store=store, project=project, workspace=workspace, tmp_path=tmp_path)
    store.close()


def _seed_history(s, session_id, tag, *, events=0, messages=0, turns=0, searches=0, prompts=0, artifacts=0,
                  snapshot=False, body_sha=None):
    with s.db:
        s.db.executemany(
            "insert into event(session_id, seq, time, type, data, payload_bytes, stored_bytes, payload_state, body_sha)"
            " values (?, ?, ?, 'probe', '{}', 10, 4, 'full', ?)",
            ((session_id, i, float(i), body_sha) for i in range(events)))
        s.db.executemany(
            "insert into message(id, session_id, seq, role, parts, created) values (?, ?, ?, 'user', '[]', ?)",
            ((f"{tag}_m{i}", session_id, i, float(i)) for i in range(messages)))
        for i in range(turns):
            s.db.execute("insert into turn(id, session_id, status, started) values (?, ?, 'done', ?)",
                         (f"{tag}_t{i}", session_id, float(i)))
            for j in range(2):
                s.db.execute(
                    "insert into turn_request(id, turn_id, session_id, step, status, started)"
                    " values (?, ?, ?, ?, 'done', ?)",
                    (f"{tag}_r{i}_{j}", f"{tag}_t{i}", session_id, j, float(i)))
                for k in range(2):
                    s.db.execute(
                        "insert into turn_attempt(id, turn_id, request_id, session_id, attempt, status)"
                        " values (?, ?, ?, ?, ?, 'done')",
                        (f"{tag}_a{i}_{j}_{k}", f"{tag}_t{i}", f"{tag}_r{i}_{j}", session_id, k))
                s.db.execute(
                    "insert into turn_tool(turn_id, session_id, call_id, name, state)"
                    " values (?, ?, ?, 'read', 'done')",
                    (f"{tag}_t{i}", session_id, f"c{i}_{j}"))
        for i in range(searches):
            s._insert_search_index(session_id, "user", f"words {tag} {i} alpha", f"{tag}_m{i}")
        s.db.executemany(
            "insert into search_final_answer(message_id, session_id) values (?, ?)",
            ((f"{tag}_fa{i}", session_id) for i in range(searches)))
        s.db.executemany(
            "insert into prompt_history(session_id, text, created) values (?, ?, ?)",
            ((session_id, f"{tag} prompt {i}", float(i)) for i in range(prompts)))
        s.db.executemany(
            "insert into artifact(id, session_id, sha, mime, name, bytes, source, created)"
            " values (?, ?, ?, 'text/plain', 'a', 1, 'test', ?)",
            ((f"{tag}_art{i}", session_id, hashlib.sha256(f"{tag}_{i}".encode()).hexdigest(), float(i))
             for i in range(artifacts)))
        if snapshot:
            s.db.execute(
                "insert into session_snapshot(session_id, data, created, version) values (?, '{}', 1.0, 1)"
                " on conflict(session_id) do update set data = excluded.data", (session_id,))


def _session_tables(s):
    tables = []
    for row in s.db.execute("select name from sqlite_master where type = 'table'"):
        name = row["name"]
        if name.startswith("sqlite_"):
            continue
        if any(col["name"] == "session_id" for col in s.db.execute(f'pragma table_info("{name}")')):
            tables.append(name)
    return sorted(tables)


def _counts_for(s, ids):
    marks = ",".join("?" * len(ids))
    return {table: s.db.execute(f'select count(*) from "{table}" where session_id in ({marks})',
                                list(ids)).fetchone()[0]
            for table in _session_tables(s)}


def _metrics(s):
    return dict(s.db.execute("select * from storage_metrics where id = 1").fetchone())


def _expected_metrics(s):
    events = s.db.execute(
        "select count(*),"
        " coalesce(sum(case when payload_state = 'full' then max(payload_bytes, 0) else 0 end), 0),"
        " coalesce(sum(case when payload_state = 'expired' then max(payload_bytes, 0) else 0 end), 0),"
        " coalesce(sum(case when payload_state = 'full' and type in"
        "   ('wire_request', 'wire_response', 'wire_event') then max(payload_bytes, 0) else 0 end), 0),"
        " coalesce(sum(max(stored_bytes, 0)), 0),"
        " coalesce(sum(case when payload_bytes < 0 then 1 else 0 end), 0) from event").fetchone()
    bodies = s.db.execute(
        "select count(*), coalesce(sum(stored_bytes), 0) from event_body").fetchone()
    return (*events, *bodies)


async def test_project_delete_batches_off_loop_and_another_session_writes_during_it(env, monkeypatch):
    rt, store = env.rt, env.store
    root = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    child = rt.create_session(env.project, title="child", model=None, permission=None, agent="build", parent=root)
    other_dir = env.tmp_path / "other"
    other_dir.mkdir()
    other_project = rt.open_project(str(other_dir))
    other = rt.create_session(other_project, title="other", model=None, permission=None, agent="build")
    await store.w.run(lambda s: (
        _seed_history(s, root.id, "root", events=18000, messages=1500, turns=150, searches=700,
                      prompts=100, artifacts=50),
        _seed_history(s, child.id, "child", events=2000, messages=200, turns=20, searches=100,
                      prompts=10, artifacts=5, snapshot=True),
        _seed_history(s, other.id, "other")))

    loop = asyncio.get_running_loop()
    first_batch = asyncio.Event()
    batches: list[tuple[int, float]] = []
    original = store.delete_session_rows

    def tracked(ids, limit):
        started = time.perf_counter()
        result = original(ids, limit)
        batches.append((threading.get_ident(), time.perf_counter() - started))
        if len(batches) == 1:
            loop.call_soon_threadsafe(first_batch.set)
        return result

    monkeypatch.setattr(store, "delete_session_rows", tracked)
    max_late = 0.0
    stop = asyncio.Event()

    async def heartbeat():
        nonlocal max_late
        period = 0.005
        next_at = time.perf_counter() + period
        while not stop.is_set():
            await asyncio.sleep(max(0, next_at - time.perf_counter()))
            now = time.perf_counter()
            max_late = max(max_late, max(0.0, now - next_at))
            next_at += period

    async def publish_during_delete():
        await first_batch.wait()
        event = await rt.bus.apublish("probe", {"during": "project delete"}, session_id=other.id)
        return event, delete_task.done()

    delete_task = asyncio.create_task(rt.delete_project(env.project.id))
    publish_task = asyncio.create_task(publish_during_delete())
    ticker = asyncio.create_task(heartbeat())
    event, finished_early = await publish_task
    assert not finished_early, "the other session's event committed after the deletion had already finished"
    await delete_task
    stop.set()
    await ticker

    assert event["id"] is not None
    assert [e["data"] for e in store.events(other.id, types=["probe"])] == [{"during": "project delete"}]
    assert max_late < 0.1
    loop_thread = threading.get_ident()
    assert len(batches) > 1 and all(tid != loop_thread for tid, _ in batches)
    assert store.project(env.project.id) is None
    assert store.session(root.id) is None and store.session(child.id) is None
    assert all(count == 0 for count in _counts_for(store, [root.id, child.id]).values())
    assert not rt.closing_sessions and not rt.closing_projects


async def test_session_delete_with_descendants_batches_off_loop_and_another_session_writes_during_it(env, monkeypatch):
    rt, store = env.rt, env.store
    root = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    child = rt.create_session(env.project, title="child", model=None, permission=None, agent="build", parent=root)
    grandchild = rt.create_session(env.project, title="grandchild", model=None, permission=None, agent="build",
                                   parent=child)
    other_dir = env.tmp_path / "other"
    other_dir.mkdir()
    other_project = rt.open_project(str(other_dir))
    other = rt.create_session(other_project, title="other", model=None, permission=None, agent="build")
    await store.w.run(lambda s: (
        _seed_history(s, root.id, "root", events=15000, messages=1000, turns=100, searches=500, prompts=50,
                      artifacts=30),
        _seed_history(s, child.id, "child", events=3000, messages=300, turns=30, searches=100, prompts=10,
                      artifacts=5, snapshot=True),
        _seed_history(s, grandchild.id, "grand", events=2000, messages=200, turns=20, searches=100, prompts=10,
                      artifacts=5),
        _seed_history(s, other.id, "other")))

    loop = asyncio.get_running_loop()
    first_batch = asyncio.Event()
    batches: list[int] = []
    original = store.delete_session_rows

    def tracked(ids, limit):
        result = original(ids, limit)
        batches.append(threading.get_ident())
        if len(batches) == 1:
            loop.call_soon_threadsafe(first_batch.set)
        return result

    monkeypatch.setattr(store, "delete_session_rows", tracked)
    max_late = 0.0
    stop = asyncio.Event()

    async def heartbeat():
        nonlocal max_late
        period = 0.005
        next_at = time.perf_counter() + period
        while not stop.is_set():
            await asyncio.sleep(max(0, next_at - time.perf_counter()))
            now = time.perf_counter()
            max_late = max(max_late, max(0.0, now - next_at))
            next_at += period

    async def publish_during_delete():
        await first_batch.wait()
        event = await rt.bus.apublish("probe", {"during": "session delete"}, session_id=other.id)
        return event, delete_task.done()

    delete_task = asyncio.create_task(rt.delete_session(root.id))
    publish_task = asyncio.create_task(publish_during_delete())
    ticker = asyncio.create_task(heartbeat())
    event, finished_early = await publish_task
    assert not finished_early
    await delete_task
    stop.set()
    await ticker

    assert event["id"] is not None
    assert [e["data"] for e in store.events(other.id, types=["probe"])] == [{"during": "session delete"}]
    assert max_late < 0.1
    assert len(batches) > 1 and all(tid != threading.get_ident() for tid in batches)
    deleted = [root.id, child.id, grandchild.id]
    assert all(store.session(sid) is None for sid in deleted)
    assert store.session(other.id) is not None
    assert all(count == 0 for count in _counts_for(store, deleted).values())
    assert not rt.closing_sessions and not rt.closing_projects


async def test_pending_inputs_refuse_before_any_delete_and_creating_in_a_closing_project_conflicts(env, monkeypatch):
    rt, store = env.rt, env.store
    root = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    child = rt.create_session(env.project, title="child", model=None, permission=None, agent="build", parent=root)
    await store.w.run(lambda s: (
        _seed_history(s, root.id, "root", events=1000, messages=100),
        _seed_history(s, child.id, "child", events=1000, messages=100)))

    item = rt.inputs.add(child.id, "queue", [{"type": "text", "text": "later"}])
    before = _counts_for(store, [root.id, child.id])
    assert before["event"] >= 2000 and before["message"] == 200
    with pytest.raises(Conflict) as project_conflict:
        await rt.delete_project(env.project.id)
    assert "pending inputs" in str(project_conflict.value)
    with pytest.raises(Conflict) as session_conflict:
        await rt.delete_session(root.id)
    assert "pending inputs" in str(session_conflict.value)
    assert _counts_for(store, [root.id, child.id]) == before
    assert not rt.closing_sessions and not rt.closing_projects
    rt.inputs.remove(child.id, item["id"])

    loop = asyncio.get_running_loop()
    first_batch = asyncio.Event()
    original = store.delete_session_rows

    def tracked(ids, limit):
        if not first_batch.is_set():
            loop.call_soon_threadsafe(first_batch.set)
        return original(ids, limit)

    monkeypatch.setattr(store, "delete_session_rows", tracked)
    delete_task = asyncio.create_task(rt.delete_project(env.project.id))
    await first_batch.wait()
    assert env.project.id in rt.closing_projects and root.id in rt.closing_sessions
    with pytest.raises(Conflict) as closing:
        rt.create_session(env.project, title="late", model=None, permission=None, agent="build")
    assert str(closing.value) == "project is being deleted"
    await delete_task
    assert not rt.closing_sessions and not rt.closing_projects
    assert store.project(env.project.id) is None


async def test_after_deletion_no_rows_remain_and_metrics_and_body_refcounts_are_correct(env):
    rt, store = env.rt, env.store
    root = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    child = rt.create_session(env.project, title="child", model=None, permission=None, agent="build", parent=root)
    other_dir = env.tmp_path / "other"
    other_dir.mkdir()
    other_project = rt.open_project(str(other_dir))
    other = rt.create_session(other_project, title="other", model=None, permission=None, agent="build")

    def seed(s):
        with s.db:
            s.db.executemany(
                "insert into event_body(sha, encoding, body, raw_bytes, stored_bytes, refs, created)"
                " values (?, 'identity', ?, ?, ?, 0, 1.0)",
                (("shared", b"shared", 6, 40), ("only", b"only", 4, 25)))
            _seed_history(s, root.id, "root", events=5, messages=4, turns=2, searches=4, prompts=3, artifacts=2,
                          body_sha="shared")
            _seed_history(s, root.id, "root_only", events=7, body_sha="only")
            _seed_history(s, child.id, "child", events=3, messages=2, turns=1, searches=2, prompts=1, artifacts=1,
                          snapshot=True, body_sha="shared")
            _seed_history(s, other.id, "other", events=2, messages=1, turns=1, searches=1, prompts=1,
                          body_sha="shared")
        assert s.db.execute("select refs from event_body where sha = 'shared'").fetchone()[0] == 10

    await store.w.run(seed)
    await rt.delete_project(env.project.id)

    assert all(count == 0 for count in _counts_for(store, [root.id, child.id]).values())
    assert store.session(other.id) is not None and store.session(other.id).project_id == other_project.id
    metrics = _metrics(store)
    assert (metrics["event_count"], metrics["payload_bytes"], metrics["expired_bytes"], metrics["wire_bytes"],
            metrics["event_stored_bytes"], metrics["pending_events"], metrics["body_count"],
            metrics["body_bytes"]) == _expected_metrics(store)
    assert metrics["body_count"] == 1 and metrics["body_bytes"] == 40
    rows = {r["sha"]: r["refs"] for r in store.db.execute("select sha, refs from event_body")}
    assert rows == {"shared": 2}

    # The same for delete_session with descendants, leaving an unrelated session in the same project.
    project2_dir = env.tmp_path / "proj2"
    project2_dir.mkdir()
    project2 = rt.open_project(str(project2_dir))
    root2 = rt.create_session(project2, title="root2", model=None, permission=None, agent="build")
    child2 = rt.create_session(project2, title="child2", model=None, permission=None, agent="build", parent=root2)
    keeper = rt.create_session(project2, title="keeper", model=None, permission=None, agent="build")

    def seed2(s):
        with s.db:
            s.db.executemany(
                "insert into event_body(sha, encoding, body, raw_bytes, stored_bytes, refs, created)"
                " values (?, 'identity', ?, ?, ?, 0, 1.0)",
                (("shared2", b"shared2", 7, 30), ("only2", b"only2", 5, 20)))
            _seed_history(s, root2.id, "r2", events=4, messages=3, turns=1, searches=3, prompts=2, artifacts=1,
                          body_sha="shared2")
            _seed_history(s, root2.id, "r2only", events=6, body_sha="only2")
            _seed_history(s, child2.id, "c2", events=2, messages=1, searches=1, prompts=1, artifacts=1,
                          snapshot=True, body_sha="shared2")
            _seed_history(s, keeper.id, "keep", events=3, messages=1, searches=1, prompts=1, body_sha="shared2")

    await store.w.run(seed2)
    await rt.delete_session(root2.id)
    assert all(count == 0 for count in _counts_for(store, [root2.id, child2.id]).values())
    assert store.session(keeper.id) is not None
    metrics = _metrics(store)
    assert (metrics["event_count"], metrics["payload_bytes"], metrics["expired_bytes"], metrics["wire_bytes"],
            metrics["event_stored_bytes"], metrics["pending_events"], metrics["body_count"],
            metrics["body_bytes"]) == _expected_metrics(store)
    assert (metrics["body_count"], metrics["body_bytes"]) == (2, 70)
    rows = {r["sha"]: r["refs"] for r in store.db.execute("select sha, refs from event_body")}
    assert rows == {"shared": 2, "shared2": 3}


async def test_cancelling_a_delete_part_way_finishes_it_before_releasing_closing_sets(env, monkeypatch):
    rt, store = env.rt, env.store
    root = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    await store.w.run(lambda s: _seed_history(s, root.id, "root", events=12000, messages=500))
    loop = asyncio.get_running_loop()
    first_batch = asyncio.Event()
    original = store.delete_session_rows

    def tracked(ids, limit):
        result = original(ids, limit)
        if not first_batch.is_set():
            loop.call_soon_threadsafe(first_batch.set)
        return result

    monkeypatch.setattr(store, "delete_session_rows", tracked)
    task = asyncio.create_task(rt.delete_project(env.project.id))
    await first_batch.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert store.project(env.project.id) is None and store.session(root.id) is None
    assert not rt.closing_sessions and not rt.closing_projects
    assert all(count == 0 for count in _counts_for(store, [root.id]).values())


async def test_a_crash_part_way_leaves_the_project_and_session_listed_and_deletable_again(env, monkeypatch):
    rt, store = env.rt, env.store
    monkeypatch.setattr("nexus.runtime.DELETE_BUDGET_MS", 5.0)
    root = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    child = rt.create_session(env.project, title="child", model=None, permission=None, agent="build", parent=root)
    await store.w.run(lambda s: (
        _seed_history(s, root.id, "root", events=2500, messages=100),
        _seed_history(s, child.id, "child", events=500, messages=50)))

    calls = 0
    original = store.delete_session_rows

    def flaky(ids, limit):
        nonlocal calls
        calls += 1
        if calls == 2:
            raise RuntimeError("crash mid-delete")
        return original(ids, limit)

    monkeypatch.setattr(store, "delete_session_rows", flaky)
    with pytest.raises(RuntimeError, match="crash mid-delete"):
        await rt.delete_project(env.project.id)
    assert calls == 2
    assert store.project(env.project.id) is not None
    assert store.session(root.id) is not None and store.session(child.id) is not None
    assert not rt.closing_sessions and not rt.closing_projects
    assert any(count > 0 for count in _counts_for(store, [root.id, child.id]).values())

    monkeypatch.setattr(store, "delete_session_rows", original)
    await rt.delete_project(env.project.id)
    assert store.project(env.project.id) is None
    assert all(count == 0 for count in _counts_for(store, [root.id, child.id]).values())
    assert not rt.closing_sessions and not rt.closing_projects

    # The same retry for a session deletion.
    project2_dir = env.tmp_path / "proj2"
    project2_dir.mkdir()
    project2 = rt.open_project(str(project2_dir))
    root2 = rt.create_session(project2, title="root2", model=None, permission=None, agent="build")
    child2 = rt.create_session(project2, title="child2", model=None, permission=None, agent="build", parent=root2)
    await store.w.run(lambda s: (
        _seed_history(s, root2.id, "r2", events=1500, messages=50),
        _seed_history(s, child2.id, "c2", events=500, messages=50)))
    calls = 0

    def flaky_session(ids, limit):
        nonlocal calls
        calls += 1
        if calls == 2:
            raise RuntimeError("crash mid-delete")
        return original(ids, limit)

    monkeypatch.setattr(store, "delete_session_rows", flaky_session)
    with pytest.raises(RuntimeError, match="crash mid-delete"):
        await rt.delete_session(root2.id)
    assert store.session(root2.id) is not None and store.session(child2.id) is not None
    assert not rt.closing_sessions
    monkeypatch.setattr(store, "delete_session_rows", original)
    await rt.delete_session(root2.id)
    assert store.session(root2.id) is None and store.session(child2.id) is None
    assert all(count == 0 for count in _counts_for(store, [root2.id, child2.id]).values())


async def test_batches_leave_artifacts_for_the_final_cascade_and_avoid_not_exists(env):
    rt, store = env.rt, env.store
    session = rt.create_session(env.project, title="root", model=None, permission=None, agent="build")
    await store.w.run(lambda s: _seed_history(
        s, session.id, "root", events=200, messages=50, turns=5, searches=5, prompts=3, artifacts=4, snapshot=True))
    from nexus.store import DELETE_TABLES
    tables = [table for table, _, _, _ in DELETE_TABLES]
    assert "artifact" not in tables
    assert tables.index("turn_attempt") < tables.index("turn_request") < tables.index("turn")
    assert tables.index("turn_tool") < tables.index("turn")

    seen: list[str] = []
    original = store.db.execute

    def spy(sql: str, params=()):
        seen.append(sql)
        return original(sql, params)

    store.db.execute = spy
    try:
        assert store.delete_session_rows([session.id], budget_ms=100000) is False
    finally:
        store.db.execute = original
    assert not any("not exists" in sql.lower() for sql in seen if sql.lstrip().lower().startswith("delete "))
    assert not any(sql.lstrip().lower().startswith("delete from artifact") for sql in seen)
    counts = _counts_for(store, [session.id])
    assert store.session(session.id) is not None
    assert counts["artifact"] == 4
    assert all(count == 0 for table, count in counts.items() if table != "artifact")

    store.delete_project(env.project.id)
    assert all(count == 0 for count in _counts_for(store, [session.id]).values())
