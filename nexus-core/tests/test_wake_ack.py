"""Wake acknowledgement endpoint, warm TTS lease lifecycle and config validation."""

from __future__ import annotations

import asyncio
import threading
import time
from typing import Any

import httpx
import pytest

from nexus.config import ConfigFile
from nexus.manager.live.cascade_brain import CascadeBrain
from nexus.server import build_app, make_runtime
from nexus.store import Store
from nexus.voice import speech
from nexus.voice.manager import VoiceManager
from nexus.voice.speech import SpeechError, SpeechService, wav_header
from nexus.wake import LEASE_TTL_SECONDS

TOKEN = "wake-test-token"


class Clock:
    def __init__(self) -> None:
        self.mono = time.monotonic()

    def monotonic(self) -> float:
        return self.mono

    def advance(self, seconds: float) -> None:
        self.mono += seconds


class FakeStream:
    def __init__(self, stream_id: str) -> None:
        self.stream_id = stream_id
        self.listeners: list[Any] = []

    def add_close_listener(self, listener: Any) -> None:
        self.listeners.append(listener)

    def close(self) -> None:
        for listener in list(self.listeners):
            listener(self)


@pytest.fixture
async def api(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    (tmp_path / "home").mkdir()

    async def no_warm(self, repo=None, voice=None):
        return None

    monkeypatch.setattr(SpeechService, "warm", no_warm)
    runtime = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(runtime, token=TOKEN, url="http://test")
    async with app.router.lifespan_context(app), httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://test",
        headers={"authorization": f"Bearer {TOKEN}"},
    ) as client:
        yield runtime, app, client
    runtime.store.close()


async def open_stream(app: Any, client: httpx.AsyncClient, stream_id: str = "s1",
                      client_id: str = "tui") -> FakeStream:
    stream = FakeStream(stream_id)
    app.state.client_views.attach(stream)
    response = await client.post("/api/client/view",
                                 json={"stream_id": stream_id, "client_id": client_id})
    assert response.status_code == 200, response.text
    return stream


async def acquire(client: httpx.AsyncClient, stream_id: str = "s1",
                  client_id: str = "tui") -> str:
    response = await client.post("/api/wake/listener",
                                 json={"client_id": client_id, "stream_id": stream_id})
    assert response.status_code == 200, response.text
    return response.json()["token"]


def set_phrases(phrases: list[str]) -> None:
    config = ConfigFile()
    result = config.patch(config.read()["revision"], {"wake.acknowledgements": phrases}, [])
    assert result["values"]["wake"]["acknowledgements"] == phrases


def fake_speak(monkeypatch, spoken: list[str], voices: list[str | None] | None = None, *, fail: bool = False) -> None:
    async def speak(self, text, repo=None, voice=None):
        spoken.append(text)
        if voices is not None:
            voices.append(voice)
        if fail:
            raise SpeechError("speech_model_not_cached")

        async def gen():
            yield wav_header(16000)
            yield b"\x01\x00\x02\x00"

        return gen()

    monkeypatch.setattr(SpeechService, "speak", speak)


@pytest.mark.asyncio
async def test_acknowledge_random_no_repeat_and_header(api, monkeypatch) -> None:
    _, _, client = api
    set_phrases(["Alpha", "Beta"])
    config = ConfigFile()
    config.patch(config.read()["revision"], {"speech.voice": "Easton"}, [])
    spoken: list[str] = []
    voices: list[str | None] = []
    fake_speak(monkeypatch, spoken, voices)
    monkeypatch.setattr("nexus.wake.random.choice", lambda options: options[0])

    for expected in ("Alpha", "Beta", "Alpha"):
        response = await client.post("/api/wake/acknowledge", json={})
        assert response.status_code == 200, response.text
        assert response.headers["content-type"].startswith("audio/wav")
        assert response.headers["x-nexus-ack-text"] == expected
        assert response.content[:4] == b"RIFF"
    assert spoken == ["Alpha", "Beta", "Alpha"]
    assert voices == ["Easton", "Easton", "Easton"]


