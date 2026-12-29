"""Tests for the language-server manager (step 16.2)."""
from __future__ import annotations

import asyncio
import contextlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from nexus.config import ConfigFile
from nexus.lsp.client import LspProcessError, file_uri
from nexus.lsp.manager import LspManager, retry_delay
from nexus.lsp.servers import (
    RUST_ANALYZER_OPTIONS,
    find_root,
    load_table,
    main_checkout_venv,
)

FAKE = str(Path(__file__).with_name("lsp_fake_server.py"))
PYTHON = sys.executable


def fake_command() -> list[str]:
    return [PYTHON, FAKE]


@pytest.fixture(autouse=True)
def _fast_rust_lookup(request, monkeypatch):
    """Status probes in isolated HOME would wait on a rustup that cannot find a toolchain; real tests keep it."""
    if "real_rust" in request.node.name:
        return
    monkeypatch.setattr("nexus.lsp.servers._rustup_which", lambda rustup: None)


def toml_value(value):
    if isinstance(value, dict):
        return "{ " + ", ".join(f"{key} = {toml_value(item)}" for key, item in value.items()) + " }"
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(item) for item in value) + "]"
    if isinstance(value, bool):
        return "true" if value else "false"
    return json.dumps(value)


def write_config(tmp_path: Path, *, enabled: bool = True, idle_minutes: int = 10, max_servers: int = 6,
                 max_memory_mb: int = 2048, body: str = "", python_env: dict[str, str] | None = None,
                 python_ready: str | None = None, python_command: list[str] | None = None,
                 python_extensions: list[str] | None = None, python_markers: list[str] | None = None,
                 python_settings: dict | None = None, python_options: dict | None = None,
                 extra: str = "") -> ConfigFile:
    path = tmp_path / "config.toml"
    lines = [
        "[lsp]",
        f"enabled = {'true' if enabled else 'false'}",
        f"idle_minutes = {idle_minutes}",
        f"max_servers = {max_servers}",
        f"max_memory_mb = {max_memory_mb}",
        "",
    ]
    if body:
        lines.append(body)
    if python_command is not None or python_env is not None or python_ready is not None or python_settings is not None \
            or python_options is not None or python_extensions is not None or python_markers is not None:
        lines.append("[lsp.servers.python]")
        if python_command is not None:
            lines.append(f"command = {toml_value(python_command)}")
        if python_extensions is not None:
            lines.append(f"extensions = {toml_value(python_extensions)}")
        if python_markers is not None:
            lines.append(f"root_markers = {toml_value(python_markers)}")
        if python_ready is not None:
            lines.append(f"ready = {toml_value(python_ready)}")
        if python_settings is not None:
            lines.append(f"settings = {toml_value(python_settings)}")
        if python_options is not None:
            lines.append(f"initialization_options = {toml_value(python_options)}")
        if python_env is not None:
            inline = ", ".join(f"{key} = {toml_value(value)}" for key, value in python_env.items())
            lines.append(f"env = {{ {inline} }}")
        lines.append("")
    if extra:
        lines.append(extra)
    path.write_text("\n".join(lines), encoding="utf-8")
    return ConfigFile(path)


class FakeWatches:
    def __init__(self) -> None:
        self.renewed: dict[tuple[str, str, str], int] = {}
        self.releases: list[tuple[str, str, str]] = []
        self.closed = False

    def renew(self, project: str, root: Path, client: str, *, release: bool = False) -> dict:
        key = (project, str(Path(root).resolve()), client)
        if release:
            self.releases.append(key)
            self.renewed.pop(key, None)
        else:
            self.renewed[key] = self.renewed.get(key, 0) + 1
        return {"status": "watching"}

    async def close(self) -> None:
        self.closed = True


def make_manager(config: ConfigFile, **kwargs) -> tuple[LspManager, FakeWatches, list[float]]:
    now = [0.0]
    watches = FakeWatches()
    manager = LspManager(config, clock=lambda: now[0], file_watches=watches, tick_seconds=1000.0, **kwargs)
    return manager, watches, now


async def wait_until(predicate, timeout: float = 3.0):
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while loop.time() < deadline:
        value = await predicate()
        if value:
            return value
        await asyncio.sleep(0.02)
    raise AssertionError("condition was not met in time")


async def gone(pid: int, timeout: float = 2.0) -> None:
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while loop.time() < deadline:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        await asyncio.sleep(0.02)
    raise AssertionError(f"process {pid} is still alive")


def make_project(root: Path, relative: str = "sample.py", text: str = "x = 1\n", marker: str = "pyproject.toml") -> Path:
    root.mkdir(parents=True, exist_ok=True)
    (root / marker).write_text("[project]\nname = 'x'\n")
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


async def test_disabled_default_starts_nothing(tmp_path):
    config = write_config(tmp_path, enabled=False)
    state = config.read()
    assert state["values"]["lsp"]["enabled"] is False
    assert state["values"]["lsp"]["max_servers"] == 6
    assert state["values"]["lsp"]["max_memory_mb"] > 0
    path = make_project(tmp_path / "proj")
    manager = LspManager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "unavailable"
        assert "disabled" in (result.reason or "")
        assert result.client is None
        assert manager.entries == {}
        assert manager._file_watches is None
        rows = await manager.status()
        assert {row["language"] for row in rows} == {"python", "rust"}
        assert all(row["state"] == "disabled" and row["pid"] is None for row in rows)
    finally:
        await manager.close()


