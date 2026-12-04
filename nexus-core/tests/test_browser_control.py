"""Plan 62.6 (Core side): the user takes control of a Nexus-browser tab, the agent's calls wait behind a
"Hand the browser back?" card, and control returns on hand back, deny, idle or a closed tab."""
# ruff: noqa: F811, RUF059  (`env` is the fixture imported from test_browser; tests unpack only what they use)
import asyncio

import pytest
from test_browser import _session, env  # noqa: F401
from test_browser_ext import EXT, FakeSocket, _ext

from nexus import browser_ext
from nexus.runtime import Conflict, ToolError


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


async def _card(rt, sid, task):
    for _ in range(300):
        if rt.pending_approvals(sid) or task.done():
            break
        await asyncio.sleep(0.01)
    assert rt.pending_approvals(sid), "the call should be waiting behind a card"
    return rt.pending_approvals(sid)[0]


def _call(rt, sid, tool="browser_exec", **args):
    return asyncio.create_task(rt._browser_call(sid, tool, {"code": "print('ran')"} if tool == "browser_exec" else args, "call_1"))


async def _settle_reset(rt):
    for _ in range(300):
        tasks = list(rt.browser._reset_tasks)
        if not tasks:
            return
        await asyncio.gather(*tasks, return_exceptions=True)


async def _emulate(rt, sid, width=1440, height=900):
    return await rt._browser_call(sid, "browser_exec", {"code": (
        "switch_tab(TABS[-1])\n"
        f"cdp('Emulation.setDeviceMetricsOverride', width={width}, height={height}, deviceScaleFactor=1, mobile=False)\n"
        "print(EMULATION)")})


async def test_take_and_release_publish_events_and_show_in_tabs(env):
    rt, client, sid, tab, events = await _setup(env)
    assert [t["control"] for t in (await client.get("/api/browser/tabs")).json()["tabs"]] == [{"controller": "agent", "since": None}]
    res = await client.post(f"/api/browser/tabs/{tab}/control", json={"action": "take"})
    body = res.json()
    assert res.status_code == 200 and body["target"] == tab and body["session"] == sid and body["controller"] == "user"
    assert isinstance(body["since"], float)
    assert ("browser.control", body, sid) in events
    [entry] = (await client.get("/api/browser/tabs")).json()["tabs"]
    assert entry["control"] == {"controller": "user", "since": body["since"]}
    again = (await client.post(f"/api/browser/tabs/{tab}/control", json={"action": "take"})).json()
    assert again["since"] == body["since"] and [e for e in events if e[0] == "browser.control"] == [("browser.control", body, sid)]
    released = (await client.post(f"/api/browser/tabs/{tab}/control", json={"action": "release"})).json()
    assert released == {"target": tab, "session": sid, "controller": "agent", "since": None}
    assert events[-1] == ("browser.control", {"target": tab, "session": sid, "controller": "agent", "since": None}, sid)
    assert (await client.post(f"/api/browser/tabs/{tab}/control", json={"action": "release"})).status_code == 200  # idempotent
    await rt.shutdown()


async def test_take_control_clears_the_agents_page_size_override(env):
    rt, client, sid, tab, events = await _setup(env)
    assert "1440" in await _emulate(rt, sid)
    rt.browser.take(tab)
    await _settle_reset(rt)
    rt.browser.release_control(tab, "user")
    out = await rt._browser_call(sid, "browser_exec", {
        "code": "print(CLEARED)\nprint(EMULATION)\nprint(js('window.innerWidth'))"})
    assert "[Nexus notice: page size reset]" in out
    assert "'current'" in out and "{}" in out and "1000" in out
    await rt.shutdown()


async def test_inspect_socket_clears_the_agents_page_size_override(env):
    rt, client, sid, tab, events = await _setup(env)
    assert "1440" in await _emulate(rt, sid)
    rt.browser.ext.token = EXT
    ws = FakeSocket([{"type": "hello", "token": EXT}, {"type": "inspect", "target": tab},
                     {"type": "inspect", "target": "not-owned"}, {"type": "inspect", "target": 5}])
    task = asyncio.create_task(rt.browser.ext.serve(ws))
    await _settle_reset(rt)
    ws.incoming.put_nowait(RuntimeError("gone"))
    await asyncio.wait_for(task, 2)
    out = await rt._browser_call(sid, "browser_exec", {"code": "print(CLEARED)\nprint(EMULATION)"})
    assert "[Nexus notice: page size reset]" in out and "'current'" in out and "{}" in out
    await rt.shutdown()


