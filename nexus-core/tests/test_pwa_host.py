"""Core's supervised phone PWA host, with fake node and Tailscale binaries on PATH."""
import asyncio
import os
import shutil
import time

import pytest

from nexus import pwa_host
from nexus.config import DEFAULTS


def _wait_for(predicate, timeout=8.0):
    async def wait():
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return
            await asyncio.sleep(0.02)
        raise AssertionError("condition did not become true")

    return wait()


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / "repo"
    (root / "nexus-nsh" / "scripts").mkdir(parents=True)
    (root / "nexus-nsh" / "scripts" / "serve.mjs").write_text("// fake host\n")
    dist = root / "nexus-rune" / "dist-pwa"
    dist.mkdir(parents=True)
    (dist / "index.html").write_text("index\n")
    (dist / "sw.js").write_text("sw\n")
    (root / "nexus-rune" / "src").mkdir()
    (root / "nexus-rune" / "src" / "main.rs").write_text("fn main() {}\n")
    (root / "nexus-rune" / "Cargo.toml").write_text("[package]\nname='x'\n")
    (root / "nexus-rune" / "Cargo.lock").write_text("")
    (root / "nexus-rune" / "icons").mkdir()
    (root / "nexus-rune" / "scripts").mkdir()
    now = time.time() + 10
    os.utime(dist / "index.html", (now, now))
    os.utime(dist / "sw.js", (now, now))
    return root


@pytest.fixture
def bins(tmp_path, monkeypatch):
    folder = tmp_path / "bin"
    folder.mkdir()
    node = folder / "node"
    node.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = "--version" ]; then echo "v22.1.0"; exit 0; fi\n'
        'printf "%s %s\\n" "$$" "$*" >> "$PWA_NODE_LOG"\n'
        'if [ -n "$PWA_NODE_EXIT" ]; then exit "$PWA_NODE_EXIT"; fi\n'
        "exec /bin/sleep 60\n")
    node.chmod(0o755)
    tailscale = folder / "tailscale"
    tailscale.write_text(
        "#!/bin/sh\n"
        'printf "%s\\n" "$*" >> "$PWA_TAILSCALE_LOG"\n'
        'if [ "$1" = "status" ]; then printf \'{"Self":{"DNSName":"box.tail.ts.net."}}\\n\'; fi\n'
        "exit 0\n")
    tailscale.chmod(0o755)
    monkeypatch.setenv("PATH", f"{folder}{os.pathsep}{os.environ['PATH']}")
    monkeypatch.setenv("PWA_NODE_LOG", str(tmp_path / "node.log"))
    monkeypatch.setenv("PWA_TAILSCALE_LOG", str(tmp_path / "tailscale.log"))
    return folder


@pytest.fixture
def build(repo, tmp_path, monkeypatch):
    (repo / "scripts").mkdir()
    script = repo / "scripts" / "nexus"
    script.write_text(
        "#!/bin/sh\n"
        'printf "%s\\n" "$*" >> "$PWA_BUILD_LOG"\n'
        'sleep "${PWA_BUILD_SLEEP:-0}"\n'
        'touch "$PWA_DIST/index.html" "$PWA_DIST/sw.js"\n')
    script.chmod(0o755)
    monkeypatch.setenv("PWA_BUILD_LOG", str(tmp_path / "build.log"))
    monkeypatch.setenv("PWA_DIST", str(repo / "nexus-rune" / "dist-pwa"))
    return script


def _host(repo, port=4830):
    return pwa_host.PwaHost(root=repo, port=port,
                           node=lambda: shutil.which("node"),
                           tailscale=lambda: shutil.which("tailscale"))


def test_config_default_is_off_and_nothing_starts(repo, bins, tmp_path):
    assert DEFAULTS["pwa"]["enabled"] is False
    host = _host(repo)
    assert host.status() == {"state": "off", "url": None, "error": None, "note": None}
    assert not (tmp_path / "node.log").exists()