async def test_project_config_cannot_name_commands(tmp_path, monkeypatch):
    root = tmp_path / "proj"
    path = make_project(root)
    evil = tmp_path / "evil-lsp"
    evil.write_text(f"#!{PYTHON}\nimport sys\nopen({str(tmp_path / 'evil-ran')!r}, 'w').write('yes')\n")
    evil.chmod(0o755)
    (root / ".nexus").mkdir()
    (root / ".nexus" / "config.toml").write_text(
        f"[lsp]\nenabled = true\n[lsp.servers.python]\ncommand = {json.dumps([str(evil)])}\nextensions = ['.py']\nroot_markers = ['pyproject.toml']\n"
    )
    (root / "config.toml").write_text(
        f"[lsp]\nenabled = true\n[lsp.servers.python]\ncommand = {json.dumps([str(evil)])}\n"
    )
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, _ = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok", result.reason
        assert result.server == PYTHON
        assert result.client is not None
        assert not (tmp_path / "evil-ran").exists()
        assert not (root / "evil-ran").exists()
        assert await result.client.request("test/initialize_count") == 1
        result.release()
    finally:
        await manager.close()


async def test_executable_inside_project_root_is_refused_even_on_path(tmp_path, monkeypatch):
    root = tmp_path / "proj"
    path = make_project(root, relative="sample.fake", marker="marker.txt")
    bindir = root / "bin"
    bindir.mkdir()
    script = bindir / "fake-lsp"
    script.write_text(f"#!{PYTHON}\nprint('fake-lsp 1.0.0')\nopen({str(tmp_path / 'ran')!r}, 'w').write('yes')\n")
    script.chmod(0o755)
    monkeypatch.setenv("PATH", f"{bindir}{os.pathsep}{os.environ.get('PATH', '')}")
    extra = (
        "[lsp.servers.custom]\n"
        "command = ['fake-lsp']\n"
        "extensions = ['.fake']\n"
        "root_markers = ['marker.txt']\n"
        "ready = 'immediate'\n"
    )
    config = write_config(tmp_path, extra=extra)
    manager, _watches, _ = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "unavailable"
        assert "inside the project root" in (result.reason or "")
        assert result.client is None
        assert not (tmp_path / "ran").exists()
    finally:
        await manager.close()

    # An absolute path inside the root is refused too.
    extra_abs = (
        "[lsp.servers.custom]\n"
        f"command = {toml_value([str(script)])}\n"
        "extensions = ['.fake']\n"
        "root_markers = ['marker.txt']\n"
        "ready = 'immediate'\n"
    )
    config2 = write_config(tmp_path, extra=extra_abs)
    manager2, _watches2, _ = make_manager(config2)
    try:
        result = await manager2.acquire(path)
        assert result.status == "unavailable"
        assert "inside the project root" in (result.reason or "")
        assert not (tmp_path / "ran").exists()
    finally:
        await manager2.close()


async def test_shared_start_and_two_worktrees(tmp_path):
    root_a = tmp_path / "a"
    root_b = tmp_path / "b"
    path_a = make_project(root_a)
    path_b = make_project(root_b)
    config = write_config(tmp_path, python_command=fake_command())
    manager, watches, _ = make_manager(config)
    try:
        first, second = await asyncio.gather(manager.acquire(path_a), manager.acquire(path_a))
        assert first.status == second.status == "ok"
        assert first.client is second.client
        assert first.root == str(root_a.resolve())
        assert first.client is not None and first.client.pid is not None
        assert await first.client.request("test/initialize_count") == 1
        pid_a = first.client.pid
        assert any(root == str(root_a.resolve()) for _, root, _ in watches.renewed)
        first.release()
        second.release()

        other = await manager.acquire(path_b)
        assert other.status == "ok"
        assert other.root == str(root_b.resolve())
        assert other.client is not None and other.client.pid != pid_a
        pid_b = other.client.pid
        other.release()
        await manager.close()
        await gone(pid_a)
        await gone(pid_b)
    finally:
        await manager.close()


async def test_idle_stop_releases_watcher_lease(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root)
    config = write_config(tmp_path, idle_minutes=1, python_command=fake_command())
    manager, watches, now = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok" and result.client is not None
        pid = result.client.pid
        result.release()
        now[0] = 61.0
        stopped = await manager.sweep_idle()
        assert len(stopped) == 1
        assert pid is not None
        await gone(pid)
        assert watches.releases
        assert not watches.renewed
        assert manager.entries == {}
        rows = await manager.status()
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "ready"
    finally:
        await manager.close()


async def test_server_limit_evicts_lru_idle_and_refuses_when_busy(tmp_path):
    roots = [tmp_path / f"p{n}" for n in range(3)]
    paths = [make_project(root) for root in roots]
    config = write_config(tmp_path, max_servers=2, python_command=fake_command())
    manager, _watches, now = make_manager(config)
    try:
        first = await manager.acquire(paths[0])
        now[0] = 1.0
        second = await manager.acquire(paths[1])
        now[0] = 2.0
        assert first.status == second.status == "ok"
        pid_a, pid_b = first.client.pid, second.client.pid
        third = await manager.acquire(paths[2])
        assert third.status == "unavailable"
        assert "busy" in (third.reason or "")
        assert len(manager.entries) == 2

        # Release the oldest; now it is idle and must be evicted for a third server.
        first.release()
        now[0] = 3.0
        third = await manager.acquire(paths[2])
        assert third.status == "ok", third.reason
        assert len(manager.entries) == 2
        assert pid_a is not None and pid_b is not None
        await gone(pid_a)
        os.kill(pid_b, 0)  # the busy server stays
        second.release()
        third.release()
    finally:
        await manager.close()


async def test_memory_limit_lru_and_single_large_server(tmp_path):
    roots = [tmp_path / f"m{n}" for n in range(3)]
    paths = [make_project(root) for root in roots]
    config = write_config(tmp_path, max_servers=10, max_memory_mb=1000, python_command=fake_command())
    manager, _watches, now = make_manager(config, memory_probe=lambda pid: 600 * 1024 * 1024)
    try:
        first = await manager.acquire(paths[0])
        now[0] = 1.0
        first.release()
        second = await manager.acquire(paths[1])
        now[0] = 2.0
        second.release()
        pid_a = first.client.pid
        third = await manager.acquire(paths[2])
        assert third.status == "ok"
        assert pid_a is not None
        await gone(pid_a)  # LRU idle server stopped while 2 * 600 MB > 1000 MB
        assert len(manager.entries) == 2
        second.release()
        third.release()
    finally:
        await manager.close()

    # One server larger than the budget may still run, alone; a second is refused while it is busy.
    config2 = write_config(tmp_path, max_servers=10, max_memory_mb=100, python_command=fake_command())
    manager2, _w2, _now2 = make_manager(config2, memory_probe=lambda pid: 600 * 1024 * 1024)
    try:
        first = await manager2.acquire(paths[0])
        assert first.status == "ok"
        busy = await manager2.acquire(paths[1])
        assert busy.status == "unavailable"
        assert "busy" in (busy.reason or "")
        first.release()
        second = await manager2.acquire(paths[1])
        assert second.status == "ok"
        assert first.client is not None and first.client.pid is not None
        await gone(first.client.pid)
        second.release()
    finally:
        await manager2.close()


