"""Worktree listing: metadata at once, cached concurrent statuses, fresh checks for removal."""
import asyncio
import subprocess
from pathlib import Path

import pytest

from nexus import worktrees
from nexus.server import build_app, make_runtime
from nexus.store import Store
from nexus.workspace import worktree_text


@pytest.mark.parametrize("how", ["publish", "apublish"])
async def test_a_git_event_expires_the_cached_status_however_it_is_published(repo, tmp_path, how):
    rt = make_runtime(Store(tmp_path / "events.db"))
    try:
        build_app(rt, token="t", url="http://test")
        target = tmp_path / "wt-one"
        await worktrees.listing(repo)
        read_at = lambda path: worktrees._status_cache[worktrees._key(path)][0]  # noqa: E731
        assert read_at(target) > 0
        sent = getattr(rt.bus, how)("git.changed", {"project_id": "p", "workspace": str(target)})
        if asyncio.iscoroutine(sent):
            await sent
        assert read_at(target) == float("-inf")
        assert read_at(tmp_path / "wt-two") > 0
    finally:
        await rt.shutdown()


def git(path, *args):
    return subprocess.run(["git", *args], cwd=path, check=True, capture_output=True, text=True).stdout


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / "repo"
    root.mkdir()
    git(root, "init", "-q", "-b", "main")
    git(root, "config", "user.name", "Tester")
    git(root, "config", "user.email", "test@example.invalid")
    (root / "tracked").write_text("initial\n")
    git(root, "add", "tracked")
    git(root, "commit", "-qm", "initial")
    for name in ("one", "two", "three", "four"):
        git(root, "worktree", "add", "-q", "-b", name, str(tmp_path / f"wt-{name}"))
    worktrees.invalidate()
    return root


async def test_listing_limits_concurrent_status_and_caches(repo, monkeypatch):
    real = worktrees._status
    active = 0
    peak = 0
    calls = 0

    async def tracked(path):
        nonlocal active, peak, calls
        calls += 1
        active += 1
        peak = max(peak, active)
        try:
            await asyncio.sleep(0.02)
            return await real(path)
        finally:
            active -= 1

    monkeypatch.setattr(worktrees, "_status", tracked)
    first = await worktrees.listing(repo)
    assert len(first["worktrees"]) == 5
    assert 0 < peak <= worktrees.STATUS_CONCURRENCY
    assert calls == 5
    assert all(item["dirty"] is False for item in first["worktrees"])
    cached = await worktrees.listing(repo)
    assert calls == 5  # still within STATUS_TTL_S
    assert cached["worktrees"] == first["worktrees"]


async def test_concurrent_listings_share_one_status_per_worktree(repo, monkeypatch):
    real = worktrees._status
    calls: list[str] = []

    async def slow(path):
        calls.append(str(path))
        await asyncio.sleep(0.05)
        return await real(path)

    monkeypatch.setattr(worktrees, "_status", slow)
    first, second = await asyncio.gather(worktrees.listing(repo), worktrees.listing(repo))
    assert first["worktrees"] == second["worktrees"]
    assert sorted(calls) == sorted(str(item["path"]) for item in first["worktrees"])


async def test_invalidation_makes_listing_wait_for_a_fresh_status(repo, monkeypatch):
    await worktrees.listing(repo)
    target = repo.parent / "wt-one"
    (target / "new-file").write_text("dirty\n")
    # The watch event invalidates the worktree; the stale clean entry is not returned.
    worktrees.invalidate_event("git.changed", {"workspace": str(target)})
    data = await worktrees.listing(repo)
    entry = next(item for item in data["worktrees"] if item["path"] == str(target))
    assert entry["dirty"] is True and entry["changes"] == 1


async def settle():
    while worktrees._status_inflight:
        await asyncio.sleep(0.01)
    await asyncio.sleep(0)


def age(path, seconds):
    key = worktrees._key(path)
    at, dirty, changes = worktrees._status_cache[key]
    worktrees._status_cache[key] = (at - seconds, dirty, changes)


def entry(data, path):
    return next(item for item in data["worktrees"] if item["path"] == str(path))