async def test_control_refuses_unowned_chrome_and_bad_requests(env):
    rt, client, sid, tab, _ = await _setup(env)
    rt.browser.chrome.owned[sid] = {"C1"}
    assert (await client.post("/api/browser/tabs/T9/control", json={"action": "take"})).status_code == 404
    assert (await client.post("/api/browser/tabs/C1/control", json={"action": "take"})).status_code == 409
    assert (await client.post(f"/api/browser/tabs/{tab}/control", json={"action": "grab"})).status_code == 400
    assert (await client.post(f"/api/browser/tabs/{tab}/control", json={})).status_code == 400
    rt.browser.ext.token = EXT
    async with _ext(client, token="t") as main:  # the main token is not accepted on the extension route
        assert (await main.post("/api/browser/ext/control", json={"target": tab, "action": "take"})).status_code == 401
    async with _ext(client) as ext:
        assert (await ext.post("/api/browser/ext/control", json={"target": tab, "action": "take"})).json()["controller"] == "user"
        assert (await ext.post("/api/browser/ext/control", json={"target": "T9", "action": "take"})).status_code == 404
        assert (await ext.post("/api/browser/ext/control", json={"target": tab, "action": "release"})).json()["controller"] == "agent"
    # the extension token does not open the client route
    async with _ext(client) as ext:
        assert (await ext.post(f"/api/browser/tabs/{tab}/control", json={"action": "take"})).status_code == 401
    await rt.shutdown()


