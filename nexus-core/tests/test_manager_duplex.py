"""The duplex voice over an outbound WebSocket to a fake service and the real Core API holder routes."""
from __future__ import annotations

import asyncio
import io
import json
import wave
from array import array
from typing import Any

import pytest
from manager_support import Harness, until
from test_manager_redteam import Script

from nexus import runtime as runtime_module
from nexus.config import ConfigFile
from nexus.manager.live import duplex as duplex_module
from nexus.manager.live.duplex import (
    DUPLEX_URL_DEFAULT,
    INPUT_FRAME_BYTES,
    MAX_DELEGATE_AUDIO_S,
    NO_CATCH_TEXT,
    TOO_MANY_TEXT,
    DuplexVoice,
    LiveError,
    StreamResampler,
    detect_speech_spans,
    frame_rms,
    valid_duplex_url,
)
from nexus.manager.turn import TurnState

_EOF = object()


class FakeServiceSocket:
    def __init__(self) -> None:
        self.inbox: asyncio.Queue[Any] = asyncio.Queue()
        self.sent: list[bytes] = []
        self.sent_text: list[str] = []
        self.results: list[dict[str, Any]] = []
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

    async def send(self, data: bytes | str) -> None:
        if self.closed:
            raise ConnectionError("closed")
        if isinstance(data, str):
            self.sent_text.append(data)
            payload = json.loads(data)
            if "result" in payload:
                self.results.append(payload["result"])
        else:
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


def test_legacy_pipeline_mode_migrates_on_read_only_and_writes_accept_duplex_and_live(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir(mode=0o700)
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    path = home / "config.toml"
    original = '[manager]\nenabled = true\nmode = "pipeline"\n'
    path.write_text(original)
    config = ConfigFile()
    read = config.read()
    assert read["errors"] == [] and read["values"]["manager"]["mode"] == "duplex"
    assert read["values"]["manager"]["duplex_url"] == "ws://127.0.0.1:8765/voice"
    assert path.read_text() == original  # migrated on read, not rewritten
    for bad in ("lfm", "pipeline"):
        with pytest.raises(ValueError):
            config.patch(read["revision"], {"manager.mode": bad}, [])
    live = config.patch(read["revision"], {"manager.mode": "live"}, [])
    assert live["values"]["manager"]["mode"] == "live"
    duplex = config.patch(live["revision"], {"manager.mode": "duplex"}, [])
    assert duplex["values"]["manager"]["mode"] == "duplex"


def test_legacy_lfm_mode_falls_back_with_warning(tmp_path, monkeypatch, caplog):
    home = tmp_path / "home"
    home.mkdir(mode=0o700)
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    (home / "config.toml").write_text('[manager]\nenabled = true\nmode = "lfm"\nlfm_warm = true\n')
    with caplog.at_level("WARNING", logger="nexus.config"):
        read = ConfigFile().read()
    assert read["errors"] == []
    assert read["values"]["manager"]["mode"] == "duplex"
    assert "lfm_warm" not in read["values"]["manager"]
    warnings = [r for r in caplog.records if r.levelname == "WARNING" and "lfm" in r.message]
    assert len(warnings) == 1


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
    await start_duplex(h)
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


def _wav_pcm(data: bytes) -> tuple[tuple[int, int, int], bytes]:
    with wave.open(io.BytesIO(data), "rb") as source:
        params = (source.getnchannels(), source.getsampwidth(), source.getframerate())
        return params, source.readframes(source.getnframes())


async def test_delegate_uses_service_text_without_stt_and_returns_result(h, monkeypatch):
    service = FakeServiceSocket()
    transcribe_calls: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        transcribe_calls.append(wav)
        return "wrong local transcript"

    h.manager.duplex_transcribe = transcribe
    scripted = Script(lambda said, step, messages: ["Here are the checkout sessions."])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (scripted, "scripted"))
    said_seen: list[tuple[Any, str, str]] = []
    original_utterance = h.manager.live_utterance

    def spy_utterance(call: Any, text: str, delegation_id: str | None = None) -> None:
        if delegation_id is not None:
            said_seen.append((call, text, delegation_id))
        original_utterance(call, text, delegation_id)

    h.manager.live_utterance = spy_utterance
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = [bytes([i]) * INPUT_FRAME_BYTES for i in range(10)]
    for frame in frames:
        await voice._send_frame(frame)
    assert voice._next_frame == 10 and len(service.sent) == 10
    service.feed_text({"speech": {"start": 4, "end": 6}})
    service_text = "  No, no, I mean, tell me in Kumbaloor as well.  "
    service.feed_text({"delegate": {"id": "d1", "frame": 6, "text": service_text}})
    await until(lambda: said_seen and service.results, what="the delegated utterance and result")
    assert said_seen == [(h.manager.call, service_text.strip(), "d1")]
    assert not transcribe_calls
    assert voice.stats["delegate.text_source.service"] == 1
    assert service.results == [{"id": "d1", "status": "done", "text": "Here are the checkout sessions."}]
    assert any(e["type"] == "manager.caption" and e["data"].get("role") == "user"
               and e["data"].get("text") == service_text.strip() for e in h.events)
    # Duplicate id is ignored: no second utterance or result.
    service.feed_text({"delegate": {"id": "d1", "frame": 6, "text": "another text"}})
    await asyncio.sleep(0.05)
    assert not transcribe_calls and len(said_seen) == 1 and len(service.results) == 1


