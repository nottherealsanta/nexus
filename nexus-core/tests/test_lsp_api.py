"""The language-server API, reconciliation with config, and the doctor rows (step 16.4)."""
import asyncio

import httpx
import pytest
from conftest import remembering
from test_lsp_manager import (
    _fast_rust_lookup,  # noqa: F401 - autouse fixture
    fake_command,
    gone,
    make_manager,
    make_project,
    write_config,
)
from test_mcp import Scripted

from nexus import doctor
from nexus import runtime as runtime_module
from nexus.config import ConfigFile
from nexus.server import build_app, make_runtime
from nexus.store import Store


@pytest.fixture
async def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    yield rt, client, home
    await client.aclose()
    await rt.shutdown()


def _row(body, language="python"):
    return next(row for row in body["servers"] if row["language"] == language)


async def _start(rt, tmp_path) -> int:
    result = await rt.lsp.acquire(make_project(tmp_path / "proj"))
    assert result.status == "ok", result.reason
    pid = result.client.pid
    result.release()
    return pid


async def test_get_with_lsp_off_starts_nothing(env):
    rt, client, _home = env
    response = await client.get("/api/lsp")
    assert response.status_code == 200
    body = response.json()
    assert set(body) == {"enabled", "servers"} and body["enabled"] is False
    assert [row["language"] for row in body["servers"]] == ["python", "rust"]
    for row in body["servers"]:
        assert set(row) == {"language", "enabled", "state", "pid", "memory_mb", "root", "reason",
                            "install_command", "server"}
        assert row["state"] == "disabled" and row["pid"] is None
    assert rt.lsp.entries == {} and rt.lsp._file_watches is None and rt.lsp._maintenance is None


async def test_get_with_lsp_on_shows_the_running_server(env, tmp_path):
    rt, client, home = env
    write_config(home, python_command=fake_command())
    pid = await _start(rt, tmp_path)
    body = (await client.get("/api/lsp")).json()
    print(body)
    row = _row(body)
    assert body["enabled"] is True
    assert (row["state"], row["enabled"], row["pid"]) == ("running", True, pid)
    assert row["roots"] == [row["root"]] == [str(tmp_path / "proj")]


ORIGINAL = """# top comment
[lsp]
enabled = true   # keep me
max_servers = 3

# about python
[lsp.servers.python]
command = ["ty", "server"]
env = { API_TOKEN = "s3cret-value" }
enabled = true # switch

[mcp]
max_listed_tools = 5
"""


async def test_patch_writes_only_that_switch_and_keeps_everything_else(env):
    rt, client, home = env
    path = home / "config.toml"
    path.write_text(ORIGINAL)
    before = ConfigFile(path).read()["revision"]
    published = []
    publish = rt.bus.publish

    def record(kind, data=None, **kwargs):
        published.append(kind)
        return publish(kind, data, **kwargs)

    rt.bus.publish = record
    response = await client.patch("/api/lsp/python", json={"enabled": False})
    assert response.status_code == 200
    assert path.read_text() == ORIGINAL.replace("enabled = true # switch", "enabled = false # switch")
    assert "s3cret-value" not in response.text
    assert _row(response.json())["enabled"] is False
    assert ConfigFile(path).read()["revision"] != before
    assert "config.changed" in published

    # A built-in with no table gets one holding only `enabled`.
    assert (await client.patch("/api/lsp/rust", json={"enabled": False})).status_code == 200
    assert ConfigFile(path).lsp_servers()["rust"] == {"enabled": False}
    assert 'env = { API_TOKEN = "s3cret-value" }' in path.read_text()


async def test_config_patch_refuses_lsp_servers_so_a_masked_secret_cannot_be_written(env):
    _rt, client, home = env
    path = home / "config.toml"
    path.write_text(ORIGINAL)
    config = (await client.get("/api/config")).json()
    servers = config["values"]["lsp"]["servers"]
    assert servers["python"]["env"] == {"API_TOKEN": "********"}
    response = await client.patch("/api/config", json={"expected_revision": config["revision"],
                                                      "set": {"lsp.servers": servers}})
    assert response.status_code == 400 and response.json() == {"error": "invalid setting: lsp.servers"}
    assert path.read_text() == ORIGINAL


@pytest.mark.parametrize("text", [
    "",
    "[lsp]\nenabled = true\n",
    "[lsp]\nservers = {}\n",
    "lsp.enabled = true\n",
    "[lsp]\nenabled = true\n[mcp]\nmax_listed_tools = 5\n[lsp.servers.python]\nenv = {}\n",
])
def test_switch_written_into_any_table_shape(tmp_path, text):
    path = tmp_path / "config.toml"
    path.write_text(text)
    config = ConfigFile(path)
    old = config.lsp_servers()
    for language in ("rust", "python"):
        config.set_lsp_server_enabled(language, False)
    assert config.read()["errors"] == []
    assert config.lsp_servers()["rust"] == {"enabled": False}
    assert config.lsp_servers()["python"] == {**old.get("python", {}), "enabled": False}


async def test_unknown_language_and_bad_body_are_rejected(env):
    _rt, client, home = env
    assert (await client.patch("/api/lsp/cobol", json={"enabled": True})).status_code == 404
    assert (await client.post("/api/lsp/cobol/stop")).status_code == 404
    for body in ({"enabled": "no"}, {"enabled": 0}, {}):
        response = await client.patch("/api/lsp/python", json=body)
        assert response.status_code == 400 and "error" in response.json()
    assert not (home / "config.toml").exists()


