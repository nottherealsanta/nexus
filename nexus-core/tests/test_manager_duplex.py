"""The duplex voice over an outbound WebSocket to a fake service and the real Core API holder routes."""
from __future__ import annotations

import asyncio
import json
from array import array
from typing import Any

import pytest
from manager_support import Harness, until

from nexus.config import ConfigFile
from nexus.manager.live import duplex as duplex_module
from nexus.manager.live.duplex import (
    DUPLEX_URL_DEFAULT,
    INPUT_FRAME_BYTES,
    DuplexVoice,
    LiveError,
    StreamResampler,
    valid_duplex_url,
)

_EOF = object()


class FakeServiceSocket:
    def __init__(self) -> None:
        self.inbox: asyncio.Queue[Any] = asyncio.Queue()
        self.sent: list[bytes] = []
        self.closed = False
        self.close_code: int | None = None

    def feed_text(self, event: dict[str, Any] | str) -> None:
        self.inbox.put_nowait(json.dumps(event) if isinstance(event, dict) else event)

    def feed_binary(self, data: bytes) -> None:
        self.inbox.put_nowait(bytes(data))

    def feed_eof(self) -> None:
        self.inbox.put_nowait(_EOF)

    async def recv(self) -> Any:
        item = await self.inbox.get()
        if item is _EOF:
            raise EOFError("service closed")
        return item

    async def send(self, data: bytes) -> None:
        if self.closed:
            raise ConnectionError("closed")
        self.sent.append(bytes(data))

    async def close(self, code: int = 1000, reason: str = "") -> None:
        self.closed = True
        self.close_code = code


class Socket:
    def __init__(self) -> None:
        self.inbox: asyncio.Queue[dict[str, Any]] = asyncio.Queue()
        self.sent_bytes: list[bytes] = []
        self.sent_text: list[str] = []
        self.closed: int | None = None
        self.gate: asyncio.Event | None = None
        self.first_started = asyncio.Event()
        self.first = True

    async def receive(self) -> dict[str, Any]:
        return await self.inbox.get()

    async def send_bytes(self, data: bytes) -> None:
        if self.first and self.gate is not None:
            self.first = False
            self.first_started.set()
            await self.gate.wait()
        self.sent_bytes.append(data)

    async def send_text(self, text: str) -> None:
        self.sent_text.append(text)

    async def close(self, code: int = 1000) -> None:
        self.closed = code


def make_connect(service: FakeServiceSocket, urls: list[str] | None = None):
    async def connect(url: str) -> FakeServiceSocket:
        if urls is not None:
            urls.append(url)
        service.feed_text({"ready": True})
        return service

    return connect


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)  # default mode is duplex
    harness.store.set_preference("model.last", "mock/hello")
    yield harness
    await harness.close()


async def start_duplex(h: Harness, service: FakeServiceSocket | None = None, urls: list[str] | None = None):
    service = service or FakeServiceSocket()
    h.manager.duplex_connect = make_connect(service, urls)
    h.open_stream()
    await h.start()
    response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 200, response.text
    return service, response


def test_streaming_resampler_keeps_ratio_and_state_across_split_bytes():
    resampler = StreamResampler(24000, 16000)
    samples = [((i * 37) % 2000) - 1000 for i in range(1920)]
    raw = array("h", samples).tobytes()
    out = bytearray()
    for index in range(0, len(raw), 777):  # odd byte splits too
        out.extend(resampler.feed(raw[index:index + 777]))
    result = array("h")
    result.frombytes(out)
    assert len(result) == 1280 and bytes(out) == StreamResampler(24000, 16000).feed(raw)


def test_duplex_url_default_and_validation():
    assert DUPLEX_URL_DEFAULT == "ws://127.0.0.1:8765/voice"
    for good in (
        "ws://127.0.0.1:8765/voice",
        "wss://duplex.example.test/voice",
        "ws://[::1]:8765/voice",
        "ws://host/path?token=abc",
    ):
        assert valid_duplex_url(good), good
    for bad in (
        "", "http://127.0.0.1:8765/voice", "ssh://host/voice", "ws://user:pass@host/voice",
        "ws://host/voice#frag", "ws:///voice", "ws://bad host/voice", "ws://host:99999/voice", None,
    ):
        assert not valid_duplex_url(bad), bad


