"""Cascade Manager voice adapter: config, live_start dispatch, audio pipeline, delegation and recording."""
from __future__ import annotations

import asyncio
import json
import logging
import sys
import wave
from array import array
from collections import deque
from pathlib import Path
from typing import Any

import numpy as np
import pytest
from manager_support import Harness, until

from nexus.config import DEFAULTS, ConfigFile
from nexus.manager.live import cascade as cascade_module
from nexus.manager.live.backchannel import is_backchannel_text
from nexus.manager.live.cascade import ACK_PHRASES, CascadeVoice
from nexus.manager.live.cascade_brain import Clause, Delegated
from nexus.voice.speech import wav_header


class Socket:
    def __init__(self) -> None:
        self.inbox: asyncio.Queue[dict[str, Any]] = asyncio.Queue()
        self.sent_bytes: list[bytes] = []
        self.sent_text: list[str] = []
        self.closed: int | None = None

    async def receive(self) -> dict[str, Any]:
        return await self.inbox.get()

    async def send_bytes(self, data: bytes) -> None:
        self.sent_bytes.append(bytes(data))

    async def send_text(self, text: str) -> None:
        self.sent_text.append(text)

    async def close(self, code: int = 1000) -> None:
        self.closed = code

    def feed_audio(self, pcm: bytes) -> None:
        self.inbox.put_nowait({"type": "websocket.receive", "bytes": pcm})

    def disconnect(self) -> None:
        self.inbox.put_nowait({"type": "websocket.disconnect"})


class FakeDetector:
    """Speech while the audio is loud; a silent chunk ends the utterance."""

    def __init__(self, max_pause_ms: int | None = None) -> None:
        self.max_pause_ms = max_pause_ms
        self.speech_prob = 0.0
        self.in_speech = False
        self._started = False
        self._chunks: list[np.ndarray] = []
        self._progressed = False

    def reset(self) -> None:
        self.speech_prob = 0.0
        self.in_speech = False
        self._started = False
        self._chunks = []
        self._progressed = False

    def feed(self, samples: np.ndarray) -> list[Any]:
        samples = np.asarray(samples, dtype=np.float32)
        loud = float(np.abs(samples).mean()) > 0.05
        events: list[Any] = []
        if loud:
            self.speech_prob = 0.95
            self.in_speech = True
            if not self._started:
                self._started = True
                events.append(cascade_module.SpeechStarted(t=0.0))
            self._chunks.append(samples.copy())
            if not self._progressed and len(self._chunks) >= 3:
                self._progressed = True
                events.append(cascade_module.SpeechProgress(t=0.0, audio=np.concatenate(self._chunks)))
        else:
            self.speech_prob = 0.0
            self.in_speech = False
            if self._started and self._chunks:
                audio = np.concatenate(self._chunks)
                self._started = False
                self._chunks = []
                self._progressed = False
                events.append(cascade_module.TurnEnded(t=0.0, audio=audio, p_complete=0.9, reason="timeout"))
        return events


class FakeSpeech:
    def __init__(self, duration: Any = 0.04, rate: int = 24000) -> None:
        self.rate = rate
        self.duration = duration
        self.calls: list[str] = []
        self.stopped = 0
        self.unloaded = 0

    def speak(self, text: str):
        self.calls.append(text)
        seconds = self.duration(text) if callable(self.duration) else float(self.duration)
        samples = max(1, int(self.rate * seconds))
        pcm = array("h", [1200] * samples).tobytes()

        async def gen():
            yield wav_header(self.rate)
            yield pcm

        return gen()

    def stop(self) -> bool:
        self.stopped += 1
        return True

    def unload(self) -> None:
        self.unloaded += 1


class FakeTranscribe:
    def __init__(self, text: str = "what is the weather", texts: list[str] | None = None) -> None:
        self.text = text
        self.texts = deque(texts) if texts is not None else None
        self.calls: list[bytes] = []
        self.prepared = 0

    async def prepare(self) -> None:
        self.prepared += 1

    async def __call__(self, wav: bytes) -> str:
        self.calls.append(wav)
        if self.texts is not None:
            return self.texts.popleft() if self.texts else ""
        return self.text


