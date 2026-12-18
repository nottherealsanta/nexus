"""Automatic archive of root session trees idle longer than the configured threshold."""
import asyncio
import threading

import pytest
from waiting import until

from nexus.autoarchive import AutoArchive, configured_idle_seconds
from nexus.bus import Bus
from nexus.config import ConfigFile
from nexus.runtime import Runtime
from nexus.store import Store

NOW = 1_000_000.0
HOUR = 3600.0


@pytest.fixture
def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    store = Store(tmp_path / "nexus.db")
    project, _ = store.project_for_path(str(workspace))
    rt = Runtime(store, Bus())
    return rt, store, project, home


def _session(store, project, title, *, idle):
    session = store.create_session(project, title=title, agent="build")
    with store.db:
        store.db.execute("update session set updated = ? where id = ?", (NOW - idle, session.id))
    return session


def test_default_threshold_is_one_hour_and_strict(env):
    rt, store, project, home = env
    assert ConfigFile(home / "config.toml").read()["values"]["sessions"]["auto_archive_idle_seconds"] == 3600
    assert configured_idle_seconds(ConfigFile(home / "config.toml")) == HOUR
    created = {name: _session(store, project, name, idle=seconds)
               for name, seconds in (("fresh", 60), ("exactly", HOUR), ("just-over", HOUR + 1), ("old", 5 * HOUR))}

    assert rt.autoarchive.sweep(now=NOW) == [created["old"].id, created["just-over"].id]
    sessions = {s.title: s for s in store.sessions(archived="include")}
    assert sessions["fresh"].archived == 0 and sessions["exactly"].archived == 0
    assert sessions["just-over"].archived == 1 and sessions["old"].archived == 1
    events = [e for e in store.events(created["old"].id, limit=50) if e["type"] == "session.archived"]
    assert events[0]["data"] == {"root": created["old"].id, "sessions": [created["old"].id], "archived": True,
                                 "revisions": {created["old"].id: store.session(created["old"].id).revision}}


def test_zero_disables_and_the_threshold_is_read_live(env):
    rt, store, project, home = env
    session = _session(store, project, "old", idle=5 * HOUR)
    config = ConfigFile(home / "config.toml")
    config.patch(config.read()["revision"], {"sessions.auto_archive_idle_seconds": 0}, [])
    assert rt.autoarchive.sweep(now=NOW) == []
    assert store.session(session.id).archived == 0

    config = ConfigFile(home / "config.toml")
    config.patch(config.read()["revision"], {"sessions.auto_archive_idle_seconds": int(2 * HOUR)}, [])
    assert rt.autoarchive.sweep(now=NOW) == [session.id]
    assert store.session(session.id).archived == 1


def test_activity_in_a_child_keeps_the_whole_tree(env):
    rt, store, project, _ = env
    root = _session(store, project, "root", idle=5 * HOUR)
    child = store.create_session(project, title="child", agent="build", parent=root)
    with store.db:
        store.db.execute("update session set updated = ? where id = ?", (NOW - 2 * HOUR, root.id))
        store.db.execute("update session set updated = ? where id = ?", (NOW - 60, child.id))
    assert rt.autoarchive.sweep(now=NOW) == []
    assert store.session(root.id).archived == 0 and store.session(child.id).archived == 0

    with store.db:
        store.db.execute("update session set updated = ? where id = ?", (NOW - 2 * HOUR, child.id))
    assert rt.autoarchive.sweep(now=NOW) == [root.id]
    assert store.session(root.id).archived == 1 and store.session(child.id).archived == 1


async def test_running_waiting_queued_and_job_sessions_are_skipped(env):
    rt, store, project, _ = env
    running = _session(store, project, "running", idle=5 * HOUR)
    approval = _session(store, project, "approval", idle=5 * HOUR)
    question = _session(store, project, "question", idle=5 * HOUR)
    queued = _session(store, project, "queued", idle=5 * HOUR)
    job = _session(store, project, "job", idle=5 * HOUR)
    idle = _session(store, project, "idle", idle=5 * HOUR)

    gate = asyncio.Event()

    async def blocked():
        await gate.wait()

    rt.turns[running.id] = asyncio.create_task(blocked())
    future = asyncio.get_running_loop().create_future()
    rt.approvals["per_1"] = (approval.id, future, {})
    rt.questions["qst_1"] = type("Question", (), {"session_id": question.id})()
    rt.inputs.add(queued.id, "queue", [{"type": "text", "text": "later"}])
    rt.jobs.items["job_1"] = type("Job", (), {"root": job.id, "finished": None, "started": 0.0})()

    try:
        assert rt.autoarchive.sweep(now=NOW) == [idle.id]
        assert {s.title for s in store.sessions(archived="only")} == {"idle"}
        for session in (running, approval, question, queued, job):
            assert store.session(session.id).archived == 0
    finally:
        rt.turns[running.id].cancel()
        gate.set()
        future.cancel()
        del rt.turns[running.id]
        rt.approvals.clear()
        rt.questions.clear()
        rt.jobs.items.clear()
        rt.inputs.remove(queued.id, rt.inputs.list(queued.id)[0]["id"])


