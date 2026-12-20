"""Cascade Manager voice: Core-side turn detection, STT and TTS with a remote LLM (Inkling 2 Mini by default).

The client audio socket is the same one duplex and GPT-Live use (`/api/manager/live/audio`, PCM16 mono 24 kHz both
ways). Inbound mic audio is resampled to 16 kHz and fed to Silero VAD + Smart Turn; an utterance is transcribed by
Cohere (`VoiceManager.transcribe`), answered by `CascadeBrain` (the remote cascade LLM: Inkling 2 Mini on
mlx-vlm by default, Loyal on llama.cpp) and streamed back clause by
clause through Phonon TTS. Delegated requests go to the unchanged Manager (`svc.live_utterance`); the Manager's
sentences come back through `speak`/`turn_done` and are handed to the brain, which announces results when the user and
the voice are quiet.
"""
from __future__ import annotations

import asyncio
import contextlib
import inspect
import logging
import struct
import time
from collections import Counter, deque
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np

from ...config import (
    CASCADE_BACKEND_DEFAULT,
    CASCADE_EXTRA_BODY_DEFAULT,
    CASCADE_MODEL_DEFAULT,
    CASCADE_REASONING_EFFORT_DEFAULT,
    CASCADE_URL_DEFAULT,
)
from ..redact import redact
from .backchannel import (
    BACKCHANNEL_MAX_OVERLAP_S,
    BackchannelModel,
    is_backchannel_text,
    load_backchannel_model,
)
from .cascade_brain import CascadeBrain, Clause, Delegated, LlmConfig
from .cascade_prompt import SYSTEM_PROMPT
from .duplex import StreamResampler, _local_transcribe
from .media import RATE
from .prompt import with_context
from .recorder import Recorder, recording_enabled
from .turn import (
    SpeechPaused,
    SpeechProgress,
    SpeechStarted,
    TurnDetector,
    TurnEnded,
    load_turn_models,
)

log = logging.getLogger(__name__)

CASCADE_MAX_PAUSE_MS = 800
OUTPUT_RATE = RATE
INPUT_RATE = 16000
OUT_FRAME_SAMPLES = 960  # 40 ms at 24 kHz per paced client frame
BARGE_IN_SPEECH_S = 0.25
MERGE_WINDOW_S = 1.5
MERGE_SPEECH_S = 0.15
TICKER_S = 0.1
MAX_RESULT_CHARS = 2000
ACK_PHRASES = (
    "Sure, let me check on that.",
    "Got it, one sec.",
    "Okay, checking.",
    "On it.",
)

_CLEAR = object()


def _pcm16_wav(audio: np.ndarray, rate: int = INPUT_RATE) -> bytes:
    """Standard mono PCM16 WAV from float32 [-1, 1] samples."""
    samples = np.clip(np.asarray(audio, dtype=np.float32), -1.0, 1.0)
    pcm = (samples * 32767.0).astype("<i2").tobytes()
    size = len(pcm)
    header = (
        b"RIFF" + struct.pack("<I", 36 + size) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16)
        + b"data" + struct.pack("<I", size)
    )
    return header + pcm


def _parse_wav_rate(header: bytes) -> int:
    if len(header) < 28:
        return OUTPUT_RATE
    return int.from_bytes(header[24:28], "little") or OUTPUT_RATE


def _transcribe_text(result: Any) -> str:
    text = result.text if hasattr(result, "text") else result
    return text.strip() if isinstance(text, str) else ""


def _call_id(call: Any) -> str:
    return str(getattr(call, "call_id", "") or "-")


def _elapsed_ms(started: float) -> float:
    return round((time.monotonic() - started) * 1000.0, 1)


def _span_ms(started: float | None, ended: float | None) -> float | None:
    if started is None or ended is None:
        return None
    return round((ended - started) * 1000.0, 1)


@dataclass
class _PlaybackToken:
    text: str | None  # None for acks (not part of the spoken assistant text)
    total: int
    sent: int = 0

    @property
    def complete(self) -> bool:
        return self.sent >= self.total


@dataclass
class _Turn:
    """One user utterance (possibly several merged fragments) and its reply state."""

    text: str
    t_ended: float
    timing: dict[str, Any] | None
    commit_task: asyncio.Task[Any] | None = None
    handoff_tasks: list[asyncio.Task[Any]] = field(default_factory=list)
    delegation_ids: list[str] = field(default_factory=list)
    audio_started: bool = False
    committed: bool = False
    merged: bool = False
    caption_published: bool = False
    timing_ready: bool = False
    committed_event: asyncio.Event = field(default_factory=asyncio.Event)


@dataclass
class _AudioChunk:
    pcm: bytes
    token: _PlaybackToken | None = None
    timing: dict[str, Any] | None = None


class _Connection:
    def __init__(self, websocket: Any) -> None:
        self.websocket = websocket
        self.out: deque[Any] = deque()
        self.controls: deque[str] = deque()
        self.event = asyncio.Event()
        self.sender: asyncio.Task[None] | None = None
        self.generation = 0