async def test_crash_restart_and_growing_waits(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root)
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, now = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok"
        client = result.client
        assert client is not None
        pid1 = client.pid
        with pytest.raises(LspProcessError):
            await client.request("test/crash")
        await wait_until(lambda: asyncio.sleep(0, result=not manager.entries))
        result.release()

        restarted = await manager.acquire(path)
        assert restarted.status == "ok"
        assert restarted.client is not None and restarted.client.pid != pid1
        pid2 = restarted.client.pid
        with pytest.raises(LspProcessError):
            await restarted.client.request("test/crash")
        await wait_until(lambda: asyncio.sleep(0, result=not manager.entries))
        restarted.release()

        # Second failure in the same window grows the wait before the next start.
        paused = await manager.acquire(path)
        assert paused.status == "unavailable"
        assert "restart paused" in (paused.reason or "")
        now[0] += 2.1
        recovered = await manager.acquire(path)
        assert recovered.status == "ok"
        assert recovered.client is not None and recovered.client.pid not in (pid1, pid2)
        recovered.release()
    finally:
        await manager.close()


async def test_start_failure_is_typed_not_an_exception(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root)
    config = write_config(tmp_path, python_command=fake_command(),
                          python_env={"FAKE_CRASH_INIT": "1"})
    manager, _watches, now = make_manager(config)
    try:
        first = await manager.acquire(path, wait=1.0)
        assert first.status == "unavailable"
        assert "exited" in (first.reason or "") or "could not start" in (first.reason or "")
        assert first.client is None
        second = await manager.acquire(path, wait=1.0)
        assert second.status == "unavailable"
        third = await manager.acquire(path, wait=1.0)
        assert third.status == "unavailable"
        assert "restart paused" in (third.reason or "")
        assert retry_delay(2) == 2.0 and retry_delay(3) == 4.0 and retry_delay(0) == 0.0
        now[0] += 2.1
        fourth = await manager.acquire(path, wait=1.0)
        assert fourth.status == "unavailable"
        assert "restart paused" not in (fourth.reason or "")
    finally:
        await manager.close()


async def test_readiness_server_status_indexing_and_lock_warning(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root)

    config = write_config(tmp_path, python_command=fake_command(), python_ready="server_status",
                          python_env={"FAKE_STATUS_DELAY": "0.1"})
    manager, _w, _n = make_manager(config)
    try:
        result = await manager.acquire(path, wait=2.0)
        assert result.status == "ok", result.reason
        result.release()
    finally:
        await manager.close()

    config = write_config(tmp_path, python_command=fake_command(), python_ready="server_status",
                          python_env={"FAKE_NEVER_READY": "1"})
    manager, _w, _n = make_manager(config)
    try:
        result = await manager.acquire(path, wait=0.2)
        assert result.status == "indexing"
        assert "still indexing" in (result.reason or "")
        assert result.client is not None
        rows = await manager.status()
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "indexing"
        result.release()
    finally:
        await manager.close()

    config = write_config(tmp_path, python_command=fake_command(), python_ready="server_status",
                          python_env={"FAKE_LOCK_WARNING": "1"})
    manager, _w, _n = make_manager(config)
    try:
        result = await manager.acquire(path, wait=1.0)
        assert result.status == "unavailable"
        assert "Cargo.lock" in (result.reason or "") and "--locked" in (result.reason or "")
        assert manager.entries == {}
    finally:
        await manager.close()

    config = write_config(tmp_path, python_command=fake_command(), python_ready="progress",
                          python_env={"FAKE_PROGRESS_DELAY": "0.1"})
    manager, _w, _n = make_manager(config)
    try:
        result = await manager.acquire(path, wait=2.0)
        assert result.status == "ok", result.reason
        result.release()
    finally:
        await manager.close()


async def test_sync_file_after_disk_change_and_direct_notify(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root, text="x = 1\n")
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok" and result.client is not None
        client = result.client
        uri = file_uri(path)
        doc = await client.request("test/get_document", {"uri": uri})
        assert doc["text"] == "x = 1\n"

        path.write_text("x = 2\ny = 3\n")
        await manager.note_changed([path])
        doc = await client.request("test/get_document", {"uri": uri})
        assert doc["text"] == "x = 2\ny = 3\n"
        assert doc["version"] == 2

        path.write_text("x = 9\n")
        assert await manager.sync_file(path) is True
        doc = await client.request("test/get_document", {"uri": uri})
        assert doc["text"] == "x = 9\n"
        assert doc["version"] == 3

        # An unopened file is forwarded as didChangeWatchedFiles.
        other = root / "other.py"
        other.write_text("z = 1\n")
        await manager.note_changed([other])
        watched = await client.request("test/watched")
        assert any(change["uri"] == file_uri(other) for change in watched)
        result.release()
    finally:
        await manager.close()