def test_reads_and_listings_do_not_refresh_activity(env):
    rt, store, project, _ = env
    session = _session(store, project, "quiet", idle=2 * HOUR)
    before = store.session(session.id).updated
    store.sessions(archived="include")
    store.session(session.id)
    rt.session_json(store.session(session.id))
    assert store.session(session.id).updated == before == NOW - 2 * HOUR
    assert rt.autoarchive.sweep(now=NOW) == [session.id]


def test_manager_episodes_are_archived_by_the_same_idle_sweep(env):
    rt, store, _project, home = env
    (home / "manager").mkdir(parents=True, exist_ok=True)
    manager_project, _ = store.project_for_path(str(home / "manager"), "Manager", hidden=True)
    episode = store.create_session(manager_project, title="Manager", agent="manager", kind="manager")
    with store.db:
        store.db.execute("update session set updated = ? where id = ?", (NOW - 2 * HOUR, episode.id))
    assert rt.autoarchive.sweep(now=NOW) == [episode.id]
    assert store.session(episode.id).archived == 1


def test_excluded_busy_roots_do_not_fill_the_sweep_limit(env):
    _, store, project, _ = env
    oldest = _session(store, project, "oldest", idle=5 * HOUR)
    middle = _session(store, project, "middle", idle=4 * HOUR)
    newest = _session(store, project, "newest", idle=3 * HOUR)
    before = NOW - HOUR
    assert store.stale_root_sessions(before=before, limit=2) == [oldest.id, middle.id]
    assert store.stale_root_sessions(before=before, limit=2, exclude={oldest.id}) == [middle.id, newest.id]


def test_unarchive_starts_a_new_idle_window(env):
    rt, store, project, _ = env
    session = _session(store, project, "restored", idle=5 * HOUR)
    assert rt.autoarchive.sweep(now=NOW) == [session.id]
    restored = rt.archive_session(session.id, archived=False)
    assert restored.updated > NOW
    assert rt.autoarchive.sweep(now=NOW) == []
    assert store.session(session.id).archived == 0


def test_sweep_archives_once_and_reports_the_roots(env):
    rt, store, project, _ = env
    first = _session(store, project, "first", idle=3 * HOUR)
    second = _session(store, project, "second", idle=2 * HOUR)
    assert rt.autoarchive.sweep(now=NOW) == [first.id, second.id]
    assert rt.autoarchive.last_archived == [first.id, second.id]
    assert rt.autoarchive.sweep(now=NOW) == []
    events = [e for e in store.events(first.id, limit=100) if e["type"] == "session.archived"]
    assert len(events) == 1


async def test_daemon_maintenance_starts_the_sweeper(env):
    rt, store, project, _ = env
    stale = _session(store, project, "stale", idle=2 * HOUR)
    await rt.start_maintenance()
    try:
        for _ in range(100):
            if store.session(stale.id).archived:
                break
            await asyncio.sleep(0.01)
        assert store.session(stale.id).archived == 1
    finally:
        await rt.shutdown()


async def test_the_scheduler_sweeps_on_start_and_stops_cleanly():
    class Fake:
        def __init__(self):
            self.calls = []

        async def archive_stale_sessions_async(self, *, older_than, now=None):
            self.calls.append(older_than)
            return []

    runtime = Fake()
    auto = AutoArchive(runtime, interval_seconds=1)
    auto.start()
    for _ in range(100):
        if runtime.calls:
            break
        await asyncio.sleep(0.01)
    await auto.stop()
    assert runtime.calls == [HOUR]
    assert auto.last_error is None
    assert auto._task is None


async def test_async_sweep_keeps_loop_responsive_while_writer_locked(env):
    rt, store, project, _ = env
    stale = _session(store, project, "stale", idle=5 * HOUR)
    locked, release = threading.Event(), threading.Event()

    def hold():
        with store._lock:
            locked.set()
            release.wait(5)

    holder = asyncio.create_task(asyncio.to_thread(hold))
    try:
        assert await asyncio.to_thread(locked.wait, 5)
        sweep = asyncio.create_task(rt.autoarchive.sweep_async(now=NOW, older_than=HOUR))
        await until(lambda: stale.id in rt.closing_sessions, "archive transition to wait on writer")
        assert not sweep.done()
        release.set()
        assert await asyncio.wait_for(sweep, 5) == [stale.id]
        assert store.session(stale.id).archived
    finally:
        release.set()
        await holder
        await rt.shutdown()