class CascadeVoice:
    """Core-owned full-duplex voice call for ``manager.mode = "cascade"``."""

    speaks_for_manager = False
    style = "cascade"
    tier1 = False

    def __init__(
        self,
        svc: Any,
        call: Any,
        *,
        url: str = CASCADE_URL_DEFAULT,
        model: str = CASCADE_MODEL_DEFAULT,
        backend: str | None = None,
        reasoning_effort: str | None = None,
        extra_body: dict[str, Any] | None = None,
        max_tokens: int = 400,
        transcribe: Callable[[bytes], Any] | None = None,
        speech: Any = None,
        brain: Any = None,
        http_transport: Any = None,
        models_loader: Callable[[], Any] | None = None,
        detector_factory: Callable[[], Any] | None = None,
        backchannel_loader: Callable[[], Any] | None = None,
        pace_s: float = 0.02,
        recorder_root: Path | None = None,
    ) -> None:
        self.svc, self.call = svc, call
        self.url, self.model = url, model
        self._transcribe = transcribe or _local_transcribe
        self._owns_speech = speech is None
        if speech is None:
            from ...config import ConfigFile
            from ...voice.speech import SpeechService

            try:
                chosen = ConfigFile().read()["values"]["speech"]
                repo, voice = chosen["tts_model"], chosen.get("voice", "default")
            except Exception:  # noqa: BLE001 - fall back to the default model and voice
                repo, voice = "gradium/phonon-40m-en", "default"
            speech = SpeechService(repo, voice)
        self._speech = speech
        self._models_loader = models_loader or load_turn_models
        self._detector_factory = detector_factory
        self._backchannel_loader = backchannel_loader
        self._backchannel: BackchannelModel | Any | None = None
        self._pace_s = pace_s
        self._recorder_root = recorder_root
        if brain is None:
            try:
                settings = svc.settings()
            except Exception:  # noqa: BLE001 - tests and callers without settings use defaults
                settings = {}
            if not isinstance(settings, dict):
                settings = {}
            if backend is None:
                backend = str(settings.get("cascade_backend") or CASCADE_BACKEND_DEFAULT)
            if reasoning_effort is None:
                reasoning_effort = str(settings.get("cascade_reasoning_effort") or CASCADE_REASONING_EFFORT_DEFAULT)
            if extra_body is None:
                configured = settings.get("cascade_extra_body")
                extra_body = dict(configured) if isinstance(configured, dict) else dict(CASCADE_EXTRA_BODY_DEFAULT)
            context_tokens = 16384
            system_prompt = SYSTEM_PROMPT
            voice_context = getattr(svc, "voice_context", None)
            if callable(voice_context):
                try:
                    context = voice_context(call) or {}
                except Exception:  # noqa: BLE001 - the call still works without shared context
                    context = {}
                system_prompt = with_context(
                    SYSTEM_PROMPT, memory=str(context.get("memory") or ""),
                    soul=str(context.get("soul") or ""))
                try:
                    context_tokens = int(settings.get("cascade_context_tokens", 16384) or 16384)
                except Exception:  # noqa: BLE001 - fall back to the default budget
                    context_tokens = 16384

            self.brain = CascadeBrain(
                config=LlmConfig(
                    url=url, model=model, backend=backend, reasoning_effort=reasoning_effort,
                    extra_body=extra_body, max_tokens=max_tokens),
                delegate=lambda _id, _text: None,
                transport=http_transport, system_prompt=system_prompt,
                context_tokens=context_tokens)
        else:
            self.brain = brain
        if brain is not None and hasattr(self.brain, "delegate"):
            with contextlib.suppress(Exception):
                self.brain.delegate = lambda _id, _text: None

        self._ending = False
        self._accept_input = True
        self._muted = False
        self._client: _Connection | None = None
        self._detector: Any = None
        self._pending_input: deque[np.ndarray] = deque(maxlen=64)
        self._input_resampler = StreamResampler(RATE, INPUT_RATE)
        self._barge_s = 0.0
        self._overlap_s = 0.0
        self._client_ducked = False
        self._bot_onset: float | None = None
        self._bot_stop: float | None = None
        self._bot_was_playing = False
        self._speech_lock = asyncio.Lock()
        self._ack_clips: list[bytes] = []
        self._ack_index = 0
        self._interim_task: asyncio.Task[Any] | None = None
        self._interim_audio_key: bytes | None = None
        self._interim_text_key: bytes | None = None
        self._interim_text: str | None = None
        self._prefill_tasks: set[asyncio.Task[Any]] = set()
        self._tasks: set[asyncio.Task[Any]] = set()
        self._output_task: asyncio.Task[Any] | None = None
        self._playback_tokens: list[_PlaybackToken] = []
        self._playback_event = asyncio.Event()
        self._playback_event.set()
        self._interrupt_played = ""
        self._pending_delegations: set[str] = set()
        self._answers: dict[str, list[str]] = {}
        self._recorder: Recorder | None = None
        self._ticker_task: asyncio.Task[None] | None = None
        self._farewell_done = asyncio.Event()
        self._last_turn: _Turn | None = None
        self._merge_text: str | None = None
        self._merge_speech_s = 0.0
        self.stats: Counter[str] = Counter()
        self.turn_timings: list[dict[str, Any]] = []
        self.captions: list[str] = []
        self.replies: list[str] = []

    # -- lifecycle -----------------------------------------------------------

    async def open(self) -> None:
        self._recorder = self._make_recorder()
        self.stats["open"] += 1
        loop = asyncio.get_running_loop()
        self._ticker_task = loop.create_task(self._ticker_loop(), name="nexus-cascade-ticker")
        prepare = loop.create_task(self._prepare(), name="nexus-cascade-prepare")
        self._track(prepare)
        # Opening the call does not wait for models, the LLM or TTS.

    def _make_recorder(self) -> Recorder | None:
        try:
            if not recording_enabled(self.svc.settings()):
                return None
            recorder = Recorder(self._recorder_root)
            # Recorder names its directory `<stamp>-live`; cascade calls use `<stamp>-cascade`.
            old = recorder.dir
            base = old.name.removesuffix("-live")
            target = old.with_name(base + "-cascade")
            suffix = 2
            while target.exists():
                target = old.with_name(f"{base}-cascade-{suffix}")
                suffix += 1
            old.rename(target)
            recorder.dir = target
            return recorder
        except Exception:
            log.exception("could not start cascade call recording")
            return None

    async def _prepare(self) -> None:
        # Load the turn models in a thread, then build the detector before feeding buffered audio.
        started = time.monotonic()
        timings: dict[str, float | None] = {}
        try:
            if self._detector_factory is not None:
                detector = self._detector_factory()
            else:
                models = await asyncio.to_thread(self._models_loader)
                detector = TurnDetector(models, max_pause_ms=CASCADE_MAX_PAUSE_MS)
            if self._ending:
                return
            self._detector = detector
            buffered = list(self._pending_input)
            self._pending_input.clear()
            for chunk in buffered:
                await self._feed_samples(chunk)
        except asyncio.CancelledError:
            raise
        except Exception:
            log.exception("could not load cascade turn models")
            self.stats["prepare.models_failed"] += 1
        timings["models_ms"] = _elapsed_ms(started)
        step = time.monotonic()
        await self._prepare_backchannel()
        timings["backchannel_ms"] = _elapsed_ms(step)
        step = time.monotonic()
        await self._warm_brain()
        timings["brain_ms"] = _elapsed_ms(step)
        step = time.monotonic()
        await self._prepare_stt()
        timings["stt_ms"] = _elapsed_ms(step)
        step = time.monotonic()
        await self._prepare_acks()
        timings["acks_ms"] = _elapsed_ms(step)
        timings["total_ms"] = _elapsed_ms(started)
        log.info(
            "cascade prepare call=%s models_ms=%s backchannel_ms=%s brain_ms=%s stt_ms=%s acks_ms=%s total_ms=%s",
            _call_id(self.call), timings["models_ms"], timings["backchannel_ms"], timings["brain_ms"],
            timings["stt_ms"], timings["acks_ms"], timings["total_ms"],
        )

    async def _prepare_backchannel(self) -> None:
        if self._detector_factory is not None and self._backchannel_loader is None:
            return  # fake-detector tests skip the model unless they inject one
        loader = self._backchannel_loader or load_backchannel_model
        try:
            self._backchannel = await asyncio.to_thread(loader)
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - the short word-list fallback still works
            log.warning("cascade backchannel model failed: %s", type(exc).__name__)
            self.stats["backchannel.load_failed"] += 1

    async def _warm_brain(self) -> None:
        try:
            await self.brain.warm()
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - remote LLM may be down; replies fail then
            log.warning("cascade brain warm failed: %s", type(exc).__name__)

    async def _prepare_stt(self) -> None:
        try:
            prepare = getattr(self._transcribe, "prepare", None)
            if callable(prepare):
                result = prepare()
                if inspect.isawaitable(result):
                    await result
                return
            if self._transcribe is _local_transcribe:
                from . import duplex as duplex_module

                if duplex_module._local_voice is None:
                    from ...config import ConfigFile
                    from ...voice.manager import VoiceManager

                    # Same singleton duplex's fallback builds, so both modes share one STT worker.
                    duplex_module._local_voice = VoiceManager(
                        lambda: ConfigFile().read()["values"]["voice"]["stt_model"])
                await duplex_module._local_voice.prepare()
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - STT loads on first real turn if prepare fails
            log.warning("cascade STT prepare failed: %s", type(exc).__name__)

    async def _prepare_acks(self) -> None:
        clips: list[bytes] = []
        for phrase in ACK_PHRASES:
            if self._ending:
                return
            try:
                clips.append(await self._synthesize(phrase))
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # noqa: BLE001 - a missing ack clip only costs latency
                log.warning("cascade ack clip failed: %s", type(exc).__name__)
        if not self._ending:
            self._ack_clips = [clip for clip in clips if clip]

    async def close(self, reason: str = "done") -> None:
        if self._ending:
            return
        self._ending = True
        self.stats[f"close.{reason}"] += 1
        self._farewell_done.set()
        recorder, self._recorder = self._recorder, None
        if recorder is not None:
            with contextlib.suppress(Exception):
                recorder.close(reason)
        if self._ticker_task is not None:
            self._ticker_task.cancel()
        for task in list(self._tasks):
            task.cancel()
        if self._output_task is not None:
            self._output_task.cancel()
        await asyncio.gather(*[t for t in [self._ticker_task, *self._tasks] if t is not None], return_exceptions=True)
        self._tasks.clear()
        self._interim_task = None
        client, self._client = self._client, None
        if client is not None:
            client.out.clear()
            client.event.set()
            if client.sender is not None:
                client.sender.cancel()
                await asyncio.gather(client.sender, return_exceptions=True)
            with contextlib.suppress(Exception):
                await client.websocket.close(code=1000)
        if self._owns_speech:
            unload = getattr(self._speech, "unload", None)
            if callable(unload):
                with contextlib.suppress(Exception):
                    unload()

    def stop_input(self) -> None:
        self._accept_input = False

    async def wait_farewell(self) -> None:
        task = self._output_task
        if task is not None and not task.done():
            with contextlib.suppress(Exception):
                await asyncio.shield(task)

    # -- client socket -------------------------------------------------------

    async def attach_client(self, websocket: Any) -> None:
        previous = self._client
        connection = _Connection(websocket)
        self._client = connection
        if previous is not None:
            previous.out.clear()
            previous.event.set()
            if previous.sender is not None:
                previous.sender.cancel()
                await asyncio.gather(previous.sender, return_exceptions=True)
            with contextlib.suppress(Exception):
                await previous.websocket.close(code=4409)
        if self._ending:
            self._client = None
            with contextlib.suppress(Exception):
                await websocket.close(code=4404)
            return
        loop = asyncio.get_running_loop()
        connection.sender = loop.create_task(self._send_loop(connection), name="nexus-cascade-send")
        try:
            while True:
                message = await websocket.receive()
                if message["type"] == "websocket.disconnect":
                    break
                data = message.get("bytes")
                if data:
                    if not self._accept_input or self._muted:
                        continue
                    self.stats["audio.from_client"] += 1
                    if self._recorder is not None:
                        self._recorder.audio_in(data)
                    resampled = self._input_resampler.feed(data)
                    if resampled:
                        await self._feed_bytes(resampled)
                elif message.get("text") == "mute":
                    self._muted = True
                    self.stats["client.mute"] += 1
                elif message.get("text") == "unmute":
                    self._muted = False
                    self.stats["client.unmute"] += 1
        finally:
            if self._client is connection:
                self._client = None
            connection.out.clear()
            connection.event.set()
            sender = connection.sender
            if sender is not None:
                sender.cancel()
                await asyncio.gather(sender, return_exceptions=True)

    async def _send_loop(self, connection: _Connection) -> None:
        """Send queued audio to the client paced at playback speed, and `clear` text on barge-in."""
        try:
            while True:
                while connection.controls:
                    await connection.websocket.send_text(connection.controls.popleft())
                while connection.out:
                    item = connection.out.popleft()
                    if item is _CLEAR:
                        connection.controls.clear()
                        await connection.websocket.send_text("clear")
                        continue
                    if not isinstance(item, _AudioChunk):
                        continue
                    gen = connection.generation
                    pcm = item.pcm
                    frame_bytes = OUT_FRAME_SAMPLES * 2
                    for offset in range(0, len(pcm), frame_bytes):
                        if connection.generation != gen or self._ending:
                            break
                        while connection.controls:
                            await connection.websocket.send_text(connection.controls.popleft())
                        frame = pcm[offset:offset + frame_bytes]
                        await connection.websocket.send_bytes(frame)
                        if connection.generation != gen:
                            break
                        self.stats["audio.to_client"] += 1
                        if self._recorder is not None:
                            self._recorder.audio_out(frame)
                        if item.token is not None:
                            self._on_samples_sent(item.token, len(frame) // 2, item.timing)
                        elif item.timing is not None:
                            self._note_first_audio(item.timing)
                        if self._pace_s > 0:
                            await asyncio.sleep(self._pace_s)
                connection.event.clear()
                if not connection.out and not connection.controls:
                    await connection.event.wait()
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - the client socket went away; receive will end it
            return

    def _deliver_audio(self, pcm: bytes, token: _PlaybackToken | None = None,
                       timing: dict[str, Any] | None = None) -> None:
        if not pcm:
            if token is not None:
                token.sent = token.total
                self._update_playback_event()
            if timing is not None:
                self._note_first_audio(timing)
            return
        self._note_activity()
        connection = self._client
        if connection is None:
            if token is not None:
                token.sent = token.total
                self._update_playback_event()
            if timing is not None:
                self._note_first_audio(timing)
            return
        connection.out.append(_AudioChunk(pcm, token, timing))
        connection.event.set()

    def _clear_outbound(self) -> None:
        connection = self._client
        if connection is None:
            return
        connection.generation += 1
        connection.out.clear()
        connection.controls.clear()
        connection.out.append(_CLEAR)
        connection.event.set()

    def _send_control(self, text: str) -> None:
        connection = self._client
        if connection is None:
            return
        if not connection.controls or connection.controls[-1] != text:
            connection.controls.append(text)
        connection.event.set()

    def _resume_client(self) -> None:
        if self._client_ducked:
            self._client_ducked = False
            self._send_control("resume")

    # -- playback bookkeeping / barge-in -------------------------------------

    def _on_samples_sent(self, token: _PlaybackToken, samples: int, timing: dict[str, Any] | None) -> None:
        if timing is not None:
            self._note_first_audio(timing)
        token.sent += samples
        self._update_playback_event()

    def _update_playback_event(self) -> None:
        if not self._playback_tokens or all(token.complete for token in self._playback_tokens):
            self._playback_event.set()
        else:
            self._playback_event.clear()

    def _bot_speaking(self) -> bool:
        task = self._output_task
        return task is not None and not task.done()

    def _played_text(self) -> str:
        parts: list[str] = []
        for token in self._playback_tokens:
            if token.text is None:
                continue
            if token.complete:
                parts.append(token.text)
                continue
            if token.total > 0 and token.sent >= token.total / 2:
                parts.append(token.text)
            break
        return " ".join(p.strip() for p in parts if p.strip()).strip()

    def _bot_state_row(self, now: float) -> np.ndarray:
        playing = self._bot_speaking() and bool(self._playback_tokens)
        if playing:
            if self._bot_onset is None:
                self._bot_onset = now
                self._bot_stop = None
            since_onset = min(now - self._bot_onset, 5.0) / 5.0
            since_pause = since_onset
            since_stop = 1.0 if self._bot_stop is None else min(now - self._bot_stop, 5.0) / 5.0
        else:
            if self._bot_onset is not None and self._bot_stop is None:
                self._bot_stop = now
            since_onset = 0.0
            since_pause = 0.0
            since_stop = 0.0 if self._bot_stop is None else min(now - self._bot_stop, 5.0) / 5.0
        return np.array([1.0 if playing else 0.0, since_onset, since_pause, since_stop, 0.0, 0.0, 0.0, 0.0],
                        dtype=np.float32)

    def _is_backchannel(self, audio: np.ndarray, *, speaking: bool) -> bool:
        """True when the overlapping utterance is a backchannel ("mm-hm") and must not barge in."""
        model = self._backchannel
        if not speaking or model is None:
            return False
        decision = model.feed(audio, self._bot_state_row(time.monotonic()))
        return bool(decision is not None and decision.is_backchannel)

    def _is_backchannel_text(self, text: str) -> bool:
        return is_backchannel_text(text)

    async def _feed_bytes(self, pcm16: bytes) -> None:
        if len(pcm16) % 2:
            pcm16 = pcm16[:-1]
        if not pcm16:
            return
        samples = np.frombuffer(pcm16, dtype="<i2").astype(np.float32) / 32768.0
        await self._feed_samples(samples)

    async def _feed_samples(self, samples: np.ndarray) -> None:
        detector = self._detector
        if detector is None:
            self._pending_input.append(samples)
            return
        samples = np.asarray(samples, dtype=np.float32)
        events = detector.feed(samples)
        duration = len(samples) / INPUT_RATE
        bot_playing = self._bot_speaking() and bool(self._playback_tokens)
        if not bot_playing:
            if self._bot_was_playing:
                self._bot_stop = time.monotonic()
                if self._backchannel is not None:
                    with contextlib.suppress(Exception):
                        self._backchannel.reset()
            self._bot_was_playing = False
            self._overlap_s = 0.0
            self._barge_s = 0.0
            self._resume_client()
        else:
            self._bot_was_playing = True
        # Feed the streaming backchannel model continuously while the bot speaks (silence is context too).
        backchannel = self._is_backchannel(samples, speaking=True) if bot_playing else False
        if self._can_merge() and detector.in_speech:
            if not backchannel:
                self._merge_speech_s += duration
            if any(isinstance(e, SpeechStarted) for e in events) or self._merge_speech_s >= MERGE_SPEECH_S:
                self._merge_speech_s = 0.0
                await self._begin_merge()
        else:
            self._merge_speech_s = 0.0
        if bot_playing and detector.in_speech:
            self._overlap_s += duration
            if not self._client_ducked:
                self._client_ducked = True
            if backchannel and self._overlap_s < BACKCHANNEL_MAX_OVERLAP_S:
                self._barge_s = 0.0
                self.stats["backchannel.overlap"] += 1
                self._resume_client()
            else:
                self._barge_s += duration
                if self._barge_s >= BARGE_IN_SPEECH_S:
                    self._barge_s = 0.0
                    self._overlap_s = 0.0
                    await self._stop_bot()
        elif not detector.in_speech:
            self._overlap_s = 0.0
            self._barge_s = 0.0
            if bot_playing:
                self._resume_client()
        for event in events:
            if isinstance(event, SpeechStarted):
                self.call.listening = True
                self._merge_speech_s = 0.0
                self.stats["vad.speech_started"] += 1
                self._note_activity()
            elif isinstance(event, (SpeechProgress, SpeechPaused)):
                self._start_interim(event.audio)
            elif isinstance(event, TurnEnded):
                self._merge_speech_s = 0.0
                self._spawn(self._handle_turn_end(event))

    # -- turn merging ---------------------------------------------------------

    def _can_merge(self) -> bool:
        turn = self._last_turn
        if turn is None or turn.merged or turn.committed or turn.audio_started:
            return False
        return time.monotonic() - turn.t_ended <= MERGE_WINDOW_S

    def _commit_turn(self, turn: _Turn) -> None:
        if turn.committed or turn.merged or self._ending:
            return
        turn.committed = True
        if self._last_turn is turn:
            self._last_turn = None
        if (turn.commit_task is not None and not turn.commit_task.done()
                and turn.commit_task is not asyncio.current_task()):
            turn.commit_task.cancel()
        if not turn.caption_published:
            turn.caption_published = True
            self._note_activity()
            self.captions.append(turn.text)
            if self._recorder is not None:
                self._recorder.event("user.caption", text=turn.text, phase="done")
            voice_transcript = getattr(self.svc, "voice_transcript", None)
            if callable(voice_transcript):
                with contextlib.suppress(Exception):
                    voice_transcript(self.call, turn.text)
        turn.committed_event.set()
        if turn.timing_ready and turn.timing is not None:
            self._finalize_timing(turn.timing)

    def _schedule_commit(self, turn: _Turn) -> None:
        async def later() -> None:
            delay = turn.t_ended + MERGE_WINDOW_S - time.monotonic()
            if delay > 0:
                await asyncio.sleep(delay)
            if not turn.merged and not turn.committed and self._last_turn is turn:
                self._commit_turn(turn)

        turn.commit_task = self._spawn(later())

    async def _begin_merge(self) -> None:
        turn = self._last_turn
        if turn is None or not self._can_merge():
            return
        self.stats["turn.merge"] += 1
        self._merge_text = turn.text
        turn.merged = True
        self._last_turn = None
        self._merge_speech_s = 0.0
        self._barge_s = 0.0
        if turn.commit_task is not None and not turn.commit_task.done():
            turn.commit_task.cancel()
            await asyncio.gather(turn.commit_task, return_exceptions=True)
        for task in list(turn.handoff_tasks):
            task.cancel()
        if turn.handoff_tasks:
            await asyncio.gather(*list(turn.handoff_tasks), return_exceptions=True)
        for delegation_id in turn.delegation_ids:
            self._pending_delegations.discard(delegation_id)
            self._answers.pop(delegation_id, None)
        task = turn.output_task or self._output_task
        self._interrupt_played = ""
        self._clear_outbound()
        self._playback_tokens = []
        self._playback_event.set()
        stop = getattr(self._speech, "stop", None)
        if callable(stop):
            with contextlib.suppress(Exception):
                result = stop()
                if inspect.isawaitable(result):
                    await result
        if task is not None and not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        else:
            await asyncio.sleep(0)
        retract = getattr(self.brain, "retract_last_turn", None)
        if callable(retract):
            with contextlib.suppress(Exception):
                retract()
        self._reset_interim()

    def _spawn(self, coro: Awaitable[Any]) -> asyncio.Task[Any]:
        task = asyncio.ensure_future(coro)
        self._track(task)
        return task

    def _track(self, task: asyncio.Task[Any]) -> None:
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    async def _stop_bot(self) -> None:
        """Barge-in or end of turn while speaking: flush client audio, stop TTS, close the reply."""
        if self._ending:
            return
        task = self._output_task
        if (task is None or task.done()) and not self._playback_tokens:
            return
        self.stats["stop_speaking"] += 1
        self._client_ducked = False
        self._overlap_s = 0.0
        self._barge_s = 0.0
        self._interrupt_played = self._played_text()
        self._clear_outbound()
        self._playback_tokens = []
        self._playback_event.set()
        stop = getattr(self._speech, "stop", None)
        if callable(stop):
            with contextlib.suppress(Exception):
                result = stop()
                if inspect.isawaitable(result):
                    await result
        if task is not None and not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    # -- speech-to-text ------------------------------------------------------

    async def _transcribe_audio(self, audio: np.ndarray) -> str:
        wav = _pcm16_wav(audio)
        function = self._transcribe
        if inspect.iscoroutinefunction(function) or inspect.iscoroutinefunction(type(function).__call__):
            raw = await function(wav)
        else:
            raw = await asyncio.to_thread(function, wav)
            if inspect.isawaitable(raw):
                raw = await raw
        return _transcribe_text(raw)

    def _start_interim(self, audio: np.ndarray) -> None:
        task = self._interim_task
        if task is not None and not task.done():
            return
        arr = np.array(audio, dtype=np.float32, copy=True)
        key = arr.tobytes()
        self._interim_audio_key = key

        async def run() -> str:
            text = await self._transcribe_audio(arr)
            if text:
                self._interim_text_key = key
                self._interim_text = text
                prefill = asyncio.ensure_future(self.brain.prefill(text))
                self._prefill_tasks.add(prefill)
                prefill.add_done_callback(self._prefill_tasks.discard)
            return text

        self._interim_task = self._spawn(run())

    async def _final_text(self, audio: np.ndarray) -> str:
        arr = np.asarray(audio, dtype=np.float32)
        key = arr.tobytes()
        if self._interim_text is not None and self._interim_text_key == key:
            text = self._interim_text
            self._reset_interim()
            return text
        task = self._interim_task
        if task is not None and not task.done():
            if self._interim_audio_key == key:
                with contextlib.suppress(Exception):
                    await task
                if self._interim_text is not None and self._interim_text_key == key:
                    text = self._interim_text
                    self._reset_interim()
                    return text
            else:
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
        self._reset_interim()
        return await self._transcribe_audio(arr)

    def _reset_interim(self) -> None:
        self._interim_task = None
        self._interim_audio_key = None
        self._interim_text_key = None
        self._interim_text = None

    async def _handle_turn_end(self, event: TurnEnded) -> None:
        t_turn_end = time.monotonic()
        self.call.listening = False
        self.stats["turn"] += 1
        try:
            text = await self._final_text(event.audio)
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - failed STT ends this utterance
            log.warning("cascade STT failed: %s", type(exc).__name__)
            text = ""
        t_stt_done = time.monotonic()
        if self._ending or not text:
            return
        if self._bot_speaking() and not self._merge_text and self._is_backchannel_text(text):
            self.stats["backchannel.turn"] += 1
            self._reset_interim()
            self._resume_client()
            return
        if self._merge_text:
            joined = f"{self._merge_text} {text}".strip()
            self._merge_text = None
            self.stats["turn.merged_fragment"] += 1
        else:
            joined = text
        if self._bot_speaking():
            await self._stop_bot()
        timing = {
            "t_turn_end": t_turn_end,
            "t_stt_done": t_stt_done,
            "t_first_token": None,
            "t_first_audio_sent": None,
            "finalized": False,
            "caption": joined,
            "reply": "",
            "prefill_ms": None,
            "waited_for_prefill_ms": None,
            "prompt_n": None,
        }
        turn = _Turn(text=joined, t_ended=t_turn_end, timing=timing)
        self._last_turn = turn
        self._schedule_commit(turn)
        self._start_output("reply", joined, timing, turn=turn)

    # -- brain output / TTS --------------------------------------------------

    def _start_output(self, kind: str, user_text: str | None, timing: dict[str, Any] | None,
                      *, turn: _Turn | None = None) -> None:
        if self._ending:
            return
        self._playback_tokens = []
        self._playback_event.set()
        task = asyncio.ensure_future(self._run_output(kind, user_text, timing, turn))
        self._output_task = task
        if turn is not None:
            turn.output_task = task
        self._track(task)
        task.add_done_callback(lambda _t: self._farewell_done.set())

    async def _run_output(self, kind: str, user_text: str | None, timing: dict[str, Any] | None,
                          turn: _Turn | None = None) -> None:
        agen = self.brain.reply(user_text) if kind == "reply" else self.brain.announce()
        clause_texts: list[str] = []
        try:
            async for item in agen:
                if timing is not None and timing["t_first_token"] is None:
                    timing["t_first_token"] = time.monotonic()
                    timing["prefill_ms"] = getattr(self.brain, "last_prefill_ms", None)
                    timing["waited_for_prefill_ms"] = getattr(self.brain, "last_waited_for_prefill_ms", None)
                    timing["prompt_n"] = getattr(self.brain, "last_prompt_n", None)
                if isinstance(item, Clause):
                    clause_texts.append(item.text)
                    await self._play_clause(item.text, timing, turn)
                elif isinstance(item, Delegated):
                    await self._handle_delegated(item, timing, turn)
            await self._wait_playback()
            full = " ".join(clause_texts).strip()
            if full:
                self.replies.append(full)
                self._record_voice("assistant", full)
                if timing is not None:
                    timing["reply"] = full
            with contextlib.suppress(Exception):
                self.brain.spoken(full, interrupted=False)
            if self._recorder is not None and full:
                self._recorder.event("model.transcript", phase="done", text=full)
            self._finish_timing(turn, timing)
        except asyncio.CancelledError:
            with contextlib.suppress(Exception):
                await agen.aclose()
            if turn is not None and turn.merged:
                raise
            played = self._interrupt_played
            self._interrupt_played = ""
            with contextlib.suppress(Exception):
                self.brain.spoken(played, interrupted=True)
            if self._recorder is not None and played:
                self._recorder.event("model.transcript", phase="done", text=played, interrupted=True)
            self._finish_timing(turn, timing)
            raise
        except Exception as exc:  # noqa: BLE001 - voice failures must not kill the call
            log.warning("cascade brain output failed: %s", type(exc).__name__)
            with contextlib.suppress(Exception):
                await agen.aclose()
            self._finish_timing(turn, timing)
        finally:
            if self._output_task is asyncio.current_task():
                self._output_task = None
            if self.call is not None:
                with contextlib.suppress(Exception):
                    self.call.speaking = False

    async def _wait_playback(self) -> None:
        if self._playback_tokens and not all(token.complete for token in self._playback_tokens):
            self._playback_event.clear()
            await self._playback_event.wait()

    async def _handle_delegated(self, item: Delegated, timing: dict[str, Any] | None,
                                turn: _Turn | None = None) -> None:
        self.stats["delegate"] += 1
        self._note_activity()
        self._pending_delegations.add(item.id)
        self._answers.setdefault(item.id, [])
        if turn is not None:
            turn.delegation_ids.append(item.id)
        if item.ack:
            await self._play_ack(timing)
        if turn is None or turn.committed:
            self._handoff(item)
            return

        async def release() -> None:
            await turn.committed_event.wait()
            if not self._ending:
                self._handoff(item)

        task = self._spawn(release())
        turn.handoff_tasks.append(task)
        task.add_done_callback(
            lambda t: turn.handoff_tasks.remove(t) if t in turn.handoff_tasks else None)

    def _note_activity(self) -> None:
        note = getattr(self.svc, "note_activity", None)
        if callable(note):
            note(getattr(self.call, "call_id", None))

    def _record_voice(self, kind: str, text: str) -> None:
        record = getattr(self.svc, "record_voice", None)
        if callable(record) and text:
            with contextlib.suppress(Exception):
                record(self.call, kind, text)

    def _handoff(self, item: Delegated) -> None:
        if self._ending:
            return
        if self._recorder is not None:
            self._recorder.event("delegation.request", id=item.id, user_text=item.text)
        self._record_voice("delegation", item.text)
        with contextlib.suppress(Exception):
            self.svc.live_utterance(self.call, item.text, delegation_id=item.id)

    async def _play_ack(self, timing: dict[str, Any] | None) -> None:
        clip = b""
        if self._ack_clips:
            clip = self._ack_clips[self._ack_index % len(self._ack_clips)]
            self._ack_index += 1
        if not clip:
            try:
                clip = await self._synthesize(ACK_PHRASES[self._ack_index % len(ACK_PHRASES)])
                self._ack_index += 1
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # noqa: BLE001
                log.warning("cascade ack synthesis failed: %s", type(exc).__name__)
                return
        if not clip:
            return
        token = _PlaybackToken(text=None, total=len(clip) // 2)
        self._playback_tokens.append(token)
        self._update_playback_event()
        self._deliver_audio(clip, token, timing)

    async def _play_clause(self, text: str, timing: dict[str, Any] | None,
                           turn: _Turn | None = None) -> None:
        try:
            pcm = await self._synthesize(text)
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - skip a clause that failed TTS
            log.warning("cascade TTS failed: %s", type(exc).__name__)
            return
        if turn is not None and not turn.audio_started:
            turn.audio_started = True
            self._commit_turn(turn)
        token = _PlaybackToken(text=text, total=len(pcm) // 2)
        self._playback_tokens.append(token)
        self._update_playback_event()
        self._deliver_audio(pcm, token, timing)

    def _finish_timing(self, turn: _Turn | None, timing: dict[str, Any] | None) -> None:
        if turn is not None and not turn.committed and not turn.merged:
            turn.timing_ready = True
            return
        self._finalize_timing(timing)

    async def _synthesize(self, text: str) -> bytes:
        async with self._speech_lock:
            if self._ending:
                return b""
            result = self._speech.speak(text)
            if inspect.isawaitable(result):
                result = await result
            header = bytearray()
            resampler: StreamResampler | None = None
            passthrough = False
            parsed = False
            out = bytearray()
            async for chunk in result:
                if not chunk:
                    continue
                if not parsed:
                    header.extend(chunk)
                    index = header.find(b"data")
                    if index < 0 or len(header) < index + 8:
                        continue
                    rate = _parse_wav_rate(bytes(header))
                    payload = bytes(header[index + 8:])
                    header.clear()
                    parsed = True
                    if rate == OUTPUT_RATE:
                        passthrough = True
                    else:
                        resampler = StreamResampler(rate, OUTPUT_RATE)
                    if payload:
                        out.extend(payload if passthrough else resampler.feed(payload))
                else:
                    out.extend(chunk if passthrough else resampler.feed(chunk))
            if not parsed and header:
                out.extend(bytes(header))
            return bytes(out)

    def _note_first_audio(self, timing: dict[str, Any] | None) -> None:
        if timing is not None and timing.get("t_first_audio_sent") is None:
            timing["t_first_audio_sent"] = time.monotonic()

    def _finalize_timing(self, timing: dict[str, Any] | None) -> None:
        if timing is None or timing.get("finalized"):
            return
        timing["finalized"] = True
        t0 = timing["t_turn_end"]
        t1 = timing["t_stt_done"]
        t2 = timing["t_first_token"]
        t3 = timing["t_first_audio_sent"]
        if timing.get("prefill_ms") is None:
            timing["prefill_ms"] = getattr(self.brain, "last_prefill_ms", None)
        if timing.get("waited_for_prefill_ms") is None:
            timing["waited_for_prefill_ms"] = getattr(self.brain, "last_waited_for_prefill_ms", None)
        if timing.get("prompt_n") is None:
            timing["prompt_n"] = getattr(self.brain, "last_prompt_n", None)
        endpoint_ms = _span_ms(t1, t2)
        stt_ms = _span_ms(t0, t1)
        first_clause_ms = _span_ms(t0, t2)
        tts_first_ms = _span_ms(t2, t3)
        total_ms = round((time.monotonic() - t0) * 1000.0, 1)
        record = {
            "t_turn_end": t0,
            "t_stt_done": t1,
            "t_first_token": t2,
            "t_first_audio_sent": t3,
            "stt_s": None if t1 is None else round(t1 - t0, 4),
            "first_token_s": None if t2 is None else round(t2 - t0, 4),
            "first_audio_s": None if t3 is None else round(t3 - t0, 4),
            "endpoint_ms": endpoint_ms,
            "stt_ms": stt_ms,
            "first_clause_ms": first_clause_ms,
            "tts_first_ms": tts_first_ms,
            "total_ms": total_ms,
            "prefill_ms": timing.get("prefill_ms"),
            "waited_for_prefill_ms": timing.get("waited_for_prefill_ms"),
            "prompt_n": timing.get("prompt_n"),
            "caption": timing.get("caption", ""),
            "reply": timing.get("reply", ""),
        }
        if self._recorder is not None:
            self._recorder.event("turn.timing", **record)
        self.turn_timings.append(record)
        log.info(
            "cascade turn timing call=%s endpoint_ms=%s stt_ms=%s first_clause_ms=%s tts_first_ms=%s total_ms=%s",
            _call_id(self.call), endpoint_ms, stt_ms, first_clause_ms, tts_first_ms, total_ms,
        )

    # -- announcements -------------------------------------------------------

    async def _ticker_loop(self) -> None:
        while not self._ending:
            await asyncio.sleep(TICKER_S)
            if self._ending or self._detector is None:
                continue
            task = self._output_task
            if task is not None and not task.done():
                continue
            try:
                prob = float(self._detector.speech_prob)
                if self.brain.should_announce(now=time.monotonic(), user_speech_prob=prob,
                                              bot_speaking=self._bot_speaking()):
                    self._start_output("announce", None, None)
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # noqa: BLE001
                log.debug("cascade announce check failed: %s", type(exc).__name__)

    # -- Manager voice hooks -------------------------------------------------

    def speak(self, text: str, delegation_id: str | None) -> None:
        """Collect one redacted Manager sentence for a delegated answer."""
        if self._ending or not isinstance(text, str):
            return
        cleaned = redact(text).strip()
        if not cleaned:
            return
        if self._recorder is not None:
            self._recorder.event("manager.say", delegation_id=delegation_id, text=cleaned)
        if delegation_id is None or delegation_id not in self._pending_delegations:
            return
        self._answers.setdefault(delegation_id, []).append(cleaned)

    def progress(self, text: str, delegation_id: str | None) -> bool:
        """Progress is folded into the delegated result; it is not spoken separately in cascade mode."""
        del text, delegation_id
        return False

    def note(self, text: str, delegation_id: str | None = None) -> None:
        if self._recorder is not None and isinstance(text, str) and text.strip():
            self._recorder.event("manager.note", delegation_id=delegation_id, text=text)

    def turn_done(self, delegation_id: str | None, spoke: bool, error: str | None) -> None:
        if delegation_id is None:
            return
        was_pending = delegation_id in self._pending_delegations
        self._pending_delegations.discard(delegation_id)
        parts = self._answers.pop(delegation_id, [])
        text = " ".join(parts).strip()
        if error and not text:
            text = redact(str(error))
        text = redact(text)[:MAX_RESULT_CHARS]
        if self._recorder is not None:
            self._recorder.delegation_result(delegation_id, spoke, error)
        if self._ending or not was_pending:
            return
        if not text:
            text = "The Manager had nothing to add to this request." if not error else "The Manager could not finish this request."
        self._record_voice("result", text)
        with contextlib.suppress(Exception):
            self.brain.add_result(delegation_id, text)

    async def stop_speaking(self) -> None:
        await self._stop_bot()

    def info(self) -> dict[str, Any]:
        return {"style": self.style, "client_attached": self._client is not None, "counts": dict(self.stats)}
