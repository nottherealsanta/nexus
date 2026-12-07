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

    exe = tmp_path / "opencode-browser-engine"
    exe.write_text("#!/bin/sh\n")
    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(exe))
    assert browser_launcher.engine_binary() == exe
    assert browser_launcher.find_browser() == ("Nexus Browser", exe, True)

    app = tmp_path / "Nexus Browser Engine.app"
    macos = app / "Contents" / "MacOS"
    macos.mkdir(parents=True)
    app_exe = macos / "opencode-browser-engine"
    app_exe.write_text("#!/bin/sh\n")
    import plistlib
    with (app / "Contents" / "Info.plist").open("wb") as handle:
        plistlib.dump({"CFBundleExecutable": "opencode-browser-engine"}, handle)
    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(app))
    assert browser_launcher.engine_binary() == app_exe

    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(tmp_path / "missing"))
    with pytest.raises(browser_launcher.LaunchError):
        browser_launcher.engine_binary()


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
    import websockets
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
        assert phone_profile.exists()
        await phone_launched.close()
        import shutil
        shutil.rmtree(phone_profile, ignore_errors=True)
