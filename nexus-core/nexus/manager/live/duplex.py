"""Full-duplex voice over an outbound WebSocket to an independent duplex service.

Core owns the call: the client sends PCM16 mono 24 kHz on `/api/manager/live/audio` and receives PCM16 mono 24 kHz
back. This adapter opens an outbound WebSocket to ``manager.duplex_url`` (default
``ws://127.0.0.1:8765/voice``). The service sends one text ``{"ready": true}``, then text ``{"clear": true}`` on a
yield or raw PCM16 mono 24 kHz binary audio. Core sends raw PCM16 mono 16 kHz binary in fixed 80 ms chunks
(1280 samples, 2560 bytes). There are no credentials in the URL, status or logs, and no retry or fallback: a failed
start, timeout, EOF or write error ends the voice and leaves the Manager call (and its typed path) open.
"""
from __future__ import annotations

import asyncio
import contextlib
import inspect
import io
import json
import logging
import math
import re
import sys
import wave
from array import array
from collections import Counter, deque
from collections.abc import Awaitable, Callable, Sequence
from typing import Any
from urllib.parse import urlsplit

from ..redact import redact
from .media import MAX_QUEUED_FRAMES, RATE
from .protocol import LiveError

log = logging.getLogger(__name__)

DUPLEX_URL_DEFAULT = "ws://127.0.0.1:8765/voice"
INPUT_RATE = 16000
INPUT_FRAME_SAMPLES = 1280  # 80 ms at 16 kHz
INPUT_FRAME_MS = 80
INPUT_FRAME_BYTES = INPUT_FRAME_SAMPLES * 2
OUTPUT_RATE = RATE  # 24 kHz

READY_TIMEOUT_S = 45.0  # connect plus readiness stays under a 60 s client request timeout
WRITE_TIMEOUT_S = 5.0
STOP_TIMEOUT_S = 3.0
MAX_MESSAGE_BYTES = 1_048_576
# The voice service sends a whole synthesized clause at once (up to ~7 s seen), so the client
# queue must hold one clause without dropping its start: 375 packets is 30 s at 80 ms.
MAX_OUT_QUEUE = 375
MAX_INPUT_BYTES = INPUT_RATE * 2 * 2  # two seconds of resampled microphone audio
CHAR_MS = INPUT_FRAME_MS / 1000.0
SAMPLE_RATE = INPUT_RATE
FRAME_SAMPLES = INPUT_FRAME_SAMPLES
FRAME_RING_SECONDS = 60.0
FRAME_RING_FRAMES = int(FRAME_RING_SECONDS / (INPUT_FRAME_MS / 1000.0))
MAX_SPEECH_SPANS = 256
SPEECH_GAP_S = 1.5
SPEECH_PADDING_S = 0.3
MAX_DELEGATE_AUDIO_S = 30.0
MAX_PENDING_DELEGATIONS = 4
MAX_SEEN_DELEGATIONS = 256
MAX_RESULT_CHARS = 2000
NO_CATCH_TEXT = "I did not catch that request. Ask the user to repeat it."
TOO_MANY_TEXT = "Too many requests are waiting. Ask the user to try again in a moment."
VAD_NOISE_FACTOR = 3.0
VAD_MIN_RMS = 120.0
VAD_NOISE_CAP = 500.0
VAD_NOISE_UPDATE = 0.05
VAD_HANGOVER_MS = 400.0
VAD_MIN_SPAN_MS = 200.0

_CLEAR = object()
_HOST_RE = re.compile(r"^[A-Za-z0-9._-]+$|^[0-9A-Fa-f:.]+$")
_local_voice: Any = None


async def _local_transcribe(wav: bytes) -> str:
    """Production fallback: the same in-process local VoiceManager API used by `/api/voice/transcribe`."""
    global _local_voice
    if _local_voice is None:
        from ...config import ConfigFile
        from ...voice.manager import VoiceManager

        _local_voice = VoiceManager(lambda: ConfigFile().read()["values"]["voice"]["stt_model"])
    result = await _local_voice.transcribe(wav)
    return result.text if hasattr(result, "text") else str(result)


def valid_duplex_url(value: Any) -> bool:
    """A ws/wss URL with a host and port, no userinfo credentials and no fragment."""
    if not isinstance(value, str) or not value or len(value) > 2048 or any(c.isspace() for c in value):
        return False
    try:
        parts = urlsplit(value)
        port = parts.port
    except ValueError:
        return False
    if parts.scheme not in ("ws", "wss") or not parts.hostname:
        return False
    if parts.username is not None or parts.password is not None or "@" in parts.netloc:
        return False
    if parts.fragment or not _HOST_RE.fullmatch(parts.hostname):
        return False
    if port is not None and not 1 <= port <= 65535:
        return False
    return True