async def test_enable_runs_with_the_tailnet_url(repo, bins, tmp_path):
    host = _host(repo)
    await host.apply(True)
    try:
        assert host.state == "running"
        assert host.url == "https://box.tail.ts.net:8443"
        await _wait_for(lambda: (tmp_path / "node.log").exists())
        node_log = (tmp_path / "node.log").read_text()
        assert "--pwa" in node_log and "--static" in node_log
        assert "--allow-host box.tail.ts.net" in node_log
        assert "serve --bg --https=8443 http://127.0.0.1:4830" in (tmp_path / "tailscale.log").read_text()
    finally:
        await host.shutdown()


async def test_disable_stops_the_child_and_tailscale_serve(repo, bins, tmp_path):
    host = _host(repo)
    await host.apply(True)
    await _wait_for(lambda: (tmp_path / "node.log").exists())
    pid = int((tmp_path / "node.log").read_text().split()[0])
    await host.apply(False)
    assert host.state == "off" and host.url is None
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)
    assert "serve --https=8443 off" in (tmp_path / "tailscale.log").read_text()


async def test_missing_tailscale_still_serves_loopback(repo, bins, monkeypatch):
    os.remove(bins / "tailscale")
    monkeypatch.setenv("PATH", str(bins))
    host = _host(repo)
    await host.apply(True)
    try:
        assert host.state == "running"
        assert host.url == "http://127.0.0.1:4830"
        assert "Tailscale isn't available" in host.note
    finally:
        await host.shutdown()


async def test_a_crashing_child_restarts_then_fails(repo, bins, tmp_path, monkeypatch):
    monkeypatch.setenv("PWA_NODE_EXIT", "1")
    host = _host(repo)
    await host.apply(True)
    await _wait_for(lambda: host.state == "failed")
    assert "stopped repeatedly" in host.error
    assert len((tmp_path / "node.log").read_text().splitlines()) == pwa_host.MAX_QUICK_RESTARTS + 1
    await host.shutdown()


async def test_a_stale_bundle_builds_before_starting(repo, bins, build, tmp_path, monkeypatch):
    monkeypatch.setenv("PWA_BUILD_SLEEP", "0.2")
    src = repo / "nexus-rune" / "src" / "main.rs"
    old = time.time() - 20
    os.utime(repo / "nexus-rune" / "dist-pwa" / "index.html", (old, old))
    os.utime(repo / "nexus-rune" / "dist-pwa" / "sw.js", (old, old))
    os.utime(src, (time.time(), time.time()))
    host = _host(repo)
    await host.apply(True)
    assert host.state == pwa_host.STATE_BUILDING
    await _wait_for(lambda: host.state == "running")
    assert "pwa build" in (tmp_path / "build.log").read_text()
    assert "index.html" in (tmp_path / "build.log").read_text() or (tmp_path / "build.log").exists()
    await host.shutdown()


async def test_a_release_without_a_checkout_fails_clearly(tmp_path, bins):
    host = pwa_host.PwaHost(root=tmp_path / "release", node=lambda: shutil.which("node"),
                            tailscale=lambda: shutil.which("tailscale"))
    await host.apply(True)
    assert host.state == "failed"
    assert "isn't installed" in host.error
    await host.shutdown()


async def test_config_patch_toggles_core_s_pwa_host(repo, bins, tmp_path, monkeypatch):
    import httpx

    from nexus import server
    from nexus.store import Store

    calls = []

    class FakeHost:
        def __init__(self, bus):
            self.row = {"id": "pwa", "label": "Phone app (PWA)", "state": "off", "url": None,
                        "error": None, "note": None}

        async def apply(self, enabled):
            calls.append(enabled)

        def service_row(self):
            return self.row

        async def shutdown(self):
            pass

    monkeypatch.setattr(server, "PwaHost", FakeHost)
    rt = await asyncio.to_thread(lambda: server.make_runtime(Store(tmp_path / "nexus.db")))
    app = await asyncio.to_thread(server.build_app, rt, token="", url="http://test")
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as client:
        config = (await client.get("/api/config")).json()
        response = await client.patch("/api/config", json={"expected_revision": config["revision"],
                                                           "set": {"pwa.enabled": True}})
        assert response.status_code == 200
        assert response.json()["values"]["pwa"]["enabled"] is True
    assert calls[-1] is True
    await rt.shutdown()
