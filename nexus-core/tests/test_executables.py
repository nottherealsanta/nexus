"""Executable lookup and version probing, used by grep, doctor, startup and Settings > Tools."""
from __future__ import annotations

import os
import sys

import httpx
import pytest
from conftest import remembering

from nexus import executables, searchservice
from nexus.server import build_app, make_runtime
from nexus.store import Store
from nexus.tools import ToolContext
from nexus.tools.grep import run as grep


def _script(path, body: str = "", *, version: str | None = None) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    if version is not None:
        body = f"if '--version' in sys.argv:\n    print({version!r})\n    raise SystemExit(0)\n" + body
    path.write_text(f"#!{sys.executable}\nimport sys\n{body}")
    path.chmod(0o755)
    return str(path)


@pytest.fixture(autouse=True)
def _no_system_fallbacks(monkeypatch, tmp_path):
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.setenv("HOMEBREW_PREFIX", str(tmp_path / "brew"))
    monkeypatch.setattr(executables, "SYSTEM_FALLBACK_DIRS", ())


def test_find_rg_on_path(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    rg = _script(bin_dir / "rg", version="ripgrep 16.0.0")
    monkeypatch.setenv("PATH", str(bin_dir))
    assert executables.find("rg") == rg
    assert executables.version(rg) == "16.0.0"


def test_find_rg_only_in_a_fallback_folder(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    prefix_rg = _script(tmp_path / "brew" / "bin" / "rg", version="ripgrep 16.0.0")
    assert executables.find("rg") == prefix_rg
    # The remaining fallback folders, in order: ~/.local/bin then ~/.cargo/bin.
    (tmp_path / "brew" / "bin" / "rg").unlink()
    local_rg = _script(tmp_path / "home" / ".local" / "bin" / "rg")
    assert executables.find("rg") == local_rg
    (tmp_path / "home" / ".local" / "bin" / "rg").unlink()
    cargo_rg = _script(tmp_path / "home" / ".cargo" / "bin" / "rg")
    assert executables.find("rg") == cargo_rg


def test_find_rg_missing(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", str(tmp_path / "empty"))
    assert executables.find("rg") is None
    assert executables.ripgrep_status()["found"] is False


def test_version_none_when_version_command_fails(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", str(tmp_path))
    rg = _script(tmp_path / "rg", "raise SystemExit(2)\n")
    assert executables.find("rg") == rg
    assert executables.version(rg) is None
    status = executables.ripgrep_status()
    assert status["found"] is True and status["path"] == rg and status["version"] is None


def test_install_command_uses_the_package_manager_found(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", str(tmp_path))
    for manager, expected in [
        ("brew", "brew install ripgrep"),
        ("apt", "sudo apt install ripgrep"),
        ("dnf", "sudo dnf install ripgrep"),
        ("pacman", "sudo pacman -S ripgrep"),
    ]:
        _script(tmp_path / manager)
        assert executables.install_command("ripgrep") == expected
        (tmp_path / manager).unlink()
    assert executables.install_command("ripgrep") == "cargo install ripgrep"


def test_version_cache_is_keyed_by_path_and_mtime(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", str(tmp_path))
    rg = _script(tmp_path / "rg", version="ripgrep 14.0.0")
    assert executables.version(rg) == "14.0.0"
    # Rewriting changes the modification time, so the next probe sees the new version.
    _script(tmp_path / "rg", version="ripgrep 16.0.0")
    stat = os.stat(rg)
    os.utime(rg, ns=(stat.st_atime_ns, stat.st_mtime_ns + 1_000_000_000))
    assert executables.version(rg) == "16.0.0"


def _fake_rg(path, marker):
    return _script(path, (
        f"from pathlib import Path\n"
        f"Path({str(marker)!r}).write_text('used')\n"
        "sys.stdout.write('./hello.txt\\0' '1:needle\\n')\n"
    ), version="ripgrep 16.0.0")


async def test_grep_uses_rg_from_a_fallback_with_minimal_path(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", "/nonexistent")
    marker = tmp_path / "marker"
    _fake_rg(tmp_path / "brew" / "bin" / "rg", marker)
    workspace = tmp_path / "ws"
    workspace.mkdir()
    (workspace / "hello.txt").write_text("needle\n")
    ctx = ToolContext(workspace)
    assert await grep({"pattern": "needle"}, ctx) == "hello.txt:1:needle"
    assert marker.read_text() == "used"


@pytest.fixture
def installing_env(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", "/nonexistent")
    home = tmp_path / "nexus-home"
    home.mkdir(mode=0o700)
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    searchservice._clear_start()
    monkeypatch.setattr(searchservice, "_answers", lambda url: False)
    monkeypatch.setattr(searchservice, "_runtime", lambda: "container")
    monkeypatch.setattr(searchservice, "runtime_status",
                        lambda: {"kind": "container", "state": "ready", "detail": "Apple container"})
    monkeypatch.setattr(searchservice, "_exists", lambda runtime: False)
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    app = build_app(rt, token="t", url="http://test")
    workspace = tmp_path / "ws"
    workspace.mkdir()
    (workspace / "hello.txt").write_text("needle\n")
    return tmp_path, rt, app, ToolContext(workspace)


async def test_installing_rg_while_core_runs_changes_grep_and_the_services_row(installing_env, monkeypatch):
    tmp_path, rt, app, ctx = installing_env
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    try:
        before = (await client.get("/api/services")).json()
        row = next(r for r in before["services"] if r["id"] == "ripgrep")
        assert row["found"] is False and row["path"] is None
        assert await grep({"pattern": "needle"}, ctx) == "hello.txt:1:needle"

        marker = tmp_path / "marker"
        rg = _fake_rg(tmp_path / "brew" / "bin" / "rg", marker)
        monkeypatch.setenv("PATH", "/nonexistent")
        after = (await client.get("/api/services")).json()
        row = next(r for r in after["services"] if r["id"] == "ripgrep")
        assert row == {"id": "ripgrep", "label": "ripgrep", "found": True, "path": rg,
                       "version": "16.0.0", "install_command": row["install_command"]}
        assert await grep({"pattern": "needle"}, ctx) == "hello.txt:1:needle"
        assert marker.read_text() == "used"
    finally:
        await client.aclose()
        await rt.shutdown()
        searchservice._clear_start()
