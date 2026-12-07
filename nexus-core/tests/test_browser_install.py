"""Nexus Browser install, launch arguments, extension copy and the new browser API shapes."""
import base64
import hashlib
import json
import os
import sys
import zipfile
from pathlib import Path

import httpx
import pytest
from conftest import remembering
from test_mcp import Scripted

from nexus import browser as browser_control
from nexus import browser_install, browser_launcher
from nexus import runtime as runtime_module
from nexus.server import build_app, make_runtime
from nexus.store import Store

BUILD = browser_install.Build("testplat", "chrome-test.zip", ("chrome-test", "chrome"))
VERSION = "9.9.9"


@pytest.fixture
def scratch(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    return home


def _archive() -> tuple[bytes, str]:
    import io
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as bundle:
        executable = zipfile.ZipInfo("chrome-test/chrome")
        executable.external_attr = 0o100755 << 16
        bundle.writestr(executable, "#!/bin/sh\nexit 0\n")
        link = zipfile.ZipInfo("chrome-test/current")
        link.external_attr = 0o120777 << 16
        bundle.writestr(link, "chrome")
    payload = buffer.getvalue()
    return payload, base64.b64encode(hashlib.md5(payload).digest()).decode()


def _client(payload: bytes, md5: str, *, size: int | None = None):
    def handler(request: httpx.Request) -> httpx.Response:
        if "/storage/v1/" in request.url.path:
            return httpx.Response(200, json={"size": len(payload) if size is None else size, "md5Hash": md5})
        return httpx.Response(200, content=payload)
    return lambda: httpx.AsyncClient(transport=httpx.MockTransport(handler), follow_redirects=True)


async def test_install_downloads_verifies_and_renames_atomically(scratch):
    payload, md5 = _archive()
    seen = []
    installer = browser_install.Installer(version=VERSION, build_=BUILD, client_factory=_client(payload, md5))
    await installer.run(lambda data: seen.append(data))

    assert installer.state == "ready"
    installed = browser_install.binary(VERSION, BUILD)
    assert installed is not None and os.access(installed, os.X_OK)
    assert (installed.parent / "current").is_symlink()
    assert seen[0]["state"] == "downloading" and seen[-1]["state"] == "ready"
    assert seen[-1]["bytes"] == len(payload) and seen[-1]["total"] == len(payload)
    assert not list(browser_install.chromium_root().glob(".install-*"))


async def test_an_md5_mismatch_is_broken_and_cleans_its_temporary_files(scratch):
    payload, _ = _archive()
    wrong = base64.b64encode(hashlib.md5(b"not the archive").digest()).decode()
    seen = []
    installer = browser_install.Installer(version=VERSION, build_=BUILD, client_factory=_client(payload, wrong))
    with pytest.raises(browser_install.VerifyError):
        await installer.run(lambda data: seen.append(data))

    assert installer.state == "broken" and "checksum" in installer.error
    assert seen[-1]["state"] == "broken" and "checksum" in seen[-1]["error"]
    directory = browser_install.install_dir(VERSION)
    assert (directory / ".failed").is_file()
    assert browser_install.binary(VERSION, BUILD) is None
    assert not list(browser_install.chromium_root().glob(".install-*"))


async def test_a_size_mismatch_is_also_verified(scratch):
    payload, md5 = _archive()
    installer = browser_install.Installer(version=VERSION, build_=BUILD,
                                          client_factory=_client(payload, md5, size=len(payload) + 5))
    with pytest.raises(browser_install.VerifyError):
        await installer.run()
    assert installer.state == "broken" and "expected" in installer.error


async def test_a_ready_install_is_reused_without_a_download(scratch):
    payload, md5 = _archive()
    first = browser_install.Installer(version=VERSION, build_=BUILD, client_factory=_client(payload, md5))
    await first.run()
    calls = []

    def forbidden() -> httpx.AsyncClient:
        calls.append(True)
        raise AssertionError("a ready install must not download again")
    second = browser_install.Installer(version=VERSION, build_=BUILD, client_factory=forbidden)
    await second.run()
    assert second.state == "ready" and not calls


def test_launch_arguments_are_the_spike_recipe(tmp_path):
    profile, extension = tmp_path / "profile", tmp_path / "extension"
    args = browser_launcher.launch_args(Path("/chrome"), profile, extension, headless=False)
    for flag in (f"--user-data-dir={profile}", "--remote-debugging-port=0", "--no-first-run",
                 "--no-default-browser-check", "--no-startup-window", f"--load-extension={extension}",
                 f"--disable-extensions-except={extension}", "--disable-background-timer-throttling",
                 "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows",
                 "--use-mock-keychain"):
        assert flag in args
    assert "--headless=new" not in args and "--window-size=1440,900" not in args

    headless = browser_launcher.launch_args(Path("/chrome"), profile, None, headless=True)
    assert "--headless=new" in headless and "--window-size=1440,900" in headless
    assert not [a for a in headless if a.startswith("--load-extension")]


def test_display_detection_decides_headed_or_headless(monkeypatch):
    monkeypatch.setenv("SSH_CONNECTION", "1 2 3 4")
    monkeypatch.setattr(browser_launcher.sys, "platform", "darwin")
    assert browser_launcher.headless() is True
    monkeypatch.delenv("SSH_CONNECTION")
    assert browser_launcher.headless() is False

    monkeypatch.setattr(browser_launcher.sys, "platform", "linux")
    monkeypatch.delenv("DISPLAY", raising=False)
    monkeypatch.delenv("WAYLAND_DISPLAY", raising=False)
    assert browser_launcher.headless() is True
    monkeypatch.setenv("DISPLAY", ":0")
    assert browser_launcher.headless() is False
    monkeypatch.setattr(browser_launcher.sys, "platform", "win32")
    monkeypatch.delenv("DISPLAY")
    assert browser_launcher.headless() is False


def test_the_packaged_extension_is_copied_and_refreshed(tmp_path, monkeypatch, scratch):
    source = tmp_path / "packaged"
    (source / "nested").mkdir(parents=True)
    (source / "manifest.json").write_text('{"manifest_version": 3, "name": "Nexus", "version": "0.1.0"}')
    (source / "background.js").write_text("// one")
    (source / "nested" / "content.js").write_text("// one")
    monkeypatch.setattr(browser_install, "PACKAGE_EXTENSION", source)

    destination = browser_install.ensure_extension()
    assert destination == browser_install.extension_dir()
    assert (destination / "manifest.json").is_file() and (destination / "nested" / "content.js").read_text() == "// one"

    (source / "nested" / "content.js").write_text("// two")
    again = browser_install.ensure_extension()
    assert again == destination and (destination / "nested" / "content.js").read_text() == "// two"


def test_the_packaged_skeleton_is_a_loadable_mv3_extension():
    directory = browser_install.packaged_extension()
    assert directory is not None
    manifest = json.loads((directory / "manifest.json").read_text())
    assert manifest["manifest_version"] == 3
    assert (directory / manifest["background"]["service_worker"]).is_file()
    assert all((directory / item["js"][0]).is_file() for item in manifest["content_scripts"])


@pytest.fixture
def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    rt.browser.command = (sys.executable, str(Path(__file__).parent / "fixtures" / "browser_fixture.py"))
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    return rt, client, home


async def test_api_reports_install_window_profile_and_extension(env, monkeypatch):
    rt, client, home = env
    monkeypatch.setattr(browser_control, "requirements", lambda mine: {
        "ok": True, "mode": "own", "uvx": "/bin/uvx", "browser": {"name": "Nexus Browser", "path": "/c"},
        "chrome": None, "package": browser_control.PACKAGE, "problems": [], "note": "n"})
    body = (await client.get("/api/browser")).json()
    assert body["install"]["state"] == "missing" and body["install"]["version"] == browser_install.VERSION
    assert body["window"] == "stopped" and body["extension"] is False
    assert body["profile"] == str(home / "browser" / "profile")
    assert body["ok"] and body["browser"]["name"] == "Nexus Browser"
    assert body["engine"]["selected"] == "auto"
    assert {"resolved", "live_viewer", "error"} <= set(body["engine"])
    await rt.shutdown()


async def test_install_endpoint_publishes_browser_install_events(env, monkeypatch):
    rt, client, _ = env
    events = []
    monkeypatch.setattr(rt.bus, "publish", lambda kind, data=None, **kw: events.append((kind, data)))

    def fake_start(publish):
        publish({"state": "downloading", "bytes": 1, "total": 2})
        publish({"state": "ready", "bytes": 2, "total": 2})
        return {"state": "downloading", "version": browser_install.VERSION, "path": "/x", "bytes": 1, "total": 2}
    monkeypatch.setattr(browser_install, "start", fake_start)

    response = await client.post("/api/browser/install")
    assert response.status_code == 202 and response.json()["state"] == "downloading"
    assert events == [("browser.install", {"state": "downloading", "bytes": 1, "total": 2}),
                      ("browser.install", {"state": "ready", "bytes": 2, "total": 2})]
    await rt.shutdown()


async def test_install_endpoint_is_409_while_already_installing(env, monkeypatch):
    rt, client, _ = env

    def busy(publish):
        raise browser_install.Busy("a Nexus Browser download is already running")
    monkeypatch.setattr(browser_install, "start", busy)
    response = await client.post("/api/browser/install")
    assert response.status_code == 409 and "already running" in response.json()["error"]
    await rt.shutdown()


async def test_clear_stops_and_deletes_the_profile_but_not_while_a_call_runs(env):
    rt, client, home = env
    profile = home / "browser" / "profile"
    profile.mkdir(parents=True)
    (profile / "Cookies").write_text("secret")
    async with rt.browser.nexus.lock:
        busy = await client.post("/api/browser/clear")
        assert busy.status_code == 409
    assert (profile / "Cookies").is_file()
    cleared = await client.post("/api/browser/clear")
    assert cleared.status_code == 204 and not profile.exists()
    await rt.shutdown()


def test_theme_is_copied_and_refreshed(scratch):
    destination = browser_install.ensure_theme()
    assert destination == browser_install.theme_dir()
    assert "theme" in json.loads((destination / "manifest.json").read_text())
    assert browser_install.ensure_theme() == destination


def test_launch_args_load_the_theme_next_to_the_extension(tmp_path):
    from nexus import browser_launcher
    args = browser_launcher.launch_args(tmp_path / "chrome", tmp_path / "p", tmp_path / "ext",
                                        headless=False, theme=tmp_path / "theme")
    assert f"--load-extension={tmp_path / 'ext'},{tmp_path / 'theme'}" in args


def test_prepare_app_is_a_noop_without_a_mac_app(scratch):
    linux = browser_install.Build("linux64", "chrome-linux64.zip", ("chrome-linux64", "chrome"))
    assert browser_install.prepare_app(VERSION, linux) is None


def test_engine_discovery_handles_binary_app_bundle_and_missing(tmp_path, monkeypatch):
    monkeypatch.delenv(browser_launcher.ENGINE_ENV, raising=False)
    assert browser_launcher.engine_binary() is None

    exe = tmp_path / "nexus-browser-engine"
    exe.write_text("#!/bin/sh\n")
    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(exe))
    assert browser_launcher.engine_binary() == exe
    assert browser_launcher.find_browser() == ("Nexus Browser", exe, True)

    app = tmp_path / "Nexus Browser Engine.app"
    macos = app / "Contents" / "MacOS"
    macos.mkdir(parents=True)
    app_exe = macos / "nexus-browser-engine"
    app_exe.write_text("#!/bin/sh\n")
    import plistlib
    with (app / "Contents" / "Info.plist").open("wb") as handle:
        plistlib.dump({"CFBundleExecutable": "nexus-browser-engine"}, handle)
    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(app))
    assert browser_launcher.engine_binary() == app_exe

    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(tmp_path / "missing"))
    with pytest.raises(browser_launcher.LaunchError):
        browser_launcher.engine_binary()