async def test_old_entry_is_served_at_once_and_a_change_notifies_once(repo):
    events: list[int] = []
    notify = ("p", lambda: events.append(1))
    await worktrees.listing(repo, notify)
    targets = [repo.parent / "wt-one", repo.parent / "wt-two"]
    for target in targets:
        (target / "new-file").write_text("dirty\n")
        age(target, 30)
    data = await worktrees.listing(repo, notify)
    assert [entry(data, target)["dirty"] for target in targets] == [False, False]
    await settle()
    assert events == [1]  # one for both changes
    data = await worktrees.listing(repo, notify)
    assert [entry(data, target)["dirty"] for target in targets] == [True, True]


@pytest.mark.parametrize("state", ["never read", "invalidated", "too old"])
async def test_slow_status_is_waited_for_briefly_then_announced(repo, monkeypatch, state):
    events: list[int] = []
    notify = ("p", lambda: events.append(1))
    target = repo.parent / "wt-one"
    if state != "never read":
        await worktrees.listing(repo, notify)
    (target / "new-file").write_text("dirty\n")
    if state == "invalidated":
        worktrees.invalidate(target)
    elif state == "too old":
        age(target, worktrees.STATUS_MAX_AGE_S + 1)
    release = asyncio.Event()
    real = worktrees._status

    async def slow(path):
        await release.wait()
        return await real(path)

    monkeypatch.setattr(worktrees, "_status", slow)
    monkeypatch.setattr(worktrees, "STATUS_WAIT_S", 0.05)
    data = await asyncio.wait_for(worktrees.listing(repo, notify), 5)
    assert entry(data, target)["dirty"] is (None if state == "never read" else False)
    assert events == []
    release.set()
    await settle()
    assert events == [1]
    assert entry(await worktrees.listing(repo, notify), target)["dirty"] is True


async def test_quiet_repository_settles_to_no_events_and_no_git(repo, monkeypatch):
    """A client that reloads on every event must stop: unchanged values announce nothing."""
    events: list[int] = []
    notify = ("p", lambda: events.append(1))
    await worktrees.listing(repo, notify)
    (repo.parent / "wt-one" / "new-file").write_text("dirty\n")
    age(repo.parent / "wt-one", 30)
    seen, reloads = 0, 0
    await worktrees.listing(repo, notify)
    await settle()
    while len(events) > seen:
        seen, reloads = len(events), reloads + 1
        assert reloads < 3
        worktrees.invalidate_event("git.changed", {"workspace": str(repo), "source": worktrees.STATUS_SOURCE})
        await worktrees.listing(repo, notify)
        await settle()
    assert (len(events), reloads) == (1, 1)
    for key in list(worktrees._status_cache):
        age(Path(key), 10)
    await worktrees.listing(repo, notify)  # a later poll refreshes, finds nothing new
    await settle()
    assert len(events) == 1
    real = asyncio.create_subprocess_exec
    spawned: list[tuple] = []

    async def counted(*args, **kwargs):
        spawned.append(args)
        return await real(*args, **kwargs)

    monkeypatch.setattr(asyncio, "create_subprocess_exec", counted)
    await asyncio.sleep(0.3)
    assert spawned == [] and len(events) == 1


async def test_removal_uses_fresh_status_not_cache(repo):
    await worktrees.listing(repo)
    target = repo.parent / "wt-three"
    (target / "new-file").write_text("dirty\n")  # the cache still says clean
    with pytest.raises(worktrees.WorktreeError, match="dirty"):
        await worktrees.remove(repo, str(target))


async def test_the_models_worktree_list_reads_fresh_and_the_client_route_uses_the_cache(repo, tmp_path):
    from nexus.server import make_runtime
    from nexus.store import Store

    rt = make_runtime(Store(tmp_path / "nexus.db"))
    try:
        project = rt.open_project(str(repo))
        session = rt.create_session(project, title=None, model="codex/gpt-6", permission=None)
        await rt.list_worktrees(session.id)
        target = repo.parent / "wt-one"
        (target / "new-file").write_text("dirty\n")  # no event: the cache still says clean
        assert entry(await rt.list_worktrees(session.id), target)["dirty"] is False
        text = await rt._worktree_tool(session.id, {"action": "list"})
        assert entry(await rt.list_worktrees(session.id), target)["dirty"] is False  # the client's cache
        data = await worktrees.listing(repo, fresh=True)
        assert entry(data, target)["dirty"] is True
        assert text == worktree_text("list", data | {"session_directory": session.directory})
    finally:
        await rt.shutdown()
