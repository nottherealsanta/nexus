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


@pytest.fixture
async def lfm_call(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch, mode="lfm")
    async def no_start():
        return None
    monkeypatch.setattr(h.app.state.lfm, "start", no_start)
    h.open_stream()
    await h.start()

    upstream = _Upstream()
    client = _Client()

    class Connect:
        async def __aenter__(self):
            return upstream

        async def __aexit__(self, *args):
            return False

    monkeypatch.setattr(proxy.websockets, "connect", lambda *a, **k: Connect())
    monkeypatch.setattr(proxy, "DigestWatcher", _Watcher)
    supervisor = type("Supervisor", (), {"url": "http://127.0.0.1:1"})()
    task = asyncio.create_task(proxy.bridge(client, supervisor, h.manager, h.manager.call))
    await _until(lambda: isinstance(h.manager.live, proxy.LfmVoice))
    yield h, task, upstream, client
    await _disconnect(client, task)
    await h.close()


async def test_lfm_transcript_captions_and_ends_the_call_after_the_farewell(lfm_call, monkeypatch):
    monkeypatch.setattr(service_module, "FAREWELL_GRACE", 0.02)
    h, task, upstream, client = lfm_call
    await upstream.incoming.put(json.dumps({"type": "transcript", "turn": 5, "text": "bye"}))
    await until(lambda: any(e["data"].get("role") == "user" for e in h.of("manager.caption")),
                what="the user caption")
    caption = [e["data"] for e in h.of("manager.caption") if e["data"].get("role") == "user"][-1]
    assert caption["text"] == "bye" and caption["final"] is True
    assert not h.manager.live.accepting_input
    await client.incoming.put({"type": "websocket.receive", "bytes": b"\x01\x00\x00\x00"})
    await asyncio.sleep(0.01)
    assert b"\x01\x00\x00\x00" not in upstream.sent
    await upstream.incoming.put(json.dumps({"type": "done", "turn": 5, "text": "Bye-bye."}))
    await until(lambda: not h.manager.call.active, what="the call to end after the farewell")
    assert any(e["data"].get("active") is False for e in h.of("manager.state"))


async def test_lfm_non_end_transcript_only_captions(lfm_call):
    h, task, upstream, client = lfm_call
    await upstream.incoming.put(json.dumps({"type": "transcript", "turn": 6, "text": "what is the weather?"}))
    await until(lambda: any(e["data"].get("role") == "user" for e in h.of("manager.caption")),
                what="the user caption")
    await upstream.incoming.put(json.dumps({"type": "done", "turn": 6, "text": "Checking."}))
    await asyncio.sleep(0.05)
    assert h.manager.call.active and h.manager.live is not None


async def test_lfm_stale_and_matching_call_id_stops(lfm_call):
    h, task, upstream, client = lfm_call
    call_id = h.manager.call.call_id
    stale = {"stream_id": h.stream.stream_id, "call_id": "call_0000000000000000"}
    for route in ("/api/manager/stop", "/api/manager/live/stop"):
        response = await h.client.post(route, json=stale)
        assert response.status_code == 200 and response.json() == {"ok": True, "ignored": True}
        await asyncio.sleep(0.01)
        assert h.manager.call.active and h.manager._holder(h.stream.stream_id).call_id == call_id
        assert isinstance(h.manager.live, proxy.LfmVoice)
        assert not client.closed and not upstream.closed
    response = await h.client.post("/api/manager/live/stop",
                                   json={"stream_id": h.stream.stream_id, "call_id": call_id})
    assert response.status_code == 204
    assert upstream.closed and h.manager.live is None and h.manager.call.active
    await upstream.incoming.put(None)
    await until(lambda: client.closed, what="the LFM voice socket to close")
    response = await h.client.post("/api/manager/stop",
                                   json={"stream_id": h.stream.stream_id, "call_id": call_id})
    assert response.status_code == 204 and not h.manager.call.active


async def test_lfm_delegated_turn_does_not_duplicate_its_user_caption(lfm_call):
    h, task, upstream, client = lfm_call
    await _delegate(upstream, turn=7, heard="What is the weather?")
    await until(lambda: any(e["data"].get("role") == "user" for e in h.of("manager.caption")),
                what="the user caption")
    await upstream.incoming.put(json.dumps({"type": "transcript", "turn": 7, "text": "What is the weather?"}))
    await asyncio.sleep(0.01)
    users = [e["data"]["text"] for e in h.of("manager.caption") if e["data"].get("role") == "user"]
    assert users == ["What is the weather?"]
