"""Duplicate, trash, host mutations, and their events."""
import os
from pathlib import Path

import httpx
import pytest

from nexus import files, paths
from nexus.files import FsError, mutate_path
from nexus.fs_api import LOCAL_ONLY
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"
URL = "http://127.0.0.1:4747"
AUTH = {"authorization": f"Bearer {TOKEN}"}


@pytest.fixture
def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    runtime = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(runtime, token=TOKEN, url=URL)
    workspace = tmp_path / "proj"
    workspace.mkdir()
    files._indexes.clear()
    yield runtime, app, workspace, home, Path(os.path.realpath(tmp_path))
    files._indexes.clear()


def _client(app, peer=("127.0.0.1", 40000), headers=None):
    merged = dict(AUTH)
    if headers:
        merged.update(headers)
    return httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=peer),
                             base_url=URL, headers=merged, timeout=5)


def _fake_trash(bucket: Path):
    def trash(path: str) -> None:
        source = Path(path)
        os.rename(source, bucket / f"{len(list(bucket.iterdir()))}-{source.name}")

    return trash


def test_project_duplicate_files_collisions_folders_symlinks_and_cleanup(tmp_path):
    (tmp_path / "note.txt").write_text("one", encoding="utf-8")
    first = mutate_path(tmp_path, "duplicate", "note.txt")
    assert first == {"action": "duplicate", "path": "note.txt", "to": "note copy.txt"}
    assert (tmp_path / "note copy.txt").read_text() == "one"
    (tmp_path / "note copy.txt").write_text("keep", encoding="utf-8")
    second = mutate_path(tmp_path, "duplicate", "note.txt")
    assert second["to"] == "note copy 2.txt"
    assert (tmp_path / "note copy.txt").read_text() == "keep"
    (tmp_path / "note copy 2.txt").write_text("keep2", encoding="utf-8")
    third = mutate_path(tmp_path, "duplicate", "note.txt")
    assert third["to"] == "note copy 3.txt"
    assert (tmp_path / "note copy 2.txt").read_text() == "keep2"

    outside = tmp_path.parent / "outside-target"
    outside.write_text("outside", encoding="utf-8")
    folder = tmp_path / "folder"
    (folder / "sub").mkdir(parents=True)
    (folder / "sub" / "a.txt").write_text("a", encoding="utf-8")
    (folder / "link").symlink_to(outside)
    (folder / "dir-link").symlink_to(outside.parent, target_is_directory=True)
    copied = mutate_path(tmp_path, "duplicate", "folder")
    assert copied["to"] == "folder copy"
    assert (tmp_path / "folder copy" / "sub" / "a.txt").read_text() == "a"
    assert (tmp_path / "folder copy" / "link").is_symlink()
    assert os.readlink(tmp_path / "folder copy" / "link") == str(outside)
    assert (tmp_path / "folder copy" / "dir-link").is_symlink()
    assert outside.read_text() == "outside"

    with pytest.raises(ValueError):
        mutate_path(tmp_path, "duplicate", "folder/link")
    with pytest.raises(ValueError):
        mutate_path(tmp_path, "duplicate", "folder/dir-link")
    with pytest.raises(ValueError):
        mutate_path(tmp_path, "duplicate", "../outside")

    original_copy = files._copy_file
    (tmp_path / "broken").mkdir()
    (tmp_path / "broken" / "inner.txt").write_text("x", encoding="utf-8")

    def fail(src_fd, src_name, dst_fd, dst_name, mode):
        out = os.open(dst_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644, dir_fd=dst_fd)
        os.close(out)
        raise OSError("disk full")

    files._copy_file = fail
    try:
        with pytest.raises(ValueError):
            mutate_path(tmp_path, "duplicate", "broken")
    finally:
        files._copy_file = original_copy
    assert not (tmp_path / "broken copy").exists()


def test_project_duplicate_limits(tmp_path, monkeypatch):
    folder = tmp_path / "many"
    folder.mkdir()
    for index in range(4):
        (folder / f"{index}.txt").write_text("x", encoding="utf-8")
    monkeypatch.setattr(files, "MAX_DUPLICATE_ENTRIES", 3)
    with pytest.raises(FsError) as error:
        mutate_path(tmp_path, "duplicate", "many")
    assert error.value.code == "too_large"
    assert not (tmp_path / "many copy").exists()

    monkeypatch.setattr(files, "MAX_DUPLICATE_ENTRIES", 2000)
    monkeypatch.setattr(files, "MAX_DUPLICATE_BYTES", 4)
    big = tmp_path / "big"
    big.mkdir()
    (big / "data").write_bytes(b"12345")
    with pytest.raises(FsError) as error:
        mutate_path(tmp_path, "duplicate", "big")
    assert error.value.code == "too_large"
    assert not (tmp_path / "big copy").exists()