async def test_bad_url_fails_before_connecting():
    called: list[str] = []

    async def connect(url: str) -> FakeServiceSocket:
        called.append(url)
        return FakeServiceSocket()

    voice = DuplexVoice(object(), type("Call", (), {"active": False})(),
                        url="ws://user:secret@127.0.0.1:8765/voice", connect=connect)
    with pytest.raises(LiveError) as caught:
        await voice.open()
    assert caught.value.code == "duplex_config"
    assert "secret" not in caught.value.message and not called


@pytest.mark.parametrize("legacy", ["lfm", "pipeline"])
def test_legacy_modes_migrate_on_read_only_and_writes_accept_duplex_and_live(tmp_path, monkeypatch, legacy):
    home = tmp_path / "home"
    home.mkdir(mode=0o700)
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    path = home / "config.toml"
    original = f'[manager]\nenabled = true\nmode = "{legacy}"\nlfm_warm = true\n'
    path.write_text(original)
    config = ConfigFile()
    read = config.read()
    assert read["errors"] == [] and read["values"]["manager"]["mode"] == "duplex"
    assert read["values"]["manager"]["duplex_url"] == "ws://127.0.0.1:8765/voice"
    assert "lfm_warm" not in read["values"]["manager"]
    assert path.read_text() == original  # migrated on read, not rewritten
    for bad in ("lfm", "pipeline"):
        with pytest.raises(ValueError):
            config.patch(read["revision"], {"manager.mode": bad}, [])
    live = config.patch(read["revision"], {"manager.mode": "live"}, [])
    assert live["values"]["manager"]["mode"] == "live"
    duplex = config.patch(live["revision"], {"manager.mode": "duplex"}, [])
    assert duplex["values"]["manager"]["mode"] == "duplex"


async def test_duplex_starts_by_default_without_codex_consent_and_uses_configured_url(h):
    urls: list[str] = []
    service, response = await start_duplex(h, urls=urls)
    assert urls == [DUPLEX_URL_DEFAULT] and response.json()["audio"]["rate"] == 24000
    assert h.manager.consent.status("codex/gpt-live")["required"] is True
    assert h.manager.call.active and h.manager.live is not None
    with pytest.raises(Exception):  # noqa: B017 - Forbidden for a client that is not the holder
        h.manager.live_voice("not-the-holder")
    assert (await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})).json()["code"] == "live_busy"
    assert not service.closed


async def test_duplex_still_requires_the_manager_model_consent(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch, model="copilot/gpt-6-luna", consent=False)
    service = FakeServiceSocket()
    harness.manager.duplex_connect = make_connect(service)
    try:
        harness.open_stream()
        response = await harness.client.post("/api/manager/start", json={
            "stream_id": harness.stream.stream_id, "client_id": "tui"})
        assert response.status_code == 409 and response.json()["code"] == "consent_required"
        assert response.json()["consent"]["provider"] != "codex"
        assert not service.sent
    finally:
        await harness.close()


