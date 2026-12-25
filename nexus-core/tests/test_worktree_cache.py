"""Worktree listing: metadata at once, cached concurrent statuses, fresh checks for removal."""
import asyncio
import subprocess

import pytest

from nexus import worktrees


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


async def test_stale_entry_refreshes_in_background(repo, monkeypatch):
    real = worktrees._status
    calls = 0

    async def counted(path):
        nonlocal calls
        calls += 1
        return await real(path)

    monkeypatch.setattr(worktrees, "_status", counted)
    await worktrees.listing(repo)
    assert calls == 5
    target = repo.parent / "wt-two"
    (target / "new-file").write_text("dirty\n")
    key = worktrees._key(target)
    at, dirty, changes = worktrees._status_cache[key]
    worktrees._status_cache[key] = (at - worktrees.STATUS_REFRESH_S - 1, dirty, changes)
    data = await worktrees.listing(repo)  # returns the cache at once, refreshes behind it
    assert next(item for item in data["worktrees"] if item["path"] == str(target))["dirty"] is False
    for _ in range(100):
        if worktrees._status_cache[key][1] is True:
            break
        await asyncio.sleep(0.01)
    assert worktrees._status_cache[key][1:] == (True, 1)


async def test_removal_uses_fresh_status_not_cache(repo):
    await worktrees.listing(repo)
    target = repo.parent / "wt-three"
    (target / "new-file").write_text("dirty\n")  # the cache still says clean
    with pytest.raises(worktrees.WorktreeError, match="dirty"):
        await worktrees.remove(repo, str(target))