def test_project_trash_uses_trash_and_never_falls_back(tmp_path, monkeypatch):
    bucket = tmp_path / "bucket"
    bucket.mkdir()
    (tmp_path / "gone.txt").write_text("bye", encoding="utf-8")
    monkeypatch.setattr(files, "_system_trash", _fake_trash(bucket))
    result = mutate_path(tmp_path, "trash", "gone.txt")
    assert result == {"action": "trash", "path": "gone.txt"}
    assert not (tmp_path / "gone.txt").exists()
    assert (bucket / "0-gone.txt").read_text() == "bye"

    (tmp_path / "safe.txt").write_text("safe", encoding="utf-8")

    def no_trash(path):
        raise OSError("no trash here")

    monkeypatch.setattr(files, "_system_trash", no_trash)
    with pytest.raises(FsError) as error:
        mutate_path(tmp_path, "trash", "safe.txt")
    assert error.value.code == "trash_unavailable"
    assert (tmp_path / "safe.txt").read_text() == "safe"

    (tmp_path / "link").symlink_to(tmp_path / "safe.txt")
    with pytest.raises(ValueError):
        mutate_path(tmp_path, "trash", "link")
    assert (tmp_path / "link").is_symlink()


async def test_project_route_duplicate_trash_events_and_error_shape(env, monkeypatch):
    runtime, app, workspace, _, _ = env
    async with _client(app) as client:
        project = (await client.post("/api/project", json={"path": str(workspace)})).json()
        base = f"/api/project/{project['id']}/files"
        (workspace / "a.txt").write_text("a", encoding="utf-8")
        published = []
        original = runtime.bus.publish

        def capture(*args, **kwargs):
            published.append((args, kwargs))
            return original(*args, **kwargs)

        runtime.bus.publish = capture
        dup = await client.post(base, json={"action": "duplicate", "path": "a.txt"})
        assert dup.status_code == 200, dup.text
        assert dup.json() == {"action": "duplicate", "path": "a.txt", "to": "a copy.txt"}
        event = [args[1] for args, _ in published if args[0] == "files.changed"][-1]
        assert event["action"] == "duplicate" and event["path"] == "a.txt" and event["to"] == "a copy.txt"
        assert event["project_id"] == project["id"] and event["source"] == "user"

        monkeypatch.setattr(files, "MAX_DUPLICATE_ENTRIES", 0)
        folder = workspace / "f"
        folder.mkdir()
        (folder / "one").write_text("1", encoding="utf-8")
        too_large = await client.post(base, json={"action": "duplicate", "path": "f"})
        assert too_large.status_code == 400
        assert set(too_large.json()) == {"error", "code"}
        assert too_large.json()["code"] == "too_large"
        assert not (workspace / "f copy").exists()

        bucket = workspace.parent / "bucket"
        bucket.mkdir()
        monkeypatch.setattr(files, "_system_trash", _fake_trash(bucket))
        trashed = await client.post(base, json={"action": "trash", "path": "a.txt"})
        assert trashed.status_code == 200, trashed.text
        assert trashed.json() == {"action": "trash", "path": "a.txt"}
        assert not (workspace / "a.txt").exists()
        assert (bucket / "0-a.txt").exists()

        (workspace / "stay.txt").write_text("stay", encoding="utf-8")
        before = len([1 for args, _ in published if args[0] == "files.changed"])

        def fail(path):
            raise OSError("unavailable")

        monkeypatch.setattr(files, "_system_trash", fail)
        failed = await client.post(base, json={"action": "trash", "path": "stay.txt"})
        assert failed.status_code == 503
        assert failed.json()["code"] == "trash_unavailable" and set(failed.json()) == {"error", "code"}
        assert (workspace / "stay.txt").read_text() == "stay"
        assert len([1 for args, _ in published if args[0] == "files.changed"]) == before