async def test_audio_is_24k_both_ways_and_input_resamples_to_16k_80ms_frames(h, monkeypatch):
    monkeypatch.setattr(duplex_module, "CHAR_MS", 0.01)
    service, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        # 80 ms of 24 kHz PCM16 = 1920 samples; resampled to 1280 samples (2560 bytes).
        pcm24 = array("h", [1000 if i % 2 else -1000 for i in range(1920)]).tobytes()
        chunks = [pcm24[i:i + 960] for i in range(0, len(pcm24), 960)]  # 20 ms client frames
        for chunk in chunks:
            await socket.inbox.put({"type": "websocket.receive", "bytes": chunk})
        await until(lambda: service.sent, what="one 16 kHz frame on the service socket")
        frame = service.sent[0]
        assert len(frame) == INPUT_FRAME_BYTES == 2560
        samples = array("h")
        samples.frombytes(frame)
        assert samples and max(abs(x) for x in samples) > 100

        voice_pcm = array("h", [900, -900] * 480).tobytes()  # 20 ms at 24 kHz, raw binary from service
        service.feed_binary(voice_pcm)
        await until(lambda: socket.sent_bytes, what="24 kHz PCM to the client")
        assert socket.sent_bytes[0] == voice_pcm
        assert h.manager.call.turns == 0 and not h.of("manager.caption")  # no fabricated transcript
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_mute_sends_time_paced_silence_to_the_service_then_resumes_audio(h, monkeypatch):
    monkeypatch.setattr(duplex_module, "CHAR_MS", 0.01)
    service, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await socket.inbox.put({"type": "websocket.receive", "text": "mute"})
        await until(lambda: len(service.sent) >= 3, what="paced silence frames")
        silence = bytes(INPUT_FRAME_BYTES)
        assert all(frame == silence for frame in service.sent)
        count = len(service.sent)
        await asyncio.sleep(0.05)
        assert len(service.sent) <= count + 7  # bounded by the 80 ms frame interval, not a busy loop
        await socket.inbox.put({"type": "websocket.receive", "text": "unmute"})
        pcm24 = array("h", [1200] * 1920).tobytes()
        for i in range(0, len(pcm24), 960):
            await socket.inbox.put({"type": "websocket.receive", "bytes": pcm24[i:i + 960]})
        await until(lambda: any(frame != silence for frame in service.sent), what="audio after unmute")
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_clear_flushes_core_buffer_and_orders_clear_before_later_audio(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    socket.gate = asyncio.Event()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await until(lambda: voice._client is not None, what="the socket to attach")
        a1, a2, a3, a4 = (bytes([i]) * 320 for i in (1, 2, 3, 4))
        service.feed_binary(a1)
        await until(lambda: socket.first_started.is_set(), what="the sender to hold the first audio")
        service.feed_binary(a2)
        service.feed_binary(a3)
        service.feed_text({"clear": True})
        service.feed_binary(a4)
        await until(lambda: voice.stats["event.clear"] == 1 and voice.stats["audio.to_client"] == 4,
                    what="the yield and later audio")
        socket.gate.set()
        await until(lambda: len(socket.sent_bytes) >= 2 and socket.sent_text,
                    what="clear then later audio")
        assert socket.sent_bytes == [a1, a4]  # a2/a3 were queued and flushed before a4
        assert socket.sent_text == ["clear"]
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_stop_speaking_sends_clear_and_flushes_buffered_audio(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    socket.gate = asyncio.Event()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await until(lambda: voice._client is not None, what="the socket to attach")
        a1, a2 = bytes([1]) * 320, bytes([2]) * 320
        service.feed_binary(a1)
        await until(lambda: socket.first_started.is_set(), what="the sender to hold the first audio")
        service.feed_binary(a2)
        await until(lambda: voice.stats["audio.to_client"] == 2)
        await voice.stop_speaking()
        socket.gate.set()
        await until(lambda: socket.sent_text == ["clear"], what="the clear text")
        assert socket.sent_bytes == [a1]  # a2 was flushed, not played after clear
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_service_eof_tears_down_and_leaves_the_typed_call_open(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    service.feed_eof()
    await until(lambda: h.manager.live is None, what="the voice to end on EOF")
    assert h.manager.call.active and h.manager.call.error["code"] == "duplex_eof"
    assert service.closed and voice._cleanup_ran


async def test_live_stop_tears_down_the_service_socket_without_ending_the_call(h):
    service, _ = await start_duplex(h)
    response = await h.client.post("/api/manager/live/stop", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 204
    assert service.closed and h.manager.live is None
    assert h.manager.call.active
    stopped = await h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id})
    assert stopped.status_code == 204 and not h.manager.call.active


async def test_stop_while_connect_is_pending_cannot_leak_the_socket(h):
    gate = asyncio.Event()
    service = FakeServiceSocket()

    async def slow_connect(url: str) -> FakeServiceSocket:
        await gate.wait()
        service.feed_text({"ready": True})
        return service

    h.manager.duplex_connect = slow_connect
    h.open_stream()
    await h.start()
    pending = asyncio.create_task(h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id}))
    await until(lambda: h.manager._live_starting, what="the duplex voice to start connecting")
    stopped = await asyncio.wait_for(
        h.client.post("/api/manager/live/stop", json={"stream_id": h.stream.stream_id}), 2)
    assert stopped.status_code == 204
    gate.set()
    response = await asyncio.wait_for(pending, 3)
    assert response.status_code == 409 and response.json()["code"] == "live_cancelled"
    assert service.closed and h.manager.live is None and h.manager.call.active


