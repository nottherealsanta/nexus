"""Browser tools: browser_exec and browser_screenshot as ordinary tools, their process and the browser setting."""
import asyncio
import json
import sys
from pathlib import Path

import pytest
from conftest import remembering
from test_mcp import Scripted, _run

from nexus import browser as browser_control
from nexus import runtime as runtime_module
from nexus.llmhub.types import Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

FIXTURE = str(Path(__file__).parent / "fixtures" / "browser_fixture.py")


async def test_browser_harness_names_are_isolated_by_home_and_connection_generation(tmp_path, monkeypatch):
    first_home, second_home = tmp_path / 'one', tmp_path / 'two'
    monkeypatch.setenv('NEXUS10_HOME', str(first_home))
    first = browser_control.BrowserProcess(browser_control.NEXUS, lambda *args: None, command=(sys.executable, FIXTURE))
    chrome = browser_control.BrowserProcess(browser_control.CHROME, lambda *args: None, command=(sys.executable, FIXTURE))
    monkeypatch.setenv('NEXUS10_HOME', str(second_home))
    second = browser_control.BrowserProcess(browser_control.NEXUS, lambda *args: None, command=(sys.executable, FIXTURE))
    a = await first._connection('s')
    b = await second._connection('s')
    c = await chrome._connection('s')
    try:
        names = [p._daemon_name() for p in (first, second, chrome)]
        assert len(set(names)) == 3
        assert [conn.config.env['BU_NAME'] for conn in (a, b, c)] == names
        assert all(conn.config.env['BH_RUNTIME_DIR_SHARED'] == '1' for conn in (a, b, c))
        assert len({first._phone_daemon('s'), second._phone_daemon('s'), *names}) == 5
        assert first._daemon_name() in first._visible_sync()
        await first.stop()
        replacement = await first._connection('s')
        assert replacement.config.env['BU_NAME'] != names[0]
    finally:
        await first.close()
        await second.close()
        await chrome.close()


@pytest.fixture
def env(tmp_path, monkeypatch):
    import httpx
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    rt.browser.command = (sys.executable, FIXTURE)
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    return rt, client, provider, workspace, home


async def _tools(client, sid):
    return [t["name"] for t in (await client.get(f"/api/session/{sid}/context")).json()["tools"]]


async def test_user_can_open_a_session_owned_browser_tab(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    events = []
    rt.browser.nexus.publish = lambda kind, data, session: events.append((kind, data, session))
    response = await client.post('/api/browser/tabs', json={'session_id': sid, 'url': 'https://example.test/path'})
    assert response.status_code == 200, response.text
    tab = response.json()['tab_id']
    assert rt.browser.owner_of_target(tab) == sid
    assert any(kind == 'browser.open' and data['tab'] == tab and session == sid for kind, data, session in events)
    assert any(t['id'] == tab and t['url'] == 'https://example.test/path' for t in (await client.get('/api/browser/tabs')).json()['tabs'])
    await rt.shutdown()


async def test_user_browser_tab_rejects_bad_inputs_and_reports_startup_failure(env, monkeypatch):
    rt, client, _, _, _ = env
    sid = await _session(env)
    for url in ('file:///tmp/a', 'javascript:alert(1)', 'https://', 'https://bad host/'):
        assert (await client.post('/api/browser/tabs', json={'session_id': sid, 'url': url})).status_code == 400
    assert (await client.post('/api/browser/tabs', json={'session_id': 'missing', 'url': 'https://example.test'})).status_code == 404
    async def fail(*args, **kwargs):
        raise browser_control.McpUnavailable('startup failed')
    monkeypatch.setattr(rt.browser.nexus, 'call', fail)
    response = await client.post('/api/browser/tabs', json={'session_id': sid, 'url': 'https://example.test'})
    assert response.status_code == 503 and 'startup failed' in response.json()['error']
    await rt.shutdown()


async def test_the_two_tools_are_offered_directly_and_start_the_process_lazily(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    tools = await _tools(client, sid)
    assert [n for n in tools if n.startswith(("browser_", "expose_browser"))] == ["browser_exec", "browser_screenshot"]
    assert not rt.browser.nexus.connections  # nothing starts before the first call

    results = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "x = 41\nprint(x + 1, FLAG)"}))],
        [ToolCall("c2", "browser_exec", json.dumps({"code": "print(x)"}))],
        [ToolCall("c3", "browser_screenshot", "{}")],
        [Text("done")]])
    assert "42 --mcp" in results[0]  # its own Chromium by default
    assert "<untrusted-mcp-data>" in results[0] and "came from the browser tools" in results[0]
    assert "browser restarted" not in results[0]  # the first start is not a restart
    assert "41" in results[1]  # the namespace persists between calls
    assert "image" in results[2]
    artifacts = (await client.get(f"/api/session/{sid}/artifact")).json()
    assert any(a["source"] == "mcp:browser-use/browser_screenshot" for a in artifacts)
    await rt.shutdown()
    assert not rt.browser.nexus.connections


async def test_show_and_hide_browser_helpers_restore_the_window_on_the_current_page(env):
    rt, *_ = env
    sid = await _session(env)
    rt.browser.nexus._hidden = lambda: False
    out = await rt._browser_call(sid, "browser_exec", {"code": (
        "new_tab('https://shop.example/cart')\n"
        "switch_tab(TABS[-1])\n"
        "print(show_browser())\n"
        "print(WINDOW_STATE)\n"
        "print(ACTIVATED)\n"
        "print(hide_browser())\n"
        "print(WINDOW_STATE)")})
    assert "The Nexus browser window is now visible on this page." in out
    assert "['normal']" in out and "['minimized']" in out
    assert "tab-1" in out and "The Nexus browser window is now minimised." in out
    await rt.shutdown()


async def test_show_browser_is_a_clear_no_op_when_headless(env):
    rt, *_ = env
    sid = await _session(env)
    out = await rt._browser_call(sid, "browser_exec", {"code": "print(show_browser())\nprint(hide_browser())"})
    assert "headless on this host, so there is no window to show" in out
    assert "headless on this host, so there is no window to hide" in out
    await rt.shutdown()


async def test_a_new_page_on_a_minimized_window_hints_show_browser_once(env):
    rt, *_ = env
    sid = await _session(env)
    rt.browser.nexus._hidden = lambda: False
    rt.browser.nexus.window_state = "minimized"
    out = await rt._browser_call(sid, "browser_exec", {"code": (
        "tid = new_tab('https://shop.example/cart')\nswitch_tab(tid)\nprint('opened')")})
    assert browser_control.MINIMIZED_HINT in out
    again = await rt._browser_call(sid, "browser_exec", {
        "code": "goto_url('https://shop.example/other')\nprint('went')"})
    assert browser_control.MINIMIZED_HINT not in again  # the same page was already hinted
    rt.browser.nexus.window_state = "normal"
    visible = await rt._browser_call(sid, "browser_exec", {"code": (
        "tid = new_tab('https://shop.example/third')\nswitch_tab(tid)\nprint('opened')")})
    assert browser_control.MINIMIZED_HINT not in visible
    await rt.shutdown()