class FakeBrain:
    def __init__(self, replies: list[list[Any]] | None = None, *, block_first: bool = False) -> None:
        self.replies = deque(replies or [])
        self.reply_texts: list[str] = []
        self.prefills: list[str] = []
        self.warmed = 0
        self.spoken_calls: list[tuple[str, bool]] = []
        self.added: list[tuple[str, str]] = []
        self.pending_announce: list[Clause] = []
        self.announce_count = 0
        self.announce_gate: list[bool] = []
        self.retract_calls = 0
        self.block_first = block_first
        self.first_started = asyncio.Event()
        self.first_gate = asyncio.Event()

    async def warm(self) -> None:
        self.warmed += 1

    async def prefill(self, text: str) -> None:
        self.prefills.append(text)

    def reply(self, user_text: str):
        self.reply_texts.append(user_text)
        first = len(self.reply_texts) == 1
        items = list(self.replies.popleft()) if self.replies else []

        async def gen():
            if first and self.block_first:
                self.first_started.set()
                await self.first_gate.wait()
            for item in items:
                yield item

        return gen()

    def retract_last_turn(self) -> None:
        self.retract_calls += 1

    def add_result(self, delegation_id: str, text: str) -> None:
        self.added.append((delegation_id, text))
        self.pending_announce.append(Clause(f"Result: {text}"))

    def should_announce(self, *, now: float, user_speech_prob: float, bot_speaking: bool) -> bool:
        del now
        if not self.pending_announce or bot_speaking:
            return False
        return user_speech_prob < 0.5

    def announce(self):
        self.announce_count += 1
        items = list(self.pending_announce)
        self.pending_announce.clear()

        async def gen():
            for item in items:
                yield item

        return gen()

    def spoken(self, text: str, *, interrupted: bool) -> None:
        self.spoken_calls.append((text, interrupted))


class FakeCall:
    active = True
    listening = False
    speaking = False
    turns = 0
    call_id = "call_test"


class FakeSvc:
    def __init__(self, settings: dict[str, Any] | None = None) -> None:
        self._settings = {"record_calls": False} | (settings or {})
        self.transcripts: list[str] = []
        self.utterances: list[tuple[str, str]] = []
        self.activity: list[str | None] = []

    def settings(self) -> dict[str, Any]:
        return self._settings

    def note_activity(self, call_id: str | None = None) -> None:
        self.activity.append(call_id)

    def voice_transcript(self, call: Any, text: str) -> None:
        self.transcripts.append(text)

    def live_utterance(self, call: Any, text: str, delegation_id: str) -> None:
        self.utterances.append((delegation_id, text))


LOUD = array("h", [8000 if i % 2 else -8000 for i in range(960)]).tobytes()  # 20 ms at 24 kHz
QUIET = bytes(960 * 2)


async def send_speech(socket: Socket, *, frames: int = 2) -> None:
    for _ in range(frames):
        socket.feed_audio(LOUD)
    socket.feed_audio(QUIET)


async def make_voice(
    tmp_path: Path,
    *,
    replies: list[list[Any]] | None = None,
    brain: FakeBrain | None = None,
    speech: FakeSpeech | None = None,
    transcribe_text: str = "what is the weather",
    transcribe_texts: list[str] | None = None,
    settings: dict[str, Any] | None = None,
    pace_s: float = 0.001,
    recorder_root: Path | None = None,
    detector_factory: Any = None,
) -> tuple[CascadeVoice, FakeBrain, FakeSpeech, FakeTranscribe, FakeSvc, Socket, asyncio.Task[Any]]:
    brain = brain or FakeBrain(replies)
    speech = speech or FakeSpeech()
    transcribe = FakeTranscribe(transcribe_text, transcribe_texts)
    svc = FakeSvc(settings)
    voice = CascadeVoice(
        svc,
        FakeCall(),
        brain=brain,
        speech=speech,
        transcribe=transcribe,
        detector_factory=detector_factory or FakeDetector,
        pace_s=pace_s,
        recorder_root=recorder_root,
    )
    await voice.open()
    await until(lambda: voice._detector is not None, what="the detector to load")
    await until(lambda: len(voice._ack_clips) == len(ACK_PHRASES), what="ack clips to pre-synthesize")
    socket = Socket()
    task = asyncio.ensure_future(voice.attach_client(socket))
    return voice, brain, speech, transcribe, svc, socket, task