async def test_stop_while_readiness_is_pending_tears_down_the_socket(h):
    service = FakeServiceSocket()

    async def waiting_connect(url: str) -> FakeServiceSocket:
        return service  # never sends {"ready": true}

    h.manager.duplex_connect = waiting_connect
    h.open_stream()
    await h.start()
    pending = asyncio.create_task(h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id}))
    await until(lambda: h.manager.live is not None and h.manager._live_starting, what="the voice to wait for ready")
    await asyncio.sleep(0.02)
    stopped = await asyncio.wait_for(
        h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id}), 2)
    assert stopped.status_code == 204
    response = await asyncio.wait_for(pending, 3)
    assert response.status_code == 409 and response.json()["code"] == "live_cancelled"
    assert service.closed and h.manager.live is None


async def test_typed_manager_turns_are_untouched_during_a_duplex_call(h):
    service, _ = await start_duplex(h)
    socket = Socket()
    task = asyncio.ensure_future(h.manager.live.attach_client(socket))
    try:
        await h.say("hello manager")
        assert h.manager.call.turns == 1
        assert h.of("manager.speech"), "duplex must not swallow the Manager's typed-turn speech events"
        assert not [e for e in h.of("manager.caption")
                    if e["data"].get("role") == "user" and e["data"].get("text") != "hello manager"]
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_open_failure_closes_the_socket_and_keeps_call_error_visible(h):
    service = FakeServiceSocket()

    async def bad_connect(url: str) -> FakeServiceSocket:
        service.feed_text("not json")
        return service

    h.manager.duplex_connect = bad_connect
    h.open_stream()
    await h.start()
    response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 409 and response.json()["code"] == "duplex_protocol"
    assert service.closed and h.manager.live is None and h.manager.call.active
    status = (await h.client.get("/api/manager")).json()
    assert status["call"]["error"]["code"] == "duplex_protocol"


async def test_duplex_url_does_not_leak_in_info_status_or_logs(tmp_path, monkeypatch, caplog):
    secret_url = "ws://127.0.0.1:8765/voice?token=secret-token"
    h = Harness(tmp_path, monkeypatch, duplex_url=secret_url)
    h.store.set_preference("model.last", "mock/hello")
    service = FakeServiceSocket()
    h.manager.duplex_connect = make_connect(service)
    try:
        h.open_stream()
        await h.start()
        response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
        assert response.status_code == 200 and "secret-token" not in response.text
        info = json.dumps(h.manager.live.info())
        assert "secret-token" not in info and secret_url not in info
        status = (await h.client.get("/api/manager")).text
        assert "secret-token" not in status and secret_url not in status
        assert "secret-token" not in caplog.text
    finally:
        await h.close()


async def test_real_loopback_fake_service_round_trip(tmp_path, monkeypatch):
    from websockets.asyncio.server import serve

    received: list[bytes] = []
    proceed = asyncio.Event()
    audio = array("h", [700, -700] * 480).tobytes()

    async def handler(ws: Any) -> None:
        await ws.send(json.dumps({"ready": True}))
        data = await ws.recv()
        received.append(bytes(data))
        # Audio after a clear must be delivered; audio still queued before it may be dropped.
        await ws.send(json.dumps({"clear": True}))
        await ws.send(audio)
        await proceed.wait()

    async with serve(handler, "127.0.0.1", 0) as server:
        port = server.sockets[0].getsockname()[1]
        h = Harness(tmp_path, monkeypatch, duplex_url=f"ws://127.0.0.1:{port}/voice")
        h.store.set_preference("model.last", "mock/hello")
        try:
            h.open_stream()
            await h.start()
            response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
            assert response.status_code == 200, response.text
            voice = h.manager.live
            socket = Socket()
            task = asyncio.ensure_future(voice.attach_client(socket))
            try:
                await until(lambda: voice._client is not None, what="the client socket to attach")
                pcm24 = array("h", [1100] * 1920).tobytes()
                for i in range(0, len(pcm24), 960):
                    await socket.inbox.put({"type": "websocket.receive", "bytes": pcm24[i:i + 960]})
                await until(lambda: received, what="the loopback service to receive one frame")
                assert len(received[0]) == INPUT_FRAME_BYTES
                await until(lambda: socket.sent_bytes == [audio] and socket.sent_text == ["clear"],
                            what="service audio and clear to reach the client")
            finally:
                await socket.inbox.put({"type": "websocket.disconnect"})
                await asyncio.wait_for(task, 2)
        finally:
            proceed.set()
            await h.close()
