"""Browser tools: browser_exec and browser_screenshot as ordinary tools, their process and the browser setting."""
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


async def test_the_two_tools_are_offered_directly_and_start_the_process_lazily(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    tools = await _tools(client, sid)
    assert [n for n in tools if n.startswith(("browser_", "expose_browser"))] == ["browser_exec", "browser_screenshot"]
    assert not rt.browser.connections  # nothing starts before the first call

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
    assert not rt.browser.connections


async def test_login_and_feedback_are_not_offered_even_though_upstream_has_them(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    tools = await _tools(client, sid)
    assert not {"browser_login", "browser_feedback", "expose_browser_tools"} & set(tools)
    results = await _run(rt, client, provider, sid, [[ToolCall("c1", "browser_login", "{}")], [Text("ok")]])
    assert "signed in" not in results[0]
    await rt.shutdown()


async def test_the_setting_picks_the_users_chrome_and_a_change_restarts_the_process(env):
    rt, client, provider, workspace, _ = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    config = (await client.get("/api/config")).json()
    assert config["values"]["browser"]["use_my_chrome"] is False
    first = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "print(FLAG)"}))], [Text("ok")]])
    assert "--mcp" in first[0] and "--cli-mcp" not in first[0]
    patched = await client.patch("/api/config", json={"expected_revision": config["revision"],
                                                      "set": {"browser.use_my_chrome": True}, "unset": []})
    assert patched.status_code == 200, patched.text
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c2", "browser_exec", json.dumps({"code": "print(FLAG)"}))], [Text("ok")]])
    assert "--cli-mcp" in results[-1]
    assert "[Nexus notice: browser restarted]" in results[-1]
    await rt.shutdown()


async def test_every_session_shares_one_browser_process(env):
    rt, client, provider, workspace, _ = env
    a = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    b = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    for sid, code in ((a, "shared = 1\nprint('a')"), (b, "print(shared)")):
        out = await _run(rt, client, provider, sid, [
            [ToolCall("c", "browser_exec", json.dumps({"code": code}))], [Text("ok")]])
    assert len(rt.browser.connections) == 1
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
    rt.browser.started.clear()  # as in a new daemon: only the stored history says the browser ran
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c2", "browser_exec", json.dumps({"code": "print(2)"}))], [Text("ok")]])
    assert "[Nexus notice: browser restarted]" in results[-1]
    await rt.shutdown()


def test_definitions_are_nexus_own_and_name_only_the_two_tools():
    assert browser_control.BROWSER_TOOLS == ("browser_exec", "browser_screenshot")
    text = json.dumps([browser_control.definition(n) for n in browser_control.BROWSER_TOOLS])
    assert "start_remote_daemon" not in text and "browser_login" not in text and "Settings" in text


def _bare_machine(monkeypatch, tmp_path, *, uvx=False, chrome=False):
    """No browser anywhere browser-use looks, optionally uvx and a Google Chrome in a fake /Applications."""
    apps = tmp_path / "Applications"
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


def test_requirements_find_chrome_and_a_playwright_chromium(monkeypatch, tmp_path):
    _bare_machine(monkeypatch, tmp_path, uvx=True, chrome=True)
    needed = browser_control.requirements(True)
    assert needed["ok"] and needed["problems"] == [] and needed["browser"]["name"] == "Google Chrome"
    assert needed["chrome"]["name"] == "Google Chrome" and "remote debugging" in needed["note"]
    chromium = tmp_path / "pw/chromium-1200/chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium"
    chromium.parent.mkdir(parents=True)
    chromium.write_text("")
    (tmp_path / "Applications").rename(tmp_path / "gone")
    needed = browser_control.requirements(True)
    assert needed["ok"] and needed["browser"]["name"] == "Chromium (Playwright cache)"
    assert any("Google Chrome is not installed" in p for p in needed["problems"])  # mode chrome needs Chrome itself


async def test_a_call_says_what_is_missing_instead_of_a_failed_start(env, monkeypatch, tmp_path):
    rt, client, provider, workspace, _ = env
    rt.browser.check = True  # as with the real browser-use command
    monkeypatch.setattr(browser_control, "requirements", lambda mine: {
        "ok": False, "problems": ["no Chrome, Chromium or Edge was found: install Google Chrome"]})
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    results = await _run(rt, client, provider, sid, [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "print(1)"}))], [Text("ok")]])
    assert "cannot start" in results[0] and "install Google Chrome" in results[0]
    assert not rt.browser.connections
    await rt.shutdown()


