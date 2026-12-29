"""Host-scoped file routes, recent files and fuzzy search ranking."""
import asyncio
import os
import stat
import time

import httpx
import pytest

from nexus import files
from nexus.fs_api import LOCAL_ONLY
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"
URL = "http://127.0.0.1:4747"
AUTH = {"authorization": f"Bearer {TOKEN}"}


@pytest.fixture
def fs_app(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    rt = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(rt, token=TOKEN, url=URL)
    workspace = tmp_path / "proj"
    workspace.mkdir()
    files._indexes.clear()
    yield rt, app, workspace, home
    files._indexes.clear()


def _client(app, peer=("127.0.0.1", 40000), headers=None):
    merged = dict(AUTH)
    if headers:
        merged.update(headers)
    return httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=peer),
                             base_url=URL, headers=merged, timeout=5)


async def test_fs_trusted_stat_list_read_raw_write_and_stale(fs_app, tmp_path):
    _, app, _, _ = fs_app
    target = tmp_path / "outside" / "note.txt"
    target.parent.mkdir()
    target.write_text("hello world", encoding="utf-8")
    target.chmod(0o640)
    directory = target.parent
    async with _client(app) as client:
        stat_response = await client.get("/api/fs/stat", params={"path": str(target)})
        assert stat_response.status_code == 200, stat_response.text
        body = stat_response.json()
        assert body["path"] == str(target.resolve())
        assert body["requested"] == str(target)
        assert body["kind"] == "file" and body["size"] == 11
        assert body["mime"] == "text/plain"
        assert body["editable"] is True and body["too_large"] is False
        assert body["project"] is None

        listing = await client.get("/api/fs/list", params={"path": str(directory)})
        assert listing.status_code == 200, listing.text
        data = listing.json()
        assert data["path"] == str(directory.resolve()) and data["requested"] == str(directory)
        assert data["entries"][0]["name"] == "note.txt"
        assert data["entries"][0]["kind"] == "file" and data["entries"][0]["git_status"] is None

        read = await client.get("/api/fs/file", params={"path": str(target)})
        assert read.status_code == 200, read.text
        read_body = read.json()
        assert read_body["path"] == str(target.resolve())
        assert read_body["requested"] == str(target)
        assert read_body["content"] == "hello world"
        assert read_body["revision"].startswith("sha256:")

        large = tmp_path / "outside" / "big.txt"
        large.write_bytes(b"x" * (files.MAX_FILE_BYTES + 1))
        rejected = await client.get("/api/fs/file", params={"path": str(large)})
        assert rejected.status_code == 415
        assert rejected.json() == {
            "error": f"file exceeds {files.MAX_FILE_BYTES} bytes", "code": "not_text",
            "mime": "text/plain", "size": files.MAX_FILE_BYTES + 1, "reason": "too_large"}
        large_stat = (await client.get("/api/fs/stat", params={"path": str(large)})).json()
        assert large_stat["too_large"] is True and large_stat["editable"] is False

        binary = tmp_path / "outside" / "data.bin"
        binary.write_bytes(b"a\0b")
        bin_rejected = await client.get("/api/fs/file", params={"path": str(binary)})
        assert bin_rejected.status_code == 415 and bin_rejected.json()["reason"] == "binary"

        raw = await client.get("/api/fs/raw", params={"path": str(target)})
        assert raw.status_code == 200 and raw.content == b"hello world"
        assert raw.headers["accept-ranges"] == "bytes"
        ranged = await client.get("/api/fs/raw", params={"path": str(target)}, headers={"range": "bytes=2-5"})
        assert ranged.status_code == 206 and ranged.content == b"llo "
        assert ranged.headers["content-range"] == "bytes 2-5/11"
        assert (await client.get("/api/fs/raw", params={"path": str(target)},
                                 headers={"range": "bytes=999-"})).status_code == 416

        stale = await client.put("/api/fs/file", json={
            "path": str(target), "content": "new", "revision": "sha256:wrong"})
        assert stale.status_code == 409
        assert stale.json()["code"] == "stale_file"
        assert stale.json()["current_revision"] == read_body["revision"]
        assert target.read_text() == "hello world"

        saved = await client.put("/api/fs/file", json={
            "path": str(target), "content": "updated", "revision": read_body["revision"]})
        assert saved.status_code == 200, saved.text
        assert saved.json()["path"] == str(target.resolve())
        assert target.read_text() == "updated"
        assert stat.S_IMODE(target.stat().st_mode) == 0o640

        created = await client.put("/api/fs/file", json={
            "path": str(tmp_path / "outside" / "created.txt"), "content": "hi", "revision": "new"})
        assert created.status_code == 200
        assert (tmp_path / "outside" / "created.txt").read_text() == "hi"

        relative = await client.get("/api/fs/stat", params={"path": "note.txt"})
        assert relative.status_code == 400 and relative.json()["code"] == "path_not_absolute"


