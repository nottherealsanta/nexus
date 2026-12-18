"""The duplex voice over a fake SSH subprocess and real Core API holder routes."""
from __future__ import annotations

import asyncio
import base64
import json
from array import array
from typing import Any

import pytest
from manager_support import Harness, until

from nexus.config import ConfigFile
from nexus.manager.live import duplex as duplex_module
from nexus.manager.live.duplex import (
    DUPLEX_COMMAND,
    INPUT_FRAME_BYTES,
    DUPLEX_HOST_DEFAULT,
    DuplexVoice,
    LiveError,
    StreamResampler,
)


class FakeStdin:
    def __init__(self, proc: "FakeProc") -> None:
        self.proc = proc
        self.writes: list[bytes] = []
        self.closed = False

    def write(self, data: bytes) -> None:
        if self.closed:
            raise BrokenPipeError("stdin closed")
        self.writes.append(bytes(data))

    async def drain(self) -> None:
        if self.closed:
            raise BrokenPipeError("stdin closed")

    def close(self) -> None:
        self.closed = True

    async def wait_closed(self) -> None:
        return None


class FakeProc:
    def __init__(self) -> None:
        self.stdout = asyncio.StreamReader()
        self.stderr = asyncio.StreamReader()
        self.stdin = FakeStdin(self)
        self.returncode: int | None = None
        self.terminated = False
        self.killed = False
        self._wait = asyncio.Event()

    def feed_event(self, event: dict[str, Any]) -> None:
        self.stdout.feed_data((json.dumps(event) + "\n").encode())

    def feed_line(self, line: bytes) -> None:
        self.stdout.feed_data(line)

    def feed_eof(self) -> None:
        self.stdout.feed_eof()

    def exit(self, code: int = 0) -> None:
        self.returncode = code
        self.stdout.feed_eof()
        self._wait.set()

    def terminate(self) -> None:
        self.terminated = True
        if self.returncode is None:
            self.returncode = -15
        self.stdout.feed_eof()
        self._wait.set()

    def kill(self) -> None:
        self.killed = True
        if self.returncode is None:
            self.returncode = -9
        self.stdout.feed_eof()
        self._wait.set()

    async def wait(self) -> int:
        await self._wait.wait()
        return self.returncode or 0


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


def make_spawn(proc: FakeProc, hosts: list[str] | None = None):
    async def spawn(host: str) -> FakeProc:
        if hosts is not None:
            hosts.append(host)
        proc.feed_event({"ready": True})
        return proc

    return spawn


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)  # default mode is duplex
    harness.store.set_preference("model.last", "mock/hello")
    yield harness
    await harness.close()


async def start_duplex(h: Harness, proc: FakeProc | None = None, hosts: list[str] | None = None):
    proc = proc or FakeProc()
    h.manager.duplex_spawn = make_spawn(proc, hosts)
    h.open_stream()
    await h.start()
    response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 200, response.text
    return proc, response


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


def test_ssh_spawn_is_the_fixed_command_with_safe_noninteractive_options(monkeypatch):
    captured: dict[str, Any] = {}

    async def fake_exec(*args, **kwargs):
        captured["args"], captured["kwargs"] = args, kwargs
        return "proc"

    monkeypatch.setattr(duplex_module.asyncio, "create_subprocess_exec", fake_exec)
    assert asyncio.run(duplex_module.spawn_duplex("hamming")) == "proc"
    assert captured["args"] == (
        "ssh", "-T",
        "-o", "BatchMode=yes",
        "-o", "ConnectTimeout=8",
        "-o", "StrictHostKeyChecking=yes",
        "hamming", DUPLEX_COMMAND,
    )
    assert captured["args"][-1] == "cd repos/nexus-full-duplex && PYTHONPATH=.upstream/mac exec .venv/bin/python -u engine.py"
    for bad in ("-oProxyCommand=x", "bad host", "a;b", "", None):
        with pytest.raises(LiveError) as caught:
            asyncio.run(duplex_module.spawn_duplex(bad))
        assert caught.value.code == "duplex_config"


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
    assert "lfm_warm" not in read["values"]["manager"]
    assert path.read_text() == original  # migrated on read, not rewritten
    for bad in ("lfm", "pipeline"):
        with pytest.raises(ValueError):
            config.patch(read["revision"], {"manager.mode": bad}, [])
    live = config.patch(read["revision"], {"manager.mode": "live"}, [])
    assert live["values"]["manager"]["mode"] == "live"
    duplex = config.patch(live["revision"], {"manager.mode": "duplex"}, [])
    assert duplex["values"]["manager"]["mode"] == "duplex"