def _require_url(url: str) -> str:
    if not valid_duplex_url(url):
        raise LiveError("duplex_config", "The duplex service URL must be a ws:// or wss:// URL without credentials")
    return url


async def connect_duplex(url: str) -> Any:
    """Open the single outbound WebSocket connection. No shell, subprocess or retry."""
    _require_url(url)
    from websockets.asyncio.client import connect

    return await connect(url)


class StreamResampler:
    """Streaming linear PCM16 resampler with state carried across arbitrary chunk boundaries."""

    def __init__(self, in_rate: int = RATE, out_rate: int = INPUT_RATE) -> None:
        if in_rate <= 0 or out_rate <= 0:
            raise ValueError("sample rates must be positive")
        self.step = in_rate / out_rate
        self.next_pos = 0.0
        self.count = 0
        self.prev: int | None = None
        self.tail = b""

    def feed(self, pcm: bytes) -> bytes:
        if not pcm:
            return b""
        if self.tail:
            pcm = self.tail + pcm
            self.tail = b""
        if len(pcm) % 2:
            self.tail = pcm[-1:]
            pcm = pcm[:-1]
        if not pcm:
            return b""
        samples = array("h")
        samples.frombytes(pcm)
        if sys.byteorder != "little":
            samples.byteswap()
        values = samples.tolist()
        n = len(values)
        if self.prev is None:
            data = values
            data_start = self.count
        else:
            data = [self.prev, *values]
            data_start = self.count - 1
        last_index = self.count + n - 1
        out = array("h")
        pos = self.next_pos
        while pos < last_index:
            index = int(pos)
            frac = pos - index
            a = data[index - data_start]
            b = data[index - data_start + 1]
            if frac == 0.0:
                value = a
            else:
                value = int(round(a * (1.0 - frac) + b * frac))
            if value > 32767:
                value = 32767
            elif value < -32768:
                value = -32768
            out.append(value)
            pos += self.step
        self.next_pos = pos
        self.count += n
        self.prev = values[-1]
        if sys.byteorder != "little":
            out.byteswap()
        return out.tobytes()


def frame_rms(frame: bytes) -> float:
    """RMS amplitude of one PCM16 frame (0..32768)."""
    count = len(frame) // 2
    if count <= 0:
        return 0.0
    samples = array("h")
    samples.frombytes(frame[: count * 2])
    if sys.byteorder != "little":
        samples.byteswap()
    total = 0
    for sample in samples:
        total += sample * sample
    return math.sqrt(total / count)


def detect_speech_spans(
    frames: Sequence[bytes],
    *,
    start_frame: int = 0,
    frame_ms: float = INPUT_FRAME_MS,
    noise_factor: float = VAD_NOISE_FACTOR,
    min_rms: float = VAD_MIN_RMS,
    hangover_ms: float = VAD_HANGOVER_MS,
    min_span_ms: float = VAD_MIN_SPAN_MS,
) -> list[tuple[int, int]]:
    """Energy VAD over fixed-size PCM16 frames: adaptive noise floor, hangover and minimum span.

    Returns inclusive-start/exclusive-end frame spans offset by ``start_frame``.
    """
    if not frames or frame_ms <= 0:
        return []
    energies = [frame_rms(frame) for frame in frames]
    noise = min(energies[0], VAD_NOISE_CAP)
    active: list[int] = []
    for index, energy in enumerate(energies):
        threshold = max(min_rms, noise * noise_factor)
        if energy > threshold:
            active.append(index)
        else:
            noise += (min(energy, VAD_NOISE_CAP * 1.5) - noise) * VAD_NOISE_UPDATE
            if noise < 0.0:
                noise = 0.0
    if not active:
        return []
    hangover_frames = max(0, int(round(hangover_ms / frame_ms)))
    groups: list[list[int]] = []
    for index in active:
        if groups and index - groups[-1][-1] <= hangover_frames + 1:
            groups[-1].append(index)
        else:
            groups.append([index])
    spans: list[tuple[int, int]] = []
    for group in groups:
        first, last = group[0], group[-1]
        if (last - first + 1) * frame_ms < min_span_ms:
            continue
        end = min(len(frames), last + 1 + hangover_frames)
        spans.append((start_frame + first, start_frame + end))
    return spans