async def test_fs_write_through_symlink_keeps_the_link(fs_app, tmp_path):
    _, app, _, _ = fs_app
    real = tmp_path / "real.txt"
    real.write_text("before", encoding="utf-8")
    link = tmp_path / "link.txt"
    link.symlink_to(real)
    async with _client(app) as client:
        read = (await client.get("/api/fs/file", params={"path": str(link)})).json()
        assert read["path"] == str(real.resolve())
        saved = await client.put("/api/fs/file", json={
            "path": str(link), "content": "after", "revision": read["revision"]})
        assert saved.status_code == 200, saved.text
    assert link.is_symlink()
    assert real.read_text() == "after"


async def test_fs_tilde_expansion(fs_app, tmp_path, monkeypatch):
    _, app, _, _ = fs_app
    home = tmp_path / "userhome"
    home.mkdir()
    (home / "tilde.txt").write_text("tilde", encoding="utf-8")
    monkeypatch.setenv("HOME", str(home))
    async with _client(app) as client:
        stat = await client.get("/api/fs/stat", params={"path": "~/tilde.txt"})
        assert stat.status_code == 200, stat.text
        assert stat.json()["requested"] == "~/tilde.txt"
        assert stat.json()["path"] == str((home / "tilde.txt").resolve())
        read = await client.get("/api/fs/file", params={"path": "~/tilde.txt"})
        assert read.status_code == 200 and read.json()["content"] == "tilde"


async def test_fs_refuses_fifo_and_directory_without_hanging(fs_app, tmp_path):
    _, app, _, _ = fs_app
    fifo = tmp_path / "pipe"
    os.mkfifo(fifo)
    directory = tmp_path / "folder"
    directory.mkdir()
    (directory / "inside.txt").write_text("x", encoding="utf-8")
    async with _client(app) as client:
        read_fifo = await asyncio.wait_for(client.get("/api/fs/file", params={"path": str(fifo)}), 5)
        assert read_fifo.status_code == 400
        assert read_fifo.json()["code"] == "not_regular_file"
        raw_fifo = await asyncio.wait_for(client.get("/api/fs/raw", params={"path": str(fifo)}), 5)
        assert raw_fifo.status_code == 400 and raw_fifo.json()["code"] == "not_regular_file"
        stat_fifo = await asyncio.wait_for(client.get("/api/fs/stat", params={"path": str(fifo)}), 5)
        assert stat_fifo.status_code == 200 and stat_fifo.json()["kind"] == "fifo"

        file_for_dir = await client.get("/api/fs/file", params={"path": str(directory)})
        assert file_for_dir.status_code == 400 and file_for_dir.json()["code"] == "not_regular_file"
        dir_for_raw = await client.get("/api/fs/raw", params={"path": str(directory)})
        assert dir_for_raw.status_code == 400 and dir_for_raw.json()["code"] == "not_regular_file"
        stat_dir = (await client.get("/api/fs/stat", params={"path": str(directory)})).json()
        assert stat_dir["kind"] == "directory" and stat_dir["editable"] is False
        listing = await client.get("/api/fs/list", params={"path": str(directory)})
        assert listing.status_code == 200 and listing.json()["entries"][0]["name"] == "inside.txt"
        list_file = await client.get("/api/fs/list", params={"path": str(directory / "inside.txt")})
        assert list_file.status_code == 400 and list_file.json()["code"] == "not_directory"
        assert (await client.get("/api/fs/stat", params={"path": str(tmp_path / "missing")})).status_code == 404


