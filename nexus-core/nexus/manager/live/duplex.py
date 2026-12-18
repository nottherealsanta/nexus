"""Full-duplex voice over the static SSH subprocess (plan 88 step 4: generic duplex endpoint).

Core owns the call: the client sends PCM16 mono 24 kHz on the audio WebSocket and receives PCM16 mono 24 kHz
back. The voice model runs on another host as a line-oriented process:

    ssh -T <host> 'cd repos/nexus-full-duplex && PYTHONPATH=.upstream/mac exec .venv/bin/python -u engine.py'

Its stdin is raw PCM16 mono 16 kHz in 80 ms frames (1280 samples, 2560 bytes); stdout is one JSON object per line:
``{"ready": true}`` once at startup, ``{"clear": true}`` when a reply is yielded, and ``{"audio": "<base64>"}`` with
24 kHz PCM16. There is no retry and no fallback: EOF or a write failure ends the voice and leaves the Manager call
(and its typed path) open with the error shown.
"""
from __future__ import annotations

import asyncio
import base64
import contextlib
import json
import logging
import re
import sys
import time
from array import array
from collections import Counter, deque
from collections.abc import Awaitable, Callable
from typing import Any

from ..redact import redact
from .media import MAX_QUEUED_FRAMES, RATE
from .protocol import LiveError

log = logging.getLogger(__name__)

DUPLEX_HOST_DEFAULT = "hamming"
DUPLEX_HOST_RE = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._@-]{0,254}")
# Exact static command from nexus-full-duplex/talk.py: fixed, never taken from user input.
DUPLEX_COMMAND = (
    "cd repos/nexus-full-duplex && PYTHONPATH=.upstream/mac exec .venv/bin/python -u engine.py"
)
INPUT_RATE = 16000
INPUT_FRAME_SAMPLES = 1280  # 80 ms at 16 kHz
INPUT_FRAME_MS = 80
INPUT_FRAME_BYTES = INPUT_FRAME_SAMPLES * 2
OUTPUT_RATE = RATE  # 24 kHz

READY_TIMEOUT_S = 45.0  # plus SSH ConnectTimeout=8 stays under a 60 s client request timeout
WRITE_TIMEOUT_S = 5.0
STOP_TIMEOUT_S = 3.0
EOF_GRACE_S = 2.0
MAX_EVENT_BYTES = 1_048_576
MAX_OUT_QUEUE = MAX_QUEUED_FRAMES
MAX_INPUT_BYTES = INPUT_RATE * 2 * 2  # two seconds of resampled microphone audio
CHAR_MS = INPUT_FRAME_MS / 1000.0

_CLEAR = object()


def valid_host(host: Any) -> bool:
    """An SSH alias or ``user@host`` that cannot be mistaken for an option or another argument."""
    return isinstance(host, str) and bool(DUPLEX_HOST_RE.fullmatch(host))


def _resample_host(host: str) -> str:
    if not valid_host(host):
        raise LiveError("duplex_config", f"Invalid duplex SSH host {host!r}")
    return host