def test_installed_engine_discovery_and_pin_match(tmp_path, monkeypatch, scratch):
    monkeypatch.delenv(browser_launcher.ENGINE_ENV, raising=False)
    prefix = tmp_path / "prefix"
    monkeypatch.setenv("PREFIX", str(prefix))
    assert browser_launcher.engine_binary() is None

    install_sh = Path(__file__).resolve().parents[2] / "install.sh"
    pinned = next(
        line.split("=", 1)[1].strip()
        for line in install_sh.read_text(encoding="utf-8").splitlines()
        if line.startswith("ENGINE_VERSION=")
    )
    assert pinned == browser_install.ENGINE_VERSION

    exe = prefix / "lib" / "nexus" / "browser-engine" / browser_install.ENGINE_VERSION / "Nexus Browser Engine.app" / "Contents" / "MacOS" / "nexus-browser-engine"
    exe.parent.mkdir(parents=True)
    exe.write_text("#!/bin/sh\n", encoding="utf-8")
    assert browser_launcher.engine_binary() == exe
    assert browser_launcher.find_browser() == ("Nexus Browser", exe, True)
    assert browser_install.disk_status()["state"] == "ready"
    assert browser_control.requirements()["ok"] is True


async def test_install_engine_and_browser_init_from_file_base(tmp_path, monkeypatch, scratch):
    import io
    import tarfile

    prefix = tmp_path / "prefix"
    monkeypatch.setenv("PREFIX", str(prefix))
    monkeypatch.delenv(browser_launcher.ENGINE_ENV, raising=False)

    eng_os = "darwin" if sys.platform == "darwin" else "linux"
    import platform as plat_mod
    arch = "arm64" if plat_mod.machine().lower() in ("arm64", "aarch64") else "amd64"
    asset = f"nexus-browser-engine-{browser_install.ENGINE_VERSION}-{eng_os}-{arch}.tar.gz"
    rel = tmp_path / "mirror" / f"v{browser_install.ENGINE_VERSION}"
    rel.mkdir(parents=True)

    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        data = b"#!/bin/sh\necho ok\n"
        info = tarfile.TarInfo("Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine")
        info.size = len(data)
        info.mode = 0o755
        tar.addfile(info, io.BytesIO(data))
    payload = buf.getvalue()
    (rel / asset).write_bytes(payload)
    digest = hashlib.sha256(payload).hexdigest()
    (rel / "SHA256SUMS").write_text(f"{digest}  {asset}\n", encoding="utf-8")

    monkeypatch.setenv(browser_install.ENGINE_BASE_ENV, f"file://{tmp_path / 'mirror'}")
    found = await browser_install.install_engine()
    assert found is not None and found.is_file()
    assert browser_install.installed_engine_binary() == found

    # Tampered archive must fail verification and leave nothing installed
    (rel / asset).write_bytes(b"bad")
    with pytest.raises(browser_install.VerifyError, match="SHA256SUMS"):
        await browser_install.install_engine()