def test_config_accepts_cascade_mode_and_keys(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    defaults = DEFAULTS["manager"]
    assert defaults["cascade_url"] == "http://100.96.162.55:8081/v1"
    assert defaults["cascade_model"] == "/Users/santa/repos/voice-cascade-bench/minicpm5-mlx"
    assert defaults["cascade_backend"] == "mlx"
    assert defaults["cascade_reasoning_effort"] == ""
    assert defaults["cascade_extra_body"] == {
        "enable_thinking": False, "temperature": 0.7, "top_p": 0.8, "top_k": 20, "presence_penalty": 1.5,
    }
    read = ConfigFile().read()
    assert read["values"]["manager"]["mode"] == "duplex"
    assert read["values"]["manager"]["cascade_url"] == "http://100.96.162.55:8081/v1"
    assert read["values"]["manager"]["cascade_model"] == "/Users/santa/repos/voice-cascade-bench/minicpm5-mlx"
    assert read["values"]["manager"]["cascade_backend"] == "mlx"
    assert read["values"]["manager"]["cascade_reasoning_effort"] == ""
    assert read["values"]["manager"]["cascade_extra_body"] == defaults["cascade_extra_body"]
    config = ConfigFile()
    revision = config.patch(read["revision"], {"manager.mode": "cascade",
                                               "manager.cascade_url": "http://127.0.0.1:8081/v1",
                                               "manager.cascade_model": "loyal",
                                               "manager.cascade_backend": "llamacpp",
                                               "manager.cascade_reasoning_effort": "low",
                                               "manager.cascade_extra_body": {"temperature": 0.2}}, [])
    values = config.read()["values"]["manager"]
    assert values["mode"] == "cascade"
    assert values["cascade_url"] == "http://127.0.0.1:8081/v1"
    assert values["cascade_backend"] == "llamacpp"
    assert values["cascade_reasoning_effort"] == "low"
    assert values["cascade_extra_body"] == {"temperature": 0.2}
    for bad in ("ws://127.0.0.1:8081/v1", "http://user:pass@host/v1", "http://bad host/v1", "ftp://host/v1"):
        with pytest.raises(ValueError):
            config.patch(revision, {"manager.cascade_url": bad}, [])
    with pytest.raises(ValueError):
        config.patch(revision, {"manager.cascade_model": ""}, [])
    with pytest.raises(ValueError):
        config.patch(revision, {"manager.cascade_backend": "vllm"}, [])
    with pytest.raises(ValueError):
        config.patch(revision, {"manager.cascade_reasoning_effort": "extreme"}, [])


async def test_live_start_builds_cascade_voice(tmp_path, monkeypatch):
    monkeypatch.setattr(cascade_module, "load_turn_models", lambda: object())
    monkeypatch.setattr(cascade_module, "TurnDetector", lambda models, max_pause_ms=0: FakeDetector(max_pause_ms))
    from nexus.voice import speech as speech_module

    monkeypatch.setattr(speech_module, "SpeechService", lambda repo=None, voice=None: FakeSpeech())
    h = Harness(tmp_path, monkeypatch, mode="cascade", cascade_url="http://127.0.0.1:8081/v1",
                cascade_model="loyal")
    try:
        h.store.set_preference("model.last", "mock/hello")
        h.manager.duplex_transcribe = FakeTranscribe()
        h.open_stream()
        await h.start()
        response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
        assert response.status_code == 200, response.text
        voice = h.manager.live
        assert isinstance(voice, CascadeVoice)
        assert voice.url == "http://127.0.0.1:8081/v1" and voice.model == "loyal"
        assert voice.brain.config.backend == "mlx"
        assert voice.brain.config.reasoning_effort == ""
        assert voice.brain.config.extra_body == {
            "enable_thinking": False, "temperature": 0.7, "top_p": 0.8, "top_k": 20, "presence_penalty": 1.5,
        }
        assert voice.brain.config.max_tokens == 400
        await until(lambda: voice._detector is not None, what="cascade detector to load")
        await voice.close("test")
    finally:
        await h.close()


async def test_live_start_builds_llamacpp_cascade_voice_from_settings(tmp_path, monkeypatch):
    monkeypatch.setattr(cascade_module, "load_turn_models", lambda: object())
    monkeypatch.setattr(cascade_module, "TurnDetector", lambda models, max_pause_ms=0: FakeDetector(max_pause_ms))
    from nexus.voice import speech as speech_module

    monkeypatch.setattr(speech_module, "SpeechService", lambda repo=None, voice=None: FakeSpeech())
    h = Harness(tmp_path, monkeypatch, mode="cascade", cascade_url="http://127.0.0.1:8081/v1",
                cascade_model="loyal", cascade_backend="llamacpp", cascade_reasoning_effort="low")
    try:
        h.store.set_preference("model.last", "mock/hello")
        h.manager.duplex_transcribe = FakeTranscribe()
        h.open_stream()
        await h.start()
        response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
        assert response.status_code == 200, response.text
        voice = h.manager.live
        assert isinstance(voice, CascadeVoice)
        assert voice.brain.config.backend == "llamacpp"
        assert voice.brain.config.model == "loyal"
        assert voice.brain.config.reasoning_effort == "low"
        await until(lambda: voice._detector is not None, what="cascade detector to load")
        await voice.close("test")
    finally:
        await h.close()


async def test_speech_caption_reply_clauses_to_24k_pcm(tmp_path):
    voice, brain, _speech, transcribe, svc, socket, task = await make_voice(
        tmp_path, replies=[[Clause("Hello there."), Clause("Second part.")]], transcribe_text="hello manager")
    try:
        await send_speech(socket)
        await until(lambda: brain.reply_texts == ["hello manager"], what="the brain reply")
        await until(lambda: len(voice.turn_timings) == 1, what="turn timing")
        await until(lambda: len(socket.sent_bytes) >= 2, what="PCM out to the client")
        assert svc.transcripts == ["hello manager"]
        assert voice.captions == ["hello manager"]
        assert brain.spoken_calls[-1] == ("Hello there. Second part.", False)
        assert any(sample != b"" for sample in socket.sent_bytes)
        # FakeSpeech emits 24 kHz WAV; resampling to 24 kHz preserves the stream length and adds no header.
        total = sum(len(chunk) for chunk in socket.sent_bytes)
        assert total == 2 * int(24000 * 0.04) * 2
        timing = voice.turn_timings[0]
        assert timing["t_first_token"] >= timing["t_stt_done"] >= timing["t_turn_end"]
        assert timing["t_first_audio_sent"] >= timing["t_first_token"]
        assert brain.warmed == 1 and transcribe.prepared == 1
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_turn_and_prepare_timing_logged(tmp_path, caplog):
    caplog.set_level(logging.INFO, logger="nexus.manager.live.cascade")
    voice, _brain, _speech, _transcribe, _svc, socket, task = await make_voice(
        tmp_path, replies=[[Clause("Hello there.")]], transcribe_text="hello")
    try:
        await send_speech(socket)
        await until(lambda: len(voice.turn_timings) == 1, what="turn timing")
        lines = [record.getMessage() for record in caplog.records]
        prepare = next(line for line in lines if line.startswith("cascade prepare call="))
        turn = next(line for line in lines if line.startswith("cascade turn timing call="))
        assert "call=call_test" in prepare and "call=call_test" in turn
        for field in ("models_ms=", "backchannel_ms=", "brain_ms=", "stt_ms=", "acks_ms=", "total_ms="):
            assert field in prepare
        for field in ("endpoint_ms=", "stt_ms=", "first_clause_ms=", "tts_first_ms=", "total_ms="):
            assert field in turn
        timing = voice.turn_timings[0]
        assert timing["stt_ms"] >= 0 and timing["endpoint_ms"] >= 0
        assert timing["first_clause_ms"] >= timing["stt_ms"]
        assert timing["tts_first_ms"] >= 0 and timing["total_ms"] >= timing["first_clause_ms"]
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_delegated_ack_plays_clip_and_calls_manager(tmp_path):
    voice, brain, speech, _transcribe, svc, socket, task = await make_voice(
        tmp_path, replies=[[Delegated(id="d1", text="check the weather", ack=True)]])
    try:
        await send_speech(socket)
        await until(lambda: svc.utterances == [("d1", "check the weather")], what="Manager delegation")
        await until(lambda: len(socket.sent_bytes) >= 1, what="the cached ack clip")
        await until(lambda: any(interrupted is False for _, interrupted in brain.spoken_calls),
                    what="the ack playback to finish")
        assert len(speech.calls) == len(ACK_PHRASES)  # only the pre-synthesized clips were used
        assert brain.spoken_calls[-1] == ("", False)
        # Tool-only turns still time the delegation item and the ack audio sent for it.
        await until(lambda: len(voice.turn_timings) == 1, what="tool-only turn timing")
        timing = voice.turn_timings[0]
        assert timing["t_first_token"] is not None and timing["t_first_audio_sent"] is not None
        assert timing["t_first_audio_sent"] >= timing["t_first_token"]
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_manager_completion_adds_result_and_announces_when_quiet(tmp_path):
    voice, brain, speech, _transcribe, svc, socket, task = await make_voice(
        tmp_path, replies=[[Delegated(id="d1", text="check the weather", ack=True)]])
    try:
        await send_speech(socket)
        await until(lambda: svc.utterances, what="delegation")
        await until(lambda: voice._output_task is None, what="ack playback done")
        voice._detector.speech_prob = 0.9  # user speaking: do not announce yet
        voice.speak("It is sunny.", "d1")
        voice.turn_done("d1", True, None)
        assert brain.added == [("d1", "It is sunny.")]
        await asyncio.sleep(0.25)
        assert brain.announce_count == 0
        voice._detector.speech_prob = 0.0
        await until(lambda: brain.announce_count == 1, what="announcement")
        await until(lambda: "Result: It is sunny." in speech.calls, what="announcement TTS")
        await until(lambda: len(voice.replies) == 1 and voice.replies[0] == "Result: It is sunny.",
                    what="announcement playback")
        assert brain.spoken_calls[-1] == ("Result: It is sunny.", False)
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_barge_in_clears_output_and_reports_played_text(tmp_path):
    text = "This is a very long reply that keeps going for a while."
    speech = FakeSpeech(duration=lambda t: 2.0 if t == text else 0.04)
    voice, brain, speech, _transcribe, _svc, socket, task = await make_voice(
        tmp_path, replies=[[Clause(text)]], speech=speech, pace_s=0.01)
    try:
        await send_speech(socket)
        await until(lambda: brain.reply_texts, what="reply started")
        # Wait until more than half the clause has been sent (2 s = 50 frames at 40 ms).
        await until(lambda: len(socket.sent_bytes) >= 26, what="half the clause played")
        for _ in range(22):  # 440 ms of loud speech while the bot is speaking
            socket.feed_audio(LOUD)
        await until(lambda: any(interrupted for _, interrupted in brain.spoken_calls), what="barge-in spoken report")
        await until(lambda: "clear" in socket.sent_text, what="client clear")
        played, interrupted = brain.spoken_calls[-1]
        assert interrupted is True
        assert played == text
        assert voice._output_task is None
        assert speech.stopped >= 1
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_barge_stops_on_vad_onset_without_smart_turn_end(tmp_path):
    text = "This is a very long reply that keeps going for a while."
    speech = FakeSpeech(duration=lambda t: 2.0 if t == text else 0.04)
    voice, brain, speech, _transcribe, _svc, socket, task = await make_voice(
        tmp_path, replies=[[Clause(text)]], speech=speech, pace_s=0.01)
    try:
        await send_speech(socket)
        await until(lambda: brain.reply_texts, what="reply started")
        await until(lambda: len(socket.sent_bytes) >= 5, what="reply audio playing")
        # 7 x 40 ms of VAD speech = 280 ms: stops on onset, without waiting for turn end.
        for _ in range(7):
            socket.feed_audio(LOUD)
            await asyncio.sleep(0.005)
        await until(lambda: "clear" in socket.sent_text, what="barge clear at VAD onset")
        await until(lambda: voice._output_task is None, what="reply cancelled")
        assert brain.spoken_calls and brain.spoken_calls[-1][1] is True
        assert speech.stopped >= 1
        assert voice.stats["stop_speaking"] >= 1
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_backchannel_overlap_does_not_barge_and_turn_end_is_ignored(tmp_path):
    text = "This is a very long reply that keeps going for a while."
    speech = FakeSpeech(duration=lambda t: 2.0 if t == text else 0.04)
    voice, brain, speech, _transcribe, _svc, socket, task = await make_voice(
        tmp_path, replies=[[Clause(text)]], speech=speech,
        transcribe_texts=["what is the weather"] + ["mm-hm"] * 8, pace_s=0.01)
    voice._is_backchannel = lambda audio, *, speaking: True
    try:
        await send_speech(socket)
        await until(lambda: brain.reply_texts, what="reply started")
        for _ in range(20):
            socket.feed_audio(LOUD)
            await asyncio.sleep(0.004)
        assert "clear" not in socket.sent_text
        assert brain.spoken_calls == []
        assert "resume" in socket.sent_text
        assert voice._output_task is not None
        # Quiet ends the overlapping utterance; STT says "mm-hm" so it is not a new turn or barge.
        socket.feed_audio(QUIET)
        await until(lambda: voice.stats["backchannel.turn"] >= 1, what="backchannel turn ignored")
        assert "clear" not in socket.sent_text
        assert brain.reply_texts == ["what is the weather"]
        assert voice._output_task is not None
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


def test_backchannel_text_word_list():
    for text in ("mm-hm", "Mm hm.", "yeah", "Okay.", "right", "uh-huh", "sure", "got it"):
        assert is_backchannel_text(text), text
    for text in ("Hold on, wait a second.", "No, stop.", "What is the latest Mac Mini price?", "", "okay stop"):
        assert not is_backchannel_text(text), text


async def test_recorder_writes_cascade_events(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS_MANAGER_RECORD", "1")
    root = tmp_path / "recordings"
    brain = FakeBrain([[Clause("Sure."), Delegated(id="d7", text="do the thing", ack=False)]])
    speech = FakeSpeech()
    transcribe = FakeTranscribe("please do the thing")
    svc = FakeSvc({"record_calls": True})
    voice = CascadeVoice(svc, FakeCall(), brain=brain, speech=speech, transcribe=transcribe,
                         detector_factory=FakeDetector, pace_s=0.001, recorder_root=root)
    await voice.open()
    await until(lambda: voice._detector is not None and len(voice._ack_clips) == len(ACK_PHRASES),
                what="cascade prepare")
    socket = Socket()
    task = asyncio.ensure_future(voice.attach_client(socket))
    try:
        await send_speech(socket)
        await until(lambda: svc.utterances, what="delegation")
        await until(lambda: voice._output_task is None, what="reply played")
        voice.speak("Done.", "d7")
        voice.turn_done("d7", True, None)
        await until(lambda: brain.announce_count == 1 and voice._output_task is None, what="announcement")
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("done")

    dirs = list(root.iterdir())
    assert len(dirs) == 1 and dirs[0].name.endswith("-cascade")
    assert {"input.wav", "output.wav", "events.jsonl"} <= {p.name for p in dirs[0].iterdir()}
    events = [json.loads(line) for line in (dirs[0] / "events.jsonl").read_text().splitlines()]
    names = [event["event"] for event in events]
    for required in ("call.start", "user.caption", "model.transcript", "delegation.request", "manager.say",
                     "delegation.result", "turn.timing", "call.end"):
        assert required in names, required
    assert names[-1] == "call.end"
    with wave.open(str(dirs[0] / "input.wav"), "rb") as handle:
        assert handle.getframerate() == 24000 and handle.getnframes() > 0
    with wave.open(str(dirs[0] / "output.wav"), "rb") as handle:
        assert handle.getframerate() == 24000 and handle.getnframes() > 0
    caption = next(e for e in events if e["event"] == "user.caption")
    assert caption["text"] == "please do the thing"
    timing = next(e for e in events if e["event"] == "turn.timing")
    assert timing["t_turn_end"] <= timing["t_stt_done"] <= timing["t_first_token"] <= timing["t_first_audio_sent"]


async def test_fragments_resume_before_audio_merges_and_replies_to_joined_text(tmp_path):
    brain = FakeBrain([[Clause("first reply")], [Clause("Merged reply.")]], block_first=True)
    voice, brain, speech, _transcribe, svc, socket, task = await make_voice(
        tmp_path, brain=brain, transcribe_texts=["Can you tell me what's the", "weather in Bangalore?"])
    try:
        await send_speech(socket)
        await until(lambda: brain.reply_texts == ["Can you tell me what's the"], what="first fragment reply")
        await until(lambda: brain.first_started.is_set(), what="reply in flight")
        assert socket.sent_bytes == [] and voice.captions == []

        await send_speech(socket)  # user resumes well inside merge_window_s
        await until(lambda: len(brain.reply_texts) == 2, what="merged reply")
        joined = "Can you tell me what's the weather in Bangalore?"
        assert brain.reply_texts[1] == joined
        assert brain.retract_calls == 1
        await until(lambda: voice.replies == ["Merged reply."], what="merged reply played")
        await until(lambda: len(voice.turn_timings) == 1, what="one turn timing")
        assert voice.captions == [joined]
        assert svc.transcripts == [joined]
        assert "first reply" not in speech.calls
        assert brain.spoken_calls[-1] == ("Merged reply.", False)
        assert voice.turn_timings[0]["caption"] == joined
        assert voice.stats["turn.merge"] >= 1
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_resume_after_audio_started_takes_normal_barge_path(tmp_path):
    text = "A long first reply that is playing."
    speech = FakeSpeech(duration=lambda t: 2.0 if t == text else 0.04)
    brain = FakeBrain([[Clause(text)]])
    voice, brain, speech, _transcribe, _svc, socket, task = await make_voice(
        tmp_path, brain=brain, speech=speech, pace_s=0.01)
    try:
        await send_speech(socket)
        await until(lambda: brain.reply_texts, what="reply started")
        await until(lambda: len(socket.sent_bytes) >= 26, what="half the clause played")
        assert voice.captions == ["what is the weather"]
        assert voice._last_turn is None  # audio start committed the turn
        for _ in range(22):  # 440 ms of user speech over the bot
            socket.feed_audio(LOUD)
        await until(lambda: any(interrupted for _, interrupted in brain.spoken_calls), what="barge-in")
        assert brain.retract_calls == 0
        assert voice.stats.get("turn.merge", 0) == 0
        assert brain.spoken_calls[-1] == (text, True)
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_delegated_handoff_held_then_sent_once_with_joined_text(tmp_path):
    brain = FakeBrain([
        [Delegated(id="d_old", text="partial weather question", ack=True)],
        [Delegated(id="d1", text="What is the weather in Bangalore?", ack=True)],
    ], block_first=True)
    voice, brain, _speech, _transcribe, svc, socket, task = await make_voice(
        tmp_path, brain=brain, transcribe_texts=["Can you tell me what's the", "weather in Bangalore?"])
    try:
        await send_speech(socket)
        await until(lambda: brain.first_started.is_set(), what="first reply in flight")
        await send_speech(socket)
        await until(lambda: len(brain.reply_texts) == 2, what="second fragment reply")
        joined = "Can you tell me what's the weather in Bangalore?"
        assert brain.reply_texts[1] == joined
        assert brain.retract_calls == 1
        # The ack may play at once, but the Manager hand-off waits for the merge window to commit.
        await until(lambda: voice._pending_delegations == {"d1"}, what="delegation registered")
        await asyncio.sleep(0.4)
        assert svc.utterances == []
        assert voice.captions == []
        await until(lambda: svc.utterances, timeout=4, what="held handoff released")
        assert svc.utterances == [("d1", "What is the weather in Bangalore?")]
        assert voice.captions == [joined]
        assert svc.transcripts == [joined]
        assert all(did != "d_old" for did, _ in svc.utterances)
        await asyncio.sleep(1.0)
        assert len(svc.utterances) == 1
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")


async def test_brain_retract_last_turn_restores_history_after_clause_and_delegation():
    from test_manager_cascade_brain import content_sse, make_brain, tool_sse

    brain, _server, _delegated, _ = make_brain([content_sse(["Hello ", "there."])])
    before = [dict(msg) for msg in brain._messages]
    stream = brain.reply("fragment")
    first = await anext(stream)
    assert first == Clause("Hello there.")
    await stream.aclose()
    assert len(brain._messages) > len(before)
    brain.retract_last_turn()
    assert brain._messages == before
    assert brain.pending() == []

    brain, _server, delegated, _ = make_brain([tool_sse("check the weather")])
    before = [dict(msg) for msg in brain._messages]
    stream = brain.reply("fragment")
    item = await anext(stream)
    assert isinstance(item, Delegated) and item.text == "check the weather"
    await stream.aclose()
    assert len(brain._messages) > len(before)
    assert brain.pending() == ["d1"]
    brain.retract_last_turn()
    assert brain._messages == before
    assert brain.pending() == []
    assert len(delegated) == 1  # the callback itself is the caller's to defer/hold


async def test_retract_reapplies_result_arriving_during_inflight_fragment_reply():
    from test_manager_cascade_brain import content_sse, make_brain, tool_sse

    brain, _server, _delegated, _ = make_brain([
        tool_sse("old request"),
        content_sse(["Partial fragment reply."]),
        content_sse(["The old result is sunny."]),
    ])
    first = await anext(brain.reply("old question"))
    assert isinstance(first, Delegated)
    brain.spoken("", interrupted=False)
    assert brain.pending() == ["d1"]

    stream = brain.reply("fragment")
    clause = await anext(stream)
    assert clause == Clause("Partial fragment reply.")
    brain.add_result("d1", "It is sunny.")  # arrives while the fragment reply is in flight
    await stream.aclose()
    brain.retract_last_turn()

    results = [
        msg for msg in brain._messages
        if msg.get("role") == "user" and str(msg.get("content", "")).startswith('[Result for "old request"]')
    ]
    assert len(results) == 1
    assert "It is sunny." in results[0]["content"]
    assert brain.pending() == []
    assert len(brain._announce_queue) == 1

    announced = [item async for item in brain.announce()]
    assert announced == [Clause("The old result is sunny.")]
    assert not brain._announce_queue
    assert [item async for item in brain.announce()] == []


async def test_cascade_start_without_voice_dependencies_raises_clear_conflict(tmp_path, monkeypatch):
    import builtins

    from nexus.manager.live import cascade as cascade_mod
    from nexus.runtime import Conflict

    h = Harness(tmp_path, monkeypatch, mode="cascade")
    try:
        h.store.set_preference("model.last", "mock/hello")
        h.open_stream()
        await h.start()

        def blocked(name, *args, **kwargs):
            if name in ("nexus.manager.live.cascade", "numpy"):
                raise ModuleNotFoundError("No module named 'numpy'", name="numpy")
            return real_import(name, *args, **kwargs)

        real_import = builtins.__import__
        # Ensure the lazy import actually runs even though the test suite loaded the module earlier.
        monkeypatch.setattr(builtins, "__import__", blocked)
        monkeypatch.delitem(sys.modules, cascade_mod.__name__, raising=False)
        with pytest.raises(Conflict) as info:
            await h.manager.live_start(h.stream.stream_id)
        assert info.value.code == "voice_dependency_missing"
        assert "voice extra" in str(info.value)
    finally:
        await h.close()


async def test_cascade_vad_speech_and_tts_audio_reset_the_idle_clock(tmp_path):
    voice, _brain, _speech, _transcribe, svc, socket, task = await make_voice(
        tmp_path, replies=[[Clause("Hello there.")]])
    try:
        await send_speech(socket)
        await until(lambda: svc.activity, what="the speech-started activity")
        assert set(svc.activity) == {"call_test"}
        await until(lambda: voice.replies, what="the reply audio to play")
        assert svc.activity.count("call_test") >= 2
    finally:
        socket.disconnect()
        await asyncio.wait_for(task, 2)
        await voice.close("test")