async def test_disabling_a_language_stops_its_server(env, tmp_path):
    rt, client, home = env
    write_config(home, python_command=fake_command())
    pid = await _start(rt, tmp_path)
    body = (await client.patch("/api/lsp/python", json={"enabled": False})).json()
    assert _row(body)["state"] == "disabled"
    await gone(pid)


async def test_disabling_lsp_in_config_stops_servers(env, tmp_path):
    rt, client, home = env
    write_config(home, python_command=fake_command())
    pid = await _start(rt, tmp_path)
    revision = (await client.get("/api/config")).json()["revision"]
    response = await client.patch("/api/config", json={"expected_revision": revision,
                                                      "set": {"lsp.enabled": False}})
    assert response.status_code == 200
    assert rt.lsp.entries == {}
    await gone(pid)


async def test_config_patch_does_not_construct_the_manager(env):
    rt, client, _home = env
    revision = (await client.get("/api/config")).json()["revision"]
    response = await client.patch("/api/config", json={"expected_revision": revision,
                                                      "set": {"lsp.enabled": False}})
    assert response.status_code == 200 and rt._lsp_manager is None


async def test_stop_leaves_the_language_enabled(env, tmp_path):
    rt, client, home = env
    write_config(home, python_command=fake_command())
    pid = await _start(rt, tmp_path)
    before = (home / "config.toml").read_bytes()
    body = (await client.post("/api/lsp/python/stop")).json()
    assert body["stopped"] == 1
    assert (_row(body)["enabled"], _row(body)["state"]) == (True, "ready")
    assert (home / "config.toml").read_bytes() == before
    await gone(pid)


@pytest.mark.parametrize("change", ["global", "language", "removed"])
async def test_maintenance_reconciles_a_hand_edit(tmp_path, change):
    extra = ("[lsp.servers.custom]\ncommand = " + str(fake_command()).replace("'", '"')
             + "\nextensions = ['.py']\nroot_markers = ['pyproject.toml']\n")
    manager, _watches, _ = make_manager(write_config(tmp_path, extra=extra))
    manager._tick_seconds = 0.05
    try:
        result = await manager.acquire(make_project(tmp_path / "proj"), language="custom")
        assert result.status == "ok", result.reason
        pid = result.client.pid
        result.release()
        if change == "global":
            write_config(tmp_path, enabled=False, extra=extra)
        elif change == "language":
            write_config(tmp_path, extra=extra + "enabled = false\n")
        else:
            write_config(tmp_path)
        await gone(pid)
        assert manager.entries == {}
    finally:
        await manager.close()


async def test_status_shows_a_live_process_until_it_has_stopped(tmp_path):
    manager, _watches, _ = make_manager(write_config(tmp_path, python_command=fake_command()))
    try:
        result = await manager.acquire(make_project(tmp_path / "proj"))
        client, pid = result.client, result.client.pid
        result.release()
        write_config(tmp_path, enabled=False, python_command=fake_command())
        row = _row({"servers": await manager.status()})
        assert (row["state"], row["enabled"], row["pid"]) == ("running", False, pid)

        release, shutdown = asyncio.Event(), client.shutdown

        async def slow_shutdown(**kwargs):
            await release.wait()
            await shutdown(**kwargs)

        client.shutdown = slow_shutdown
        stopping = asyncio.create_task(manager.reconcile())
        while manager.entries:
            await asyncio.sleep(0.01)
        assert _row({"servers": await manager.status()})["pid"] == pid
        release.set()
        assert await stopping == 1
        assert _row({"servers": await manager.status()})["state"] == "disabled"
        await gone(pid)
    finally:
        await manager.close()


def _server(language, state, **more):
    return {"language": language, "enabled": True, "state": state, "pid": None, "memory_mb": None, "root": None,
            "reason": None, "install_command": "install it", "server": None, **more}


def test_doctor_lists_servers(monkeypatch):
    body = {"enabled": True, "servers": [
        _server("python", "running", pid=7, memory_mb=120, root="/p", server="/bin/ty"),
        _server("rust", "failed", reason="exited"),
        _server("go", "not_installed", reason="not found"),
    ]}
    monkeypatch.setattr(doctor, "_get", lambda found, path: body if path == "/api/lsp" else None)
    rows = doctor.check_lsp({"url": "u"})
    assert [(row["name"], row["status"]) for row in rows] == [
        ("lsp python", "ok"), ("lsp rust", "fail"), ("lsp go", "warn")]
    assert rows[0]["detail"] == "running; enabled; pid 7; 120 MB; /p; /bin/ty"
    assert "exited" in rows[1]["detail"]
    assert "install: install it" in rows[2]["detail"]


def test_doctor_off_and_core_not_running(monkeypatch):
    monkeypatch.setattr(doctor, "_get", lambda found, path: {"enabled": False, "servers": [_server("python", "disabled")]})
    assert doctor.check_lsp({"url": "u"}) == [{"name": "lsp", "status": "ok", "detail": "off"}]
    assert [row["status"] for row in doctor.check_lsp(None)] == ["warn"]