async def test_wait_gateway_follows_throwaway_profile(tmp_path):
    class Proc:
        pid = 4242
        returncode = None

    profile = tmp_path / "profile"
    profile.mkdir()
    fallback = tmp_path / "profile-throwaway" / "pid-4242"
    fallback.mkdir(parents=True)
    (fallback / "NexusGatewayPort").write_text("54321\n/devtools/abc/browser\n", encoding="utf-8")
    port, ws = await browser_launcher._wait_gateway(profile, Proc())  # type: ignore[arg-type]
    assert (port, ws) == (54321, "ws://127.0.0.1:54321/devtools/abc/browser")


def test_parse_gateway_port_and_cdp_url(tmp_path):
    port_file = tmp_path / "NexusGatewayPort"
    assert browser_launcher.parse_gateway_port(port_file) is None
    port_file.write_text("bad\n/devtools/tok/browser\n", encoding="utf-8")
    assert browser_launcher.parse_gateway_port(port_file) is None
    port_file.write_text("54321\n/devtools/abc_123/browser\n", encoding="utf-8")
    assert browser_launcher.parse_gateway_port(port_file) == (54321, "ws://127.0.0.1:54321/devtools/abc_123/browser")

    launched = browser_launcher.Launched(None, None, 54321, "t1", Path("/e"), "Nexus Browser", False, "headless", True,  # type: ignore[arg-type]
                                         cdp_token="abc_123")
    assert launched.cdp_url == "http://127.0.0.1:54321/devtools/abc_123"
    plain = browser_launcher.Launched(None, None, 54321, "t1", Path("/c"), "Chrome", False, "headless", True)  # type: ignore[arg-type]
    assert plain.cdp_url == "http://127.0.0.1:54321"