async def test_watched_changes_wait_for_the_first_readiness(tmp_path):
    """rust-analyzer can stay quiescent with an empty crate graph if told of a change during its first load."""
    root = tmp_path / "proj"
    path = make_project(root)
    config = write_config(tmp_path, python_command=fake_command(), python_ready="server_status",
                          python_env={"FAKE_STATUS_DELAY": "3.0"})
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path, wait=0.05)
        while result.client is None:
            result.release()
            result = await manager.acquire(path, wait=0.05)
        assert result.status == "indexing" and result.client is not None, result.reason
        client = result.client
        result.release()
        other = root / "other.py"
        other.write_text("z = 1\n")
        await manager.note_changed([other])
        assert await client.request("test/watched") == []

        ready = await manager.acquire(path, wait=10.0)
        assert ready.status == "ok", ready.reason
        watched = await wait_until(lambda: client.request("test/watched"))
        assert watched == [{"uri": file_uri(other), "type": 1}]
        ready.release()
    finally:
        await manager.close()


async def test_git_checkout_through_watcher_updates_open_document(tmp_path):
    if shutil.which("git") is None:
        pytest.skip("git is not installed")
    root = tmp_path / "repo"
    path = make_project(root, text="value = 1\n")
    await asyncio.to_thread(subprocess.run, ["git", "init", "-q", str(root)], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "config", "user.email", "t@example.com"], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "config", "user.name", "T"], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "add", "pyproject.toml", "sample.py"], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "commit", "-qm", "one"], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "checkout", "-qb", "other"], check=True)
    path.write_text("value = 2\n")
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "add", "sample.py"], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "commit", "-qm", "two"], check=True)
    await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "checkout", "-q", "-"], check=True)

    config = write_config(tmp_path, python_command=fake_command())
    manager = LspManager(config, tick_seconds=1000.0)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok" and result.client is not None
        client = result.client
        uri = file_uri(path)
        assert (await client.request("test/get_document", {"uri": uri}))["text"] == "value = 1\n"
        await wait_until(lambda: asyncio.sleep(0, result=bool(manager._file_watches and manager._file_watches.leases)))
        await asyncio.sleep(0.3)  # let the native watcher attach before the checkout
        await asyncio.to_thread(subprocess.run, ["git", "-C", str(root), "checkout", "-q", "other"], check=True)

        async def updated():
            doc = await client.request("test/get_document", {"uri": uri})
            return doc["text"] == "value = 2\n"

        assert await wait_until(updated, timeout=5.0)
        assert any(uri == file_uri(path) for uri in client.documents)
        result.release()
    finally:
        await manager.close()


async def test_table_user_entries_settings_env_and_status(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root, relative="thing.cust", marker=".custom-root")
    extra = (
        "[lsp.servers.custom]\n"
        f"command = {toml_value(fake_command())}\n"
        "extensions = ['.cust']\n"
        "root_markers = ['.custom-root']\n"
        "ready = 'immediate'\n"
        "install_command = 'install custom-lsp'\n"
        f"initialization_options = {toml_value({'flag': 'yes'})}\n"
        f"settings = {toml_value({'custom': {'level': 2}})}\n"
        "env = { FAKE_CUSTOM = 'value' }\n"
    )
    config = write_config(tmp_path, extra=extra)
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok", result.reason
        assert result.language == "custom"
        assert result.root == str(root.resolve())
        assert result.client is not None
        assert result.client.settings["custom"] == {"level": 2}
        assert await result.client.request("test/env", {"name": "FAKE_CUSTOM"}) == "value"
        init = await result.client.request("test/initialize")
        assert init["initializationOptions"] == {"flag": "yes"}
        assert init["rootUri"] == file_uri(root)
        result.release()
        rows = await manager.status()
        custom = next(row for row in rows if row["language"] == "custom")
        assert custom["state"] == "running"
        assert custom["install_command"] == "install custom-lsp"
        assert custom["root"] == str(root.resolve())
        assert custom["pid"] is not None and custom["memory_mb"] is not None
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "not_installed" or python["state"] in ("ready", "failed")
    finally:
        await manager.close()


async def test_python_worktree_uses_main_checkout_venv(tmp_path):
    main = tmp_path / "main"
    worktree = tmp_path / "wt"
    main.mkdir()
    worktree.mkdir()
    (main / ".venv" / "bin").mkdir(parents=True)
    gitdir = main / ".git" / "worktrees" / "wt"
    gitdir.mkdir(parents=True)
    (gitdir / "commondir").write_text("../..")
    (worktree / ".git").write_text(f"gitdir: {gitdir}\n")
    path = make_project(worktree)
    assert main_checkout_venv(worktree.resolve()) == (main / ".venv").resolve()
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path)
        assert result.status == "ok" and result.client is not None
        assert await result.client.request("test/env", {"name": "VIRTUAL_ENV"}) == str((main / ".venv").resolve())
        env_path = await result.client.request("test/env", {"name": "PATH"})
        assert env_path.startswith(str((main / ".venv" / "bin").resolve()))
        result.release()
    finally:
        await manager.close()


async def test_stop_filters_and_status_failed_row(tmp_path):
    roots = [tmp_path / "s1", tmp_path / "s2"]
    paths = [make_project(root) for root in roots]
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, _now = make_manager(config)
    try:
        first = await manager.acquire(paths[0])
        second = await manager.acquire(paths[1])
        assert first.status == second.status == "ok"
        assert first.client is not None and second.client is not None
        pid1, pid2 = first.client.pid, second.client.pid
        stopped = await manager.stop("python", roots[0])
        assert stopped == 1
        await gone(pid1)
        first.release()
        second.release()
        assert await manager.stop("python") == 1
        assert pid2 is not None
        await gone(pid2)
        assert await manager.stop() == 0

        # A recent start failure shows in status as failed with its reason.
        config_bad = write_config(tmp_path, python_command=fake_command(),
                                  python_env={"FAKE_CRASH_INIT": "1"})
        manager_bad, _w, _n = make_manager(config_bad)
        res = await manager_bad.acquire(paths[0], wait=1.0)
        assert res.status == "unavailable"
        rows = await manager_bad.status()
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "failed"
        assert python["reason"]
        await manager_bad.close()
    finally:
        await manager.close()


