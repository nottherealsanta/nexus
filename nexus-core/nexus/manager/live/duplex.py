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
import json
import logging
import re
import sys
from array import array
from collections import Counter, deque
from collections.abc import Awaitable, Callable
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
MAX_OUT_QUEUE = MAX_QUEUED_FRAMES
MAX_INPUT_BYTES = INPUT_RATE * 2 * 2  # two seconds of resampled microphone audio
CHAR_MS = INPUT_FRAME_MS / 1000.0

_CLEAR = object()
_HOST_RE = re.compile(r"^[A-Za-z0-9._-]+$|^[0-9A-Fa-f:.]+$")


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
                 connect: Callable[[str], Awaitable[Any]] | None = None) -> None:
        self.svc, self.call = svc, call
        self.url = url
        self._connect = connect or connect_duplex
        self.ws: Any = None
        self._ending = False
        self._lost_code: str | None = None
        self._closing_event = asyncio.Event()
        self._cleanup_task: asyncio.Task[None] | None = None
        self._cleanup_ran = False
        self._reader_task: asyncio.Task[None] | None = None
        self._input_task: asyncio.Task[None] | None = None
        self._resampler = StreamResampler(RATE, INPUT_RATE)
        self._pcm = bytearray()
        self._frame_ready = asyncio.Event()
        self._muted = False
        self._accept_input = True
        self._farewell_done = asyncio.Event()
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
        self._wake_loops()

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
        tasks = [task for task in (self._reader_task, self._input_task)
                 if task is not None and task is not asyncio.current_task()]
        for task in tasks:
            task.cancel()
        if tasks:
            await asyncio.gather(*tasks, return_exceptions=True)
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
                elif isinstance(message, str):
                    event = self._parse_text(message)
                    if event.get("clear"):
                        self.stats["event.clear"] += 1
                        self._clear_outbound()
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
            await asyncio.wait_for(ws.send(frame), WRITE_TIMEOUT_S)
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

    # -- Manager protocol hooks ----------------------------------------------

    async def stop_speaking(self) -> None:
        """Barge-in: tell the client to flush queued playback and drop Core's buffered audio."""
        if not self._ending:
            self.stats["stop_speaking"] += 1
            self._clear_outbound()

    def speak(self, text: str, delegation_id: str | None) -> None:
        """Duplex audio is model-to-model; the initial feature adds no Manager speech bridge."""

    def note(self, text: str, delegation_id: str | None = None) -> None:
        pass

    def turn_done(self, delegation_id: str | None, spoke: bool, error: str | None) -> None:
        pass

    def info(self) -> dict[str, Any]:
        return {"style": self.style, "client_attached": self._client is not None,
                "counts": dict(self.stats)}