@pytest.mark.asyncio
async def test_acknowledge_empty_disables_and_tts_failure_is_204(api, monkeypatch) -> None:
    _, _, client = api
    spoken: list[str] = []
    fake_speak(monkeypatch, spoken)

    set_phrases([])
    response = await client.post("/api/wake/acknowledge", json={})
    assert response.status_code == 204
    assert "x-nexus-ack-text" not in response.headers

    set_phrases(["Yes?"])
    async def fail_speak(self, text, repo=None, voice=None):
        spoken.append(text)
        raise SpeechError("speech_model_not_cached")

    monkeypatch.setattr(SpeechService, "speak", fail_speak)
    response = await client.post("/api/wake/acknowledge", json={})
    assert response.status_code == 204


@pytest.mark.asyncio
async def test_acknowledge_holder_validation(api, monkeypatch) -> None:
    _, app, client = api
    set_phrases(["Yes?"])
    spoken: list[str] = []
    fake_speak(monkeypatch, spoken)
    await open_stream(app, client)
    token = await acquire(client)

    ok = await client.post("/api/wake/acknowledge", json={"token": token})
    assert ok.status_code == 200 and ok.headers["x-nexus-ack-text"] == "Yes?"
    # No token is still accepted (body may be `{}`).
    assert (await client.post("/api/wake/acknowledge", json={})).status_code == 200
    wrong = await client.post("/api/wake/acknowledge", json={"token": "wrong-token-123456"})
    assert wrong.status_code == 409 and wrong.json()["code"] == "not_holder"
    bad = await client.post("/api/wake/acknowledge", json={"token": "short"})
    assert bad.status_code == 400
    await client.post("/api/wake/listener/release", json={"token": token})
    stale = await client.post("/api/wake/acknowledge", json={"token": token})
    assert stale.status_code == 409 and stale.json()["code"] == "not_holder"
    assert len(spoken) == 2


@pytest.mark.asyncio
async def test_wake_lease_warms_and_release_resumes_idle(api, monkeypatch) -> None:
    _, app, client = api
    config = ConfigFile()
    config.patch(config.read()["revision"], {"speech.voice": "Easton"}, [])
    warmed = asyncio.Event()
    warm_calls: list[tuple[str | None, str | None]] = []
    holds: list[bool] = []

    async def warm(self, repo=None, voice=None):
        warm_calls.append((repo, voice))
        warmed.set()

    original_hold = SpeechService.set_wake_hold

    def record_hold(self, held):
        holds.append(held)
        original_hold(self, held)

    monkeypatch.setattr(SpeechService, "warm", warm)
    monkeypatch.setattr(SpeechService, "set_wake_hold", record_hold)

    async def wait_holds(expected: list[bool]) -> None:
        for _ in range(100):
            if holds == expected:
                return
            await asyncio.sleep(0.01)
        assert holds == expected

    await open_stream(app, client)
    token = await acquire(client)
    await asyncio.wait_for(warmed.wait(), 2.0)
    assert warm_calls[0][1] == "Easton"
    await wait_holds([True])
    await client.post("/api/wake/listener/release", json={"token": token})
    await wait_holds([True, False])

    clock = Clock()
    app.state.wake.monotonic = clock.monotonic
    await acquire(client)
    await asyncio.wait_for(warmed.wait(), 2.0)
    await wait_holds([True, False, True])
    clock.advance(LEASE_TTL_SECONDS + 1)
    app.state.wake.sweep()
    await wait_holds([True, False, True, False])


@pytest.mark.asyncio
async def test_duplex_transcribe_wrapper_forwards_prepare(tmp_path, monkeypatch) -> None:
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    (tmp_path / "home").mkdir()

    class FakeVoice:
        prepared = 0

        async def prepare(self):
            self.prepared += 1

    voice = FakeVoice()
    runtime = make_runtime(Store(tmp_path / "nexus.db"))
    try:
        build_app(runtime, token=TOKEN, url="http://test", voice_manager=voice)
        assert runtime.manager.duplex_transcribe is not None
        await runtime.manager.duplex_transcribe.prepare()
        assert voice.prepared == 1
    finally:
        runtime.store.close()


@pytest.mark.asyncio
async def test_wake_lease_hold_prepares_stt_and_warms_brain(api, monkeypatch) -> None:
    _, app, client = api
    prepared = asyncio.Event()
    warmed = asyncio.Event()
    calls: list[str] = []

    async def prepare(self):
        calls.append("stt")
        prepared.set()

    async def warm(self):
        calls.append("brain")
        warmed.set()

    monkeypatch.setattr(VoiceManager, "prepare", prepare)
    monkeypatch.setattr(CascadeBrain, "warm", warm)
    await open_stream(app, client)
    await acquire(client)
    await asyncio.wait_for(asyncio.gather(prepared.wait(), warmed.wait()), 2.0)
    assert sorted(calls) == ["brain", "stt"]