async def test_the_unowned_blank_startup_tab_closes_after_a_session_page_exists(env):
    rt, *_ = env
    sid = await _session(env)
    await rt._browser_call(sid, "browser_exec", {
        "code": "cdp('Target.createTarget', url='about:blank')\nprint('blank')"})
    rt.browser.nexus.owned[sid].discard("tab-1")  # the browser's startup page is not owned by any session
    rt.browser.nexus.opened.discard("tab-1")
    before = await rt._browser_call(sid, "browser_exec", {
        "code": "print([t for t in TABS if INFO[t][1] in ('', 'about:blank')])"})
    assert "tab-1" in before
    await rt._browser_call(sid, "browser_exec", {
        "code": "tid = new_tab('https://shop.example/cart')\nswitch_tab(tid)\nprint('opened')"})
    after = await rt._browser_call(sid, "browser_exec", {
        "code": "print([t for t in TABS if INFO[t][1] in ('', 'about:blank')])"})
    assert "[]" in after
    await rt.shutdown()


async def test_closing_the_last_tab_leaves_a_usable_blank_browser(env):
    rt, *_ = env
    sid = await _session(env)
    await rt._browser_call(sid, "browser_exec", {
        "code": "tid = new_tab('https://shop.example/cart')\nswitch_tab(tid)\nprint('opened')"})
    [tab] = rt.browser.nexus.owned[sid]
    await rt._browser_call(sid, "browser_exec", {
        "code": "cdp('Target.closeTarget', targetId='user-tab')\nprint('closed the extra tab')"})
    await rt.browser.close_tab(tab)
    out = await rt._browser_call(sid, "browser_exec", {
        "code": "print(TABS)\nprint([t for t in TABS if INFO[t][1] in ('', 'about:blank')])"})
    assert "tab-" in out and "[]" not in out  # a blank tab was recreated
    assert "alive" in await rt._browser_call(sid, "browser_exec", {"code": "print('alive')"})
    await rt.shutdown()


async def test_a_show_browser_helper_call_publishes_the_real_window_state(env):
    from types import SimpleNamespace
    rt, *_ = env
    published = []
    rt.bus.publish = lambda kind, data=None, session_id=None: published.append((kind, data, session_id))

    class FakeCDP:
        async def send(self, method, params, *, timeout=20.0):
            return {"bounds": {"windowState": "normal"}}

    rt.browser.nexus.launched = SimpleNamespace(headless=False, target="T1", cdp=FakeCDP())
    rt.browser.nexus.window_state = "minimized"
    await rt.browser.nexus._refresh_window()
    assert rt.browser.nexus.window_state == "normal"
    assert published == [("browser.window", {"browser": "nexus", "window": "normal", "extension": False}, None)]
    rt.browser.nexus.launched = None
    await rt.shutdown()


async def test_login_and_feedback_are_not_offered_even_though_upstream_has_them(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    tools = await _tools(client, sid)
    assert not {"browser_login", "browser_feedback", "expose_browser_tools"} & set(tools)
    results = await _run(rt, client, provider, sid, [[ToolCall("c1", "browser_login", "{}")], [Text("ok")]])
    assert "signed in" not in results[0]
    await rt.shutdown()


async def test_the_legacy_setting_migrates_to_always_allow_and_is_not_settable(env):
    rt, client, _, _, home = env
    config = (await client.get("/api/config")).json()
    assert config["values"]["browser"] == {"engine": "auto", "always_allow_user": False, "show_window": False, "user_browser": "Google Chrome", "user_browser_path": "", "user_browser_profile": ""}
    patched = await client.patch("/api/config", json={"expected_revision": config["revision"],
                                                      "set": {"browser.always_allow_user": True}, "unset": []})
    assert patched.status_code == 200, patched.text
    assert (await client.get("/api/config")).json()["values"]["browser"]["always_allow_user"] is True
    from nexus.config import ConfigFile
    (home / "config.toml").write_text("[browser]\nuse_my_chrome = true\n")
    read = ConfigFile().read()
    assert read["values"]["browser"]["always_allow_user"] is True and not read["errors"]
    (home / "config.toml").write_text("[browser]\nuse_my_chrome = true\nalways_allow_user = false\n")
    assert ConfigFile().read()["values"]["browser"]["always_allow_user"] is False  # an explicit new key wins
    (home / "config.toml").write_text("[browser]\nuse_my_chrome = false\n")
    assert ConfigFile().read()["values"]["browser"]["always_allow_user"] is False
    await rt.shutdown()


async def test_every_session_shares_one_browser_process(env):
    rt, client, provider, workspace, _ = env
    a = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    b = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    for sid, code in ((a, "shared = 1\nprint('a')"), (b, "print(shared)")):
        out = await _run(rt, client, provider, sid, [
            [ToolCall("c", "browser_exec", json.dumps({"code": code}))], [Text("ok")]])
    assert len(rt.browser.nexus.connections) == 1
    assert "browser restarted" not in out[-1] and "1" in out[-1]
    await rt.shutdown()


async def test_an_agent_with_a_tools_list_gets_them_only_by_name(env):
    rt, client, _, workspace, _ = env
    (workspace / ".agents" / "agents").mkdir(parents=True)
    (workspace / ".agents" / "agents" / "narrow.md").write_text(
        "---\ndescription: reads only\nmode: primary\ntools: [read]\n---\nRead.\n")
    (workspace / ".agents" / "agents" / "browsing.md").write_text(
        "---\ndescription: reads and browses\nmode: primary\ntools: [read, browser_exec]\n---\nBrowse.\n")
    made = (await client.post("/api/session", json={"directory": str(workspace), "agent": "narrow"})).json()
    sid = made["id"]
    assert not {"browser_exec", "browser_screenshot"} & set(await _tools(client, sid))
    named = (await client.post("/api/session", json={"directory": str(workspace), "agent": "browsing"})).json()["id"]
    assert [n for n in await _tools(client, named) if n.startswith("browser_")] == ["browser_exec"]
    off = (await client.post("/api/session", json={"directory": str(workspace),
                                                    "disabled_tools": ["browser_exec"]})).json()["id"]
    tools = await _tools(client, off)
    assert "browser_screenshot" in tools and "browser_exec" not in tools
    assert {"browser_exec", "browser_screenshot"} <= runtime_module.FORK_REFUSED
    await rt.shutdown()


async def test_a_dead_process_restarts_on_the_next_call_and_says_the_state_is_gone(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "x = 1\nprint('first')"}))],
        [ToolCall("c2", "browser_exec", json.dumps({"code": "import os\nos._exit(1)"}))],
        [ToolCall("c3", "browser_exec", json.dumps({"code": "print('x' in globals())"}))],
        [ToolCall("c4", "browser_exec", json.dumps({"code": "print('steady')"}))],
        [Text("done")]])
    assert "first" in results[0] and "browser restarted" not in results[0]
    assert "unavailable" in results[1] and "starts browser-use again" in results[1]
    assert "[Nexus notice: browser restarted]" in results[2] and "False" in results[2]  # no backoff, state is gone
    assert "steady" in results[3] and "browser restarted" not in results[3]
    await rt.shutdown()


async def test_after_a_daemon_restart_the_first_call_says_the_browser_restarted(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "print(1)"}))], [Text("ok")]])
    await rt.browser.close()
    rt.browser.nexus.started.clear()  # as in a new daemon: only the stored history says the browser ran
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c2", "browser_exec", json.dumps({"code": "print(2)"}))], [Text("ok")]])
    assert "[Nexus notice: browser restarted]" in results[-1]
    await rt.shutdown()


def test_definitions_are_nexus_own_and_name_only_the_two_tools():
    assert browser_control.BROWSER_TOOLS == ("browser_exec", "browser_screenshot")
    text = json.dumps([browser_control.definition(n) for n in browser_control.BROWSER_TOOLS])
    assert "start_remote_daemon" not in text and "browser_login" not in text and "user" in text