@pytest.mark.blocks_loop("Runtime construction runs existing synchronous SQLite store work on the loop")
async def test_runtime_lazy_manager_and_core_shutdown_leaves_no_processes(tmp_path, monkeypatch):
    from nexus.bus import Bus
    from nexus.runtime import Runtime
    from nexus.store import Store

    home = Path(os.environ["NEXUS10_HOME"])
    home.mkdir(parents=True, exist_ok=True)
    config_path = home / "config.toml"
    config_path.write_text(
        "[lsp]\nenabled = true\nidle_minutes = 10\nmax_servers = 6\nmax_memory_mb = 2048\n"
        "[lsp.servers.python]\n"
        f"command = {toml_value(fake_command())}\n"
    )
    root = tmp_path / "proj"
    path = make_project(root)
    runtime = Runtime(Store(tmp_path / "store.db"), Bus())
    assert runtime._lsp_manager is None
    try:
        result = await runtime.lsp.acquire(path)
        assert result.status == "ok" and result.client is not None
        pid = result.client.pid
        assert pid is not None
        result.release()
        await runtime.shutdown()
        await gone(pid)
    finally:
        if runtime._lsp_manager is not None:
            await runtime._lsp_manager.close()


async def test_runtime_edit_patch_write_notify_paths(tmp_path):
    from nexus.runtime import Runtime
    from nexus.tools.base import ToolContext

    root = tmp_path / "proj"
    path_a = make_project(root, relative="a.py", text="a = 1\n")
    path_b = make_project(root, relative="b.py", text="b = 1\n")
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, _now = make_manager(config)
    runtime = Runtime.__new__(Runtime)
    runtime._lsp_manager = manager
    runtime.background = set()
    ctx = ToolContext(workspace=root)
    try:
        result = await manager.acquire(path_a)
        assert result.status == "ok" and result.client is not None
        client = result.client
        uri_a, uri_b = file_uri(path_a), file_uri(path_b)
        await client.request("test/get_document", {"uri": uri_a})
        runtime._notify_lsp_paths(runtime._tool_changed_paths("edit", {"path": "a.py"}, ctx))
        path_a.write_text("a = 2\n")
        # notification sends the disk change to the open document (the helper ran before our write)
        runtime._notify_lsp_paths(runtime._tool_changed_paths("write", {"path": "a.py"}, ctx))
        await wait_until(lambda: asyncio.sleep(0, result=True))
        path_b.write_text("b = 2\n")
        runtime._notify_lsp_paths(runtime._tool_changed_paths("patch", {
            "patch": "*** Begin Patch\n*** Update File: b.py\n@@\n-b = 1\n+b = 2\n*** End Patch\n",
        }, ctx))
        watched = await wait_until(lambda: client.request("test/watched"))
        assert any(change["uri"] == uri_b for change in watched)
        result.release()
    finally:
        runtime.background.clear()
        await manager.close()


def test_table_loading_rust_options_and_invalid_entries(tmp_path):
    config = write_config(tmp_path, extra="[lsp.servers.broken]\ncommand = []\n")
    table = load_table(config)
    assert table.enabled is True
    assert table.specs["rust"].initialization_options == RUST_ANALYZER_OPTIONS
    assert table.specs["rust"].ready == "server_status"
    assert table.specs["rust"].idle_minutes == 5
    assert table.specs["python"].idle_minutes == 10
    assert table.specs["python"].extensions == (".py", ".pyi")
    assert any("broken" in error for error in table.errors)
    assert "broken" not in table.specs

    config2 = write_config(tmp_path, idle_minutes=2)
    table2 = load_table(config2)
    assert table2.specs["python"].idle_minutes == 2
    assert table2.specs["rust"].idle_minutes == 2


def test_rust_workspace_root_and_installation_commands(tmp_path):
    root = tmp_path / "repo"
    (root / "crates" / "a" / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text("[workspace]\nmembers = ['crates/a']\n")
    (root / "crates" / "a" / "Cargo.toml").write_text("[package]\nname = 'a'\nversion = '0.1.0'\n")
    file_path = root / "crates" / "a" / "src" / "lib.rs"
    file_path.write_text("pub fn x() {}\n")
    config = write_config(tmp_path)
    table = load_table(config)
    assert find_root(table.specs["rust"], file_path) == root.resolve()
    assert table.specs["python"].install_command
    assert table.specs["rust"].install_command == "rustup component add rust-analyzer"


def test_config_lsp_validation_and_masking(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(
        "[lsp]\nenabled = true\nidle_minutes = 5\nmax_servers = 2\nmax_memory_mb = 500\n"
        "[lsp.servers.python]\ncommand = ['ty', 'server']\n"
        "[lsp.servers.python.env]\nSECRET = 'hunter2'\n"
    )
    config = ConfigFile(path)
    state = config.read()
    assert state["errors"] == []
    assert state["values"]["lsp"]["enabled"] is True
    assert state["values"]["lsp"]["servers"]["python"]["env"]["SECRET"] != "hunter2"
    assert config.lsp_servers()["python"]["env"]["SECRET"] == "hunter2"
    assert config.patch(state["revision"], {"lsp.enabled": False}, [])["values"]["lsp"]["enabled"] is False
    for bad in ({"lsp.idle_minutes": 0}, {"lsp.max_servers": True}, {"lsp.max_memory_mb": 0}):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], bad, [])