async def test_host_mutate_create_duplicate_rename_and_no_replace(env, monkeypatch):
    _runtime, app, workspace, _, tmp_path = env
    async with _client(app) as client:
        await client.post("/api/project", json={"path": str(workspace)})
        target = tmp_path / "host"
        target.mkdir()
        created = await client.post("/api/fs/mutate", json={"action": "create_file", "path": str(target / "a.txt")})
        assert created.status_code == 200, created.text
        assert created.json() == {"action": "create_file", "path": str(target / "a.txt"), "to": None}
        assert (target / "a.txt").is_file()
        made_dir = await client.post("/api/fs/mutate", json={"action": "create_dir", "path": "relative/not-here"})
        assert made_dir.status_code == 400 and made_dir.json()["code"] == "path_not_absolute"
        made_dir = await client.post("/api/fs/mutate", json={"action": "create_dir", "path": str(target / "d")})
        assert made_dir.status_code == 200 and (target / "d").is_dir()

        (target / "a.txt").write_text("v1", encoding="utf-8")
        first = await client.post("/api/fs/mutate", json={"action": "duplicate", "path": str(target / "a.txt")})
        assert first.status_code == 200, first.text
        assert first.json()["to"] == str(target / "a copy.txt")
        assert (target / "a copy.txt").read_text() == "v1"
        (target / "a copy.txt").write_text("keep", encoding="utf-8")
        second = await client.post("/api/fs/mutate", json={"action": "duplicate", "path": str(target / "a.txt")})
        assert second.json()["to"] == str(target / "a copy 2.txt")
        assert (target / "a copy.txt").read_text() == "keep"

        (target / "a copy 2.txt").write_text("existing", encoding="utf-8")
        no_replace = await client.post("/api/fs/mutate", json={
            "action": "rename", "path": str(target / "a.txt"), "to": str(target / "a copy 2.txt")})
        assert no_replace.status_code == 400 and no_replace.json()["code"] == "already_exists"
        assert (target / "a.txt").read_text() == "v1"
        assert (target / "a copy 2.txt").read_text() == "existing"
        moved = await client.post("/api/fs/mutate", json={
            "action": "rename", "path": str(target / "a.txt"), "to": str(target / "d" / "moved.txt")})
        assert moved.status_code == 200, moved.text
        assert moved.json() == {"action": "rename", "path": str(target / "a.txt"),
                                "to": str(target / "d" / "moved.txt")}
        assert (target / "d" / "moved.txt").read_text() == "v1"

        delete = await client.post("/api/fs/mutate", json={"action": "delete", "path": str(target / "d")})
        assert delete.status_code == 400 and delete.json()["code"] == "unknown_action"
        assert (target / "d").exists()
        unknown = await client.post("/api/fs/mutate", json={"action": "chmod", "path": str(target / "d")})
        assert unknown.status_code == 400 and unknown.json()["code"] == "unknown_action"


async def test_host_mutate_symlinks_protected_paths_and_failure(env, monkeypatch):
    _runtime, app, workspace, home, tmp_path = env
    monkeypatch.setenv("HOME", str(home))
    async with _client(app) as client:
        await client.post("/api/project", json={"path": str(workspace)})
        target = tmp_path / "real.txt"
        target.write_text("real", encoding="utf-8")
        link = tmp_path / "link.txt"
        link.symlink_to(target)
        renamed = await client.post("/api/fs/mutate", json={
            "action": "rename", "path": str(link), "to": str(tmp_path / "moved-link.txt")})
        assert renamed.status_code == 200, renamed.text
        assert (tmp_path / "moved-link.txt").is_symlink()
        assert os.readlink(tmp_path / "moved-link.txt") == str(target)
        assert target.read_text() == "real"

        bucket = tmp_path / "bucket"
        bucket.mkdir()
        monkeypatch.setattr(files, "_system_trash", _fake_trash(bucket))
        trashed = await client.post("/api/fs/mutate", json={
            "action": "trash", "path": str(tmp_path / "moved-link.txt")})
        assert trashed.status_code == 200, trashed.text
        assert trashed.json()["path"] == str(tmp_path / "moved-link.txt")
        assert target.read_text() == "real"
        assert (bucket / "0-moved-link.txt").is_symlink()

        calls = []
        monkeypatch.setattr(files, "_system_trash", lambda path: calls.append(path))
        protected_paths = ["/", str(workspace), str(tmp_path), str(home), str(paths.home())]
        # The same folders under another spelling, where the filesystem ignores letter case (macOS).
        protected_paths += [other for path in (home, workspace, tmp_path)
                            if os.path.exists(other := str(path.parent / path.name.upper()))]
        for protected in protected_paths:
            for action, extra in (("trash", {}), ("rename", {"to": str(tmp_path / "dest")})):
                response = await client.post("/api/fs/mutate", json={"action": action, "path": protected, **extra})
                assert response.status_code == 403, (protected, action, response.text)
                assert response.json()["code"] == "protected_path"
                assert set(response.json()) == {"error", "code"}
        assert calls == []
        assert workspace.exists() and home.exists()

        stay = tmp_path / "stay.txt"
        stay.write_text("stay", encoding="utf-8")

        def fail(path):
            raise OSError("unavailable")

        monkeypatch.setattr(files, "_system_trash", fail)
        failed = await client.post("/api/fs/mutate", json={"action": "trash", "path": str(stay)})
        assert failed.status_code == 503 and failed.json()["code"] == "trash_unavailable"
        assert stay.read_text() == "stay"

        monkeypatch.setattr(files, "MAX_DUPLICATE_ENTRIES", 1)
        folder = tmp_path / "many"
        folder.mkdir()
        (folder / "a").write_text("1", encoding="utf-8")
        (folder / "b").write_text("2", encoding="utf-8")
        too_large = await client.post("/api/fs/mutate", json={"action": "duplicate", "path": str(folder)})
        assert too_large.status_code == 400 and too_large.json()["code"] == "too_large"
        assert set(too_large.json()) == {"error", "code"}
        assert not (tmp_path / "many copy").exists()


