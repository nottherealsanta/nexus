"""Native comment hit testing (plan 68 D3, Core side) and the new comment pin kinds."""
# ruff: noqa: F811  (`env` is the fixture imported from test_browser)
import httpx
from test_browser import env  # noqa: F401

from nexus import browser_ext
from nexus.browser import TabNotFound
from nexus.browser_cdp import CDPError
from nexus.llmhub.types import Text


def _group_pin(**over):
    return {"kind": "group", "comment": "These two", "x": 10, "y": 20, "w": 300, "h": 200,
            "elements": [
                {"selector": "#pay", "role": "button", "name": "Pay now", "x": 40, "y": 40, "w": 120, "h": 50},
                {"selector": "#note", "role": "paragraph", "name": "Notes", "x": 40, "y": 120, "w": 220, "h": 40},
            ], **over}


def _text_pin(**over):
    return {"kind": "text", "comment": "Wording is wrong", "x": 20, "y": 300, "w": 280, "h": 24,
            "text": "Hello selection world", "selector": "#copy", "role": "paragraph", "name": "Hello selection world",
            **over}


def test_group_and_text_pins_render_as_chips():
    target, parts, images = browser_ext.comment_message({
        "target": "T1", "url": "https://shop.example/cart", "title": "Cart",
        "pins": [_group_pin(), _text_pin()]})
    assert target == "T1" and images == []
    assert parts == [
        Text('Browser comment on https://shop.example/cart ("Cart"):\n1. These two '),
        Text("[group 1: 2 elements · at 10,20 300×200\n"
             "1. selector #pay · role button · \"Pay now\" · at 40,40 120×50\n"
             "2. selector #note · role paragraph · \"Notes\" · at 40,120 220×40]",
             collapsed=True, label="group: 2 elements"),
        Text("\n2. Wording is wrong "),
        Text('[text 2: "Hello selection world" · at 20,300 280×24\n'
             'in selector #copy · role paragraph · "Hello selection world"]',
             collapsed=True, label='text: "Hello selection world"'),
    ]


def test_group_and_text_pins_validate_shape():
    base = {"target": "T1", "url": "u", "title": "t", "pins": [_group_pin(comment="x")]}
    for pins in (
        [_group_pin(comment="x", elements=[])],
        [_group_pin(comment="x", elements=[{"selector": "#a"}])],
        [_text_pin(comment="x", text="")],
        [{"kind": "nope", "comment": "x", "x": 0, "y": 0, "w": 1, "h": 1}],
    ):
        try:
            browser_ext.comment_message({**base, "pins": pins})
        except (ValueError, TypeError):
            pass
        else:
            raise AssertionError(f"accepted {pins!r}")
    # A legacy pin without `kind` keeps its old element/region meaning.
    _, legacy, _ = browser_ext.comment_message({**base, "pins": [
        {"selector": "#pay", "role": "button", "name": "Pay", "x": 1, "y": 2, "w": 3, "h": 4, "comment": "x"}]})
    assert legacy[1].text.startswith("[element 1: selector #pay")
    _, region, _ = browser_ext.comment_message({**base, "pins": [
        {"region": True, "x": 1, "y": 2, "w": 3, "h": 4, "comment": "x"}]})
    assert region[1].text == "[region 1: at 1,2 3×4]"