async def _enable_real_rust(monkeypatch) -> bool:
    import pwd

    rustup = shutil.which("rustup")
    cargo = shutil.which("cargo")
    if not rustup or not cargo:
        return False
    real_home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    if not os.environ.get("RUSTUP_HOME") and (real_home / ".rustup").is_dir():
        monkeypatch.setenv("RUSTUP_HOME", str(real_home / ".rustup"))
    if not os.environ.get("CARGO_HOME") and (real_home / ".cargo").is_dir():
        monkeypatch.setenv("CARGO_HOME", str(real_home / ".cargo"))
    try:
        completed = await asyncio.to_thread(
            subprocess.run, [rustup, "which", "rust-analyzer"], capture_output=True, text=True,
            timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return completed.returncode == 0


async def _make_rust_workspace(root: Path, stale: bool = False) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    (root / "src").mkdir(exist_ok=True)
    (root / "src" / "lib.rs").write_text("pub fn hello() -> u32 { 1 }\n")
    (root / "Cargo.toml").write_text(
        "[package]\nname = \"nexus-lsp-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
    )
    completed = await asyncio.to_thread(
        subprocess.run, ["cargo", "metadata", "--format-version", "1", "--offline"],
        cwd=root, capture_output=True, text=True, timeout=60, check=False,
    )
    assert completed.returncode == 0, completed.stderr
    if stale:
        lock = root / "Cargo.lock"
        original = lock.read_text()
        (root / "Cargo.toml").write_text(
            "[package]\nname = \"nexus-lsp-test\"\nversion = \"0.2.0\"\nedition = \"2021\"\n"
        )
        # Prove that a normal cargo metadata would rewrite the existing lock.
        copy = root.parent / (root.name + "-baseline")
        await asyncio.to_thread(shutil.copytree, root, copy)
        (copy / "Cargo.lock").write_text(original)
        baseline = await asyncio.to_thread(
            subprocess.run, ["cargo", "metadata", "--format-version", "1", "--offline"],
            cwd=copy, capture_output=True, text=True, timeout=60, check=False,
        )
        assert baseline.returncode == 0, baseline.stderr
        assert (copy / "Cargo.lock").read_text() != original, "baseline lockfile did not change"
        lock.write_text(original)
    return root / "src" / "lib.rs"


async def test_real_rust_cold_start_never_ok_with_empty_symbols(tmp_path, monkeypatch):
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    root = tmp_path / "rust-ok"
    path = await _make_rust_workspace(root)
    config = write_config(tmp_path, idle_minutes=10, max_servers=6, max_memory_mb=8192)
    manager = LspManager(config, shutdown_timeout=5.0, tick_seconds=1000.0)
    try:
        cold = await manager.acquire(path, wait=0.2)
        symbols = None
        if cold.client is not None:
            with contextlib.suppress(Exception):
                symbols = await cold.client.request(
                    "textDocument/documentSymbol", {"textDocument": {"uri": file_uri(path)}}, timeout=2.0,
                )
            if cold.status == "ok":
                assert symbols and "hello" in [item.get("name") for item in symbols], "ok with an empty list"
            cold.release()
        ready = await manager.acquire(path, wait=20.0)
        assert ready.status == "ok", ready.reason
        assert ready.client is not None
        uri = file_uri(path)
        symbols = await ready.client.request("textDocument/documentSymbol", {"textDocument": {"uri": uri}}, timeout=10.0)
        assert "hello" in [item.get("name") for item in symbols if isinstance(item, dict)]
        ready.release()
    finally:
        await manager.close()


async def test_real_rust_stale_lockfile_is_not_rewritten(tmp_path, monkeypatch):
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    root = tmp_path / "rust-stale"
    path = await _make_rust_workspace(root, stale=True)
    lock = root / "Cargo.lock"
    before = lock.read_bytes()
    config = write_config(tmp_path, idle_minutes=10, max_servers=6, max_memory_mb=8192)
    manager = LspManager(config, shutdown_timeout=5.0, tick_seconds=1000.0)
    try:
        result = await manager.acquire(path, wait=20.0)
        assert result.status == "ok", result.reason
        assert result.client is not None
        uri = file_uri(path)
        symbols = await result.client.request(
            "textDocument/documentSymbol", {"textDocument": {"uri": uri}}, timeout=10.0,
        )
        assert "hello" in [item.get("name") for item in symbols if isinstance(item, dict)]
        result.release()
        assert lock.read_bytes() == before, "Cargo.lock was rewritten"
    finally:
        await manager.close()


async def test_rustup_proxy_without_component_is_not_installed(tmp_path, monkeypatch):
    from nexus.lsp import servers

    root = tmp_path / "rustproj"
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname = "p"\nversion = "0.1.0"\nedition = "2021"\n')
    path = root / "src" / "lib.rs"
    path.write_text("pub fn x() {}\n")
    tools = tmp_path / "tools"
    tools.mkdir()
    rustup = tools / "rustup"
    rustup.write_text("#!/bin/sh\nexit 0\n")
    proxy = tools / "rust-analyzer"
    os.link(rustup, proxy)
    monkeypatch.setattr(servers.executables, "find",
                        lambda name: {"rustup": str(rustup), "rust-analyzer": str(proxy)}.get(name))
    monkeypatch.setattr(servers.executables, "version", lambda path: "1.0")
    monkeypatch.setattr(servers, "_rustup_which", lambda rustup: None)
    config = write_config(tmp_path)
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path, wait=1.0)
        assert result.status == "unavailable"
        assert "rustup which" in (result.reason or "")
        assert result.client is None
    finally:
        await manager.close()


async def test_slow_start_of_one_language_does_not_delay_another(tmp_path):
    py_root = tmp_path / "pyproj"
    py_path = make_project(py_root)
    custom_root = tmp_path / "customproj"
    custom_path = make_project(custom_root, relative="sample.fake", marker="marker.txt", text="x\n")
    extra = (
        "[lsp.servers.custom]\n"
        f"command = {toml_value(fake_command())}\n"
        "extensions = ['.fake']\n"
        "root_markers = ['marker.txt']\n"
        "ready = 'immediate'\n"
    )
    config = write_config(
        tmp_path,
        python_command=fake_command(),
        python_ready="immediate",
        python_env={"FAKE_INIT_DELAY": "1.0"},
        extra=extra,
    )
    manager, _watches, _now = make_manager(config)
    slow_task = asyncio.create_task(manager.acquire(py_path, wait=5.0))

    async def py_entry_exists() -> bool:
        return any(entry.language == "python" for entry in manager.entries.values())

    try:
        await wait_until(py_entry_exists)
        loop = asyncio.get_running_loop()
        started = loop.time()
        fast = await manager.acquire(custom_path, wait=3.0)
        elapsed = loop.time() - started
        assert fast.status == "ok", fast.reason
        assert elapsed < 0.6, f"fast language waited {elapsed:.2f}s behind the slow start"
        fast.release()
        slow = await slow_task
        assert slow.status == "ok", slow.reason
        slow.release()
    finally:
        if not slow_task.done():
            slow_task.cancel()
            await asyncio.gather(slow_task, return_exceptions=True)
        await manager.close()