async def spawn_duplex(host: str) -> Any:
    """Spawn the one fixed SSH command. No shell is involved in the local command line."""
    _resample_host(host)
    return await asyncio.create_subprocess_exec(
        "ssh", "-T",
        "-o", "BatchMode=yes",
        "-o", "ConnectTimeout=8",
        "-o", "StrictHostKeyChecking=yes",
        host, DUPLEX_COMMAND,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
        limit=MAX_EVENT_BYTES + 1,
    )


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
    """A Core-owned full-duplex call: mic/playback PCM both ways, process over SSH."""

    speaks_for_manager = False

    def __init__(self, svc: Any, call: Any, *, host: str = DUPLEX_HOST_DEFAULT,
                 spawn: Callable[[str], Awaitable[Any]] | None = None) -> None:
        self.svc, self.call = svc, call
        self.host = host
        self._spawn = spawn or spawn_duplex
        self.proc: Any = None
        self._ending = False
        self._lost_code: str | None = None
        self._cleanup_task: asyncio.Task[None] | None = None
        self._cleanup_ran = False
        self._reader_task: asyncio.Task[None] | None = None
        self._input_task: asyncio.Task[None] | None = None
        self._stderr_task: asyncio.Task[None] | None = None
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
        _resample_host(self.host)
        self.stats["open"] += 1
        try:
            self.proc = await self._spawn(self.host)
        except LiveError:
            await self._cleanup(notify=False)
            raise
        except Exception as exc:  # noqa: BLE001 - startup details stay bounded
            await self._cleanup(notify=False)
            raise LiveError("duplex_start", f"Could not start the duplex voice: {type(exc).__name__}") from None
        if self._ending:
            proc, self.proc = self.proc, None
            await self._terminate_proc(proc)
            raise LiveError("duplex_cancelled", "The Manager call ended while the duplex voice was starting")
        if self.proc is None:
            await self._cleanup(notify=False)
            raise LiveError("duplex_start", "The duplex voice process did not start")
        self._stderr_task = asyncio.create_task(self._drain_stderr(), name="nexus-duplex-stderr")
        try:
            line = await asyncio.wait_for(self._read_line(), READY_TIMEOUT_S)
            if self._ending:
                raise LiveError("duplex_cancelled", "The Manager call ended while the duplex voice was starting")
            if not line:
                raise LiveError("duplex_closed", "The duplex voice exited before it was ready")
            event = self._parse_event(line)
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
            raise LiveError("duplex_protocol", f"Could not read the duplex voice readiness: {type(exc).__name__}") from None
        except BaseException:
            await self._cleanup(notify=False)
            raise
        self.stats["ready"] += 1
        self._reader_task = asyncio.create_task(self._read_loop(), name="nexus-duplex-read")
        self._input_task = asyncio.create_task(self._input_loop(), name="nexus-duplex-input")

    async def close(self, reason: str = "done") -> None:
        if self._ending:
            task = self._cleanup_task
            if task is not None and not task.done() and task is not asyncio.current_task():
                await asyncio.gather(task, return_exceptions=True)
            return
        self._ending = True
        self.stats[f"close.{reason}"] += 1
        self._wake_loops()
        await self._cleanup(notify=False)

    def stop_input(self) -> None:
        """Stop forwarding microphone audio to the voice model; keep the engine fed with paced silence."""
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
        if self.call.active:
            self.svc._set_error(self.call, {"code": code, "message": redact(message), "fix": fix})
        self._wake_loops()
        self._cleanup_task = asyncio.ensure_future(self._cleanup(notify=True))

    async def _cleanup(self, *, notify: bool) -> None:
        if self._cleanup_ran:
            return
        self._cleanup_ran = True
        tasks = [task for task in (self._reader_task, self._input_task, self._stderr_task)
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
        proc, self.proc = self.proc, None
        if proc is not None:
            await self._terminate_proc(proc, grace=EOF_GRACE_S if self._lost_code == "duplex_eof" else 0.0)
        if notify:
            self.svc.live_ended(self)

    async def _terminate_proc(self, proc: Any, *, grace: float = 0.0) -> None:
        if proc is None:
            return
        stdin = getattr(proc, "stdin", None)
        if stdin is not None:
            with contextlib.suppress(Exception):
                stdin.close()
            wait_closed = getattr(stdin, "wait_closed", None)
            if wait_closed is not None:
                with contextlib.suppress(Exception):
                    outcome = wait_closed()
                    if hasattr(outcome, "__await__"):
                        await asyncio.wait_for(outcome, STOP_TIMEOUT_S)
        if grace > 0 and getattr(proc, "returncode", None) is None:
            with contextlib.suppress(TimeoutError, asyncio.TimeoutError, Exception):
                await asyncio.wait_for(proc.wait(), grace)
        if getattr(proc, "returncode", None) is None:
            with contextlib.suppress(Exception):
                proc.terminate()
            try:
                await asyncio.wait_for(proc.wait(), STOP_TIMEOUT_S)
            except (TimeoutError, Exception):  # noqa: BLE001
                with contextlib.suppress(Exception):
                    proc.kill()
                with contextlib.suppress(Exception):
                    await asyncio.wait_for(proc.wait(), STOP_TIMEOUT_S)

    # -- process I/O ----------------------------------------------------------

    async def _read_line(self) -> bytes:
        proc = self.proc
        if proc is None:
            return b""
        line = await proc.stdout.readline()
        if not isinstance(line, (bytes, bytearray)):
            line = bytes(line or b"")
        if len(line) > MAX_EVENT_BYTES:
            raise LiveError("duplex_protocol", "The duplex voice sent an oversize event")
        return bytes(line)

    @staticmethod
    def _parse_event(line: bytes) -> dict[str, Any]:
        try:
            event = json.loads(line.decode("utf-8"))
        except (UnicodeDecodeError, ValueError):
            raise LiveError("duplex_protocol", "The duplex voice sent a malformed event") from None
        if not isinstance(event, dict):
            raise LiveError("duplex_protocol", "The duplex voice sent a malformed event")
        return event

    async def _drain_stderr(self) -> None:
        """Drain the engine's diagnostic stream without retaining or logging its text (it can echo model output)."""
        proc = self.proc
        stderr = getattr(proc, "stderr", None) if proc is not None else None
        if stderr is None:
            return
        try:
            while True:
                line = await stderr.readline()
                if not line:
                    return
                self.stats["diag.lines"] += 1
                self.stats["diag.bytes"] += len(line) if isinstance(line, (bytes, bytearray)) else len(str(line))
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - stderr is diagnostic only
            return

    async def _read_loop(self) -> None:
        try:
            while not self._ending:
                line = await self._read_line()
                if not line:
                    if not self._ending:
                        self._lost("The duplex voice ended the call.", "duplex_eof")
                    return
                event = self._parse_event(line)
                if event.get("clear"):
                    self.stats["event.clear"] += 1
                    self._clear_outbound()
                if "audio" in event:
                    audio = event.get("audio")
                    if audio is None or audio == "":
                        continue
                    if not isinstance(audio, str):
                        raise LiveError("duplex_protocol", "The duplex voice sent malformed audio")
                    try:
                        pcm = base64.b64decode(audio, validate=True)
                    except Exception:  # noqa: BLE001
                        raise LiveError("duplex_protocol", "The duplex voice sent malformed audio") from None
                    if len(pcm) % 2:
                        raise LiveError("duplex_protocol", "The duplex voice sent malformed audio")
                    if pcm:
                        self.stats["audio.to_client"] += 1
                        self._deliver_audio(pcm)
        except asyncio.CancelledError:
            raise
        except LiveError as exc:
            if not self._ending:
                self._lost(exc.message, exc.code)
        except Exception as exc:  # noqa: BLE001
            if not self._ending:
                log.warning("duplex voice reader failed: %s", type(exc).__name__)
                self._lost("The duplex voice connection failed.", "duplex_failed")

    async def _write_frame(self, frame: bytes) -> None:
        proc = self.proc
        if proc is None or self._ending:
            return
        try:
            proc.stdin.write(frame)
            await asyncio.wait_for(proc.stdin.drain(), WRITE_TIMEOUT_S)
            self.stats["frames.to_voice"] += 1
        except asyncio.CancelledError:
            raise
        except TimeoutError:
            self._lost("The duplex voice stopped accepting audio.", "duplex_write_timeout")
        except Exception:  # noqa: BLE001 - broken pipe or closed stdin
            self._lost("The duplex voice ended the call.", "duplex_eof")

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
                    await self._write_frame(bytes(INPUT_FRAME_BYTES))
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
                await self._write_frame(frame)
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
        if self._ending or self.proc is None:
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
        return {"style": self.style, "host": self.host, "client_attached": self._client is not None,
                "counts": dict(self.stats)}