async def test_api_and_doctor_report_the_requirements(env, monkeypatch):
    rt, client, _, _, _ = env
    from nexus import doctor
    await _set(client, use_my_chrome=True)
    monkeypatch.setattr(browser_control, "requirements", lambda mine: {
        "ok": True, "mode": "chrome" if mine else "own", "uvx": "/bin/uvx", "problems": [], "note": "n",
        "browser": {"name": "Google Chrome", "path": "/c"}, "chrome": {"name": "Google Chrome", "path": "/c"}, "package": browser_control.PACKAGE})
    body = (await client.get("/api/browser")).json()
    assert body["ok"] and body["mode"] == "chrome" and body["browser"]["name"] == "Google Chrome"
    row = doctor.check_browser()
    assert row["status"] == "ok" and "your Chrome profile" in row["detail"] and "/bin/uvx" in row["detail"]
    monkeypatch.setattr(browser_control, "requirements", lambda mine: {"ok": False, "mode": "own", "problems": ["no uvx"]})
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

    service = browser_control.BrowserService(lambda *a: None, lambda: False)
    service.connections[browser_control.SHARED] = Conn()
    service.flags[browser_control.SHARED] = browser_control.OWN_FLAG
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
    assert values == {"use_my_chrome": False, "show_window": False}
    out = await _go(env, sid, "print(FLAG, 'headless=' + HEADLESS)")
    assert "--mcp headless=1" in out
    await _set(client, show_window=True)
    out = await _go(env, sid, "print(FLAG, 'headless=' + HEADLESS)")
    assert "headless=0" in out and "browser restarted" in out
    await _set(client, show_window=False)
    assert "headless=1" in await _go(env, sid, "print('headless=' + HEADLESS)")
    await rt.shutdown()


async def test_the_fallback_chromium_of_cli_mcp_is_headless_too(env):
    rt, client, _, _, _ = env
    await _set(client, use_my_chrome=True)
    assert "--cli-mcp headless=1" in await _go(env, await _session(env), "print(FLAG, 'headless=' + HEADLESS)")
    await rt.shutdown()


async def test_a_session_owns_only_the_tabs_it_opened_and_they_close_when_it_is_deleted(env):
    rt, client, _, _, _ = env
    a, b = await _session(env), await _session(env)
    await _go(env, a, "new_tab('tabA1'); new_tab('tabA2')")
    await _go(env, b, "new_tab('tabB1')")
    assert len(rt.browser.owned[a]) == 2 and len(rt.browser.owned[b]) == 1
    assert (await client.delete(f"/api/session/{a}")).status_code in (200, 204)
    out = await _go(env, b, "print(TABS)")
    assert "user-tab" in out and next(iter(rt.browser.owned[b])) in out and not rt.browser.owned.get(a)
    assert out.count("tab-") == 1
    await rt.shutdown()


async def test_idle_session_tabs_close_after_ten_minutes_and_the_process_quits_then_relaunches(env):
    rt, _, _, _, _ = env
    service = rt.browser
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
    tabs = [rt.browser.owned[sid] for sid in sids]
    assert all(len(t) == 2 for t in tabs) and len(set().union(*tabs)) == 6
    await rt.shutdown()


async def test_closing_the_service_closes_the_agents_tabs_but_not_the_users(env):
    rt, _, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('x')")
    seen = []
    conn = rt.browser.connections[browser_control.SHARED]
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
    assert not rt.browser.connections  # listing is not a reason to launch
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
    rt.browser.publish = lambda kind, data, sid: events.append((kind, data, sid))
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    assert ("browser.tabs", {"session": sid}, sid) in events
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
    assert ("browser.tabs", {"session": sid}, sid) in events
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
    rt, client, _, _, _ = env
    await _set(client, use_my_chrome=True)
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    rt.browser.kind = "chrome"
    tab = (await _tabs(client))[0]["id"]
    assert (await _tabs(client))[0]["mode"] == "chrome"
    assert (await client.post(f"/api/browser/tabs/{tab}/front")).status_code == 204
    await rt.shutdown()


async def test_screenshot_captures_that_tab_without_activating_anything_or_counting_as_activity(env):
    rt, client, _, _, _ = env
    sid = await _session(env)
    await _go(env, sid, "new_tab('https://a.example/')")
    tab = (await _tabs(client))[0]["id"]
    seen = dict(rt.browser.last_used), rt.browser.last_any
    rt.browser.clock = lambda: 10**9  # any activity bookkeeping would show
    shot = await client.get(f"/api/browser/tabs/{tab}/screenshot")
    assert shot.status_code == 200 and shot.headers["content-type"] in ("image/png", "image/jpeg")
    assert shot.content.startswith(b"\x89PNG") and tab.encode() in shot.content  # that target's own session
    assert (dict(rt.browser.last_used), rt.browser.last_any) == seen
    rt.browser.clock = __import__("time").monotonic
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