async def test_engine_launch_reports_exit_101_as_profile_in_use(tmp_path, monkeypatch, scratch):
    fake_engine = tmp_path / "fake-engine"
    fake_engine.write_text("#!/bin/sh\nexit 101\n", encoding="utf-8")
    fake_engine.chmod(0o755)
    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(fake_engine))

    with pytest.raises(browser_launcher.LaunchError, match="already in use"):
        await browser_launcher.launch()
    with pytest.raises(browser_launcher.LaunchError, match="already in use"):
        await browser_launcher.launch_phone(tmp_path / "phone-prof")


async def test_engine_launch_connects_builds_cdp_url_and_closes(tmp_path, monkeypatch, scratch):
    from websockets.asyncio.server import serve

    seen_tokens = []

    async def handler(ws):
        async for raw in ws:
            msg = json.loads(raw)
            method = msg.get("method")
            if method == "Target.setAutoAttach":
                await ws.send(json.dumps({"id": msg["id"], "result": {}}))
            elif method == "Target.createTarget":
                await ws.send(json.dumps({"id": msg["id"], "result": {"targetId": "T-1"}}))
            elif method == "Target.attachToTarget":
                await ws.send(json.dumps({"id": msg["id"], "result": {"sessionId": "S-1"}}))
            elif method == "Emulation.setFocusEmulationEnabled":
                await ws.send(json.dumps({"id": msg["id"], "result": {}}))
            elif method == "Browser.close":
                await ws.send(json.dumps({"id": msg["id"], "result": {}}))
                break

    async with serve(handler, "127.0.0.1", 0) as server:
        port = server.sockets[0].getsockname()[1]

        class FakeProc:
            returncode = None

            def terminate(self):
                self.returncode = 0

            def kill(self):
                self.returncode = -9

            async def wait(self):
                return self.returncode

        async def fake_exec(*cmd, **kwargs):
            env = kwargs["env"]
            token = env["NEXUS_BROWSER_CDP_TOKEN"]
            seen_tokens.append(token)
            profile = Path(cmd[cmd.index("--profile") + 1])
            (profile / "NexusGatewayPort").write_text(f"{port}\n/devtools/{token}/browser\n", encoding="utf-8")
            return FakeProc()

        fake_engine = tmp_path / "fake-engine"
        fake_engine.write_text("#!/bin/sh\n", encoding="utf-8")
        fake_engine.chmod(0o755)
        monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(fake_engine))
        monkeypatch.setattr(browser_launcher.asyncio, "create_subprocess_exec", fake_exec)

        launched = await browser_launcher.launch()
        assert launched.target == "T-1"
        assert launched.headless is True and launched.extension is False
        assert launched.cdp_url == f"http://127.0.0.1:{port}/devtools/{seen_tokens[0]}"
        await launched.close()

        phone_launched, phone_profile = await browser_launcher.launch_phone()
        assert phone_launched.cdp_url == f"http://127.0.0.1:{port}/devtools/{seen_tokens[1]}"
        assert phone_launched.control_socket is None and phone_launched.viewer_token is None
        assert phone_profile.exists()
        await phone_launched.close()
        import shutil
        shutil.rmtree(phone_profile, ignore_errors=True)