def _bare_machine(monkeypatch, tmp_path, *, uvx=False, chrome=False):
    """No browser anywhere browser-use looks, optionally uvx and a Google Chrome in a fake /Applications."""
    apps = tmp_path / "Applications"
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(browser_control.sys, "platform", "darwin")
    monkeypatch.setenv("PLAYWRIGHT_BROWSERS_PATH", str(tmp_path / "pw"))
    monkeypatch.setattr(browser_control.Path, "home", staticmethod(lambda: tmp_path / "home"))
    real_path = browser_control.Path

    def fake_path(*parts):
        text = str(real_path(*parts))
        return real_path(text.replace("/Applications", str(apps), 1) if text.startswith("/Applications") else text)
    monkeypatch.setattr(browser_control, "Path", fake_path)
    fake_path.home = staticmethod(lambda: tmp_path / "home")  # type: ignore[attr-defined]
    monkeypatch.setattr(browser_control.shutil, "which", lambda name: str(tmp_path / "bin" / name) if uvx and name == "uvx" else None)
    if uvx:
        (tmp_path / "bin").mkdir(exist_ok=True)
        (tmp_path / "bin" / "uvx").write_text("")
    if chrome:
        binary = apps / "Google Chrome.app/Contents/MacOS/Google Chrome"
        binary.parent.mkdir(parents=True)
        binary.write_text("")


def test_requirements_name_each_gap_and_its_fix(monkeypatch, tmp_path):
    _bare_machine(monkeypatch, tmp_path)
    needed = browser_control.requirements(False)
    assert needed["ok"] is False and needed["mode"] == "own"
    assert any("uvx was not found" in p for p in needed["problems"])
    assert any("brew install --cask google-chrome" in p for p in needed["problems"])


def test_requirements_name_the_packaged_browser_nexus_browser(monkeypatch, tmp_path):
    _bare_machine(monkeypatch, tmp_path, uvx=True)
    installed = tmp_path / "browser" / "chrome"
    installed.parent.mkdir(parents=True)
    installed.write_text("")
    from nexus import browser_install
    monkeypatch.setattr(browser_install, "binary", lambda *a, **k: installed)
    needed = browser_control.requirements()
    assert needed["ok"] and needed["browser"] == {"name": "Nexus Browser", "path": str(installed)}


def test_requirements_find_chrome_and_a_playwright_chromium(monkeypatch, tmp_path):
    _bare_machine(monkeypatch, tmp_path, uvx=True, chrome=True)
    needed = browser_control.requirements(True)
    assert needed["ok"] and needed["problems"] == [] and needed["browser"]["name"] == "Google Chrome"
    assert needed["chrome"]["name"] == "Google Chrome" and "remote debugging" in needed["note"]
    chromium = tmp_path / "pw/chromium-1200/chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium"
    chromium.parent.mkdir(parents=True)
    chromium.write_text("")
    (tmp_path / "Applications").rename(tmp_path / "gone")
    needed = browser_control.requirements()
    assert needed["ok"] and needed["browser"]["name"] == "Chromium (Playwright cache)"
    assert needed["chrome"] is None and not needed["problems"]  # Google Chrome is optional: only `chrome` calls need it


async def test_a_call_says_what_is_missing_instead_of_a_failed_start(env, monkeypatch, tmp_path):
    rt, client, provider, workspace, _ = env
    rt.browser.nexus.check = True  # as with the real browser-use command
    monkeypatch.setattr(browser_control, "requirements", lambda mine=False: {
        "ok": False, "problems": ["no Chrome, Chromium or Edge was found: install Google Chrome"]})
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "print(1)"}))], [Text("ok")]])
    assert "cannot start" in results[0] and "install Google Chrome" in results[0]
    assert not rt.browser.nexus.connections
    await rt.shutdown()


async def test_api_and_doctor_report_the_requirements(env, monkeypatch):
    rt, client, _, _, _ = env
    from nexus import doctor
    await _set(client, always_allow_user=True)
    monkeypatch.setattr(browser_control, "requirements", lambda mine=False: {
        "ok": True, "mode": "chrome" if mine else "own", "always_allow_user": mine, "uvx": "/bin/uvx", "problems": [], "note": "n",
        "browser": {"name": "Google Chrome", "path": "/c"}, "chrome": {"name": "Google Chrome", "path": "/c"}, "package": browser_control.PACKAGE})
    body = (await client.get("/api/browser")).json()
    assert body["ok"] and body["mode"] == "chrome" and body["browser"]["name"] == "Google Chrome"
    row = doctor.check_browser()
    assert row["status"] == "ok" and "always allowed" in row["detail"] and "/bin/uvx" in row["detail"]
    monkeypatch.setattr(browser_control, "requirements", lambda mine=False: {"ok": False, "mode": "own", "problems": ["no uvx"]})
    assert doctor.check_browser() == {"name": "browser", "status": "warn", "detail": "no uvx"}
    await rt.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("given, sent", [({}, 1800), ({"max_dim": 5000}, 1800), ({"max_dim": 0}, 1800),
                                         ({"max_dim": 900}, 900), ({"full": True}, 1800)])
async def test_screenshots_never_exceed_the_image_size_limit(given, sent):
    seen = []

    class Conn:
        state = "connected"

        async def call(self, tool, arguments):
            seen.append(arguments)
            return "ok"

    service = browser_control.BrowserService(lambda *a: None).nexus
    service.connections[browser_control.SHARED] = Conn()
    service.windows[browser_control.SHARED] = False
    await service.call("s", "browser_screenshot", given)
    assert seen[0]["max_dim"] == sent
    assert {k: v for k, v in seen[0].items() if k != "max_dim"} == {k: v for k, v in given.items() if k != "max_dim"}


def _exec(code):
    return json.dumps({"code": code})


async def _go(env, sid, code):
    rt, client, provider, _, _ = env
    return (await _run(rt, client, provider, sid, [[ToolCall("c", "browser_exec", _exec(code))], [Text("ok")]]))[-1]


async def _session(env):
    return (await env[1].post("/api/session", json={"directory": str(env[3])})).json()["id"]


async def _set(client, **values):
    config = (await client.get("/api/config")).json()
    patched = await client.patch("/api/config", json={"expected_revision": config["revision"],
                                                      "set": {f"browser.{k}": v for k, v in values.items()}, "unset": []})
    assert patched.status_code == 200, patched.text


