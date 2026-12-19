"""Per-call recordings for GPT-Live voice (``manager.record_calls`` or ``NEXUS_MANAGER_RECORD=1``).

Writes ``~/.nexus/manager-recordings/<YYYYmmdd-HHMMSS>-live/`` with ``input.wav`` (PCM16 mono 24 kHz received from
the client), ``output.wav`` (model audio sent to the client, on the call timeline with silence for gaps) and
``events.jsonl`` (``t_rel`` seconds since call start, wall time, event kind and fields). Off unless enabled, and
bounded to 30 minutes per call.
"""
from __future__ import annotations

import contextlib
import json
import logging
import os
import time
import wave
from collections.abc import Callable, Mapping
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from .media import RATE

log = logging.getLogger(__name__)

MAX_SECONDS = 30 * 60.0


def recording_enabled(settings: Mapping[str, Any], env: Mapping[str, str] | None = None) -> bool:
    environ = os.environ if env is None else env
    return environ.get("NEXUS_MANAGER_RECORD") == "1" or bool(settings.get("record_calls"))


def _wall_iso(epoch: float) -> str:
    return datetime.fromtimestamp(epoch, UTC).isoformat(timespec="milliseconds").replace("+00:00", "Z")


class Recorder:
    """One call's recording. All methods are safe to call after ``close`` or after the 30 minute bound."""

    def __init__(self, root: Path | None = None, *, clock: Callable[[], float] = time.monotonic,
                 wall: Callable[[], float] = time.time, max_seconds: float = MAX_SECONDS,
                 rate: int = RATE) -> None:
        self._clock, self._wall = clock, wall
        self._start_mono = clock()
        self._start_wall = wall()
        self._max_seconds, self._rate = max_seconds, rate
        self._closed = False
        if root is None:
            from ...paths import home

            root = home() / "manager-recordings"
        root.mkdir(parents=True, exist_ok=True)
        base = datetime.fromtimestamp(self._start_wall).strftime("%Y%m%d-%H%M%S") + "-live"
        directory = root / base
        suffix = 2
        while directory.exists():
            directory = root / f"{base}-{suffix}"
            suffix += 1
        directory.mkdir()
        self.dir = directory
        self._input = self._open_wav(directory / "input.wav")
        self._output = self._open_wav(directory / "output.wav")
        self._events = (directory / "events.jsonl").open("w", encoding="utf-8")
        self._written_in = self._written_out = 0
        self._delegations: dict[str, float] = {}
        self.event("call.start", sample_rate=rate, channels=1, encoding="pcm_s16le")

    def _open_wav(self, path: Path) -> wave.Wave_write:
        handle = wave.open(str(path), "wb")  # noqa: SIM115 - kept open for the call
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(self._rate)
        return handle

    def _elapsed(self) -> float:
        return max(0.0, self._clock() - self._start_mono)

    def _expire_if_needed(self) -> bool:
        if self._closed:
            return True
        if self._elapsed() < self._max_seconds:
            return False
        self._close_files()
        return True

    def _close_files(self) -> None:
        if self._closed:
            return
        self._closed = True
        for handle in (self._input, self._output, self._events):
            with contextlib.suppress(Exception):
                handle.close()

    def event(self, kind: str, **fields: Any) -> None:
        if self._expire_if_needed():
            return
        item: dict[str, Any] = {"t_rel": round(self._elapsed(), 6), "wall": _wall_iso(self._wall()), "event": kind}
        item.update(fields)
        try:
            self._events.write(json.dumps(item, ensure_ascii=False, default=str) + "\n")
            self._events.flush()
        except Exception:  # recording never breaks a call
            log.debug("manager recording write failed", exc_info=True)
        if kind == "delegation.created" and isinstance(fields.get("id"), str):
            self._delegations[fields["id"]] = self._elapsed()

    def delegation_result(self, delegation_id: str | None, spoke: bool, error: str | None) -> None:
        if delegation_id is None:
            return
        started = self._delegations.pop(delegation_id, None)
        duration = None if started is None else round(max(0.0, self._elapsed() - started), 6)
        self.event("delegation.result", id=delegation_id, spoke=spoke, error=error, duration_s=duration)

    def _write_audio(self, handle: wave.Wave_write, written: int, data: bytes) -> int:
        if not data:
            return written
        max_samples = int(self._max_seconds * self._rate)
        target = min(int(self._elapsed() * self._rate), max_samples)
        if target > written:
            pad = min(target - written, max_samples - written)
            if pad > 0:
                handle.writeframesraw(bytes(pad * 2))
                written += pad
        room = max_samples - written
        if room <= 0:
            return written
        chunk = data[: room * 2]
        if len(chunk) % 2:
            chunk = chunk[:-1]
        if chunk:
            handle.writeframesraw(chunk)
            written += len(chunk) // 2
        return written

    def audio_in(self, data: bytes) -> None:
        if self._expire_if_needed():
            return
        self._written_in = self._write_audio(self._input, self._written_in, data)

    def audio_out(self, data: bytes) -> None:
        if self._expire_if_needed():
            return
        self._written_out = self._write_audio(self._output, self._written_out, data)

    def close(self, reason: str = "done") -> None:
        if self._closed:
            return
        self.event("call.end", reason=reason)
        self._close_files()