async def test_duplex_starts_by_default_without_codex_consent_and_uses_configured_host(h):
    hosts: list[str] = []
    proc, response = await start_duplex(h, hosts=hosts)
    assert hosts == [DUPLEX_HOST_DEFAULT] and response.json()["audio"]["rate"] == 24000
    assert h.manager.consent.status("codex/gpt-live")["required"] is True
    assert h.manager.call.active and h.manager.live is not None
    with pytest.raises(Exception):  # noqa: B017 - Forbidden for a client that is not the holder
        h.manager.live_voice("not-the-holder")
    assert (await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})).json()["code"] == "live_busy"


async def test_duplex_still_requires_the_manager_model_consent(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch, model="copilot/gpt-6-luna", consent=False)
    proc = FakeProc()
    harness.manager.duplex_spawn = make_spawn(proc)
    try:
        harness.open_stream()
        response = await harness.client.post("/api/manager/start", json={
            "stream_id": harness.stream.stream_id, "client_id": "tui"})
        assert response.status_code == 409 and response.json()["code"] == "consent_required"
        assert response.json()["consent"]["provider"] != "codex"
        assert not proc.stdin.writes
    finally:
        await harness.close()


async def test_audio_is_24k_both_ways_and_input_resamples_to_16k_80ms_frames(h, monkeypatch):
    monkeypatch.setattr(duplex_module, "CHAR_MS", 0.01)
    proc, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        # 80 ms of 24 kHz PCM16 = 1920 samples; resampled to 1280 samples (2560 bytes).
        pcm24 = array("h", [1000 if i % 2 else -1000 for i in range(1920)]).tobytes()
        chunks = [pcm24[i:i + 960] for i in range(0, len(pcm24), 960)]  # 20 ms client frames
        for chunk in chunks:
            await socket.inbox.put({"type": "websocket.receive", "bytes": chunk})
        await until(lambda: proc.stdin.writes, what="one 16 kHz frame on engine stdin")
        frame = proc.stdin.writes[0]
        assert len(frame) == INPUT_FRAME_BYTES == 2560
        samples = array("h")
        samples.frombytes(frame)
        assert samples and max(abs(x) for x in samples) > 100

        voice_pcm = array("h", [900, -900] * 480).tobytes()  # 20 ms at 24 kHz
        proc.feed_event({"audio": base64.b64encode(voice_pcm).decode("ascii")})
        await until(lambda: socket.sent_bytes, what="24 kHz PCM to the client")
        assert socket.sent_bytes[0] == voice_pcm
        assert h.manager.call.turns == 0 and not h.of("manager.caption")  # no fabricated transcript
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_mute_sends_time_paced_silence_on_engine_stdin_then_resumes_audio(h, monkeypatch):
    monkeypatch.setattr(duplex_module, "CHAR_MS", 0.01)
    proc, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await socket.inbox.put({"type": "websocket.receive", "text": "mute"})
        await until(lambda: len(proc.stdin.writes) >= 3, what="paced silence frames")
        silence = bytes(INPUT_FRAME_BYTES)
        assert all(frame == silence for frame in proc.stdin.writes)
        count = len(proc.stdin.writes)
        await asyncio.sleep(0.05)
        assert len(proc.stdin.writes) <= count + 7  # bounded by the 80 ms frame interval, not a busy loop
        await socket.inbox.put({"type": "websocket.receive", "text": "unmute"})
        pcm24 = array("h", [1200] * 1920).tobytes()
        for i in range(0, len(pcm24), 960):
            await socket.inbox.put({"type": "websocket.receive", "bytes": pcm24[i:i + 960]})
        await until(lambda: any(frame != silence for frame in proc.stdin.writes), what="audio after unmute")
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_clear_flushes_core_buffer_and_orders_clear_before_later_audio(h):
    proc, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    socket.gate = asyncio.Event()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await until(lambda: voice._client is not None, what="the socket to attach")
        a1, a2, a3, a4 = (bytes([i]) * 320 for i in (1, 2, 3, 4))
        proc.feed_event({"audio": base64.b64encode(a1).decode()})
        await until(lambda: socket.first_started.is_set(), what="the sender to hold the first audio")
        proc.feed_event({"audio": base64.b64encode(a2).decode()})
        proc.feed_event({"audio": base64.b64encode(a3).decode()})
        proc.feed_event({"clear": True})
        proc.feed_event({"audio": base64.b64encode(a4).decode()})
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
    proc, _ = await start_duplex(h)
    voice = h.manager.live
    socket = Socket()
    socket.gate = asyncio.Event()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await until(lambda: voice._client is not None, what="the socket to attach")
        a1, a2 = bytes([1]) * 320, bytes([2]) * 320
        proc.feed_event({"audio": base64.b64encode(a1).decode()})
        await until(lambda: socket.first_started.is_set(), what="the sender to hold the first audio")
        proc.feed_event({"audio": base64.b64encode(a2).decode()})
        await until(lambda: voice.stats["audio.to_client"] == 2)
        await voice.stop_speaking()
        socket.gate.set()
        await until(lambda: socket.sent_text == ["clear"], what="the clear text")
        assert socket.sent_bytes == [a1]  # a2 was flushed, not played after clear
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_engine_eof_tears_down_and_leaves_the_typed_call_open(h):
    proc, _ = await start_duplex(h)
    voice = h.manager.live
    proc.feed_eof()
    await until(lambda: h.manager.live is None, what="the voice to end on EOF")
    assert h.manager.call.active and h.manager.call.error["code"] == "duplex_eof"
    assert proc.terminated and voice._cleanup_ran