async def test_fs_open_and_reveal_use_the_system_app(fs_app, tmp_path, monkeypatch):
    _, app, _, _ = fs_app
    target = tmp_path / "shown.txt"
    target.write_text("x", encoding="utf-8")
    folder = tmp_path / "shown"
    folder.mkdir()
    calls = []
    monkeypatch.setattr(files.subprocess, "Popen", lambda command, **kwargs: calls.append(command))
    async with _client(app) as client:
        opened = await client.post("/api/fs/open", json={"path": str(target), "action": "open"})
        assert opened.status_code == 200, opened.text
        assert opened.json() == {"opened": str(target.resolve()), "path": str(target.resolve()),
                                 "requested": str(target)}
        revealed = await client.post("/api/fs/open", json={"path": str(folder), "action": "reveal"})
        assert revealed.status_code == 200, revealed.text
        assert revealed.json()["revealed"] == str(folder.resolve())
        bad_action = await client.post("/api/fs/open", json={"path": str(target), "action": "edit"})
        assert bad_action.status_code == 400
        folder_for_open = await client.post("/api/fs/open", json={"path": str(folder), "action": "open"})
        assert folder_for_open.status_code == 400 and folder_for_open.json()["code"] == "not_regular_file"
    assert len(calls) == 2


async def test_fs_routes_forbid_remote_and_forwarded_clients(fs_app, tmp_path):
    _, app, _, _ = fs_app
    target = tmp_path / "secret.txt"
    target.write_text("secret", encoding="utf-8")
    requests = [
        ("GET", "/api/fs/stat", {"params": {"path": str(target)}}),
        ("GET", "/api/fs/list", {"params": {"path": str(tmp_path)}}),
        ("GET", "/api/fs/file", {"params": {"path": str(target)}}),
        ("PUT", "/api/fs/file", {"json": {"path": str(target), "content": "x", "revision": "new"}}),
        ("GET", "/api/fs/raw", {"params": {"path": str(target)}}),
        ("POST", "/api/fs/open", {"json": {"path": str(target), "action": "reveal"}}),
    ]
    for label, client_kwargs in (
        ("remote", {"peer": ("192.0.2.10", 40000)}),
        ("forwarded", {"headers": {"x-forwarded-for": "192.0.2.10"}}),
    ):
        async with _client(app, **client_kwargs) as client:
            for method, path, kwargs in requests:
                response = await client.request(method, path, **kwargs)
                assert response.status_code == 403, (label, method, path, response.text)
                assert response.json()["code"] == LOCAL_ONLY
    async with _client(app, headers={"origin": "http://evil.example"}) as client:
        response = await client.get("/api/fs/stat", params={"path": str(target)})
        assert response.status_code == 403 and response.json()["code"] == LOCAL_ONLY
    async with _client(app, headers={"origin": URL}) as client:
        response = await client.get("/api/fs/stat", params={"path": str(target)})
        assert response.status_code == 200
    assert target.read_text() == "secret"


async def test_fs_stat_detects_project_and_worktree_and_write_publishes(fs_app, tmp_path):
    rt, app, workspace, _ = fs_app
    async with _client(app) as client:
        project = (await client.post("/api/project", json={"path": str(workspace)})).json()
        project_file = workspace / "src" / "main.py"
        project_file.parent.mkdir()
        project_file.write_text("x = 1\n", encoding="utf-8")
        inside = await client.get("/api/fs/stat", params={"path": str(project_file)})
        assert inside.status_code == 200
        assert inside.json()["project"] == {
            "project_id": project["id"], "directory": str(workspace.resolve()), "path": "src/main.py"}

        outside = tmp_path / "elsewhere.txt"
        outside.write_text("x", encoding="utf-8")
        assert (await client.get("/api/fs/stat", params={"path": str(outside)})).json()["project"] is None

        published = []
        original = rt.bus.publish

        def capture(*args, **kwargs):
            published.append((args, kwargs))
            return original(*args, **kwargs)

        rt.bus.publish = capture
        read = (await client.get("/api/fs/file", params={"path": str(project_file)})).json()
        saved = await client.put("/api/fs/file", json={
            "path": str(project_file), "content": "x = 2\n", "revision": read["revision"]})
        assert saved.status_code == 200
        events = [args[1] for args, _ in published if args[0] == "files.changed"]
        assert events and events[-1]["project_id"] == project["id"]
        assert events[-1]["path"] == "src/main.py" and events[-1]["workspace"] == str(workspace.resolve())
        search = await client.get(f"/api/project/{project['id']}/files/search", params={"q": "main"})
        assert search.json()["paths"] == ["src/main.py"]