async def test_default_is_own_chromium_headless_and_show_window_is_headed(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    values = (await client.get("/api/config")).json()["values"]["browser"]
    assert values == {"engine": "auto", "always_allow_user": False, "show_window": False, "user_browser": "Google Chrome", "user_browser_path": "", "user_browser_profile": ""}
    out = await _go(env, sid, "print(FLAG, 'headless=' + HEADLESS)")
    assert "--mcp headless=1" in out
    await _set(client, show_window=True)
    out = await _go(env, sid, "print(FLAG, 'headless=' + HEADLESS)")
    assert "headless=0" in out and "browser restarted" in out
    await _set(client, show_window=False)
    assert "headless=1" in await _go(env, sid, "print('headless=' + HEADLESS)")
    await rt.shutdown()


async def test_a_session_owns_only_the_tabs_it_opened_and_they_close_when_it_is_deleted(env):
    rt, client, _, _, _ = env
    a, b = await _session(env), await _session(env)
    await _go(env, a, "new_tab('tabA1'); new_tab('tabA2')")
    await _go(env, b, "new_tab('tabB1')")
    assert len(rt.browser.nexus.owned[a]) == 2 and len(rt.browser.nexus.owned[b]) == 1
    assert (await client.delete(f"/api/session/{a}")).status_code in (200, 204)
    out = await _go(env, b, "print(TABS)")
    assert "user-tab" in out and next(iter(rt.browser.nexus.owned[b])) in out and not rt.browser.nexus.owned.get(a)
    assert out.count("tab-") == 1
    await rt.shutdown()


async def test_idle_session_tabs_close_after_ten_minutes_and_the_process_quits_then_relaunches(env):
    rt, _, _, _, _ = env
    service = rt.browser.nexus
    now = [1000.0]
    service.clock = lambda: now[0]
    a, b = await _session(env), await _session(env)
    await _go(env, a, "new_tab('tabA1')")
    now[0] += 300
    await _go(env, b, "new_tab('tabB1')")
    now[0] += 301  # a idle 601 s, b 301 s
    await service.reap()
    assert not service.owned.get(a) and service.owned[b]
    assert "tab-1" not in await _go(env, b, "print(TABS)") and SHARED_IN(service)
    now[0] += 601
    await service.reap()
    assert not SHARED_IN(service) and not service.owned  # no browser use anywhere: the process quit
    out = await _go(env, a, "print('again')")
    assert "again" in out and "browser restarted" in out and SHARED_IN(service)
    await rt.shutdown()


def SHARED_IN(service):
    return browser_control.SHARED in service.connections


async def test_concurrent_sessions_get_their_own_tabs(env):
    import asyncio
    rt, _, _, _, _ = env
    sids = [await _session(env) for _ in range(3)]
    await asyncio.gather(*(rt.browser.call(sid, "browser_exec", {"code": f"new_tab('t{i}'); import time; time.sleep(0.05); new_tab('u{i}')"})
                           for i, sid in enumerate(sids)))
    tabs = [rt.browser.nexus.owned[sid] for sid in sids]
    assert all(len(t) == 2 for t in tabs) and len(set().union(*tabs)) == 6
    await rt.shutdown()


async def test_closing_the_service_closes_the_agents_tabs_but_not_the_users(env):
    rt, _, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('x')")
    seen = []
    conn = rt.browser.nexus.connections[browser_control.SHARED]
    original = conn.call

    async def spy(tool, arguments):
        seen.append(arguments.get("code", ""))
        return await original(tool, arguments)
    conn.call = spy
    await rt.browser.stop()
    closes = [c for c in seen if "closeTarget" in c]
    assert len(closes) == 1 and "tab-1" in closes[0] and "user-tab" not in closes[0]


def test_launcher_defaults_headless_and_blocks_the_playwright_download():
    text = Path(browser_control.LAUNCHER).read_text()
    assert "NEXUS_BROWSER_HEADLESS" in text and "_install_chromium" in text
    assert browser_control.COMMAND[-1] == browser_control.LAUNCHER and "python" in browser_control.COMMAND


async def test_launched_show_restores_the_window_on_a_live_page_when_the_startup_page_is_gone():
    from nexus import browser_launcher
    from nexus.browser_cdp import CDPError

    class FakeCDP:
        def __init__(self):
            self.calls = []

        async def send(self, method, params=None, *, session_id=None, timeout=20.0):
            self.calls.append((method, (params or {}).get("targetId")))
            if method == "Browser.getWindowForTarget":
                if params["targetId"] == "startup":
                    raise CDPError("CDP: {'code': -32000, 'message': 'No target with given id'}")
                return {"windowId": 1}
            if method == "Target.getTargets":
                return {"targetInfos": [{"targetId": "live", "type": "page"}]}
            return {}

    launched = browser_launcher.Launched(
        process=None, cdp=FakeCDP(), port=1, target="startup", binary=Path("/browser"),
        name="Nexus Browser", extension=False, window="minimized", headless=False)
    await launched.show()
    assert launched.window == "normal"
    assert ("Target.activateTarget", "live") in launched.cdp.calls


@pytest.mark.parametrize("platform", ["darwin", "linux", "win32"])
def test_missing_browser_guidance_never_downloads_or_mentions_playwright(monkeypatch, tmp_path, platform):
    _bare_machine(monkeypatch, tmp_path)
    monkeypatch.setattr(browser_control.sys, "platform", platform)
    problems = " ".join(browser_control.requirements(True)["problems"]).lower()
    assert "no chrome, chromium or edge was found" in problems
    assert "browser-use install" not in problems and "playwright" not in problems and "uvx --from" not in problems
    if platform == "darwin":
        assert "brew install --cask google-chrome" in problems


def test_upstream_install_suggestions_are_scrubbed_from_what_the_model_reads():
    upstream = ("No Chrome, Chromium or Edge found (tried a). Install one or run `browser-use install` "
                "(Playwright's Chromium), or pass executable_path=... Install Google Chrome or Chromium on this "
                "machine (or run `sudo apt-get install -y libatomic1 && browser-use install`).")
    cleaned = browser_control.scrub(upstream)
    assert "browser-use install" not in cleaned and "Playwright" not in cleaned and "Chrome or Chromium" in cleaned


async def _tabs(client):
    return (await client.get("/api/browser/tabs")).json()["tabs"]


async def test_tab_list_never_starts_the_browser_and_lists_owned_tabs_with_title_url_and_mode(env):
    rt, client, _, _, _ = env
    assert (await client.get("/api/browser/tabs")).json() == {"tabs": []}
    assert not rt.browser.nexus.connections  # listing is not a reason to launch
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    tabs = await _tabs(client)
    assert len(tabs) == 1 and tabs[0]["session"] == sid and tabs[0]["mode"] == "own"
    assert tabs[0]["url"] == "https://a.example/" and tabs[0]["title"] == "Title of https://a.example/"
    assert "user-tab" not in json.dumps(tabs)  # only tabs a session owns
    await _go(env, sid, "navigate(TABS[-1], 'https://b.example/')")
    assert (await _tabs(client))[0]["url"] == "https://b.example/"
    await rt.shutdown()
    assert (await client.get("/api/browser/tabs")).json() == {"tabs": []}


async def test_tab_events_fire_on_open_navigate_close_and_quit(env):
    rt, client, _, _, _ = env
    events = []
    rt.browser.nexus.publish = lambda kind, data, sid: events.append((kind, data, sid))
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    assert ("browser.tabs", {"session": sid, "browser": "nexus"}, sid) in events
    events.clear()
    await _go(env, sid, "print('nothing changes')")
    assert not [e for e in events if e[0] == "browser.tabs"]
    await _go(env, sid, "navigate(TABS[-1], 'https://b.example/')")
    assert [e for e in events if e[0] == "browser.tabs"]
    events.clear()
    tab = (await _tabs(client))[0]["id"]
    assert (await client.delete(f"/api/browser/tabs/{tab}")).status_code == 204
    assert [e for e in events if e[0] == "browser.tabs"]
    await _go(env, sid, "new_tab('https://c.example/')")
    events.clear()
    await rt.browser.stop()
    assert ("browser.tabs", {"session": sid, "browser": "nexus"}, sid) in events
    await rt.shutdown()


async def test_closing_a_tab_drops_it_and_unowned_tabs_are_404(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    tab = (await _tabs(client))[0]["id"]
    assert (await client.delete("/api/browser/tabs/user-tab")).status_code == 404  # the user's tab
    assert (await client.delete(f"/api/browser/tabs/{tab}")).status_code == 204
    assert (await client.delete(f"/api/browser/tabs/{tab}")).status_code == 404
    assert await _tabs(client) == []
    assert tab not in await _go(env, sid, "print(TABS)")
    assert "user-tab" in await _go(env, sid, "print(TABS)")
    await rt.shutdown()


async def test_front_needs_a_visible_browser(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    tab = (await _tabs(client))[0]["id"]
    hidden = await client.post(f"/api/browser/tabs/{tab}/front")
    assert hidden.status_code == 409 and hidden.json() == {"error": "the browser is hidden; turn on Show browser window"}
    assert (await client.post("/api/browser/tabs/user-tab/front")).status_code == 404
    await _set(client, show_window=True)
    await _go(env, sid, "new_tab('https://b.example/')")  # restarts headed
    tab = (await _tabs(client))[0]["id"]
    assert (await client.post(f"/api/browser/tabs/{tab}/front")).status_code == 204
    assert tab in await _go(env, sid, "print(ACTIVATED)")
    await rt.shutdown()


async def test_front_works_for_the_users_chrome(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    await _set(client, always_allow_user=True)
    await _run(rt, client, provider, sid, [[ToolCall("c", "browser_exec", json.dumps(
        {"code": "new_tab('https://a.example/')", "browser": "user", "reason": "check"}))], [Text("ok")]])
    tab = (await _tabs(client))[0]
    assert tab["mode"] == "chrome" and tab["browser"] == "user"
    assert (await client.post(f"/api/browser/tabs/{tab['id']}/front")).status_code == 204
    await rt.shutdown()


class _FakeLaunched:
    """A launched Nexus window, without a real browser."""

    def __init__(self, error: Exception | None = None):
        self.headless, self.window, self.calls, self.target = False, "minimized", [], "startup"
        self.cdp_url, self.extension, self.error = "http://127.0.0.1:1", False, error

    def alive(self) -> bool:
        return True

    async def show(self, tab=None) -> None:
        if self.error is not None:
            raise self.error
        self.calls.append(("show", tab))
        self.window = "normal"

    async def close(self) -> None:
        pass


async def _open_tab(env, sid, url):
    await _go(env, sid, f"new_tab('{url}')")
    return max(env[0].browser.nexus.owned[sid])


async def test_show_drops_a_tab_closed_outside_nexus_and_falls_back_to_a_live_one(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _open_tab(env, sid, "https://a.example/")
    dead = await _open_tab(env, sid, "https://b.example/")
    live = next(tab for tab in rt.browser.nexus.owned[sid] if tab != dead)
    conn = rt.browser.nexus.connections[browser_control.SHARED]
    # Closed outside Nexus, so no browser call refreshed the tab list and the stale id is still owned.
    await conn.call("browser_exec", {"code": f"cdp('Target.closeTarget', targetId={dead!r})"})
    assert dead in rt.browser.nexus.owned[sid]
    seen = []
    rt.browser.nexus.publish = lambda kind, data, sid: seen.append((kind, data, sid))
    launched = rt.browser.nexus.launched = _FakeLaunched()
    res = await client.post("/api/browser/show", json={"tab": dead})
    assert res.status_code == 204
    assert launched.calls == [("show", live)]
    assert dead not in rt.browser.nexus.owned[sid] and live in rt.browser.nexus.owned[sid]
    assert ("browser.tabs", {"session": sid, "browser": "nexus"}, sid) in seen
    await rt.shutdown()


async def test_show_after_a_browser_restart_drops_stale_ownership_and_just_shows_the_window(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    dead = await _open_tab(env, sid, "https://a.example/")
    conn = rt.browser.nexus.connections[browser_control.SHARED]
    await conn.call("browser_exec", {"code": (
        "TABS[:] = ['user-tab', 'tab-9']\n"
        "INFO['tab-9'] = ('New page', 'https://new.example/')\n"
        "CURRENT[0] = 'tab-9'")})
    assert dead in rt.browser.nexus.owned[sid]
    seen = []
    rt.browser.nexus.publish = lambda kind, data, sid: seen.append((kind, data, sid))
    launched = rt.browser.nexus.launched = _FakeLaunched()
    res = await client.post("/api/browser/show", json={"tab": dead})
    assert res.status_code == 204
    assert not rt.browser.nexus.owned[sid]
    assert len(launched.calls) == 1 and launched.calls[0][1] in {"user-tab", "tab-9"}
    assert ("browser.tabs", {"session": sid, "browser": "nexus"}, sid) in seen
    await rt.shutdown()


async def test_front_on_a_tab_closed_outside_nexus_is_a_clear_410_and_drops_it(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _open_tab(env, sid, "https://a.example/")
    dead = await _open_tab(env, sid, "https://b.example/")
    live = next(tab for tab in rt.browser.nexus.owned[sid] if tab != dead)
    conn = rt.browser.nexus.connections[browser_control.SHARED]
    await conn.call("browser_exec", {"code": f"cdp('Target.closeTarget', targetId={dead!r})"})
    rt.browser.nexus.launched = _FakeLaunched()
    res = await client.post(f"/api/browser/tabs/{dead}/front")
    assert res.status_code == 410
    assert "closed" in res.json()["error"] and "CDP" not in res.json()["error"]
    assert dead not in rt.browser.nexus.owned[sid] and live in rt.browser.nexus.owned[sid]
    await rt.shutdown()


async def test_front_after_a_browser_restart_is_a_clear_410_and_drops_stale_ownership(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    dead = await _open_tab(env, sid, "https://a.example/")
    conn = rt.browser.nexus.connections[browser_control.SHARED]
    await conn.call("browser_exec", {"code": "TABS[:] = ['user-tab', 'tab-9']\nINFO['tab-9'] = ('New', 'https://new/')"})
    rt.browser.nexus.launched = _FakeLaunched()
    res = await client.post(f"/api/browser/tabs/{dead}/front")
    assert res.status_code == 410 and "closed" in res.json()["error"]
    assert not rt.browser.nexus.owned[sid]
    await rt.shutdown()


async def test_a_stale_window_target_never_makes_show_or_front_a_500(env):
    from nexus.browser_cdp import CDPError
    rt, client, _, _, _ = env
    sid = await _session(env)
    tab = await _open_tab(env, sid, "https://a.example/")
    error = CDPError("CDP: {'code': -32000, 'message': 'No target with given id'}")
    rt.browser.nexus.launched = _FakeLaunched(error)
    front = await client.post(f"/api/browser/tabs/{tab}/front")
    assert front.status_code == 503
    assert "Internal Server Error" not in front.text and "CDP" not in front.json()["error"]
    show = await client.post("/api/browser/show", json={"tab": tab})
    assert show.status_code == 503
    assert "Internal Server Error" not in show.text and "CDP" not in show.json()["error"]
    await rt.shutdown()


async def test_screenshot_captures_that_tab_without_activating_anything_or_counting_as_activity(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    tab = (await _tabs(client))[0]["id"]
    seen = dict(rt.browser.nexus.last_used), rt.browser.nexus.last_any
    rt.browser.nexus.clock = lambda: 10**9  # any activity bookkeeping would show
    shot = await client.get(f"/api/browser/tabs/{tab}/screenshot")
    assert shot.status_code == 200 and shot.headers["content-type"] in ("image/png", "image/jpeg")
    assert shot.content.startswith(b"\x89PNG") and tab.encode() in shot.content  # that target's own session
    assert (dict(rt.browser.nexus.last_used), rt.browser.nexus.last_any) == seen
    rt.browser.nexus.clock = __import__("time").monotonic
    out = await _go(env, sid, "print(ACTIVATED, ATTACHED)")
    assert "ACTIVATED" not in out and "[] [" in out and tab in out
    assert (await client.get("/api/browser/tabs/user-tab/screenshot")).status_code == 404
    await rt.shutdown()


async def test_a_slow_screenshot_is_a_503_not_a_wait(env, monkeypatch):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    tab = (await _tabs(client))[0]["id"]
    monkeypatch.setattr(browser_control, "SHOT_TIMEOUT", 0.3)
    await _go(env, sid, "slow(1.0)")
    shot = await client.get(f"/api/browser/tabs/{tab}/screenshot")
    assert shot.status_code == 503 and "error" in shot.json()
    await rt.shutdown()


async def test_the_agents_namespace_and_results_are_unchanged_by_nexus_snippets(env):
    rt, _, _, _, _ = env
    sid = await _session(env)
    out = await _go(env, sid, "new_tab('https://a.example/')\nprint(sorted(k for k in globals() if k.startswith('_nexus')))")
    assert "[]" in out
    await rt.shutdown()


# -- 62.3: two browsers in one session, per-session Chrome permission, tab takeover --------------------------

def _call(code="print(FLAG)", **extra):
    return json.dumps({"code": code, **extra})


async def _ask(rt, sid, args, tool="browser_exec"):
    """Run the approval of a call and return (task, the pending request or None)."""
    task = asyncio.create_task(rt._approve(sid, ToolCall("c", tool, json.dumps(args)), args))
    for _ in range(100):
        if rt.pending_approvals(sid) or task.done():
            break
        await asyncio.sleep(0.01)
    pending = rt.pending_approvals(sid)
    return task, (pending[0] if pending else None)


async def test_definitions_are_fixed_and_declare_browser_and_reason(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    before = json.dumps(rt.store.snapshot(sid)["tool_definitions"], sort_keys=True)
    exec_props = browser_control.definition("browser_exec")["parameters"]["properties"]
    shot_props = browser_control.definition("browser_screenshot")["parameters"]["properties"]
    for props in (exec_props, shot_props):
        assert props["browser"]["enum"] == ["nexus", "user"] and props["browser"]["default"] == "nexus"
        assert "reason" in props
    assert "reason" not in browser_control.definition("browser_exec")["parameters"]["required"]
    assert "needs a `reason`" in browser_control.definition("browser_exec")["description"]
    await _set(client, always_allow_user=True)
    await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", _call(browser="user", reason="x"))],
        [ToolCall("c2", "browser_exec", _call(browser="user"))],  # refused for its missing reason
        [ToolCall("c3", "browser_screenshot", json.dumps({"browser": "user", "reason": "y"}))],
        [Text("ok")]])
    assert json.dumps(rt.store.snapshot(sid)["tool_definitions"], sort_keys=True) == before
    await rt.shutdown()


async def test_chrome_needs_a_reason_and_a_known_browser(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    for args in ({"code": "1", "browser": "user"}, {"code": "1", "browser": "user", "reason": "  "},
                 {"code": "1", "browser": "user", "reason": 3}):
        with pytest.raises(runtime_module.ToolError, match="needs a `reason`"):
            await rt._approve(sid, ToolCall("c", "browser_exec", json.dumps(args)), args)
    with pytest.raises(runtime_module.ToolError, match="nexus"):
        await rt._approve(sid, ToolCall("c", "browser_exec", "{}"), {"code": "1", "browser": "firefox"})
    assert not rt.pending_approvals(sid) and not rt.browser.nexus.connections and not rt.browser.chrome.connections
    results = await _run(rt, client, provider, sid, [[ToolCall("c1", "browser_exec", _call(browser="user"))], [Text("ok")]])
    assert "needs a `reason`" in results[0] and not rt.browser.chrome.connections
    await rt.shutdown()


async def test_chrome_always_asks_even_in_an_allow_session_and_shows_the_reason(env):
    rt, _, _, _, _ = env
    sid = await _session(env)
    assert rt.session(sid).permission == "allow"
    nexus = {"code": "1"}
    assert await asyncio.wait_for(rt._approve(sid, ToolCall("c", "browser_exec", "{}"), nexus), 1) is True  # no prompt
    rt.grants.setdefault(sid, set()).add("browser_exec")  # a generic grant never covers Chrome
    task, pending = await _ask(rt, sid, {"code": "1", "browser": "user", "reason": "check my inbox"})
    assert pending is not None, "a Chrome call must ask"
    assert pending["grant"] == "browser:user" and pending["tool"] == "browser_exec"
    assert pending["title"] == "Use your browser" and pending["reason"] == "check my inbox" and pending["browser"] == "user"
    assert next(iter(pending["args"])) == "reason" and pending["args"]["code"] == "1"
    rt.reply(sid, pending["id"], True)  # allow once
    assert await asyncio.wait_for(task, 1) is True
    assert "browser:user" not in rt.session_grants(sid)
    task, pending = await _ask(rt, sid, {"code": "1", "browser": "user", "reason": "again"})
    assert pending is not None  # once means once
    rt.reply(sid, pending["id"], False)
    assert await asyncio.wait_for(task, 1) is False
    await rt.shutdown()


async def test_a_denied_chrome_call_is_a_tool_error_and_never_starts_chrome(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", _call(browser="user", reason="read mail"))], [Text("ok")]], permission=False)
    assert "declined" in results[0] and not rt.browser.chrome.connections
    await rt.shutdown()


async def test_allow_for_session_grants_chrome_only_for_this_session(env):
    rt, _, _, _, _ = env
    a, b = await _session(env), await _session(env)
    rt.update_session(a, permission="ask")
    chrome = {"code": "1", "browser": "user", "reason": "r"}
    task, pending = await _ask(rt, a, chrome)
    rt.reply(a, pending["id"], True, scope="session")
    assert await task is True
    assert rt.session_grants(a) == ["browser:user"]
    assert await asyncio.wait_for(rt._approve(a, ToolCall("c", "browser_exec", "{}"), chrome), 1) is True  # no new ask
    assert rt.chrome_allowed(a) and not rt.chrome_allowed(b)
    # it grants nothing else: a Nexus call and other tools still ask in an `ask` session
    task, pending = await _ask(rt, a, {"code": "1"})
    assert pending is not None and pending["grant"] == "browser_exec"
    rt.reply(a, pending["id"], False)
    await task
    task, pending = await _ask(rt, a, {"command": "ls"}, tool="bash")
    assert pending is not None
    rt.reply(a, pending["id"], False)
    await task
    # and allowing a Nexus call never grants Chrome
    task, pending = await _ask(rt, b, {"code": "1"})
    assert pending is None and await task is True  # allow session: Nexus needs no permission
    rt.update_session(b, permission="ask")
    task, pending = await _ask(rt, b, {"code": "1"})
    rt.reply(b, pending["id"], True, scope="session")
    await task
    assert rt.session_grants(b) == ["browser_exec"] and not rt.chrome_allowed(b)
    task, pending = await _ask(rt, b, chrome)
    assert pending is not None
    rt.reply(b, pending["id"], False)
    await task
    await rt.shutdown()


async def test_always_allow_skips_the_question(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _set(client, always_allow_user=True)
    args = {"code": "1", "browser": "user", "reason": "r"}
    assert await asyncio.wait_for(rt._approve(sid, ToolCall("c", "browser_exec", "{}"), args), 1) is True
    assert not rt.pending_approvals(sid)
    await _set(client, always_allow_user=False)
    task, pending = await _ask(rt, sid, args)
    assert pending is not None
    rt.reply(sid, pending["id"], False)
    await task
    await rt.shutdown()


async def test_a_deny_rule_beats_the_chrome_grant(env):
    rt, _, _, _, home = env
    (home / "config.toml").write_text('[tools.permission]\nbrowser_exec = "deny"\n')
    sid = await _session(env)
    rt.grants[sid] = {"browser:user"}
    with pytest.raises(runtime_module.ToolError, match="refused"):
        await rt._approve(sid, ToolCall("c", "browser_exec", "{}"), {"code": "1", "browser": "user", "reason": "r"})
    await rt.shutdown()


async def test_session_browser_state_revoke_and_events(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    events = []
    rt.bus.publish_orig = rt.bus.publish
    rt.bus.publish = lambda kind, data, **kw: (events.append((kind, data)), rt.bus.publish_orig(kind, data, **kw))[1]
    assert (await client.get(f"/api/session/{sid}/browser")).json() == {"browsers": [], "chrome_granted": False}
    await _run(rt, client, provider, sid, [[ToolCall("c1", "browser_exec", _call())], [Text("ok")]])
    assert (await client.get(f"/api/session/{sid}/browser")).json() == {"browsers": ["nexus"], "chrome_granted": False}
    task, pending = await _ask(rt, sid, {"code": "1", "browser": "user", "reason": "r"})
    rt.reply(sid, pending["id"], True, scope="session")
    await task
    await _run(rt, client, provider, sid, [[ToolCall("c2", "browser_exec", _call(browser="user", reason="r"))], [Text("ok")]])
    assert (await client.get(f"/api/session/{sid}/browser")).json() == {"browsers": ["nexus", "user"], "chrome_granted": True}
    assert ("browser.session", {"session_id": sid, "browsers": ["nexus", "user"], "chrome_granted": True}) in events
    assert (await client.delete(f"/api/session/{sid}/browser/user")).status_code == 204
    assert (await client.get(f"/api/session/{sid}/browser")).json() == {"browsers": ["nexus", "user"], "chrome_granted": False}
    assert events[-1] == ("browser.session", {"session_id": sid, "browsers": ["nexus", "user"], "chrome_granted": False})
    assert rt.browser.chrome.connections  # revoking closes nothing
    task, pending = await _ask(rt, sid, {"code": "1", "browser": "user", "reason": "r"})
    assert pending is not None  # the next call asks again
    rt.reply(sid, pending["id"], False)
    await task
    assert (await client.delete("/api/session/nope/browser/user")).status_code == 404
    await rt.shutdown()


async def test_calls_route_to_their_own_browser_and_keep_separate_namespaces(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    await _set(client, always_allow_user=True)
    out = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", _call("x = 'N'\nprint(FLAG)"))],
        [ToolCall("c2", "browser_exec", _call("x = 'C'\nprint(FLAG)", browser="user", reason="r"))],
        [ToolCall("c3", "browser_exec", _call("print(x, FLAG)", browser="nexus"))],
        [ToolCall("c4", "browser_exec", _call("print(x, FLAG)", browser="user", reason="r"))],
        [ToolCall("c5", "browser_screenshot", json.dumps({"browser": "user", "reason": "r"}))],
        [Text("ok")]])
    assert "--mcp" in out[0] and "--cli-mcp" not in out[0]
    assert "--cli-mcp" in out[1]
    assert "N --mcp" in out[2] and "C --cli-mcp" in out[3]
    assert "image" in out[4]
    assert "browser restarted" not in "".join(out)  # the second browser's first start is not a restart
    assert rt.browser.nexus.connections and rt.browser.chrome.connections
    await rt.shutdown()


async def test_both_browsers_run_at_the_same_time_without_cross_talk(env):
    rt, _, _, _, home = env
    sid = await _session(env)
    code = (
        "import time\nfrom pathlib import Path\n"
        f"home = Path({str(home)!r})\n"
        "mine = home / FLAG\nother = home / ('--cli-mcp' if FLAG == '--mcp' else '--mcp')\n"
        "mine.touch()\n"
        "deadline = time.monotonic() + 10\n"
        "while not other.exists() and time.monotonic() < deadline: time.sleep(0.01)\n"
        "print('flag', FLAG, 'overlap', other.exists())"
    )
    nexus, chrome = await asyncio.gather(
        rt.browser.call(sid, "browser_exec", {"code": code}),
        rt.browser.call(sid, "browser_exec", {"code": code, "browser": "user", "reason": "r"}))
    assert "flag --mcp overlap True" in _text(nexus[0])
    assert "flag --cli-mcp overlap True" in _text(chrome[0])
    assert rt.browser.nexus.lock is not rt.browser.chrome.lock
    await rt.shutdown()


def _text(result):
    return "".join(getattr(b, "text", "") for b in result.content)


async def test_tabs_are_owned_per_session_and_browser_and_listed_with_both(env):
    rt, client, _, _, _ = env
    sid, other = await _session(env), await _session(env)
    await _set(client, always_allow_user=True)
    await rt.browser.call(sid, "browser_exec", {"code": "new_tab('n1'); new_tab('n2')"})
    await rt.browser.call(sid, "browser_exec", {"code": "new_tab('c1')", "browser": "user", "reason": "r"})
    await rt.browser.call(other, "browser_exec", {"code": "new_tab('n3')"})
    tabs = await _tabs(client)
    by = {(t["session"], t["browser"]): [x for x in tabs if x["session"] == t["session"] and x["browser"] == t["browser"]] for t in tabs}
    assert len(by[(sid, "nexus")]) == 2 and len(by[(sid, "user")]) == 1 and len(by[(other, "nexus")]) == 1
    assert {t["mode"] for t in by[(sid, "user")]} == {"chrome"} and {t["mode"] for t in by[(sid, "nexus")]} == {"own"}
    await rt.browser.release([sid])
    assert [t["session"] for t in await _tabs(client)] == [other]
    await rt.shutdown()


class _Turn:
    def done(self):
        return False


async def test_takeover_moves_an_idle_sessions_tab_and_tells_it(env):
    rt, client, _, _, _ = env
    a, b = await _session(env), await _session(env)
    await rt.browser.call(a, "browser_exec", {"code": "new_tab('https://a.example/')"})
    tab = next(iter(rt.browser.nexus.owned[a]))
    await rt.browser.call(b, "browser_exec", {"code": f"switch_tab('{tab}')\nprint(PINNED)"})
    assert tab in rt.browser.nexus.owned[b] and not rt.browser.nexus.owned[a]
    notes = [str(m) for m in (await client.get(f"/api/session/{a}/message")).json()]
    assert any("browser tab taken over" in n and "https://a.example/" in n for n in notes)
    assert [t["session"] for t in await _tabs(client)] == [b]
    # the tab opened by a still closes with its new owner
    await client.delete(f"/api/session/{b}")
    assert not rt.browser.nexus.owned.get(b) and tab not in rt.browser.nexus.info
    await rt.shutdown()


async def test_takeover_is_refused_while_the_owner_has_a_turn_running(env):
    rt, client, _, _, _ = env
    a, b = await _session(env), await _session(env)
    await rt.browser.call(a, "browser_exec", {"code": "new_tab('https://a.example/')"})
    tab = next(iter(rt.browser.nexus.owned[a]))
    rt.turns[a] = _Turn()
    try:
        results = await _run(rt, client, env[2], b, [[ToolCall("c", "browser_exec", _call(f"switch_tab('{tab}')\nprint('pinned')"))], [Text("ok")]])
    finally:
        rt.turns.pop(a)
    assert "working right now" in results[0] and "pinned" not in results[0].replace("working", "")
    assert tab in rt.browser.nexus.owned[a] and not rt.browser.nexus.owned.get(b)
    assert not [m for m in (await client.get(f"/api/session/{a}/message")).json() if "taken over" in str(m)]
    await rt.shutdown()


async def test_an_unowned_tab_is_adopted_and_stays_open_when_the_session_ends(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await rt.browser.call(sid, "browser_exec", {"code": "switch_tab('user-tab')"})
    assert rt.browser.nexus.owned[sid] == {"user-tab"}
    assert [t["id"] for t in await _tabs(client)] == ["user-tab"]
    await rt.browser.release([sid])
    out, _ = await rt.browser.call(await _session(env), "browser_exec", {"code": "print(TABS)"})
    assert "user-tab" in _text(out)  # the user's own tab was never closed
    await rt.shutdown()


# -- follow-ups: no silent fallback for Chrome, run-time takeover guard, no tab marker ------------------------

async def test_chrome_never_falls_back_to_browser_uses_own_chromium(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    await _set(client, always_allow_user=True)
    own = "Browser: this server's own Chromium on a temp profile, not your Chrome (your Chrome has remote debugging off)."
    rt.browser.chrome.extra_env = {"FIXTURE_NOTE": own}
    out = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", _call("print('RAN')", browser="user", reason="r"))],
        [ToolCall("c2", "browser_screenshot", json.dumps({"browser": "user", "reason": "r"}))],
        [ToolCall("c3", "browser_exec", _call("print('N', FLAG)"))], [Text("ok")]])
    for text in out[:2]:
        assert "remote debugging" in text and "chrome://inspect/#remote-debugging" in text and 'browser: \\"nexus\\"' in text.replace('"nexus"', '\\"nexus\\"') or "nexus" in text
        assert "RAN" not in text
    assert "N --mcp" in out[2]  # the Nexus browser is unaffected
    assert not rt.browser.chrome.connections and not rt.browser.chrome.owned  # nothing was kept in the fallback
    rt.browser.chrome.extra_env = {}  # remote debugging is on now: the next call goes through
    ok = await _run(rt, client, provider, sid, [[ToolCall("c4", "browser_exec", _call(browser="user", reason="r"))], [Text("ok")]])
    assert "--cli-mcp" in ok[-1]
    await rt.shutdown()


async def test_chrome_fallback_reports_the_actual_connection_reason(env):
    rt, client, provider, _, _ = env
    sid = await _session(env)
    await _set(client, always_allow_user=True)
    rt.browser.chrome.extra_env = {"FIXTURE_NOTE": "Browser: this server's own Chromium on a temp profile, not your Chrome (discovery file is inaccessible)."}
    out = await _run(rt, client, provider, sid, [
        [ToolCall("c", "browser_exec", _call("print('RAN')", browser="user", reason="r"))], [Text("ok")]])
    assert "discovery file is inaccessible" in out[0]
    assert "must enable" not in out[0]
    assert "RAN" not in out[0]
    assert not rt.browser.chrome.connections
    await rt.shutdown()


async def test_both_processes_turn_the_tab_marker_off(env):
    rt, _, _, _, _ = env
    sid = await _session(env)
    for process in rt.browser.processes.values():
        await process._connection(sid)
        assert process.connections[browser_control.SHARED].config.env["BH_TAB_MARKER"] == "0"
    await rt.shutdown()


async def test_takeover_guard_works_for_an_id_found_at_run_time(env):
    rt, client, _, _, _ = env
    a, b = await _session(env), await _session(env)
    await rt.browser.call(a, "browser_exec", {"code": "new_tab('https://a.example/')"})
    tab = next(iter(rt.browser.nexus.owned[a]))
    pick = "t = [x['targetId'] for x in list_tabs() if x['url'] == 'https://a.example/'][0]\nswitch_tab(t)\nprint('pinned', t)"
    rt.turns[a] = _Turn()
    try:
        results = await _run(rt, client, env[2], b, [[ToolCall("c", "browser_exec", _call(pick))], [Text("ok")]])
    finally:
        rt.turns.pop(a)
    assert "working right now" in results[0] and "pinned" not in results[0].replace("working", "")
    assert tab in rt.browser.nexus.owned[a] and not rt.browser.nexus.owned.get(b)
    out, _ = await rt.browser.call(b, "browser_exec", {"code": pick})  # the owner is idle now
    assert "pinned " + tab in _text(out)
    assert tab in rt.browser.nexus.owned[b] and not rt.browser.nexus.owned[a]
    assert any("taken over" in str(m) for m in (await client.get(f"/api/session/{a}/message")).json())
    # an unowned tab found at run time is adopted
    out, _ = await rt.browser.call(b, "browser_exec", {"code": "switch_tab(list_tabs()[0]['targetId'])"})
    assert "user-tab" in rt.browser.nexus.owned[b]
    await rt.shutdown()


# -- hidden phone browser: a separate headless Chromium, never the visible browser -------------------------------

def _fake_phone(monkeypatch, tmp_path):
    """Patch the launcher with a phone browser that records its close, without starting Chromium."""
    class FakePhone:
        def __init__(self):
            self.cdp_url, self.closed = "http://127.0.0.1:9", False

        def alive(self):
            return not self.closed

        async def close(self):
            self.closed = True

    started = []

    async def launch(profile=None):
        profile = tmp_path / f"phone-{len(started)}"
        profile.mkdir()
        phone = FakePhone()
        started.append((phone, profile))
        return phone, profile

    monkeypatch.setattr(browser_control.browser_launcher, "launch_phone", launch)
    return started


async def test_the_hidden_phone_browser_starts_lazily_and_closes_when_the_turn_ends(env, monkeypatch, tmp_path):
    rt, *_ = env
    sid = await _session(env)
    started = _fake_phone(monkeypatch, tmp_path)
    assert not rt.browser.nexus.phone
    # The code names the helper (it does not call it here): that is enough to launch the phone browser before the call.
    await rt.browser.call(sid, "browser_exec", {"code": "print('new_phone_tab()')"})
    phone = rt.browser.nexus.phone[sid]
    assert phone.launched is started[0][0] and phone.alive() and started[0][1].exists()
    await rt.browser.turn_ended(sid)
    assert sid not in rt.browser.nexus.phone and phone.launched.closed and not started[0][1].exists()
    await rt.shutdown()


async def test_the_hidden_phone_browser_closes_on_session_release_and_idle(env, monkeypatch, tmp_path):
    rt, *_ = env
    sid = await _session(env)
    started = _fake_phone(monkeypatch, tmp_path)
    await rt.browser.call(sid, "browser_exec", {"code": "print('new_phone_tab()')"})
    await rt.browser.release([sid])
    assert sid not in rt.browser.nexus.phone and started[0][0].closed
    await rt.browser.call(sid, "browser_exec", {"code": "print('new_phone_tab()')"})
    phone = rt.browser.nexus.phone[sid]
    phone.last_used = 0
    rt.browser.nexus.phone_idle_seconds = 1
    await rt.browser.nexus.reap()
    assert sid not in rt.browser.nexus.phone and phone.launched.closed
    await rt.shutdown()


async def test_device_emulation_on_the_visible_browser_is_cleared_after_the_call(env):
    rt, *_ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    out = await _go(env, sid, (
        "switch_tab(TABS[-1])\n"
        "cdp('Emulation.setDeviceMetricsOverride', width=390, height=797, deviceScaleFactor=3, mobile=True)\n"
        "cdp('Emulation.setTouchEmulationEnabled', enabled=True, maxTouchPoints=5)\n"
        "cdp('Emulation.setSafeAreaInsetsOverride', insets={'top': 47, 'bottom': 34})\n"
        "print('set')"))
    assert "device emulation reset" in out and "new_phone_tab" in out and "hidden browser" in out
    assert "{}" in await _go(env, sid, "print(EMULATION)")
    await rt.shutdown()