async def test_engine_launch_sets_socket_viewer_token_and_reads_engine_domain(tmp_path, monkeypatch, scratch):
    import asyncio

    from websockets.asyncio.server import serve

    seen_envs = []
    seen_cmds = []

    async def handler(ws):
        async for raw in ws:
            msg = json.loads(raw)
            method = msg.get("method")
            if method == "Target.setAutoAttach":
                await ws.send(json.dumps({"id": msg["id"], "result": {}}))
            elif method == "Target.createTarget":
                await ws.send(json.dumps({"id": msg["id"], "result": {"targetId": "T-1"}}))
            elif method == "Target.attachToTarget":
                await ws.send(json.dumps({"id": msg["id"], "result": {"sessionId": "S-1"}}))
            elif method == "Emulation.setFocusEmulationEnabled":
                await ws.send(json.dumps({"id": msg["id"], "result": {}}))
            elif method == "NexusEngine.getInfo":
                await ws.send(json.dumps({"id": msg["id"], "result": {"version": "0.2.0", "controlSocket": "/tmp/s", "pid": 42}}))
            elif method == "NexusEngine.getViewers":
                await ws.send(json.dumps({"id": msg["id"], "result": {"count": 1}}))
                await asyncio.sleep(0.02)
                await ws.send(json.dumps({"method": "NexusEngine.viewersChanged", "params": {"count": 2}}))
            elif method == "Browser.close":
                await ws.send(json.dumps({"id": msg["id"], "result": {}}))
                break

    async with serve(handler, "127.0.0.1", 0) as server:
        port = server.sockets[0].getsockname()[1]

        class FakeProc:
            returncode = None
            def terminate(self): self.returncode = 0
            def kill(self): self.returncode = -9
            async def wait(self): return self.returncode

        async def fake_exec(*cmd, **kwargs):
            seen_cmds.append(list(cmd))
            seen_envs.append(dict(kwargs["env"]))
            token = kwargs["env"]["NEXUS_BROWSER_CDP_TOKEN"]
            profile = Path(cmd[cmd.index("--profile") + 1])
            (profile / "NexusGatewayPort").write_text(f"{port}\n/devtools/{token}/browser\n", encoding="utf-8")
            return FakeProc()

        fake_engine = tmp_path / "nexus-browser-engine"
        fake_engine.write_text("#!/bin/sh\n", encoding="utf-8")
        fake_engine.chmod(0o755)
        monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(fake_engine))
        monkeypatch.setattr(browser_launcher.asyncio, "create_subprocess_exec", fake_exec)

        launched = await browser_launcher.launch()
        assert launched.is_engine is True
        assert launched.control_socket is not None
        assert launched.control_socket.parent == scratch / "run"
        assert (launched.control_socket.parent.stat().st_mode & 0o777) == 0o700
        assert "--socket" in seen_cmds[0] and str(launched.control_socket) in seen_cmds[0]
        assert launched.viewer_token and seen_envs[0]["NEXUS_BROWSER_VIEWER_TOKEN"] == launched.viewer_token
        assert seen_envs[0]["NEXUS_BROWSER_MOCK_KEYCHAIN"] == "1"
        assert launched.engine_version == "0.2.0"
        import asyncio
        await asyncio.sleep(0.05)
        assert launched.viewers == 2
        await launched.close()

        phone_launched, phone_profile = await browser_launcher.launch_phone()
        assert "--socket" not in seen_cmds[1]
        assert "NEXUS_BROWSER_VIEWER_TOKEN" not in seen_envs[1]
        await phone_launched.close()
        import shutil
        shutil.rmtree(phone_profile, ignore_errors=True)