async def test_fs_stat_prefers_deepest_worktree_root(fs_app, tmp_path):
    _, app, workspace, _ = fs_app
    for args in (("init", "-q"), ("config", "user.email", "t@example.org"), ("config", "user.name", "T")):
        process = await asyncio.create_subprocess_exec("git", *args, cwd=workspace)
        assert await process.wait() == 0
    (workspace / "base.txt").write_text("x", encoding="utf-8")
    for args in (("add", "base.txt"), ("commit", "-qm", "init")):
        process = await asyncio.create_subprocess_exec("git", *args, cwd=workspace)
        assert await process.wait() == 0
    worktree = tmp_path / "wt"
    process = await asyncio.create_subprocess_exec(
        "git", "worktree", "add", "-q", "-b", "branch1", str(worktree), cwd=workspace)
    assert await process.wait() == 0
    async with _client(app) as client:
        project = (await client.post("/api/project", json={"path": str(workspace)})).json()
        stat = await client.get("/api/fs/stat", params={"path": str(worktree / "base.txt")})
        assert stat.status_code == 200, stat.text
        assert stat.json()["project"] == {
            "project_id": project["id"], "directory": str(worktree.resolve()), "path": "base.txt"}


async def test_recent_files_order_dedupe_cap_corrupt_trust_and_concurrency(fs_app, tmp_path):
    _, app, workspace, home = fs_app
    async with _client(app) as client:
        project = (await client.post("/api/project", json={"path": str(workspace)})).json()
        first = await client.post("/api/recent-files", json={"project_id": project["id"], "path": "a.py"})
        assert first.status_code == 200, first.text
        second = await client.post("/api/recent-files", json={
            "project_id": project["id"], "directory": str(workspace), "path": "b.py"})
        assert second.status_code == 200
        absolute = await client.post("/api/recent-files", json={"path": str(tmp_path / "abs.txt")})
        assert absolute.status_code == 200
        listed = (await client.get("/api/recent-files")).json()["files"]
        assert listed[0]["path"] == str((tmp_path / "abs.txt").resolve())
        assert listed[1] == {"project_id": project["id"], "directory": str(workspace.resolve()), "path": "b.py"}
        assert listed[2] == {"project_id": project["id"], "path": "a.py"}

        again = (await client.post("/api/recent-files", json={
            "project_id": project["id"], "path": "a.py"})).json()["files"]
        assert [entry["path"] for entry in again] == ["a.py", str((tmp_path / "abs.txt").resolve()), "b.py"]

        recent_path = home / "recent-files.json"
        assert recent_path.exists() and stat.S_IMODE(recent_path.stat().st_mode) == 0o600

        for index in range(55):
            response = await client.post("/api/recent-files", json={
                "project_id": project["id"], "path": f"f{index}.py"})
            assert response.status_code == 200
        capped = (await client.get("/api/recent-files")).json()["files"]
        assert len(capped) == 50 and capped[0]["path"] == "f54.py"

        recent_path.write_text("{not json", encoding="utf-8")
        corrupt = await client.get("/api/recent-files")
        assert corrupt.status_code == 200 and corrupt.json() == {"files": []}
        await client.post("/api/recent-files", json={"project_id": project["id"], "path": "after.py"})
        assert (await client.get("/api/recent-files")).json()["files"][0]["path"] == "after.py"

        await asyncio.gather(*(client.post("/api/recent-files", json={
            "project_id": project["id"], "path": f"c{index}.py"}) for index in range(20)))
        concurrent = (await client.get("/api/recent-files")).json()["files"]
        assert len(concurrent) == 21
        assert all(entry["path"].startswith("c") for entry in concurrent[:20])

        await client.post("/api/recent-files", json={"path": str(tmp_path / "abs.txt")})
        async with _client(app, peer=("192.0.2.10", 40000)) as remote:
            remote_list = (await remote.get("/api/recent-files")).json()["files"]
            assert all("project_id" in entry for entry in remote_list)
            assert all(not os.path.isabs(entry["path"]) for entry in remote_list)
            denied = await remote.post("/api/recent-files", json={"path": str(tmp_path / "abs.txt")})
            assert denied.status_code == 403 and denied.json()["code"] == LOCAL_ONLY
            allowed = await remote.post("/api/recent-files", json={
                "project_id": project["id"], "path": "remote.py"})
            assert allowed.status_code == 200