async def test_hit_test_routes(env):
    rt, _, _, _, _ = env
    from nexus.server import build_app

    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=("127.0.0.1", 123)),
                               base_url="http://test", headers={"authorization": "Bearer t"})
    calls = []

    async def fake(target, command):
        calls.append((target, command))
        return {"echo": command, "latency_ms": 0.5, "roundtrip_ms": 1.5}

    original = rt.browser.hit_test
    rt.browser.hit_test = fake
    try:
        response = await client.post("/api/browser/tabs/T1/hit-test/point", json={"x": 10, "y": 20})
        assert response.status_code == 200 and response.json()["latency_ms"] == 0.5
        assert calls[-1] == ("T1", {"action": "point", "x": 10.0, "y": 20.0})

        response = await client.post("/api/browser/tabs/T1/hit-test/rect", json={"x": 1, "y": 2, "w": 30, "h": 40})
        assert response.status_code == 200
        assert calls[-1] == ("T1", {"action": "rect", "x": 1.0, "y": 2.0, "w": 30.0, "h": 40.0})

        response = await client.post("/api/browser/tabs/T1/selection", json={})
        assert response.status_code == 200 and calls[-1] == ("T1", {"action": "selection"})
        response = await client.post("/api/browser/tabs/T1/selection",
                                     json={"start": {"x": 1, "y": 2}, "end": {"x": 3, "y": 4}})
        assert response.status_code == 200
        assert calls[-1] == ("T1", {"action": "selection", "start": {"x": 1.0, "y": 2.0},
                                    "end": {"x": 3.0, "y": 4.0}})
        assert (await client.post("/api/browser/tabs/T1/selection", json={"start": {"x": 1, "y": 2}})).status_code == 400

        response = await client.post("/api/browser/tabs/T1/animations", json={"action": "pause"})
        assert response.status_code == 200 and calls[-1] == ("T1", {"action": "animations", "animations": "pause"})
        assert (await client.post("/api/browser/tabs/T1/animations", json={"action": "wait"})).status_code == 400

        for bad in ({"x": "a", "y": 2}, {"x": True, "y": 2}, {"x": 1}, {"x": 1e9, "y": 2}):
            assert (await client.post("/api/browser/tabs/T1/hit-test/point", json=bad)).status_code == 400
        assert (await client.post("/api/browser/tabs/T1/hit-test/rect", json={"x": 0, "y": 0, "w": -1, "h": 4})).status_code == 400

        response = await client.post("/api/browser/tabs/T1/hit-test/point", json={"x": 1, "y": 2},
                                     headers={"x-forwarded-for": "1.2.3.4"})
        assert response.status_code == 404
        anonymous = httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=("127.0.0.1", 123)),
                                      base_url="http://test")
        try:
            assert (await anonymous.post("/api/browser/tabs/T1/hit-test/point",
                                         json={"x": 1, "y": 2})).status_code == 401
        finally:
            await anonymous.aclose()

        async def missing(target, command):
            raise TabNotFound(f"no session owns tab {target}")

        async def broken(target, command):
            raise CDPError("Target closed")

        rt.browser.hit_test = missing
        assert (await client.post("/api/browser/tabs/T1/hit-test/point", json={"x": 1, "y": 2})).status_code == 404
        rt.browser.hit_test = broken
        assert (await client.post("/api/browser/tabs/T1/hit-test/point", json={"x": 1, "y": 2})).status_code == 503
    finally:
        rt.browser.hit_test = original
        await client.aclose()
        await rt.shutdown()


async def test_comment_route_accepts_group_and_text_pins(env):
    rt, _, _, _, _ = env
    from nexus.server import build_app

    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=("127.0.0.1", 1)),
                               base_url="http://test", headers={"authorization": "Bearer t"})

    class Picker:
        async def command(self, target, command): pass
        async def screenshot(self, target): raise ValueError("capture unavailable")

    class Engine:
        picker = Picker()

        def alive(self): return True
        async def close(self): pass

    rt.browser.nexus.owned["s"] = {"T1"}
    rt.browser.nexus.info["T1"] = ("Cart", "https://shop.example/cart")
    rt.browser.nexus.launched = Engine()
    pins = [_group_pin(), _text_pin()]
    seen = []
    rt.browser_comment = lambda body: seen.append(body) or {"session_id": "s", "status": "busy"}
    try:
        response = await client.post("/api/browser/tabs/T1/comment", json={"pins": pins})
        assert response.status_code == 202, response.text
        assert seen[0]["pins"] == pins
        parts = browser_ext.comment_message(seen[0])[1]
        assert parts[1].label == "group: 2 elements" and parts[3].label == 'text: "Hello selection world"'
    finally:
        rt.browser.nexus.launched = None
        await client.aclose()
        await rt.shutdown()