@pytest.mark.parametrize("payload", [
    {"id": "no-text-1", "frame": 6},
    {"id": "no-text-2", "frame": 6, "text": "   "},
])
async def test_delegate_without_service_text_falls_back_to_stt(h, monkeypatch, payload):
    service = FakeServiceSocket()
    captured_wavs: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        captured_wavs.append(wav)
        return "list checkout"

    h.manager.duplex_transcribe = transcribe
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: (Script(lambda said, step, m: ["ok"]), "scripted"))
    said_seen: list[tuple[Any, str, str]] = []
    original = h.manager.live_utterance

    def spy(call: Any, text: str, delegation_id: str | None = None) -> None:
        if delegation_id is not None:
            said_seen.append((call, text, delegation_id))
        original(call, text, delegation_id)

    h.manager.live_utterance = spy
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = [bytes([i]) * INPUT_FRAME_BYTES for i in range(10)]
    for frame in frames:
        await voice._send_frame(frame)
    service.feed_text({"speech": {"start": 4, "end": 6}})
    service.feed_text({"delegate": payload})
    await until(lambda: said_seen and service.results, what="the STT delegate result")
    assert said_seen == [(h.manager.call, "list checkout", payload["id"])]
    assert len(captured_wavs) == 1
    assert voice.stats["delegate.text_source.stt"] == 1
    assert service.results == [{"id": payload["id"], "status": "done", "text": "ok"}]


@pytest.mark.parametrize("failure", ["empty", "error"])
async def test_empty_or_failed_stt_fails_closed_without_manager(h, failure):
    calls: list[Any] = []

    async def transcribe(wav: bytes) -> str:
        if failure == "error":
            raise RuntimeError("stt failed")
        return "   "

    h.manager.duplex_transcribe = transcribe
    h.manager.live_utterance = lambda *args, **kwargs: calls.append((args, kwargs))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    await voice._send_frame(bytes([1]) * INPUT_FRAME_BYTES)
    voice._record_speech({"start": 0, "end": 1})
    service.feed_text({"delegate": {"id": "fail-1", "frame": 1, "text": "   "}})
    await until(lambda: service.results, what="a failed result")
    assert service.results == [{"id": "fail-1", "status": "failed", "text": NO_CATCH_TEXT}]
    assert not calls and h.manager.call.turns == 0 and not voice._pending_delegations
    assert not voice._answers and h.manager.call.active