async def test_fs_stat_with_15_projects_spawns_no_subprocess(fs_app, tmp_path, monkeypatch):
    _, app, workspace, _ = fs_app
    projects = [workspace]
    for index in range(14):
        directory = tmp_path / f"project{index}"
        directory.mkdir()
        (directory / "f.txt").write_text("x", encoding="utf-8")
        projects.append(directory)
    (workspace / "inside.txt").write_text("x", encoding="utf-8")
    async with _client(app) as client:
        project_ids = []
        for directory in projects:
            response = await client.post("/api/project", json={"path": str(directory)})
            assert response.status_code == 200, response.text
            project_ids.append(response.json()["id"])

        def no_subprocess(*args, **kwargs):
            raise AssertionError(f"stat spawned a subprocess: {args}")

        monkeypatch.setattr(asyncio, "create_subprocess_exec", no_subprocess)
        started = time.perf_counter()
        for _ in range(50):
            stat = await client.get("/api/fs/stat", params={"path": str(workspace / "inside.txt")})
            assert stat.status_code == 200, stat.text
            assert stat.json()["project"]["project_id"] == project_ids[0]
        elapsed = (time.perf_counter() - started) * 1000
        print(f"15 projects: 50 stat requests in {elapsed:.1f} ms ({elapsed / 50:.2f} ms each)")


async def test_search_pathological_query_is_linear(fs_app):
    _, _, _, _ = fs_app
    entries = [((("a" * 80) + f"/{index:05d}/" + ("a" * 80) + ".txt"), False) for index in range(50_000)]
    index = await asyncio.to_thread(files._Index, entries, time.monotonic())
    query = "a" * 255 + "b"
    started = time.perf_counter()
    results = files._query_index(index, query, 30, False)
    elapsed = (time.perf_counter() - started) * 1000
    print(f"synthetic 50000-path pathological 256-char query: {elapsed:.1f} ms, {len(results)} results")
    assert results == []
    assert elapsed < 200, elapsed


async def test_search_is_fuzzy_ranked_and_fast(fs_app, tmp_path):
    _, app, workspace, _ = fs_app
    for rel in ("read", "readme.md", "thread.py", "readme/other.txt", "notes.txt"):
        path = workspace / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("x", encoding="utf-8")
    async with _client(app) as client:
        project = (await client.post("/api/project", json={"path": str(workspace)})).json()
        base = f"/api/project/{project['id']}/files/search"
        ranked = (await client.get(base, params={"q": "read"})).json()["paths"]
        assert ranked == ["read", "readme.md", "thread.py", "readme/other.txt"]

    fuzzy = tmp_path / "fuzzy"
    for rel in ("config/a.txt", "core/fetch/guide.md", "notes/alpha.txt"):
        path = fuzzy / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("x", encoding="utf-8")
    got = await files.search_files(fuzzy, "cfg")
    assert got == ["core/fetch/guide.md", "config/a.txt"]

    synthetic = tmp_path / "synthetic"
    synthetic.mkdir()
    entries = [(f"dir{index % 50}/sub{index % 7}/file_{index}.py", False) for index in range(50_000)]
    index = await asyncio.to_thread(files._Index, entries, time.monotonic())
    started = time.process_time()
    results = files._query_index(index, "df", 30, False)
    elapsed = (time.process_time() - started) * 1000
    print(f"synthetic 50000-path warm query: {elapsed:.1f} ms, {len(results)} results")
    assert len(results) == 30
    # Process CPU time, so parallel workers do not skew it; GitHub's ubuntu runner measured 61 ms against 13 ms on a dev machine.
    assert elapsed < 100, elapsed
