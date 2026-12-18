import asyncio
import json

import pytest
from manager_support import Harness, until

from nexus.manager import service as service_module
from nexus.manager.lfm import proxy


class _Upstream:
    def __init__(self):
        self.sent = []
        self.incoming = asyncio.Queue()
        self.closed = False

    async def send(self, data):
        self.sent.append(json.loads(data) if isinstance(data, str) else data)

    def __aiter__(self):
        return self

    async def __anext__(self):
        item = await self.incoming.get()
        if item is None:
            raise StopAsyncIteration
        return item

    async def close(self):
        self.closed = True


class _Client:
    def __init__(self):
        self.incoming = asyncio.Queue()
        self.sent = []
        self.closed = False

    async def accept(self):
        pass

    async def receive(self):
        return await self.incoming.get()

    async def send_text(self, data):
        self.sent.append(data)

    async def send_bytes(self, data):
        self.sent.append(data)

    async def close(self):
        self.closed = True


class _Watcher:
    def __init__(self, *args, **kwargs):
        pass

    def start(self):
        pass

    async def stop(self):
        pass


class _Svc:
    def __init__(self):
        self._lock = asyncio.Lock()
        self.call = type("Call", (), {"active": True})()
        self.live = None
        self.heard = []

    def live_utterance(self, call, text, id):
        self.heard.append((text, id))


def _json(item):
    if isinstance(item, dict):
        return item
    if isinstance(item, str):
        try:
            return json.loads(item)
        except ValueError:
            return None
    return None


async def _until(fn):
    for _ in range(200):
        if fn():
            return
        await asyncio.sleep(0.005)
    raise AssertionError("condition not met")


@pytest.fixture
def voice_bridge(monkeypatch):
    async def run():
        upstream = _Upstream()
        client = _Client()
        svc = _Svc()
        manager = type("Manager", (), {})()
        manager.spoken = []
        manager.done = []

        def speak(text, delegation_id):
            svc.live.speak(text, delegation_id)

        def turn_done(delegation_id, spoke, error):
            manager.done.append(delegation_id)
            svc.live.turn_done(delegation_id, spoke, error)

        manager.speak = speak
        manager.turn_done = turn_done

        class Connect:
            async def __aenter__(self):
                return upstream

            async def __aexit__(self, *args):
                return False

        monkeypatch.setattr(proxy.websockets, "connect", lambda *a, **k: Connect())
        monkeypatch.setattr(proxy, "DigestWatcher", _Watcher)
        supervisor = type("Supervisor", (), {"url": "http://127.0.0.1:1"})()
        task = asyncio.create_task(proxy.bridge(client, supervisor, svc, svc.call))
        await _until(lambda: isinstance(svc.live, proxy.LfmVoice))
        return task, upstream, client, svc, manager

    return run


async def _delegate(upstream, turn=7, heard="What is the weather?"):
    await upstream.incoming.put(json.dumps({"type": "delegate", "turn": turn, "heard": heard}))


async def _disconnect(client, task):
    await client.incoming.put({"type": "websocket.disconnect"})
    await asyncio.wait_for(task, 2)


@pytest.mark.asyncio
async def test_new_turn_keeps_pending(voice_bridge):
    task, upstream, client, svc, _manager = await voice_bridge()
    await _delegate(upstream)
    await _until(lambda: svc.heard)
    assert "7" in svc.live.pending
    await client.incoming.put({"type": "websocket.receive", "bytes": b"\x01\x00\x00\x00"})
    await _until(lambda: b"\x01\x00\x00\x00" in upstream.sent)
    assert "7" in svc.live.pending
    await _disconnect(client, task)


@pytest.mark.asyncio
async def test_cancel_keeps_pending(voice_bridge):
    task, upstream, client, svc, _manager = await voice_bridge()
    await _delegate(upstream)
    await _until(lambda: svc.heard)
    await client.incoming.put({"type": "websocket.receive", "text": json.dumps({"type": "cancel", "turn": 7})})
    await _until(lambda: any(_json(d) == {"type": "cancel", "turn": 7} for d in upstream.sent))
    assert "7" in svc.live.pending
    await _disconnect(client, task)


@pytest.mark.asyncio
async def test_forget_pending_drops_and_is_not_forwarded(voice_bridge):
    task, upstream, client, svc, _manager = await voice_bridge()
    await _delegate(upstream)
    await _until(lambda: svc.heard)
    await upstream.incoming.put(json.dumps({"type": "forget_pending"}))
    await _until(lambda: not svc.live.pending)
    await asyncio.sleep(0.01)
    assert all("forget_pending" not in str(d) for d in client.sent)
    await _disconnect(client, task)


@pytest.mark.asyncio
async def test_stop_speaking_keeps_pending(voice_bridge):
    task, upstream, client, svc, _manager = await voice_bridge()
    await _delegate(upstream)
    await _until(lambda: svc.heard)
    await svc.live.stop_speaking()
    assert "7" in svc.live.pending
    await _disconnect(client, task)


@pytest.mark.asyncio
async def test_speak_forwarded_after_intervening_turn(voice_bridge):
    task, upstream, client, svc, manager = await voice_bridge()
    await _delegate(upstream, turn=7)
    await _until(lambda: svc.heard)
    await client.incoming.put({"type": "websocket.receive", "bytes": b"\x01\x00\x00\x00"})
    await client.incoming.put({"type": "websocket.receive", "text": json.dumps({"type": "cancel", "turn": 7})})
    await client.incoming.put({"type": "websocket.receive", "bytes": b"\x01\x00\x00\x00"})
    await _until(lambda: any(_json(d) == {"type": "cancel", "turn": 7} for d in upstream.sent))
    manager.speak("It is sunny.", "7")
    manager.turn_done("7", True, None)
    await _until(lambda: any((_json(d) or {}).get("type") == "speak" for d in upstream.sent))
    speaks = [_json(d) for d in upstream.sent if (_json(d) or {}).get("type") == "speak"]
    assert speaks == [{"type": "speak", "turn": 7, "text": "It is sunny."}]
    assert "7" not in svc.live.pending
    await _disconnect(client, task)