async def test_a_call_waits_behind_a_card_and_hand_back_runs_it_with_a_notice(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.take(tab)
    task = _call(rt, sid)
    card = await _card(rt, sid, task)
    # the card is an ordinary permission card a phone already renders: tool, call_id, args, title, reason
    assert card["title"] == "Hand the browser back?" and card["reason"] == "build wants to continue in Title of https://shop.example/cart"
    assert card["tool"] == "browser_exec" and card["call_id"] == "call_1" and card["browser"] == "nexus"
    assert card["grant"] == "browser:control" and card["grantable"] is False and card["args"] == {"code": "print('ran')"}
    assert card["control"] == {"target": tab, "tab": "Title of https://shop.example/cart"}
    assert not task.done()
    assert ("permission.asked", card, sid) in events
    # nothing remembers for the session
    res = await client.post(f"/api/session/{sid}/permission/{card['id']}", json={"reply": "allow", "scope": "session"})
    assert res.status_code == 400 and not task.done()
    assert (await client.post(f"/api/session/{sid}/permission/{card['id']}", json={"reply": "allow"})).status_code == 204
    out = await asyncio.wait_for(task, 5)
    assert out.startswith('[Nexus notice: the user had the browser; now at https://shop.example/cart ("Title of https://shop.example/cart")]')
    assert "ran" in out and not rt.browser.user_controlled(sid) and not rt.approvals
    assert "browser:control" not in rt.grants.get(sid, set())
    assert [e[1]["controller"] for e in events if e[0] == "browser.control"] == ["user", "agent"]
    await rt.shutdown()


async def test_deny_keeps_control_and_tells_the_agent(env):
    rt, client, sid, tab, _ = await _setup(env)
    rt.browser.take(tab)
    task = _call(rt, sid)
    card = await _card(rt, sid, task)
    rt.reply(sid, card["id"], False)
    with pytest.raises(ToolError, match="still using the browser.*Ask them in chat.*later"):
        await asyncio.wait_for(task, 5)
    assert rt.browser.user_controlled(sid) == [tab] and not rt.approvals
    await rt.shutdown()


async def test_screenshots_wait_too_and_other_sessions_and_chrome_do_not(env):
    rt, client, sid, tab, _ = await _setup(env)
    other = await _session(env)
    rt.browser.take(tab)
    task = _call(rt, sid, "browser_screenshot")
    await _card(rt, sid, task)
    assert (await rt._browser_call(other, "browser_exec", {"code": "print('free')"})).count("free")  # another session's own tabs
    chrome = rt.browser.chrome
    assert not [r for r in rt.pending_approvals(other)]
    chrome.extra_env = {}
    rt.browser.release_session_control(sid, "user")
    out = await asyncio.wait_for(task, 5)
    assert "the user had the browser" in str(out)
    await rt.shutdown()


async def test_hand_back_from_the_extension_or_a_client_resolves_the_card(env):
    rt, client, sid, tab, events = await _setup(env)
    for source, origin in (("extension", "browser"), ("api", None)):
        events.clear()
        rt.browser.take(tab)
        task = _call(rt, sid)
        card = await _card(rt, sid, task)
        rt.control_browser(tab, "release", source)
        out = await asyncio.wait_for(task, 5)
        assert out.startswith("[Nexus notice: the user had the browser; now at ")
        [replied] = [e[1] for e in events if e[0] == "permission.replied"]
        assert replied["id"] == card["id"] and replied["allow"] is True and replied.get("origin") == origin
    await rt.shutdown()


async def test_idle_returns_control_and_resolves_a_waiting_card(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.control_idle, rt.browser.control_interval = 0.15, 0.02
    rt.browser.take(tab)
    task = _call(rt, sid)
    card = await _card(rt, sid, task)
    out = await asyncio.wait_for(task, 5)
    assert out.startswith("[Nexus notice: the user had the browser and was idle, so control returned to you; now at ")
    [replied] = [e[1] for e in events if e[0] == "permission.replied"]
    assert replied["id"] == card["id"] and replied["allow"] and replied["origin"] == "browser"
    assert rt.browser.control == {}
    # idle with no call waiting: control just returns, with an event
    events.clear()
    rt.browser.take(tab)
    for _ in range(100):
        if not rt.browser.control:
            break
        await asyncio.sleep(0.02)
    assert [e[1]["controller"] for e in events if e[0] == "browser.control"] == ["user", "agent"]
    await rt.shutdown()


async def test_user_input_keeps_control_and_the_banner_counts_down(env):
    rt, client, sid, tab, _ = await _setup(env)
    now = [100.0]
    rt.browser.nexus.clock = lambda: now[0]
    rt.browser.take(tab)
    view = lambda: rt.browser._ext_state()["targets"][tab]["control"]
    assert view()["controller"] == "user" and view()["countdown"] is None and view()["wants"] is False
    now[0] += 46
    assert view()["countdown"] == 14
    now[0] += 10
    assert view()["countdown"] == 4
    rt.browser.touch(tab)  # input from the extension
    assert view()["countdown"] is None
    task = _call(rt, sid)
    await _card(rt, sid, task)
    assert view()["wants"] is True  # the banner says the agent wants control back
    rt.browser.release_control(tab, "extension")
    await asyncio.wait_for(task, 5)
    assert view() == {"controller": "agent", "wants": False, "countdown": None, "since": None}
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


async def test_closing_the_controlled_tab_releases_it_and_the_waiting_call(env):
    rt, client, sid, tab, _ = await _setup(env)
    rt.browser.control_interval = 0.02
    rt.browser.take(tab)
    task = _call(rt, sid)
    await _card(rt, sid, task)
    rt.browser.nexus.owned[sid].clear()  # the page went away
    out = await asyncio.wait_for(task, 5)
    assert "ran" in out and rt.browser.control == {}
    await rt.shutdown()


async def test_an_interrupted_waiting_call_cancels_its_card(env):
    rt, client, sid, tab, events = await _setup(env)
    rt.browser.take(tab)
    task = _call(rt, sid)
    card = await _card(rt, sid, task)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert not rt.approvals and rt.browser.user_controlled(sid) == [tab]
    assert any(e[0] == "permission.replied" and e[1]["id"] == card["id"] and e[1]["outcome"] == "cancelled" for e in events)
    await rt.shutdown()


async def test_an_agent_action_is_refused_when_the_user_takes_control_mid_call(env):
    rt, client, sid, tab, _ = await _setup(env)
    rt.browser.nexus.extension = True
    out = await rt._browser_call(sid, "browser_exec", {"code": "REFUSE.append(True)\nclick_at_xy(5, 6)\nprint('after')"})
    assert "took control of this browser tab" in out and "after" not in out and "CLICKS" not in out
    out = await rt._browser_call(sid, "browser_exec", {"code": "print(CLICKS)"})
    assert "[]" in out  # the real click never ran
    await rt.shutdown()


def test_take_on_a_missing_tab_is_a_tab_error(env):
    from nexus.browser import TabNotFound
    rt, *_ = env
    with pytest.raises(TabNotFound):
        rt.browser.take("nope")
    with pytest.raises(Conflict):
        rt.browser.chrome.owned["s"] = {"C"}
        rt.control_browser("C", "take")