async def test_gateway_refuses_missing_or_wrong_token_and_browser_viewer_route(env, tmp_path, monkeypatch):
    rt, client, home = env
    # Not running -> 404
    assert (await client.get("/api/browser/viewer")).status_code == 404

    class FakeLaunched:
        def __init__(self, sock, tok, ver="0.2.0", engine=True):
            self.control_socket = sock
            self.viewer_token = tok
            self.engine_version = ver
            self.is_engine = engine
            self.headless = True
            self.viewers = 0
            self.cdp = None
            self.target = "t1"
        def alive(self): return True
        async def close(self): pass

    sock1 = home / "run" / "b1.sock"
    rt.browser.nexus.launched = FakeLaunched(sock1, "vtok-1")

    # Local loopback -> 200
    res = await client.get("/api/browser/viewer")
    assert res.status_code == 200
    assert res.json() == {"socket": str(sock1), "token": "vtok-1", "engine_version": "0.2.0"}

    # Proxied / remote -> 404
    proxied = await client.get("/api/browser/viewer", headers={"x-forwarded-for": "10.0.0.5"})
    assert proxied.status_code == 404
    monkeypatch.setattr("nexus.server._loopback", lambda host: False)
    assert (await client.get("/api/browser/viewer")).status_code == 404
    monkeypatch.setattr("nexus.server._loopback", lambda host: True)

    # Non-engine (Chrome) -> 404
    rt.browser.nexus.launched = FakeLaunched(sock1, "vtok-1", engine=False)
    assert (await client.get("/api/browser/viewer")).status_code == 404

    # Restarted engine -> new token
    sock2 = home / "run" / "b2.sock"
    rt.browser.nexus.launched = FakeLaunched(sock2, "vtok-2")
    res2 = await client.get("/api/browser/viewer")
    assert res2.status_code == 200 and res2.json()["token"] == "vtok-2"

    # Gateway HTTP server token check: missing/wrong token -> 404, valid token -> 200
    import asyncio
    expected = "gw_tok_123"
    async def handle_raw(reader, writer):
        line = await reader.readline()
        path = line.decode().split(" ")[1]
        while await reader.readline() not in (b"\r\n", b""):
            pass
        if path == f"/devtools/{expected}/json/version":
            writer.write(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
        else:
            writer.write(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        await writer.drain()
        writer.close()

    srv = await asyncio.start_server(handle_raw, "127.0.0.1", 0)
    try:
        port = srv.sockets[0].getsockname()[1]
        async with httpx.AsyncClient() as raw:
            base = f"http://127.0.0.1:{port}"
            assert (await raw.get(f"{base}/json/version")).status_code == 404
            assert (await raw.get(f"{base}/devtools/wrong/json/version")).status_code == 404
            assert (await raw.get(f"{base}/devtools/{expected}/json/version")).status_code == 200
    finally:
        srv.close()
        await srv.wait_closed()

    rt.browser.nexus.launched = None
    await rt.shutdown()


async def test_engine_window_rule_and_crash_restart_notice(env, tmp_path, monkeypatch):
    import asyncio
    rt, client, home = env
    spawned = []
    procs = []

    class FakeWinProc:
        def __init__(self, rc=None):
            self.returncode = rc
            self._waiter = asyncio.get_running_loop().create_future()
        def terminate(self):
            if self.returncode is None:
                self.returncode = 0
                if not self._waiter.done():
                    self._waiter.set_result(0)
        def kill(self):
            self.terminate()
        async def wait(self):
            return await self._waiter

    fake_rune = tmp_path / "nexus-rune"
    fake_rune.write_text("#!/bin/sh\ncase \"$*\" in *--probe*) echo 'nexus-rune browser-window 1';; esac\n", encoding="utf-8")
    fake_rune.chmod(0o755)
    monkeypatch.setenv(browser_launcher.RUNE_BIN_ENV, str(fake_rune))
    monkeypatch.setattr(browser_launcher, "has_display", lambda: True)

    async def fake_exec(*cmd, **kwargs):
        if "--browser-window" in cmd:
            spawned.append((list(cmd), dict(kwargs["env"])))
            p = FakeWinProc()
            procs.append(p)
            return p
        raise AssertionError(f"unexpected exec: {cmd}")

    monkeypatch.setattr(browser_launcher.asyncio, "create_subprocess_exec", fake_exec)

    class FakeEngine:
        def __init__(self, viewers=0, alive=True):
            self.is_engine = True
            self.headless = True
            self.viewers = viewers
            self._alive = alive
            self.control_socket = home / "run" / "b.sock"
            self.viewer_token = "vt"
            self.engine_version = "0.2.0"
            self.cdp_url = "http://127.0.0.1:9999/devtools/tok"
            self.target = "t1"
            self.cdp = None
        def alive(self): return self._alive
        async def close(self): self._alive = False

    # 1. Headless (no display) -> does not open
    monkeypatch.setattr(browser_launcher, "has_display", lambda: False)
    rt.browser.nexus.launched = FakeEngine(viewers=0)
    await rt.browser._on_front("tab-1")
    assert not spawned

    # 2. Viewer already attached (viewers > 0) -> does not open
    monkeypatch.setattr(browser_launcher, "has_display", lambda: True)
    rt.browser.nexus.launched = FakeEngine(viewers=1)
    await rt.browser._on_front("tab-1")
    assert not spawned

    # 3. Display + 0 viewers -> a shown page opens once with NEXUS_URL / NEXUS_TOKEN.
    # `show_browser()` has no tab argument, so the session's newest owned tab is shown.
    rt.browser.nexus.launched = FakeEngine(viewers=0)
    rt.browser.nexus.owned = {"s1": {"tab-9"}}
    await rt.browser._on_front(session_id="s1")
    assert len(spawned) == 1
    assert spawned[0][0] == [str(fake_rune), "--browser-window"]
    assert spawned[0][1]["NEXUS_URL"] == "http://test" and spawned[0][1]["NEXUS_TOKEN"] == "t"
    assert spawned[0][1]["NEXUS_BROWSER_TAB"] == "tab-9"

    # Another show while the window is alive -> does not spawn a second process
    await rt.browser._on_front("tab-9")
    assert len(spawned) == 1

    # 4. User closes the window: a hidden new tab opens nothing, a later show opens a new window.
    procs[0].terminate()
    await asyncio.sleep(0.02)
    assert not rt.browser.browser_window.alive()
    assert len(spawned) == 1
    await rt.browser._on_front("tab-9")
    assert len(spawned) == 2

    # 5. A local Rune app registered for the event stream: show opens its pane, not a window.
    seen = []
    monkeypatch.setattr(rt.browser.nexus, "publish",
                        lambda kind, data, session_id: seen.append((kind, data, session_id)))
    await rt.browser.register_viewer_client("stream-1")
    assert not rt.browser.browser_window.alive()  # attaching the app closes an existing standalone window
    await rt.browser._on_front("tab-9")
    assert len(spawned) == 2
    assert ("browser.open", {"tab": "tab-9", "browser": "nexus", "session": "s1"}, "s1") in seen
    # The app quit: the next show falls back to the standalone window.
    rt.browser.detach_viewer_client("stream-1")
    await rt.browser._on_front("tab-9")
    assert len(spawned) == 3

    # 6. Crash/restart notice when engine dies unexpectedly
    sid = (await client.post("/api/session", json={"directory": str(tmp_path)})).json()["id"]
    first = await rt._browser_call(sid, "browser_exec", {"code": "print('one')"})
    assert browser_control.RESTART_NOTICE not in first
    rt.browser.nexus.launched = FakeEngine(viewers=0, alive=False)
    second = await rt._browser_call(sid, "browser_exec", {"code": "print('two')"})
    assert browser_control.RESTART_NOTICE in second

    await rt.shutdown()


async def test_browser_client_route_needs_its_live_event_stream(env):
    rt, client, _home = env
    res = await client.post("/api/browser/client", json={"stream_id": "not-open"})
    assert res.status_code == 409
    assert not rt.browser.has_viewer_client()
    await rt.shutdown()


def _rune_script(path: Path, output: str = "nexus-rune browser-window 1", code: int = 0) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/sh\n[ \"$*\" = '--browser-window --probe' ] && printf '%s\\n' '{output}'\nexit {code}\n", encoding="utf-8")
    path.chmod(0o755)
    return path


def test_rune_browser_window_probe_and_search_order(tmp_path, monkeypatch):
    good = _rune_script(tmp_path / "good-rune")
    silent = _rune_script(tmp_path / "silent-rune", output="")
    failing = _rune_script(tmp_path / "failing-rune", code=3)
    assert browser_launcher.supports_browser_window(good)
    assert not browser_launcher.supports_browser_window(silent)
    assert not browser_launcher.supports_browser_window(failing)

    # An explicit override that lacks the mode is refused (never fall back to a full-app Rune).
    monkeypatch.setenv(browser_launcher.RUNE_BIN_ENV, str(silent))
    monkeypatch.setenv("PREFIX", str(tmp_path / "prefix"))
    installed = _rune_script(tmp_path / "prefix" / "bin" / "nexus-rune")
    assert browser_launcher.find_rune_binary() is None

    # Without the override, the install prefix's bin/nexus-rune is used.
    monkeypatch.delenv(browser_launcher.RUNE_BIN_ENV)
    assert browser_launcher.find_rune_binary() == installed

    # Then a checkout build: nexus-rune/target/<profile>/nexus-rune beside nexus-core.
    monkeypatch.setenv("PREFIX", str(tmp_path / "empty-prefix"))
    monkeypatch.setattr(browser_launcher, "__file__", str(tmp_path / "checkout" / "nexus-core" / "nexus" / "browser_launcher.py"))
    checkout = _rune_script(tmp_path / "checkout" / "nexus-rune" / "target" / "release" / "nexus-rune")
    assert browser_launcher.find_rune_binary() == checkout


async def test_browser_window_receives_the_tab_core_fronts(tmp_path, monkeypatch):
    spawned = []

    class FakeProc:
        returncode = None
        def terminate(self): self.returncode = 0
        def kill(self): self.terminate()
        async def wait(self): return self.returncode

    async def fake_exec(*cmd, **kwargs):
        spawned.append((list(cmd), dict(kwargs["env"])))
        return FakeProc()

    monkeypatch.setattr(browser_launcher, "has_display", lambda: True)
    monkeypatch.setattr(browser_launcher.asyncio, "create_subprocess_exec", fake_exec)
    monkeypatch.setenv(browser_launcher.RUNE_BIN_ENV, str(_rune_script(tmp_path / "rune")))
    window = browser_launcher.BrowserWindow()
    assert await window.open("http://test", "tok", "tab-7")
    assert spawned[0][0] == [str(tmp_path / "rune"), "--browser-window"]
    assert spawned[0][1]["NEXUS_BROWSER_TAB"] == "tab-7"
    assert spawned[0][1]["NEXUS_URL"] == "http://test"
    await window.close()


async def test_front_event_names_the_tab_and_whether_to_activate(env, monkeypatch):
    rt, _client, _home = env
    seen = []
    monkeypatch.setattr(rt.browser.nexus, "publish",
                        lambda kind, data, session_id: seen.append((kind, data, session_id)))
    rt.browser.nexus._publish_front("tab-1")
    rt.browser.nexus._publish_front("tab-1", activate=False)
    assert seen == [
        ("browser.front", {"tab": "tab-1", "browser": "nexus", "activate": True}, None),
        ("browser.front", {"tab": "tab-1", "browser": "nexus", "activate": False}, None),
    ]
