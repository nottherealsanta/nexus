"""Plan 68 D2 (Core side): shared control of a Nexus-browser tab.

The user and the agent use the same page. Agent actions soft-yield while the user's input is recent,
there is no take/hand-back prompt, and the page-size reset still applies when comment mode starts.
"""
# ruff: noqa: F811, RUF059  (`env` is the fixture imported from test_browser; tests unpack only what they use)
import asyncio

import pytest
from test_browser import _session, env  # noqa: F401
from test_browser_ext import EXT, FakeSocket, _ext

from nexus import browser_ext
from nexus.runtime import ToolError


async def _setup(env, title="Fix the cart"):
    """A session that owns one Nexus tab (opened by a real call), with events recorded."""
    rt, client, *_ = env
    sid = await _session(env)
    await client.patch(f"/api/session/{sid}", json={"title": title})
    await rt._browser_call(sid, "browser_exec", {"code": "new_tab('https://shop.example/cart')"})
    [tab] = rt.browser.nexus.owned[sid]
    events = []
    real = rt.bus.publish

    def spy(kind, data=None, **kw):
        events.append((kind, data, kw.get("session_id")))
        return real(kind, data, **kw)
    rt.bus.publish = spy
    return rt, client, sid, tab, events


def _call(rt, sid, tool="browser_exec", **args):
    return asyncio.create_task(rt._browser_call(
        sid, tool, {"code": "print('ran')"} if tool == "browser_exec" else args, "call_1"))


async def _emulate(rt, sid, width=1440, height=900):
    return await rt._browser_call(sid, "browser_exec", {"code": (
        "switch_tab(TABS[-1])\n"
        f"cdp('Emulation.setDeviceMetricsOverride', width={width}, height={height}, deviceScaleFactor=1, mobile=False)\n"
        "print(EMULATION)")})


async def test_tab_entries_have_no_controller_state(env):
    rt, client, sid, tab, _ = await _setup(env)
    [entry] = (await client.get("/api/browser/tabs")).json()["tabs"]
    assert entry["id"] == tab and "control" not in entry
    assert (await client.post(f"/api/browser/tabs/{tab}/input", json={})).status_code == 200
    await rt.shutdown()


async def test_the_input_route_is_loopback_main_token_only(env):
    rt, client, sid, tab, _ = await _setup(env)
    rt.browser.ext.token = EXT
    async with _ext(client) as ext:  # the extension token does not open the client route
        assert (await ext.post(f"/api/browser/tabs/{tab}/input", json={})).status_code == 401
    assert (await client.post("/api/browser/tabs/not-owned/input", json={})).status_code == 404
    await rt.shutdown()


async def test_an_agent_action_waits_for_the_user_to_pause_then_runs(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.yield_pause, rt.browser.yield_max = 0.2, 2.0
    rt.browser.note_input(tab)
    loop = asyncio.get_running_loop()
    started = loop.time()
    out = await rt._browser_call(sid, "browser_exec", {"code": "print('ran')"})
    assert "ran" in out
    assert loop.time() - started >= 0.18
    states = [e[1]["state"] for e in events if e[0] == "browser.activity"]
    assert states == ["waiting", "idle"]
    assert events[0][1]["target"] == tab and events[0][1]["session"] == sid
    await rt.shutdown()


async def test_no_wait_without_recent_user_input(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.yield_pause = 5.0
    loop = asyncio.get_running_loop()
    started = loop.time()
    assert "ran" in await rt._browser_call(sid, "browser_exec", {"code": "print('ran')"})
    assert loop.time() - started < 1.0
    assert not [e for e in events if e[0] == "browser.activity"]
    await rt.shutdown()


async def test_the_yield_cap_fails_the_call_with_a_clear_message(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.yield_pause, rt.browser.yield_max = 5.0, 0.2
    rt.browser.note_input(tab)
    loop = asyncio.get_running_loop()
    started = loop.time()
    with pytest.raises(ToolError, match="actively using this Nexus browser tab.*did not run.*try again when they pause"):
        await rt._browser_call(sid, "browser_exec", {"code": "print('ran')"})
    assert 0.18 <= loop.time() - started < 1.0
    assert [e[1]["state"] for e in events if e[0] == "browser.activity"] == ["waiting", "idle"]
    await rt.shutdown()


async def test_screenshots_do_not_soft_yield(env):
    rt, client, sid, tab, _ = await _setup(env)
    rt.browser.yield_pause, rt.browser.yield_max = 5.0, 1.0
    rt.browser.note_input(tab)
    loop = asyncio.get_running_loop()
    started = loop.time()
    await rt._browser_call(sid, "browser_screenshot", {"full": False})
    assert loop.time() - started < 1.0
    await rt.shutdown()


async def test_an_agent_action_publishes_its_click_point(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.nexus.extension = True  # wraps the pointer helpers and records their actions
    out = await rt._browser_call(sid, "browser_exec", {"code": (
        "switch_tab(TABS[-1])\nclick_at_xy(12, 34)\ntype_text('hi')\nprint(CLICKS)")})
    assert "(12, 34)" in out and "('type', 'hi')" in out
    acting = [e[1] for e in events if e[0] == "browser.activity" and e[1]["state"] == "acting"]
    assert [(a["action"], a["x"], a["y"]) for a in acting] == [("click", 12.0, 34.0), ("type", None, None)]
    assert all(a["target"] == tab and a["session"] == sid for a in acting)
    await rt.shutdown()


async def test_inspect_socket_clears_the_agents_page_size_override(env):
    rt, client, sid, tab, events = await _setup(env)
    assert "1440" in await _emulate(rt, sid)
    rt.browser.ext.token = EXT
    ws = FakeSocket([{"type": "hello", "token": EXT}, {"type": "inspect", "target": tab},
                     {"type": "inspect", "target": "not-owned"}, {"type": "inspect", "target": 5}])
    task = asyncio.create_task(rt.browser.ext.serve(ws))
    for _ in range(300):
        if rt.browser.reset_notices.get(sid):
            break
        await asyncio.sleep(0.01)
    ws.incoming.put_nowait(RuntimeError("gone"))
    await asyncio.wait_for(task, 2)
    out = await rt._browser_call(sid, "browser_exec", {"code": "print(CLEARED)\nprint(EMULATION)"})
    assert "[Nexus notice: page size reset]" in out and "'current'" in out and "{}" in out
    await rt.shutdown()


async def test_the_extension_socket_reports_input(env):
    rt, *_ = env
    seen = []
    hub = browser_ext.ExtensionHub(lambda: {"targets": {}}, interval=5)
    hub.token, hub.on_input = EXT, seen.append
    ws = FakeSocket([{"type": "hello", "token": EXT}, {"type": "input", "target": "T1"}, {"type": "input", "target": 5}])
    task = asyncio.create_task(hub.serve(ws))
    for _ in range(100):
        if seen:
            break
        await asyncio.sleep(0.01)
    assert seen == ["T1"]
    ws.incoming.put_nowait(RuntimeError("gone"))
    await asyncio.wait_for(task, 2)
    await hub.close()