async def test_live_stop_tears_down_the_subprocess_without_ending_the_call(h):
    proc, _ = await start_duplex(h)
    response = await h.client.post("/api/manager/live/stop", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 204
    assert proc.stdin.closed and proc.terminated and h.manager.live is None
    assert h.manager.call.active
    stopped = await h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id})
    assert stopped.status_code == 204 and not h.manager.call.active


async def test_stop_while_spawn_is_pending_cannot_leak_the_child(h):
    gate = asyncio.Event()
    spawned: list[FakeProc] = []

    async def slow_spawn(host: str) -> FakeProc:
        await gate.wait()
        proc = FakeProc()
        proc.feed_event({"ready": True})
        spawned.append(proc)
        return proc

    h.manager.duplex_spawn = slow_spawn
    h.open_stream()
    await h.start()
    pending = asyncio.create_task(h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id}))
    await until(lambda: h.manager._live_starting, what="the duplex voice to start spawning")
    stopped = await asyncio.wait_for(
        h.client.post("/api/manager/live/stop", json={"stream_id": h.stream.stream_id}), 2)
    assert stopped.status_code == 204
    gate.set()
    response = await asyncio.wait_for(pending, 3)
    assert response.status_code == 409 and response.json()["code"] == "live_cancelled"
    assert spawned and spawned[0].terminated and spawned[0].stdin.closed
    assert h.manager.live is None and h.manager.call.active


async def test_stop_while_readiness_is_pending_tears_down_the_child(h):
    proc = FakeProc()

    async def waiting_spawn(host: str) -> FakeProc:
        return proc  # never sends {"ready": true}

    h.manager.duplex_spawn = waiting_spawn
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
    assert proc.terminated and proc.stdin.closed
    assert h.manager.live is None


async def test_typed_manager_turns_are_untouched_during_a_duplex_call(h):
    proc, _ = await start_duplex(h)
    socket = Socket()
    task = asyncio.ensure_future(h.manager.live.attach_client(socket))
    try:
        await h.say("hello manager")
        assert h.manager.call.turns == 1
        assert h.of("manager.speech"), "duplex must not swallow the Manager's typed-turn speech events"
        assert not [e for e in h.of("manager.caption") if e["data"].get("role") == "user" and e["data"].get("text") != "hello manager"]
    finally:
        await socket.inbox.put({"type": "websocket.disconnect"})
        await asyncio.wait_for(task, 2)


async def test_open_failure_closes_the_child_and_keeps_call_error_visible(h):
    proc = FakeProc()

    async def bad_spawn(host: str) -> FakeProc:
        proc.stdout.feed_data(b"not json\n")
        return proc

    h.manager.duplex_spawn = bad_spawn
    h.open_stream()
    await h.start()
    response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 409 and response.json()["code"] == "duplex_protocol"
    assert proc.terminated and h.manager.live is None and h.manager.call.active
    status = (await h.client.get("/api/manager")).json()
    assert status["call"]["error"]["code"] == "duplex_protocol"


async def test_stderr_is_drained_without_exposing_its_text_in_info_or_status(h):
    proc, _ = await start_duplex(h)
    proc.stderr.feed_data(b"secret model tool text at /Users/private/path\n")
    await until(lambda: h.manager.live.stats["diag.lines"] == 1, what="diagnostics drained")
    info = json.dumps(h.manager.live.info())
    assert "secret" not in info and "private" not in info and "stderr" not in info
    status = (await h.client.get("/api/manager")).text
    assert "secret" not in status and "private" not in status