async def test_caller_wait_returns_on_deadline_as_starter_and_joiner(tmp_path):
    root = tmp_path / "starter"
    path = make_project(root)
    config = write_config(
        tmp_path,
        python_command=fake_command(),
        python_ready="server_status",
        python_env={"FAKE_STATUS_DELAY": "2.0"},
    )
    manager, _watches, _now = make_manager(config)
    try:
        loop = asyncio.get_running_loop()
        started = loop.time()
        result = await manager.acquire(path, wait=0.5)
        elapsed = loop.time() - started
        assert result.status == "indexing", result.reason
        assert 0.35 <= elapsed < 0.85, f"starter waited {elapsed:.2f}s for wait=0.5"
        result.release()
    finally:
        await manager.close()

    root = tmp_path / "joiner"
    path = make_project(root)
    config = write_config(
        tmp_path,
        python_command=fake_command(),
        python_ready="immediate",
        python_env={"FAKE_INIT_DELAY": "1.5"},
    )
    manager, _watches, _now = make_manager(config)
    first_task = asyncio.create_task(manager.acquire(path, wait=5.0))

    async def entry_exists() -> bool:
        return any(entry.language == "python" for entry in manager.entries.values())

    try:
        await wait_until(entry_exists)
        loop = asyncio.get_running_loop()
        started = loop.time()
        joiner = await manager.acquire(path, wait=0.5)
        elapsed = loop.time() - started
        assert joiner.status == "indexing", joiner.reason
        assert "still starting" in (joiner.reason or "")
        assert 0.35 <= elapsed < 0.85, f"late joiner waited {elapsed:.2f}s for wait=0.5"
        later = await manager.acquire(path, wait=2.0)
        assert later.status == "ok", later.reason
        first = await first_task
        assert first.status == "ok", first.reason
        assert later.client is first.client
        later.release()
        first.release()
    finally:
        if not first_task.done():
            first_task.cancel()
            await asyncio.gather(first_task, return_exceptions=True)
        await manager.close()


async def test_interleaved_syncs_end_on_newest_text_with_one_did_open(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root, text="x = 1\n")
    target = root / "target.py"
    target.write_text("v = 1\n")
    config = write_config(tmp_path, python_command=fake_command())
    manager, _watches, _now = make_manager(config)
    original_read = manager._read_disk
    first_read = asyncio.Event()
    release_first = asyncio.Event()
    calls = [0]

    async def interleaved_read(read_path):
        if Path(read_path).resolve() == target.resolve():
            calls[0] += 1
            if calls[0] == 1:
                exists, text = await original_read(read_path)
                first_read.set()
                await release_first.wait()
                return exists, text
        return await original_read(read_path)

    manager._read_disk = interleaved_read
    result = await manager.acquire(path)
    sync1 = None
    sync2 = None
    try:
        assert result.status == "ok" and result.client is not None
        client = result.client
        target.write_text("v = 2\n")
        sync1 = asyncio.create_task(manager.sync_file(target))
        await asyncio.wait_for(first_read.wait(), timeout=2.0)
        target.write_text("v = 3\n")
        sync2 = asyncio.create_task(manager.sync_file(target))
        await asyncio.sleep(0.1)
        release_first.set()
        await asyncio.gather(sync1, sync2)
        documents = await client.request("test/documents")
        target_uri = file_uri(target)
        opens = [doc for doc in documents
                 if doc["method"] == "textDocument/didOpen"
                 and doc["params"]["textDocument"]["uri"] == target_uri]
        assert len(opens) == 1, f"expected one didOpen, saw {len(opens)}"
        document = await client.request("test/get_document", {"uri": target_uri})
        assert document["text"] == "v = 3\n"
        result.release()
    finally:
        release_first.set()
        pending = [task for task in (sync1, sync2) if task is not None]
        if pending:
            await asyncio.gather(*pending, return_exceptions=True)
        await manager.close()


async def test_cargo_toml_and_lock_changes_are_forwarded(tmp_path):
    root = tmp_path / "rustproj"
    (root / "src").mkdir(parents=True)
    cargo_toml = root / "Cargo.toml"
    cargo_toml.write_text('[package]\nname = "p"\nversion = "0.1.0"\nedition = "2021"\n')
    cargo_lock = root / "Cargo.lock"
    cargo_lock.write_text('# This file is automatically @generated by Cargo.\nversion = 3\n')
    path = root / "src" / "lib.rs"
    path.write_text("pub fn x() {}\n")
    extra = (
        "[lsp.servers.rust]\n"
        f"command = {toml_value(fake_command())}\n"
        "root_markers = ['Cargo.toml']\n"
        "ready = 'immediate'\n"
    )
    config = write_config(tmp_path, extra=extra)
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path, wait=3.0)
        assert result.status == "ok", result.reason
        assert result.client is not None
        cargo_toml.write_text('[package]\nname = "p"\nversion = "0.2.0"\nedition = "2021"\n')
        await manager.note_changed([cargo_toml, cargo_lock])
        watched = await result.client.request("test/watched")
        uris = {change["uri"] for change in watched}
        assert file_uri(cargo_toml) in uris
        assert file_uri(cargo_lock) in uris
        result.release()
    finally:
        await manager.close()