async def test_farewell_waiter_wakes_when_delegated_result_finishes(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    voice._pending_delegations.add("bye-1")
    voice.stop_input()
    assert voice._farewell_pending
    waiter = asyncio.create_task(voice.wait_farewell())
    await asyncio.sleep(0.02)
    assert not waiter.done()
    voice.speak("Bye.", "bye-1")
    voice.turn_done("bye-1", True, None)
    await asyncio.wait_for(asyncio.shield(waiter), timeout=0.5)
    await until(lambda: service.results, what="the farewell result")
    assert service.results == [{"id": "bye-1", "status": "done", "text": "Bye."}]


async def test_delegate_media_orders_merges_pads_span_windows_and_results(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []
    transcripts = iter(["first", "second"])

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return next(transcripts)

    h.manager.duplex_transcribe = transcribe
    scripted = Script(lambda said, step, messages: [f"Manager heard: {said}"])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (scripted, "scripted"))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = [array("h", [i] * 1280).tobytes() for i in range(45)]
    for frame in frames:
        await voice._send_frame(frame)
    # Out-of-order spans: (3,5)+(6,7) merge, (30,32) is a new cluster after a 1.84 s gap,
    # so only the final cluster (30,32) is transcribed for this delegate.
    for span in ({"start": 30, "end": 32}, {"start": 6, "end": 7}, {"start": 3, "end": 5}):
        service.feed_text({"speech": span})
    service.feed_text({"delegate": {"id": "order-1", "frame": 32, "text": ""}})
    await until(lambda: len(service.results) == 1, what="the first result")
    joined = b"".join(frames)
    expected_first = joined[(30 * 1280 - 4800) * 2:(32 * 1280 + 4800) * 2]
    _, pcm_first = _wav_pcm(captured[0])
    assert pcm_first == expected_first
    # A second delegate only gathers spans after the previous delegate's frame; its 300 ms
    # padding is clamped so it never reaches back to frame 32.
    service.feed_text({"speech": {"start": 35, "end": 37}})
    service.feed_text({"delegate": {"id": "order-2", "frame": 37, "text": ""}})
    await until(lambda: len(service.results) == 2, what="the second result")
    expected_second = joined[(32 * 1280) * 2:(37 * 1280 + 4800) * 2]
    _, pcm_second = _wav_pcm(captured[1])
    assert pcm_second == expected_second
    assert [r["id"] for r in service.results] == ["order-1", "order-2"]
    assert [r["status"] for r in service.results] == ["done", "done"]
    assert service.results[0]["text"] == "Manager heard: first"
    assert service.results[1]["text"] == "Manager heard: second"


async def test_delegate_audio_is_capped_to_30_seconds(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return "capped"

    h.manager.duplex_transcribe = transcribe
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: (Script(lambda said, step, m: ["ok"]), "scripted"))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    # 450 frames = 36 s; ring keeps 60 s, audio cap keeps the last 30 s.
    for i in range(450):
        await voice._send_frame(i.to_bytes(2, "little") * 1280)
    voice._record_speech({"start": 0, "end": 450})
    service.feed_text({"delegate": {"id": "long-1", "frame": 450, "text": ""}})
    await until(lambda: service.results, what="the capped delegate result")
    _, pcm = _wav_pcm(captured[0])
    assert len(pcm) <= int(MAX_DELEGATE_AUDIO_S * 16000) * 2


async def test_manager_sentences_accumulate_redacted_and_clipped_into_result(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    voice._pending_delegations.update({"d1", "d2", "d3"})
    voice.speak("First sentence.", "d1")
    voice.speak("token = supersecretvalue", "d1")
    voice.turn_done("d1", True, None)
    await until(lambda: len(service.results) == 1, what="the redacted result")
    assert service.results[0] == {"id": "d1", "status": "done", "text": "First sentence. token = [redacted]"}
    voice.speak("x" * 2500, "d2")
    voice.turn_done("d2", True, None)
    await until(lambda: len(service.results) == 2, what="the clipped result")
    assert service.results[1]["id"] == "d2" and service.results[1]["status"] == "done"
    assert len(service.results[1]["text"]) == 2000
    voice.turn_done("d3", False, "boom")
    await until(lambda: len(service.results) == 3, what="the failed result")
    assert service.results[2] == {"id": "d3", "status": "failed", "text": "boom"}


async def test_report_progress_sends_working_and_keeps_final_result_separate(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    voice._pending_delegations.add("d1")
    h.manager.turn = TurnState(turn_id="mt_progress", source="speech", heard="start the work", index=1,
                               delegation_id="d1")
    try:
        result = await h.manager.tools.report_progress(
            {"text": "I found the session; token = supersecretvalue"})
        assert "spoken separately" in result
        await until(lambda: service.results, what="the working progress result")
        assert service.results == [{"id": "d1", "status": "working",
                                    "text": "I found the session; token = [redacted]"}]
        assert "d1" in voice._pending_delegations
        voice.speak("Final answer.", "d1")
        voice.turn_done("d1", True, None)
        await until(lambda: len(service.results) == 2, what="the final done result")
        assert service.results[1] == {"id": "d1", "status": "done", "text": "Final answer."}
        assert "d1" not in voice._pending_delegations
        assert not voice.progress("Late stale update.", "d1")
        await asyncio.sleep(0.02)
        assert [r["status"] for r in service.results] == ["working", "done"]
    finally:
        h.manager.turn = None


async def test_report_progress_skips_muted_typed_and_throttles_per_turn(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    voice._pending_delegations.add("d1")
    turn = TurnState(turn_id="mt_progress", source="speech", heard="start the work", index=1,
                     delegation_id="d1")
    h.manager.turn = turn
    now = 1000.0
    h.manager.clock = lambda: now
    try:
        turn.muted = True
        assert "not spoken" in h.manager.report_progress("mt_progress", "Checking the first session.")
        turn.muted = False
        turn.source = "typed"
        assert "not spoken" in h.manager.report_progress("mt_progress", "Checking the first session.")
        turn.source = "speech"
        await asyncio.sleep(0.02)
        assert not service.results

        assert "spoken separately" in h.manager.report_progress("mt_progress", "Checking the first session.")
        assert "too soon" in h.manager.report_progress("mt_progress", "Checking the second session.")
        await until(lambda: len(service.results) == 1, what="the first throttled update")
        assert "too soon" in h.manager.report_progress("mt_progress", "Checking the third session.")
        now += 3.0
        assert "spoken separately" in h.manager.report_progress("mt_progress", "token = secret " + "x" * 400)
        await until(lambda: len(service.results) == 2, what="the bounded update")
        assert len(service.results[1]["text"]) <= 240
        assert service.results[1]["text"].startswith("token = [redacted]")
        for _ in range(2):
            now += 3.0
            assert "spoken separately" in h.manager.report_progress("mt_progress", "Another milestone.")
        now += 3.0
        assert "limit" in h.manager.report_progress("mt_progress", "One update too many.")
        await until(lambda: len(service.results) == 4, what="the capped updates")
        await asyncio.sleep(0.02)
        assert len(service.results) == 4
    finally:
        h.manager.turn = None


async def test_pending_delegate_cap_and_close_cancels_mid_pending_cleanly(h):
    service = FakeServiceSocket()
    gate = asyncio.Event()
    started = cancelled = 0
    utterances: list[Any] = []

    async def transcribe(wav: bytes) -> str:
        nonlocal started, cancelled
        started += 1
        try:
            await gate.wait()
        except asyncio.CancelledError:
            cancelled += 1
            raise
        return "late transcript"

    h.manager.duplex_transcribe = transcribe
    h.manager.live_utterance = lambda *args, **kwargs: utterances.append((args, kwargs))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    for i in range(50):
        await voice._send_frame(bytes([i]) * INPUT_FRAME_BYTES)
    for i in range(4):
        service.feed_text({"speech": {"start": i * 10, "end": (i + 1) * 10}})
        service.feed_text({"delegate": {"id": f"p{i}", "frame": (i + 1) * 10, "text": ""}})
    await until(lambda: started == 4, what="four pending transcriptions")
    service.feed_text({"speech": {"start": 40, "end": 50}})
    service.feed_text({"delegate": {"id": "p4", "frame": 50, "text": ""}})
    await until(lambda: service.results, what="the pending-cap refusal")
    assert service.results[-1] == {"id": "p4", "status": "failed", "text": TOO_MANY_TEXT}
    assert started == 4 and not utterances
    stopped = await h.client.post("/api/manager/live/stop", json={"stream_id": h.stream.stream_id})
    assert stopped.status_code == 204
    await until(lambda: cancelled == 4 and voice._cleanup_ran, what="pending tasks cancelled on close")
    assert service.closed and not voice._pending_delegations and not voice._delegate_tasks
    gate.set()
    await asyncio.sleep(0.05)
    assert not utterances and [r["id"] for r in service.results] == ["p4"]


async def test_delegate_for_previous_call_is_ignored(h):
    service = FakeServiceSocket()
    calls: list[Any] = []

    async def transcribe(wav: bytes) -> str:
        calls.append(wav)
        return "should not happen"

    h.manager.duplex_transcribe = transcribe
    h.manager.live_utterance = lambda *args, **kwargs: calls.append((args, kwargs))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    stopped = await h.client.post("/api/manager/live/stop", json={"stream_id": h.stream.stream_id})
    assert stopped.status_code == 204
    await voice._send_frame(bytes([1]) * INPUT_FRAME_BYTES)  # closed voice ignores
    voice._record_speech({"start": 0, "end": 1})
    voice._handle_delegate({"id": "stale-1", "frame": 1, "text": "forged"})
    await asyncio.sleep(0.05)
    assert not calls and not service.results


def _tone_frame(amplitude: int = 4000, frequency: float = 440.0) -> bytes:
    import math

    samples = array("h", (int(amplitude * math.sin(2 * math.pi * frequency * i / 16000))
                          for i in range(1280)))
    return samples.tobytes()


def _noise_frame(amplitude: int = 300) -> bytes:
    return array("h", [amplitude if i % 2 else -amplitude for i in range(1280)]).tobytes()


def test_energy_vad_finds_tone_and_ignores_silence():
    silence = bytes(INPUT_FRAME_BYTES)
    tone = _tone_frame(5000)
    frames = [silence] * 3 + [tone] * 5 + [silence] * 8
    assert frame_rms(tone) > 1000 and frame_rms(silence) == 0.0
    # Tone frames 3..7, plus the 400 ms (5 frame) hangover after the last voiced frame.
    assert detect_speech_spans(frames, start_frame=10) == [(13, 23)]
    assert detect_speech_spans([silence] * 6) == []
    assert detect_speech_spans([_noise_frame(300)] * 8) == []  # adaptive noise floor, no false speech
    # 160 ms tone is shorter than the 200 ms minimum span.
    assert detect_speech_spans([silence] * 2 + [tone] * 2 + [silence] * 6) == []


def test_energy_vad_adapts_to_noise_floor_and_keeps_real_tone():
    noise = _noise_frame(600)
    tone = _tone_frame(5000)
    frames = [noise] * 5 + [tone] * 5 + [noise] * 8
    spans = detect_speech_spans(frames)
    assert len(spans) == 1 and spans[0][0] == 5 and spans[0][1] >= 10


async def test_delegate_without_service_speech_spans_uses_vad_audio(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return "list checkout"

    h.manager.duplex_transcribe = transcribe
    scripted = Script(lambda said, step, messages: ["VAD handled."])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (scripted, "scripted"))
    said_seen: list[Any] = []
    original = h.manager.live_utterance

    def spy(call: Any, text: str, delegation_id: str | None = None) -> None:
        if delegation_id is not None:
            said_seen.append((text, delegation_id))
        original(call, text, delegation_id)

    h.manager.live_utterance = spy
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = [bytes(INPUT_FRAME_BYTES)] * 2 + [_tone_frame(5000)] * 6 + [bytes(INPUT_FRAME_BYTES)] * 4
    for frame in frames:
        await voice._send_frame(frame)
    assert not voice._spans
    service.feed_text({"delegate": {"id": "vad-1", "frame": 10, "text": ""}})
    await until(lambda: service.results, what="the VAD-derived delegate result")
    assert said_seen == [("list checkout", "vad-1")]
    assert captured and len(_wav_pcm(captured[0])[1]) > 6 * 2560
    assert service.results == [{"id": "vad-1", "status": "done", "text": "VAD handled."}]


async def test_delegate_with_no_vad_speech_fails_closed(h):
    service = FakeServiceSocket()
    transcribe_calls: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        transcribe_calls.append(wav)
        return "should not happen"

    h.manager.duplex_transcribe = transcribe
    h.manager.live_utterance = lambda *args, **kwargs: transcribe_calls.append(b"utterance")
    service, _ = await start_duplex(h)
    voice = h.manager.live
    for _ in range(6):
        await voice._send_frame(bytes(INPUT_FRAME_BYTES))
    service.feed_text({"delegate": {"id": "vad-empty", "frame": 6, "text": ""}})
    await until(lambda: service.results, what="the fail-closed result")
    assert service.results == [{"id": "vad-empty", "status": "failed", "text": NO_CATCH_TEXT}]
    assert not transcribe_calls and h.manager.call.turns == 0


async def test_delegate_window_last_cluster_drops_greeting_before_3s_gap(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return "the request"

    h.manager.duplex_transcribe = transcribe
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: (Script(lambda said, step, m: ["ok"]), "scripted"))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = ([_tone_frame(3000, 440)] * 5 + [bytes(INPUT_FRAME_BYTES)] * 38
              + [_tone_frame(5000, 880)] * 5)
    for frame in frames:
        await voice._send_frame(frame)
    service.feed_text({"delegate": {"id": "cluster-1", "frame": len(frames), "text": ""}})
    await until(lambda: service.results, what="the request-only result")
    assert len(captured) == 1
    joined = b"".join(frames)
    start_sample = (5 + 38) * 1280 - 4800  # request start minus 300 ms padding
    end_sample = len(frames) * 1280  # trailing padding clamps to the ring end
    _, pcm = _wav_pcm(captured[0])
    assert pcm == joined[start_sample * 2:end_sample * 2]
    assert len(pcm) == (end_sample - start_sample) * 2 == 11200 * 2
    assert pcm != joined  # greeting audio was dropped with its stale cluster
    assert service.results[0]["text"] == "ok"


async def test_delegate_window_keeps_two_sentences_one_second_apart(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return "both sentences"

    h.manager.duplex_transcribe = transcribe
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: (Script(lambda said, step, m: ["ok"]), "scripted"))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    # 12 silent frames = 960 ms between the sentences, under the 1.5 s merge gap.
    frames = ([_tone_frame(3000, 440)] * 5 + [bytes(INPUT_FRAME_BYTES)] * 12
              + [_tone_frame(5000, 880)] * 5 + [bytes(INPUT_FRAME_BYTES)] * 3)
    for frame in frames:
        await voice._send_frame(frame)
    service.feed_text({"delegate": {"id": "cluster-2", "frame": len(frames), "text": ""}})
    await until(lambda: service.results, what="the merged-sentences result")
    _, pcm = _wav_pcm(captured[0])
    assert pcm == b"".join(frames)  # both clusters included in one merged final cluster
    assert len(captured) == 1 and service.results[0]["status"] == "done"


async def test_delegate_window_drops_sentence_before_2s_gap(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return "second sentence"

    h.manager.duplex_transcribe = transcribe
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: (Script(lambda said, step, m: ["ok"]), "scripted"))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = ([_tone_frame(3000, 440)] * 5 + [bytes(INPUT_FRAME_BYTES)] * 25
              + [_tone_frame(5000, 880)] * 5)
    for frame in frames:
        await voice._send_frame(frame)
    service.feed_text({"delegate": {"id": "cluster-3", "frame": len(frames), "text": ""}})
    await until(lambda: service.results, what="the second-sentence result")
    joined = b"".join(frames)
    start_sample = 30 * 1280 - 4800
    end_sample = len(frames) * 1280
    _, pcm = _wav_pcm(captured[0])
    assert pcm == joined[start_sample * 2:end_sample * 2]
    assert len(pcm) < len(joined)
    assert len(captured) == 1


async def test_delegate_window_never_reaches_before_previous_delegate_frame(h, monkeypatch):
    service = FakeServiceSocket()
    captured: list[bytes] = []
    transcripts = iter(["first", "second"])

    async def transcribe(wav: bytes) -> str:
        captured.append(wav)
        return next(transcripts)

    h.manager.duplex_transcribe = transcribe
    scripted = Script(lambda said, step, m: [f"heard {said}"])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (scripted, "scripted"))
    service, _ = await start_duplex(h)
    voice = h.manager.live
    frames = ([_tone_frame(3000, 440)] * 5 + [bytes(INPUT_FRAME_BYTES)] * 5
              + [_tone_frame(5000, 880)] * 5 + [bytes(INPUT_FRAME_BYTES)] * 10)
    for frame in frames:
        await voice._send_frame(frame)
    service.feed_text({"delegate": {"id": "prev-1", "frame": 10, "text": ""}})
    await until(lambda: len(service.results) == 1, what="the first delegate")
    service.feed_text({"delegate": {"id": "prev-2", "frame": len(frames), "text": ""}})
    await until(lambda: len(service.results) == 2, what="the second delegate")
    joined = b"".join(frames)
    lower_sample = 10 * 1280
    start_sample = lower_sample  # 300 ms padding would start earlier; clamped to previous frame
    end_sample = 20 * 1280 + 4800
    _, pcm = _wav_pcm(captured[1])
    assert pcm == joined[start_sample * 2:end_sample * 2]
    assert pcm != joined[:lower_sample * 2] and not pcm.startswith(joined[:lower_sample * 2])
    assert [r["text"] for r in service.results] == ["heard first", "heard second"]


async def test_duplex_speech_audio_and_uplink_vad_reset_the_idle_clock(h):
    service, _ = await start_duplex(h)
    voice = h.manager.live
    notes: list[Any] = []
    original = h.manager.note_activity

    def spy(call_id: Any = None) -> None:
        notes.append(call_id)
        original(call_id)

    h.manager.note_activity = spy
    before = len(notes)
    service.feed_text({"speech": {"start": 0, "end": 1}})
    await until(lambda: len(notes) > before, what="the speech span activity")
    before = len(notes)
    service.feed_binary(b"\x01\x00" * INPUT_FRAME_BYTES)
    await until(lambda: len(notes) > before, what="the downlink audio activity")
    before = len(notes)
    voice._detect_uplink_speech(bytes(INPUT_FRAME_BYTES))
    assert len(notes) == before  # silence is not activity
    loud = array("h", [8000 if i % 2 else -8000 for i in range(INPUT_FRAME_BYTES // 2)]).tobytes()
    voice._detect_uplink_speech(loud)
    assert len(notes) == before + 1 and notes[-1] == h.manager.call.call_id