class _Connection:
    """One attached client socket and its bounded, ordered outbound queue."""

    def __init__(self, websocket: Any) -> None:
        self.websocket = websocket
        self.out: deque[Any] = deque()
        self.event = asyncio.Event()
        self.sender: asyncio.Task[None] | None = None


class DuplexVoice:
    """A Core-owned full-duplex call: mic/playback PCM both ways, service over an outbound WebSocket."""

    speaks_for_manager = False

    def __init__(self, svc: Any, call: Any, *, url: str = DUPLEX_URL_DEFAULT,
                 connect: Callable[[str], Awaitable[Any]] | None = None,
                 transcribe: Callable[[bytes], Any] | None = None) -> None:
        self.svc, self.call = svc, call
        self.url = url
        self._connect = connect or connect_duplex
        self._transcribe = transcribe or _local_transcribe
        self.ws: Any = None
        self._ending = False
        self._lost_code: str | None = None
        self._closing_event = asyncio.Event()
        self._cleanup_task: asyncio.Task[None] | None = None
        self._cleanup_ran = False
        self._reader_task: asyncio.Task[None] | None = None
        self._input_task: asyncio.Task[None] | None = None
        self._send_lock = asyncio.Lock()
        self._frames: deque[tuple[int, bytes]] = deque(maxlen=FRAME_RING_FRAMES)
        self._next_frame = 0
        self._spans: deque[tuple[int, int]] = deque(maxlen=MAX_SPEECH_SPANS)
        self._last_delegate_frame = -1
        self._seen_delegations: deque[str] = deque(maxlen=MAX_SEEN_DELEGATIONS)
        self._seen_delegation_set: set[str] = set()
        self._pending_delegations: set[str] = set()
        self._answers: dict[str, list[str]] = {}
        self._result_state: dict[str, str] = {}  # delegation -> "working" | "terminal", for send ordering
        self._delegate_tasks: set[asyncio.Task[None]] = set()
        self._resampler = StreamResampler(RATE, INPUT_RATE)
        self._pcm = bytearray()
        self._frame_ready = asyncio.Event()
        self._muted = False
        self._accept_input = True
        self._in_noise: float | None = None
        self._farewell_done = asyncio.Event()
        self._farewell_pending = False
        self._client: _Connection | None = None
        self.stats: Counter[str] = Counter()
        self.style = "duplex"

    # -- lifecycle ------------------------------------------------------------

    async def open(self) -> None:
        _require_url(self.url)
        self.stats["open"] += 1
        loop = asyncio.get_running_loop()
        deadline = loop.time() + READY_TIMEOUT_S
        try:
            ws = await asyncio.wait_for(self._connect(self.url), max(0.001, deadline - loop.time()))
        except TimeoutError:
            await self._cleanup(notify=False)
            raise LiveError("duplex_timeout", "Timed out connecting to the duplex voice") from None
        except LiveError:
            await self._cleanup(notify=False)
            raise
        except Exception as exc:  # noqa: BLE001 - connection details stay bounded
            await self._cleanup(notify=False)
            raise LiveError("duplex_start", f"Could not connect to the duplex voice: {type(exc).__name__}") from None
        self.ws = ws
        if self._ending:
            self.ws = None
            await self._close_ws(ws)
            raise LiveError("duplex_cancelled", "The Manager call ended while the duplex voice was starting")
        try:
            message = await self._wait_ready(ws, max(0.001, deadline - loop.time()))
            if self._ending:
                raise LiveError("duplex_cancelled", "The Manager call ended while the duplex voice was starting")
            if not isinstance(message, str):
                raise LiveError("duplex_protocol", "The duplex voice did not send a readiness event")
            event = self._parse_text(message)
            if event.get("ready") is not True:
                raise LiveError("duplex_protocol", "The duplex voice did not send a readiness event")
        except TimeoutError:
            await self._cleanup(notify=False)
            raise LiveError("duplex_timeout", "Timed out waiting for the duplex voice to become ready") from None
        except LiveError:
            await self._cleanup(notify=False)
            raise
        except Exception as exc:  # noqa: BLE001
            await self._cleanup(notify=False)
            if self._ending:
                raise LiveError("duplex_cancelled", "The Manager call ended while the duplex voice was starting") from None
            raise LiveError("duplex_closed", "The duplex voice ended before it was ready") from None
        except BaseException:
            await self._cleanup(notify=False)
            raise
        self.stats["ready"] += 1
        self._reader_task = asyncio.create_task(self._read_loop(), name="nexus-duplex-read")
        self._input_task = asyncio.create_task(self._input_loop(), name="nexus-duplex-input")

    async def _wait_ready(self, ws: Any, timeout: float) -> Any:
        """Wait for the service's readiness text, waking at once if the call closes meanwhile."""
        recv = asyncio.create_task(ws.recv())
        closed = asyncio.create_task(self._closing_event.wait())
        try:
            done, _ = await asyncio.wait({recv, closed}, timeout=timeout, return_when=asyncio.FIRST_COMPLETED)
            if not done:
                raise TimeoutError
            if self._ending or (closed in done and recv not in done):
                raise LiveError("duplex_cancelled", "The Manager call ended while the duplex voice was starting")
            return recv.result()
        finally:
            for task in (recv, closed):
                if not task.done():
                    task.cancel()
            await asyncio.gather(recv, closed, return_exceptions=True)

    async def close(self, reason: str = "done") -> None:
        if self._ending:
            task = self._cleanup_task
            if task is not None and not task.done() and task is not asyncio.current_task():
                await asyncio.gather(task, return_exceptions=True)
            return
        self._ending = True
        self.stats[f"close.{reason}"] += 1
        self._closing_event.set()
        self._wake_loops()
        await self._cleanup(notify=False)

    def stop_input(self) -> None:
        """Stop forwarding microphone audio to the voice model; keep the service fed with paced silence."""
        self._accept_input = False
        self._farewell_pending = True
        self._frame_ready.set()

    async def wait_farewell(self) -> None:
        await self._farewell_done.wait()

    def _wake_loops(self) -> None:
        self._frame_ready.set()
        self._farewell_done.set()

    def _lost(self, message: str, code: str, *, fix: str = "Start the call again.") -> None:
        if self._ending:
            return
        self._ending = True
        self._lost_code = code
        self.stats[f"lost.{code}"] += 1
        self._closing_event.set()
        if self.call.active:
            self.svc._set_error(self.call, {"code": code, "message": redact(message), "fix": fix})
        self._wake_loops()
        self._cleanup_task = asyncio.ensure_future(self._cleanup(notify=True))

    async def _close_ws(self, ws: Any) -> None:
        if ws is None:
            return
        with contextlib.suppress(Exception):
            outcome = ws.close()
            if hasattr(outcome, "__await__"):
                await asyncio.wait_for(outcome, STOP_TIMEOUT_S)

    async def _cleanup(self, *, notify: bool) -> None:
        if self._cleanup_ran:
            return
        self._cleanup_ran = True
        self._closing_event.set()
        tasks = [task for task in (self._reader_task, self._input_task, *self._delegate_tasks)
                 if task is not None and task is not asyncio.current_task()]
        for task in tasks:
            task.cancel()
        if tasks:
            await asyncio.gather(*tasks, return_exceptions=True)
        self._delegate_tasks.clear()
        self._pending_delegations.clear()
        self._answers.clear()
        self._result_state.clear()
        connection, self._client = self._client, None
        if connection is not None:
            connection.out.clear()
            connection.event.set()
            sender = connection.sender
            if sender is not None:
                sender.cancel()
                await asyncio.gather(sender, return_exceptions=True)
            with contextlib.suppress(Exception):
                await connection.websocket.close(code=1000)
        ws, self.ws = self.ws, None
        if ws is not None:
            await self._close_ws(ws)
        if notify:
            self.svc.live_ended(self)

    # -- service WebSocket I/O ------------------------------------------------

    @staticmethod
    def _parse_text(message: str) -> dict[str, Any]:
        try:
            event = json.loads(message)
        except ValueError:
            raise LiveError("duplex_protocol", "The duplex voice sent a malformed event") from None
        if not isinstance(event, dict):
            raise LiveError("duplex_protocol", "The duplex voice sent a malformed event")
        return event

    @staticmethod
    def _closed_error(exc: BaseException) -> bool:
        return isinstance(exc, EOFError) or type(exc).__name__.startswith("ConnectionClosed")

    async def _read_loop(self) -> None:
        try:
            while not self._ending:
                ws = self.ws
                if ws is None:
                    return
                message = await ws.recv()
                if message is None:
                    if not self._ending:
                        self._lost("The duplex voice ended the call.", "duplex_eof")
                    return
                if isinstance(message, (bytes, bytearray)):
                    if len(message) % 2:
                        raise LiveError("duplex_protocol", "The duplex voice sent malformed audio")
                    if message:
                        self.stats["audio.to_client"] += 1
                        self._deliver_audio(bytes(message))
                        self._note_activity()
                elif isinstance(message, str):
                    event = self._parse_text(message)
                    if event.get("clear"):
                        self.stats["event.clear"] += 1
                        self._clear_outbound()
                    if "speech" in event:
                        self._record_speech(event.get("speech"))
                    if "delegate" in event:
                        self._handle_delegate(event.get("delegate"))
                else:
                    raise LiveError("duplex_protocol", "The duplex voice sent a malformed event")
        except asyncio.CancelledError:
            raise
        except LiveError as exc:
            if not self._ending:
                self._lost(exc.message, exc.code)
        except Exception as exc:  # noqa: BLE001
            if self._ending:
                return
            if self._closed_error(exc):
                self._lost("The duplex voice ended the call.", "duplex_eof")
            else:
                log.warning("duplex voice reader failed: %s", type(exc).__name__)
                self._lost("The duplex voice connection failed.", "duplex_failed")

    async def _send_frame(self, frame: bytes) -> None:
        ws = self.ws
        if ws is None or self._ending:
            return
        try:
            async with self._send_lock:
                if self.ws is None or self._ending:
                    return
                await asyncio.wait_for(ws.send(frame), WRITE_TIMEOUT_S)
                index = self._next_frame
                self._next_frame += 1
                self._frames.append((index, bytes(frame)))
                self.stats["frames.to_voice"] += 1
        except asyncio.CancelledError:
            raise
        except TimeoutError:
            self._lost("The duplex voice stopped accepting audio.", "duplex_write_timeout")
        except Exception as exc:  # noqa: BLE001
            if not self._ending:
                if self._closed_error(exc):
                    self._lost("The duplex voice ended the call.", "duplex_eof")
                else:
                    self._lost("The duplex voice connection failed.", "duplex_failed")

    async def _input_loop(self) -> None:
        loop = asyncio.get_running_loop()
        interval = CHAR_MS
        next_at = loop.time()
        try:
            while not self._ending:
                if self._muted or not self._accept_input:
                    now = loop.time()
                    if next_at > now:
                        await asyncio.sleep(next_at - now)
                    if self._ending:
                        return
                    if not (self._muted or not self._accept_input):
                        continue
                    await self._send_frame(bytes(INPUT_FRAME_BYTES))
                    next_at += interval
                    if next_at < loop.time():
                        next_at = loop.time()
                    continue
                while (len(self._pcm) < INPUT_FRAME_BYTES and not self._ending
                       and not self._muted and self._accept_input):
                    self._frame_ready.clear()
                    if (len(self._pcm) >= INPUT_FRAME_BYTES or self._ending
                            or self._muted or not self._accept_input):
                        break
                    await self._frame_ready.wait()
                if self._ending:
                    return
                if self._muted or not self._accept_input:
                    continue
                if len(self._pcm) < INPUT_FRAME_BYTES:
                    continue
                frame = bytes(self._pcm[:INPUT_FRAME_BYTES])
                del self._pcm[:INPUT_FRAME_BYTES]
                now = loop.time()
                if next_at > now:
                    await asyncio.sleep(next_at - now)
                if self._ending:
                    return
                if self._muted or not self._accept_input:
                    continue
                self._detect_uplink_speech(frame)
                await self._send_frame(frame)
                next_at = max(next_at + interval, loop.time())
        except asyncio.CancelledError:
            raise

    # -- client socket --------------------------------------------------------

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
        if self._ending or self.ws is None:
            self._client = None
            with contextlib.suppress(Exception):
                await websocket.close(code=4404)
            return
        loop = asyncio.get_running_loop()
        connection.sender = loop.create_task(self._send_loop(connection), name="nexus-duplex-send")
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
                    resampled = self._resampler.feed(data)
                    if resampled:
                        self._pcm.extend(resampled)
                        if len(self._pcm) > MAX_INPUT_BYTES:
                            excess = len(self._pcm) - MAX_INPUT_BYTES
                            if excess % 2:
                                excess += 1
                            del self._pcm[:excess]
                            self.stats["audio.dropped_oldest"] += 1
                        if len(self._pcm) >= INPUT_FRAME_BYTES:
                            self._frame_ready.set()
                elif message.get("text") == "mute":
                    self._muted = True
                    self.stats["client.mute"] += 1
                    self._frame_ready.set()
                elif message.get("text") == "unmute":
                    self._muted = False
                    self.stats["client.unmute"] += 1
                    self._frame_ready.set()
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
        try:
            while True:
                while connection.out:
                    item = connection.out.popleft()
                    if item is _CLEAR:
                        await connection.websocket.send_text("clear")
                    else:
                        await connection.websocket.send_bytes(item)
                connection.event.clear()
                if not connection.out:
                    await connection.event.wait()
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - the client socket went away; receive will end it
            return

    def _deliver_audio(self, pcm: bytes) -> None:
        connection = self._client
        if connection is None:
            return
        if len(connection.out) >= MAX_OUT_QUEUE:
            for index, item in enumerate(connection.out):
                if item is not _CLEAR:
                    del connection.out[index]
                    break
            else:
                connection.out.popleft()
            self.stats["audio.dropped_oldest"] += 1
        connection.out.append(pcm)
        connection.event.set()

    def _clear_outbound(self) -> None:
        connection = self._client
        if connection is None:
            return
        connection.out.clear()
        connection.out.append(_CLEAR)
        connection.event.set()

    # -- delegated speech -> Manager ------------------------------------------

    @staticmethod
    def _is_index(value: Any) -> bool:
        return isinstance(value, int) and not isinstance(value, bool) and value >= 0

    def _record_speech(self, payload: Any) -> None:
        if not isinstance(payload, dict):
            return
        start, end = payload.get("start"), payload.get("end")
        if not self._is_index(start) or not self._is_index(end) or end <= start:
            return
        self._spans.append((start, end))
        self.stats["speech.spans"] += 1
        self._note_activity()

    def _detect_uplink_speech(self, frame: bytes) -> None:
        rms = frame_rms(frame)
        noise = self._in_noise
        if noise is None:
            noise = min(rms, VAD_NOISE_CAP)
        threshold = max(VAD_MIN_RMS, noise * VAD_NOISE_FACTOR)
        if rms > threshold:
            self._note_activity()
        else:
            noise += (min(rms, VAD_NOISE_CAP * 1.5) - noise) * VAD_NOISE_UPDATE
            noise = max(noise, 0.0)
        self._in_noise = noise

    def _note_activity(self) -> None:
        note = getattr(self.svc, "note_activity", None)
        if callable(note):
            note(getattr(self.call, "call_id", None))

    def _call_current(self) -> bool:
        if self._ending or getattr(self.call, "active", True) is False:
            return False
        if getattr(self.svc, "call", self.call) is not self.call:
            return False
        return getattr(self.svc, "live", self) is self

    def _remember_delegation(self, delegation_id: str) -> bool:
        """True if this id is new (duplicates are ignored)."""
        if delegation_id in self._seen_delegation_set:
            return False
        self._seen_delegation_set.add(delegation_id)
        self._seen_delegations.append(delegation_id)
        while len(self._seen_delegations) > MAX_SEEN_DELEGATIONS:
            old = self._seen_delegations.popleft()
            self._seen_delegation_set.discard(old)
            self._result_state.pop(old, None)
        return True

    def _spawn_task(self, coro: Awaitable[Any]) -> asyncio.Task[Any]:
        task = asyncio.ensure_future(coro)
        self._delegate_tasks.add(task)
        task.add_done_callback(self._delegate_tasks.discard)
        return task

    def _frame_slice(self, start_sample: int, end_sample: int) -> bytes:
        if not self._frames or end_sample <= start_sample:
            return b""
        first = self._frames[0][0]
        last = self._frames[-1][0]
        available_start = first * FRAME_SAMPLES
        available_end = (last + 1) * FRAME_SAMPLES
        start_sample = max(start_sample, available_start)
        end_sample = min(end_sample, available_end)
        if end_sample <= start_sample:
            return b""
        frames = list(self._frames)
        out = bytearray()
        first_frame = start_sample // FRAME_SAMPLES
        last_frame = (end_sample - 1) // FRAME_SAMPLES
        for index in range(first_frame, last_frame + 1):
            offset = index - first
            if offset < 0 or offset >= len(frames):
                continue
            data = frames[offset][1]
            frame_start = index * FRAME_SAMPLES
            local_start = max(0, start_sample - frame_start)
            local_end = min(FRAME_SAMPLES, end_sample - frame_start)
            out.extend(data[local_start * 2:local_end * 2])
        return bytes(out)

    def _delegate_wav(self, spans: list[tuple[int, int]], *, lower_frame: int = 0) -> bytes:
        lower_sample = max(0, lower_frame) * FRAME_SAMPLES
        normalized: list[tuple[int, int]] = []
        for start, end in spans:
            s = max(start * FRAME_SAMPLES, lower_sample)
            e = end * FRAME_SAMPLES
            if e > s:
                normalized.append((s, e))
        merged = self._merge_speech_spans_seconds(normalized)
        if not merged:
            return b""
        # The current request is only the final merged utterance cluster; earlier clusters
        # separated by a >= 1.5 s gap are stale and must not be transcribed again.
        start, end = merged[-1]
        padding = int(round(SPEECH_PADDING_S * SAMPLE_RATE))
        start = max(lower_sample, start - padding)
        end = end + padding
        max_samples = int(MAX_DELEGATE_AUDIO_S * SAMPLE_RATE)
        if end - start > max_samples:
            start = max(lower_sample, end - max_samples)
        pcm = self._frame_slice(start, end)
        if len(pcm) % 2:
            pcm = pcm[:-1]
        if not pcm:
            return b""
        buffer = io.BytesIO()
        with wave.open(buffer, "wb") as output:
            output.setnchannels(1)
            output.setsampwidth(2)
            output.setframerate(SAMPLE_RATE)
            output.writeframes(pcm)
        return buffer.getvalue()

    def _merge_speech_spans_seconds(self, spans: list[tuple[int, int]]) -> list[tuple[int, int]]:
        merged: list[tuple[int, int]] = []
        gap_samples = int(SPEECH_GAP_S * SAMPLE_RATE)
        for start, end in sorted(spans):
            if merged and start - merged[-1][1] < gap_samples:
                merged[-1] = (merged[-1][0], max(merged[-1][1], end))
            else:
                merged.append((start, end))
        return merged

    def _vad_spans(self, start_frame: int, end_frame: int) -> list[tuple[int, int]]:
        end_frame = min(end_frame, self._next_frame)
        if end_frame <= start_frame:
            return []
        window = [(index, data) for index, data in self._frames if start_frame <= index < end_frame]
        if not window:
            return []
        return detect_speech_spans([data for _, data in window], start_frame=window[0][0])

    def _handle_delegate(self, payload: Any) -> None:
        if not self._call_current() or not isinstance(payload, dict):
            return
        delegation_id, frame = payload.get("id"), payload.get("frame")
        if not isinstance(delegation_id, str) or not delegation_id or len(delegation_id) > 200:
            return
        if not self._is_index(frame):
            return
        if not self._remember_delegation(delegation_id):
            return
        self._note_activity()
        if len(self._pending_delegations) >= MAX_PENDING_DELEGATIONS:
            self._spawn_task(self._send_result(delegation_id, "failed", TOO_MANY_TEXT))
            return
        previous = self._last_delegate_frame
        self._last_delegate_frame = max(previous, frame)
        raw_text = payload.get("text")
        text = raw_text.strip() if isinstance(raw_text, str) else ""
        if text:
            self._pending_delegations.add(delegation_id)
            self.stats["delegate.accepted"] += 1
            self.stats["delegate.text_source.service"] += 1
            self._spawn_task(self._run_delegate(delegation_id, b"", text=text))
            return
        lower = max(0, previous)
        if self._spans:
            spans = [(start, end) for start, end in self._spans
                     if start < end and end > previous and end <= frame]
        else:
            spans = self._vad_spans(lower, frame)
        wav = self._delegate_wav(spans, lower_frame=lower)
        if not spans or not wav:
            self.stats["delegate.empty"] += 1
            self._spawn_task(self._send_result(delegation_id, "failed", NO_CATCH_TEXT))
            return
        self._pending_delegations.add(delegation_id)
        self.stats["delegate.accepted"] += 1
        self.stats["delegate.text_source.stt"] += 1
        self._spawn_task(self._run_delegate(delegation_id, wav))

    async def _transcribe_audio(self, wav: bytes) -> Any:
        function = self._transcribe
        if inspect.iscoroutinefunction(function) or inspect.iscoroutinefunction(getattr(function, "__call__", None)):
            return await function(wav)
        result = await asyncio.to_thread(function, wav)
        if inspect.isawaitable(result):
            result = await result
        return result

    async def _run_delegate(self, delegation_id: str, wav: bytes, *, text: str = "") -> None:
        succeeded = False
        try:
            if not self._call_current():
                self._pending_delegations.discard(delegation_id)
                return
            if text:
                transcript = text
            else:
                raw = await self._transcribe_audio(wav)
                if hasattr(raw, "text"):
                    raw = raw.text
                transcript = raw.strip() if isinstance(raw, str) else ""
            if self._ending or not self._call_current():
                self._pending_delegations.discard(delegation_id)
                return
            if not transcript:
                self.stats["delegate.no_transcript"] += 1
                self._pending_delegations.discard(delegation_id)
                await self._send_result(delegation_id, "failed", NO_CATCH_TEXT)
                succeeded = True
                return
            self.svc.live_utterance(self.call, transcript, delegation_id=delegation_id)
            succeeded = True
            self.stats["delegate.transcribed"] += 1
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - STT failure fails closed
            log.warning("duplex delegate transcription failed: %s", type(exc).__name__)
        if not succeeded:
            self._pending_delegations.discard(delegation_id)
            self._answers.pop(delegation_id, None)
            if not self._ending:
                await self._send_result(delegation_id, "failed", NO_CATCH_TEXT)

    # -- Manager protocol hooks ----------------------------------------------

    async def stop_speaking(self) -> None:
        """Barge-in: tell the client to flush queued playback and drop Core's buffered audio.

        A delegated Manager answer stays pending and is delivered late.
        """
        if not self._ending:
            self.stats["stop_speaking"] += 1
            self._clear_outbound()

    def speak(self, text: str, delegation_id: str | None) -> None:
        """Accumulate one redacted Manager sentence for a delegated answer."""
        if self._ending or delegation_id is None or not isinstance(text, str):
            return
        if delegation_id not in self._pending_delegations:
            return
        cleaned = redact(text).strip()
        if cleaned:
            self._answers.setdefault(delegation_id, []).append(cleaned)

    def progress(self, text: str, delegation_id: str | None) -> bool:
        """Send one redacted interim update as a working result without releasing the delegation."""
        if self._ending or delegation_id is None or not isinstance(text, str):
            return False
        if delegation_id not in self._pending_delegations:
            return False
        if self._result_state.get(delegation_id) == "terminal":
            return False
        cleaned = redact(text).strip()[:MAX_RESULT_CHARS]
        if not cleaned:
            return False
        self.stats["result.working"] += 1
        self._spawn_task(self._send_result(delegation_id, "working", cleaned))
        return True

    def note(self, text: str, delegation_id: str | None = None) -> None:
        pass

    def turn_done(self, delegation_id: str | None, spoke: bool, error: str | None) -> None:
        if delegation_id is None or delegation_id not in self._pending_delegations:
            return
        self._pending_delegations.discard(delegation_id)
        parts = self._answers.pop(delegation_id, [])
        status = "failed" if error else "done"
        text = " ".join(parts).strip()
        if error and not text:
            text = redact(str(error))
        text = redact(text)[:MAX_RESULT_CHARS]
        self.stats[f"result.{status}"] += 1
        if self._farewell_pending:
            self._farewell_done.set()
        if not self._ending:
            self._spawn_task(self._send_result(delegation_id, status, text))

    async def _send_result(self, delegation_id: str, status: str, text: str) -> None:
        if status == "working" and self._result_state.get(delegation_id) == "terminal":
            return
        if status != "working":
            self._result_state[delegation_id] = "terminal"
        if self._ending or self.ws is None:
            return
        value = redact(str(text or ""))[:MAX_RESULT_CHARS]
        message = json.dumps({"result": {"id": delegation_id, "status": status, "text": value}},
                             separators=(",", ":"))
        try:
            async with self._send_lock:
                ws = self.ws
                if self._ending or ws is None:
                    return
                await asyncio.wait_for(ws.send(message), WRITE_TIMEOUT_S)
                self.stats["results.sent"] += 1
                self._note_activity()
        except asyncio.CancelledError:
            raise
        except TimeoutError:
            self._lost("The duplex voice stopped accepting results.", "duplex_write_timeout")
        except Exception as exc:  # noqa: BLE001
            if not self._ending:
                if self._closed_error(exc):
                    self._lost("The duplex voice ended the call.", "duplex_eof")
                else:
                    self._lost("The duplex voice connection failed.", "duplex_failed")

    def info(self) -> dict[str, Any]:
        return {"style": self.style, "client_attached": self._client is not None,
                "counts": dict(self.stats)}