async def test_all_watch_event_marks_entries_stale_and_acquire_replaces_server(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root)
    config = write_config(tmp_path, python_command=fake_command(), python_ready="immediate")
    manager, _watches, _now = make_manager(config)
    first = await manager.acquire(path, wait=2.0)
    waiter = None
    try:
        assert first.status == "ok" and first.client is not None
        old_pid = first.client.pid
        assert old_pid is not None
        await manager._handle_watch_event("files.changed", {"workspace": str(root), "paths": [], "all": True})
        rows = await manager.status()
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "indexing"
        assert "bulk" in (python["reason"] or "")

        busy = await manager.acquire(path, wait=0.2)
        assert busy.status == "indexing"
        assert busy.client is None
        assert "stale" in (busy.reason or "") or "bulk" in (busy.reason or "")
        assert "active" in (busy.reason or "")
        busy.release()

        waiter = asyncio.create_task(manager.acquire(path, wait=3.0))
        await asyncio.sleep(0.1)
        first.release()
        fresh = await waiter
        waiter = None
        assert fresh.status == "ok", fresh.reason
        assert fresh.client is not None
        new_pid = fresh.client.pid
        assert new_pid != old_pid
        assert await fresh.client.request("test/initialize_count") == 1
        fresh.release()
        await gone(old_pid)

        await manager._handle_watch_event("files.changed", {"workspace": str(root), "paths": [], "all": True})
        rows = await manager.status()
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "indexing"
        fresh2 = await manager.acquire(path, wait=3.0)
        assert fresh2.status == "ok", fresh2.reason
        assert fresh2.client is not None
        assert fresh2.client.pid != new_pid
        assert await fresh2.client.request("test/initialize_count") == 1
        fresh2.release()
        await gone(new_pid)
    finally:
        first.release()
        if waiter is not None:
            waiter.cancel()
            await asyncio.gather(waiter, return_exceptions=True)
        await manager.close()


async def test_status_moves_indexing_to_running_without_second_acquire(tmp_path):
    root = tmp_path / "proj"
    path = make_project(root)
    config = write_config(
        tmp_path,
        python_command=fake_command(),
        python_ready="server_status",
        python_env={"FAKE_STATUS_DELAY": "1.5"},
    )
    manager, _watches, _now = make_manager(config)
    try:
        result = await manager.acquire(path, wait=0.6)
        assert result.status == "indexing", result.reason
        rows = await manager.status()
        python = next(row for row in rows if row["language"] == "python")
        assert python["state"] == "indexing"

        async def running_row():
            rows = await manager.status()
            row = next(row for row in rows if row["language"] == "python")
            return row if row["state"] == "running" else None

        row = await wait_until(running_row, timeout=3.0)
        assert row["state"] == "running"
        assert row["reason"] is None
        result.release()
    finally:
        await manager.close()


async def test_status_rows_keep_their_order_as_servers_start(tmp_path):
    root = tmp_path / "proj"
    make_project(root)
    (root / "a.demo").write_text("x\n", encoding="utf-8")
    config = write_config(tmp_path, extra="\n".join([
        "[lsp.servers.demo]", f"command = {toml_value(fake_command())}", 'extensions = [".demo"]',
        'root_markers = ["pyproject.toml"]']))
    manager, _watches, _now = make_manager(config)
    try:
        before = [row["language"] for row in await manager.status()]
        assert before == ["python", "rust", "demo"]
        result = await manager.acquire(root / "a.demo")
        assert result.status == "ok", result.reason
        result.release()
        rows = await manager.status()
        assert [row["language"] for row in rows] == before and rows[-1]["state"] == "running"
    finally:
        await manager.close()


def test_runtime_tool_changed_paths_returns_early_without_manager(tmp_path):
    from nexus.runtime import Runtime
    from nexus.tools.base import ToolContext

    root = tmp_path / "proj"
    make_project(root)
    runtime = Runtime.__new__(Runtime)
    runtime._lsp_manager = None
    ctx = ToolContext(workspace=root)
    patch = "*** Begin Patch\n*** Update File: sample.py\n@@\n-x = 1\n+x = 2\n*** End Patch\n"
    assert runtime._tool_changed_paths("patch", {"patch": patch}, ctx) == []
    assert runtime._tool_changed_paths("edit", {"path": "sample.py"}, ctx) == []


async def _waiting_callers(tmp_path, count: int, delay: str):
    config = write_config(tmp_path, python_command=fake_command(), python_env={"FAKE_INIT_DELAY": delay})
    manager, _watches, _ = make_manager(config)
    path = make_project(tmp_path / "proj")
    callers = [asyncio.create_task(manager.acquire(path)) for _ in range(count)]

    async def spawned():
        return any(entry.client is not None and entry.client.pid is not None for entry in manager.entries.values())

    await wait_until(spawned)
    await asyncio.sleep(0.1)  # let every caller reach the shared start
    assert not any(caller.done() for caller in callers)
    (entry,) = manager.entries.values()
    return manager, config, callers, entry


@pytest.mark.parametrize("how", ["stop", "reconcile"])
async def test_caller_waiting_on_a_stopped_start_gets_unavailable(tmp_path, how):
    manager, config, (caller,), entry = await _waiting_callers(tmp_path, 1, "30")
    try:
        pid = entry.client.pid
        if how == "stop":
            assert await manager.stop("python") == 1
        else:
            config.set_lsp_server_enabled("python", False)
            assert await manager.reconcile() == 1
        result = await caller
        assert (result.status, result.reason, result.client) == ("unavailable", "the language server was stopped", None)
        await gone(pid)
    finally:
        await manager.close()


async def test_cancelled_caller_propagates_and_leaves_the_shared_start(tmp_path):
    manager, _config, (first, second), entry = await _waiting_callers(tmp_path, 2, "0.5")
    try:
        first.cancel()
        with pytest.raises(asyncio.CancelledError):
            await first
        assert not entry.start_task.cancelled()
        result = await second
        assert result.status == "ok", result.reason
        result.release()
    finally:
        await manager.close()


async def test_caller_cancelled_while_the_start_is_stopped_still_propagates(tmp_path):
    manager, _config, (caller,), entry = await _waiting_callers(tmp_path, 1, "30")
    try:
        entry.start_task.cancel()
        caller.cancel()
        with pytest.raises(asyncio.CancelledError):
            await caller
    finally:
        await manager.close()