async def test_async_sweep_rechecks_pending_input_on_writer(env, monkeypatch):
    rt, store, project, _ = env
    stale = _session(store, project, "stale", idle=5 * HOUR)
    entered, release = asyncio.Event(), asyncio.Event()
    original = store.w._run

    async def delayed(*args, **kwargs):
        entered.set()
        await release.wait()
        return await original(*args, **kwargs)

    monkeypatch.setattr(store.w, "_run", delayed)
    sweep = asyncio.create_task(rt.autoarchive.sweep_async(now=NOW, older_than=HOUR))
    try:
        await asyncio.wait_for(entered.wait(), 5)
        rt.inputs.add(stale.id, "queue", [{"type": "text", "text": "later"}])
        release.set()
        assert await asyncio.wait_for(sweep, 5) == []
        assert not store.session(stale.id).archived
        assert stale.id not in rt.closing_sessions
    finally:
        release.set()
        await rt.shutdown()


async def test_async_sweep_archives_tree_and_publishes_revisions(env):
    rt, store, project, _ = env
    root = _session(store, project, "root", idle=5 * HOUR)
    child = store.create_session(project, title="child", agent="build", parent=root)
    with store.db:
        store.db.execute("update session set updated = ? where id in (?, ?)", (NOW - 5 * HOUR, root.id, child.id))
    try:
        assert await rt.autoarchive.sweep_async(now=NOW, older_than=HOUR) == [root.id]
        assert store.session(root.id).archived and store.session(child.id).archived
        events = [event for event in store.events(root.id) if event["type"] == "session.archived"]
        assert len(events) == 1
        assert events[0]["data"]["revisions"] == {
            root.id: store.session(root.id).revision, child.id: store.session(child.id).revision}
    finally:
        await rt.shutdown()


def test_unreadable_config_keeps_the_default(env, tmp_path):
    home = tmp_path / "home"
    (home / "config.toml").write_text("[sessions]\nauto_archive_idle_seconds = -1\n")
    assert configured_idle_seconds(ConfigFile(home / "config.toml")) == HOUR
    (home / "config.toml").write_text("not toml")
    assert configured_idle_seconds(ConfigFile(home / "config.toml")) == HOUR


@pytest.mark.parametrize("automatic", [False, True])
async def test_archive_releases_tree_kernels_and_unarchive_starts_fresh(env, automatic):
    rt, store, project, _ = env
    root = _session(store, project, "root", idle=5 * HOUR)
    child = store.create_session(project, title="child", agent="build", parent=root)
    other = _session(store, project, "other", idle=0)
    from nexus.tools import ToolContext

    async def allow(call, args):
        return True

    async def run(session, code):
        return await rt.kernels.run({"code": code}, root=root.id, caller=session.id,
                                    ctx=ToolContext(project.path, "cell"), tools=[], approve=allow,
                                    publish=lambda kind, data: rt.bus.publish(kind, data, session_id=session.id))

    try:
        await run(child, "saved = 42")
        owned = rt.kernels.get(rt.kernels.main[root.id])
        foreign = await rt.kernels.select(other.id, other.id, None)
        # Creating the child refreshed the root; make the whole tree stale again.
        with store.db:
            store.db.execute("update session set updated = ? where id in (?, ?)",
                             (NOW - 5 * HOUR, root.id, child.id))
        if automatic:
            assert rt.archive_stale_sessions(older_than=HOUR, now=NOW) == [root.id]
        else:
            rt.archive_session(root.id, archived=True)
        assert owned.id not in rt.kernels.items and root.id not in rt.kernels.main
        assert foreign.id in rt.kernels.items
        rt.archive_session(root.id, archived=True)
        events = [e for e in store.events(root.id, limit=100) if e["type"] == "kernel.deleted"]
        assert len(events) == 1 and "state discarded" in events[0]["data"]["reason"]
        await asyncio.gather(*rt.kernels.closing)
        assert owned.closed
        rt.archive_session(root.id, archived=False)
        assert root.id not in rt.kernels.main
        await run(root, "fresh = 1")
        fresh = rt.kernels.get(rt.kernels.main[root.id])
        assert fresh.id != owned.id and {v["name"] for v in fresh.variables} == {"fresh"}
    finally:
        await rt.kernels.shutdown()


async def test_archive_refuses_busy_shared_kernel(env):
    from nexus.runtime import Conflict

    rt, store, project, _ = env
    root = _session(store, project, "root", idle=5 * HOUR)
    kernel = await rt.kernels.select(root.id, root.id, None)
    try:
        async with kernel.lock:
            with pytest.raises(Conflict, match="kernel is busy"):
                rt.archive_session(root.id, archived=True)
            assert rt.archive_stale_sessions(older_than=HOUR, now=NOW) == []
            assert not store.session(root.id).archived
            assert kernel.id in rt.kernels.items
    finally:
        await rt.kernels.shutdown()