@pytest.mark.asyncio
async def test_wake_hold_from_plain_thread_schedules_idle(api, monkeypatch) -> None:
    _, app, _ = api
    loop = asyncio.get_running_loop()
    queue: asyncio.Queue[tuple[bool, SpeechService]] = asyncio.Queue()
    original_hold = SpeechService.set_wake_hold

    def record_hold(self, held):
        original_hold(self, held)
        loop.call_soon_threadsafe(queue.put_nowait, (held, self))

    monkeypatch.setattr(SpeechService, "set_wake_hold", record_hold)
    callback = app.state.wake._on_hold
    assert callback is not None

    def call_from_thread(held: bool) -> None:
        callback(held)

    thread = threading.Thread(target=call_from_thread, args=(True,))
    thread.start()
    thread.join()
    held, service = await asyncio.wait_for(queue.get(), 2.0)
    assert held is True and service.wake_held is True and service.idle is None

    class FakeWorker:
        returncode = None

        def kill(self) -> None:
            pass

    service.worker = FakeWorker()
    thread = threading.Thread(target=call_from_thread, args=(False,))
    thread.start()
    thread.join()
    held, service = await asyncio.wait_for(queue.get(), 2.0)
    assert held is False and service.wake_held is False
    assert service.idle is not None
    service.idle.cancel()
    service.idle = None
    service.unload()


FAKE_WORKER = '''
import sys
for line in sys.stdin:
    sys.stdout.buffer.write(b'{"rate":16000,"bytes":4}\\n' + b"\\x01\\x00\\x02\\x00")
    sys.stdout.buffer.write(b'{"done":true}\\n')
    sys.stdout.buffer.flush()
'''


@pytest.mark.asyncio
async def test_warm_loads_worker_and_hold_controls_idle(tmp_path, monkeypatch) -> None:
    script = tmp_path / "w.py"
    script.write_text(FAKE_WORKER)
    service = speech.SpeechService()

    # Use an explicit interpreter so the fake worker runs everywhere.
    async def start_python(repo):
        return await asyncio.create_subprocess_exec(
            "python3", str(script),
            stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, limit=1 << 20)

    monkeypatch.setattr(service, "_start", start_python)
    service.set_wake_hold(True)
    await service.warm("repo-a")
    assert not service.busy
    assert service.wake_held is True
    assert service.worker is not None and service.model_in_worker == "repo-a"
    assert service.idle is None

    stream = await service.speak("hello", "repo-a")
    data = b"".join([chunk async for chunk in stream])
    assert data[:4] == b"RIFF" and service.idle is None

    service.set_wake_hold(False)
    assert service.idle is not None
    service.set_wake_hold(True)
    assert service.idle is None
    service.unload()


def test_wake_ack_config_normalizes(tmp_path) -> None:
    config = ConfigFile(tmp_path / "config.toml")
    defaults = config.read()["values"]["wake"]["acknowledgements"]
    assert defaults == ["Yes?", "Mm-hm?", "I'm here.", "Go ahead."]

    long = "x" * 60
    many = [" Yes? ", "", "   ", long] + [f"p{i}" for i in range(20)]
    result = config.patch(config.read()["revision"], {"wake.acknowledgements": many}, [])
    values = result["values"]["wake"]["acknowledgements"]
    assert values[0] == "Yes?" and values[1] == "x" * 40
    assert len(values) == 10 and all(len(value) <= 40 for value in values)

    result = config.patch(result["revision"], {"wake.acknowledgements": []}, [])
    assert result["values"]["wake"]["acknowledgements"] == []
    for bad in ("Yes?", [1], [None]):
        with pytest.raises(ValueError):
            config.patch(result["revision"], {"wake.acknowledgements": bad}, [])

    config.path.write_text('[wake]\nacknowledgements = ["  Hi  ", "", " "]\n')
    assert config.read()["values"]["wake"]["acknowledgements"] == ["Hi"]
