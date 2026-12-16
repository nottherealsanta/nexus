"""The Concierge's status digest: content, order, cap, the LFM proxy feed and the GPT-Live instructions."""
from __future__ import annotations

import asyncio
import json
import time

import pytest
from aiohttp import web
from manager_seed import project, seed
from manager_support import Harness, Pending, until
from test_manager_live import FakePeer, FakeTransport, offer

from nexus.manager import digest as digest_module
from nexus.manager.digest import MAX_CHARS, build_digest


def world(h, finished=("LFM server",), running=3, waiting=True):
    now, proj = time.time(), project(h.store, h.tmp, "nexus")
    out = {}
    if waiting:
        out["approval"] = seed(h.store, proj, title="wake word", user="u", answer="a", now=now)
        out["question"] = seed(h.store, proj, title="rail diamond", user="u", answer="a", now=now)
        Pending(h).approval(out["approval"])
        Pending(h).question(out["question"])
    for i in range(running):
        s = seed(h.store, proj, title=f"run {i}", user="u", answer="a", now=now)
        h.rt.turns[s.id] = asyncio.get_running_loop().create_future()
        h.rt.turns[s.id].cancel()
    for title in finished:
        seed(h.store, proj, title=title, user="u", answer="a", now=now)
    return out


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch, mode="lfm")
    yield harness
    await harness.close()


async def test_digest_orders_waiting_running_finished(h):
    world(h)
    text = build_digest(h.manager)
    assert text == ("2 sessions need you: 'wake word' is waiting for an approval; 'rail diamond' asked a question. "
                    "3 running. 1 finished: 'LFM server'.")
    assert "'wake word' is waiting for an approval" in text and "'rail diamond' asked a question" in text


async def test_digest_is_capped_at_a_clause_boundary(h):
    now, proj = time.time(), project(h.store, h.tmp, "nexus")
    for i in range(40):
        Pending(h).question(seed(h.store, proj, title=f"a long session title number {i}", user="u", answer="a", now=now))
    seed(h.store, proj, title="done one", user="u", answer="a", now=now)
    text = build_digest(h.manager)
    assert len(text) <= MAX_CHARS and text.startswith("40 sessions need you: ")
    assert "and " in text and text.endswith("more.")
    assert "finished" not in text  # a later sentence that does not fit is dropped whole


async def test_digest_when_quiet(h):
    assert build_digest(h.manager) == "Nothing is running and nothing needs you."


async def fake_lfm(received):
    async def voice(request):
        ws = web.WebSocketResponse()
        await ws.prepare(request)
        await ws.send_json({"type": "ready", "rate": 24000, "trelis": True})
        async for message in ws:
            if message.type == web.WSMsgType.TEXT:
                data = json.loads(message.data)
                if data.get("type") != "menu":  # the action menu has its own tests (test_manager_tier1.py)
                    received.append(data)
        return ws

    app = web.Application()
    app.router.add_get("/voice", voice)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    return runner, site._server.sockets[0].getsockname()[1]


async def test_proxy_sends_status_on_connect_and_on_change_debounced(h, monkeypatch):
    import socket

    import uvicorn
    import websockets

    monkeypatch.setattr(digest_module, "INTERVAL", 0.4)
    project(h.store, h.tmp, "nexus")
    received: list[dict] = []
    runner, port = await fake_lfm(received)
    supervisor = h.app.state.lfm
    supervisor.port, supervisor.state = port, "ready"

    async def start():
        pass

    monkeypatch.setattr(supervisor, "start", start)
    h.open_stream()
    await h.start()
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    sock.listen()
    server = uvicorn.Server(uvicorn.Config(h.app, lifespan="off", log_level="error"))
    task = asyncio.create_task(server.serve(sockets=[sock]))
    await until(lambda: server.started)
    from manager_support import TOKEN

    url = f"ws://127.0.0.1:{sock.getsockname()[1]}/api/manager/lfm/voice?token={TOKEN}&stream_id={h.stream.stream_id}"
    try:
        async with websockets.connect(url) as ws:
            await ws.recv()
            await until(lambda: received, what="the status on connect")
            assert received == [{"type": "status", "text": "Nothing is running and nothing needs you."}]
            # a change that does not alter the text sends nothing
            h.rt.bus.publish("session.status", {"status": "idle"}, session_id=None)
            await asyncio.sleep(0.6)
            assert len(received) == 1
            # three quick changes: one send for the burst, with the final text
            proj = h.store.projects()[0]
            for title in ("one", "two"):
                Pending(h).question(seed(h.store, proj, title=title, user="u", answer="a", now=time.time()))
            await until(lambda: len(received) == 2, what="the change")
            assert "need you" in received[1]["text"]
            Pending(h).question(seed(h.store, proj, title="three", user="u", answer="a", now=time.time()))
            await until(lambda: len(received) == 3, what="the next change")
            assert received[2]["text"].startswith("3 sessions need you")
            assert len({m["text"] for m in received}) == 3
    finally:
        server.should_exit = True
        await task
        await runner.cleanup()


async def test_gpt_live_instructions_include_the_digest_and_updates_are_quiet_context(tmp_path, monkeypatch):
    FakeTransport.instances.clear()
    FakePeer.instances.clear()
    monkeypatch.setattr(digest_module, "INTERVAL", 0.1)
    h = Harness(tmp_path, monkeypatch, mode="live")
    try:
        h.store.set_preference("model.last", "mock/hello")
        h.manager.live_factory, h.manager.peer_factory = FakeTransport, FakePeer
        h.manager.consent.set("codex/gpt-live", True)
        world(h)
        h.open_stream()
        await h.start()
        assert (await offer(h)).status_code == 200
        t = FakeTransport.instances[-1]
        assert "Delegation policy" in t.session.instructions
        assert "'wake word' is waiting for an approval" in t.session.instructions
        assert "2 sessions need you" in t.session.instructions
        sent = len(t.sent)
        Pending(h).question(seed(h.store, h.store.projects()[0], title="late one", user="u", answer="a", now=time.time()))
        await until(lambda: len(t.sent) > sent, what="the status update")
        assert "3 sessions need you" in json.dumps(t.sent[-1])
    finally:
        await h.close()