async def test_host_mutate_untrusted_clients_are_refused(env):
    _, app, _, _, tmp_path = env
    target = tmp_path / "never.txt"
    for client_kwargs in ({"peer": ("192.0.2.10", 40000)},
                          {"headers": {"x-forwarded-for": "192.0.2.10"}},
                          {"headers": {"origin": "http://evil.example"}}):
        async with _client(app, **client_kwargs) as client:
            response = await client.post("/api/fs/mutate", json={
                "action": "create_file", "path": str(target)})
            assert response.status_code == 403, response.text
            assert response.json()["code"] == LOCAL_ONLY
    assert not target.exists()


def _capture(runtime):
    published = []
    original = runtime.bus.publish

    def capture(*args, **kwargs):
        published.append((args, kwargs))
        return original(*args, **kwargs)

    runtime.bus.publish = capture
    return published


async def test_host_mutate_publishes_for_one_and_two_projects(env, monkeypatch):
    runtime, app, workspace, _, tmp_path = env
    other = tmp_path / "other"
    other.mkdir()
    async with _client(app) as client:
        project_a = (await client.post("/api/project", json={"path": str(workspace)})).json()
        project_b = (await client.post("/api/project", json={"path": str(other)})).json()
        (workspace / "orig.txt").write_text("a", encoding="utf-8")
        (other / "move.txt").write_text("m", encoding="utf-8")
        published = _capture(runtime)

        dup = await client.post("/api/fs/mutate", json={"action": "duplicate", "path": str(workspace / "orig.txt")})
        assert dup.status_code == 200, dup.text
        events = [args[1] for args, _ in published if args[0] == "files.changed"]
        assert len(events) == 1
        assert events[0]["project_id"] == project_a["id"]
        assert events[0]["path"] == "orig.txt" and events[0]["to"] == "orig copy.txt"
        assert events[0]["workspace"] == str(workspace.resolve())

        outside = tmp_path / "outside.txt"
        outside.write_text("o", encoding="utf-8")
        published.clear()
        made = await client.post("/api/fs/mutate", json={"action": "rename", "path": str(outside),
                                                          "to": str(other / "entered.txt")})
        assert made.status_code == 200, made.text
        events = [args[1] for args, _ in published if args[0] == "files.changed"]
        assert len(events) == 1 and events[0]["project_id"] == project_b["id"]
        assert events[0]["path"] == "entered.txt"

        published.clear()
        move = await client.post("/api/fs/mutate", json={"action": "rename", "path": str(other / "move.txt"),
                                                          "to": str(workspace / "arrived.txt")})
        assert move.status_code == 200, move.text
        events = [args[1] for args, _ in published if args[0] == "files.changed"]
        assert len(events) == 2
        assert {event["project_id"] for event in events} == {project_a["id"], project_b["id"]}
        by_project = {event["project_id"]: event for event in events}
        assert by_project[project_b["id"]]["path"] == "move.txt"
        assert by_project[project_a["id"]]["path"] == "arrived.txt"

        published.clear()
        trash = tmp_path / "trash-me"
        trash.write_text("t", encoding="utf-8")
        bucket = tmp_path / "bucket"
        bucket.mkdir()
        monkeypatch.setattr(files, "_system_trash", _fake_trash(bucket))
        gone = await client.post("/api/fs/mutate", json={"action": "trash", "path": str(trash)})
        assert gone.status_code == 200, gone.text
        assert not [args for args, _ in published if args[0] == "files.changed"]
