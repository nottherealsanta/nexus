"""Simulated Nexus voice client over the real /voice WebSocket protocol.

Mirrors nexus-voice/src/session.rs message flow:
- binary input turns: little-endian u32 turn ID + mono 16 kHz float32
- server output audio: u32 turn ID + mono PCM16 at `ready.rate`
- JSON: text/tool/done/error/delegate/speak/barge/cancelled plus status,
  heard and playback_stopped.
- received audio is played on a real-time playback clock; `played_ms` is what
  has actually played by wall clock (capped at received duration).
- barge frames are `(turn | 1<<31)` + 320 16 kHz PCM16 samples, sent at 20 ms
  cadence for interrupting audio at a chosen playback time.
- `playback_stopped` carries an optional `played_ms` (new field; the current
  server ignores it) and `heard` is sent only after playback finishes.
"""
from __future__ import annotations

import json
import struct
import time
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np
from websockets.sync.client import connect

TURN_HEADER = struct.Struct("<I")
BARGE_TAG = 1 << 31
BARGE_FRAME_SAMPLES = 320


@dataclass
class PlaybackClock:
    rate: int
    t0: float | None = None
    received_s: float = 0.0

    def add_bytes(self, nbytes: int, now: float) -> None:
        if self.t0 is None and nbytes > 0:
            self.t0 = now
        self.received_s += nbytes / 2 / self.rate

    def played_ms(self, now: float) -> float:
        if self.t0 is None:
            return 0.0
        elapsed_ms = (now - self.t0) * 1000.0
        return max(0.0, min(self.received_s * 1000.0, elapsed_ms))

    def elapsed_s(self, now: float) -> float:
        return 0.0 if self.t0 is None else now - self.t0

    def end_time(self) -> float | None:
        return None if self.t0 is None else self.t0 + self.received_s


@dataclass
class TurnRecord:
    turn_id: int
    input_text: str
    events: list = field(default_factory=list)
    tools: list = field(default_factory=list)
    text_events: list = field(default_factory=list)
    text_event_times: list = field(default_factory=list)
    text_event_audio_ms: list = field(default_factory=list)
    delegate: list = field(default_factory=list)
    cancelled: list = field(default_factory=list)
    barge: list = field(default_factory=list)
    done_text: str | None = None
    error: str | None = None
    pcm: bytearray = field(default_factory=bytearray)
    rate: int = 24000
    first_audio_ms: float | None = None
    done_ms: float | None = None
    total_ms: float | None = None
    audio_duration_s: float = 0.0
    played_ms: float | None = None
    playback_wait_ms: float = 0.0
    barge_sent_at_ms: list = field(default_factory=list)
    barge_received_ms: float | None = None
    cancel_sent_at_ms: float | None = None
    cancel_received_ms: float | None = None
    forget_pending: list = field(default_factory=list)
    late_events: list = field(default_factory=list)
    late_declined: list = field(default_factory=list)
    audio_frames: list = field(default_factory=list)
    extra: dict = field(default_factory=dict)

    def to_dict(self) -> dict:
        return {
            "turn_id": self.turn_id,
            "input_text": self.input_text,
            "text_events": self.text_events,
            "text_event_times": self.text_event_times,
            "text_event_audio_ms": self.text_event_audio_ms,
            "tools": self.tools,
            "delegate": self.delegate,
            "cancelled": self.cancelled,
            "barge": self.barge,
            "done_text": self.done_text,
            "error": self.error,
            "rate": self.rate,
            "first_audio_ms": self.first_audio_ms,
            "done_ms": self.done_ms,
            "total_ms": self.total_ms,
            "audio_duration_s": self.audio_duration_s,
            "played_ms": self.played_ms,
            "playback_wait_ms": self.playback_wait_ms,
            "barge_sent_at_ms": self.barge_sent_at_ms,
            "barge_received_ms": self.barge_received_ms,
            "cancel_sent_at_ms": self.cancel_sent_at_ms,
            "cancel_received_ms": self.cancel_received_ms,
            "forget_pending": self.forget_pending,
            "late_events": self.late_events,
            "late_declined": self.late_declined,
            "audio_frames": self.audio_frames,
            **self.extra,
        }


class SimClient:
    def __init__(self, address: str, *, path: str = "/voice", origin: str | None = None,
                 ready_timeout: float = 30.0):
        self.address = address
        self.ws = connect(f"ws://{address}{path}", origin=origin or f"http://{address}", max_size=None,
                          close_timeout=1.0)
        ready = json.loads(self.ws.recv(timeout=ready_timeout))
        if ready.get("type") != "ready":
            raise RuntimeError(f"expected ready, got {ready!r}")
        self.ready = ready
        self.rate = int(ready["rate"])
        self.trelis = bool(ready.get("trelis"))
        self._stash: list[tuple[float, object]] = []

    # -- outgoing messages -------------------------------------------------
    def send_json(self, obj: dict) -> None:
        self.ws.send(json.dumps(obj))

    def set_status(self, text: str, pending: int = 0) -> None:
        self.send_json({"type": "status", "text": text, "pending": pending})

    def send_turn(self, turn_id: int, audio: np.ndarray) -> float:
        x = np.asarray(audio, dtype=np.float32)
        self.ws.send(TURN_HEADER.pack(turn_id) + x.tobytes())
        return time.perf_counter()

    def send_heard(self, turn_id: int) -> None:
        self.send_json({"type": "heard", "turn": turn_id})

    def send_cancel(self, turn_id: int) -> None:
        self.send_json({"type": "cancel", "turn": turn_id})

    def send_speak(self, turn_id: int, text: str) -> None:
        self.send_json({"type": "speak", "turn": turn_id, "text": text})

    def send_playback_stopped(self, turn_id: int, played_ms: float | None = None) -> None:
        msg = {"type": "playback_stopped", "turn": turn_id}
        if played_ms is not None:
            msg["played_ms"] = round(float(played_ms), 1)
        self.send_json(msg)

    def send_barge_frame(self, turn_id: int, frame_pcm16: bytes) -> None:
        assert len(frame_pcm16) == BARGE_FRAME_SAMPLES * 2
        self.ws.send(TURN_HEADER.pack(turn_id | BARGE_TAG) + frame_pcm16)

    def close(self) -> None:
        try:
            self.ws.close()
        except Exception:
            pass

    # -- receiving ---------------------------------------------------------
    def _recv(self, timeout: float):
        try:
            return self.ws.recv(timeout=timeout)
        except TimeoutError:
            return None

    def _stash_msg(self, msg, now: float | None = None) -> None:
        self._stash.append((time.perf_counter() if now is None else now, msg))

    def _recv_or_stashed(self, timeout: float):
        if self._stash:
            return self._stash.pop(0)
        msg = self._recv(timeout)
        return None if msg is None else (time.perf_counter(), msg)

    def _pop_stashed_for(self, turn_id: int):
        for i, (t, msg) in enumerate(self._stash):
            if isinstance(msg, bytes):
                if len(msg) < 4:
                    continue
                tid, = TURN_HEADER.unpack_from(msg)
                if tid == turn_id:
                    return self._stash.pop(i)
            else:
                try:
                    ev = json.loads(msg)
                except Exception:
                    continue
                if ev.get("turn") in (None, turn_id):
                    return self._stash.pop(i)
        return None

    def run_turn(
        self,
        turn_id: int,
        audio: np.ndarray,
        *,
        input_text: str = "",
        delegate_reply: str = "Here is the result.",
        auto_delegate: bool = True,
        playback: bool = True,
        timeout: float = 180.0,
        send_heard: bool = True,
        barge: dict | None = None,
        disconnect_after_s: float | None = None,
    ) -> TurnRecord:
        """Send one turn and collect it, honouring a real-time playback clock.

        `barge` is an optional design hook for suite 12:
          {"at_s": float, "audio": np.ndarray, "kind": "barge"|"new_turn"}
        For "barge" it streams 320-sample PCM16 barge frames starting at `at_s`
        seconds after first audio and sends playback_stopped when the server
        reports barge. For "new_turn" it sends `audio` (a new turn payload is
        not supported here; use interrupt_with_turn).
        """
        rec = TurnRecord(turn_id=turn_id, input_text=input_text, rate=self.rate)
        clock = PlaybackClock(self.rate)
        t0 = self.send_turn(turn_id, audio)
        first_audio_t = None
        deadline = t0 + timeout
        barge_frames = None
        barge_next_idx = 0
        barge_started = False
        barge_stopped = False
        barge_audio_pcm16 = None
        barge_at_s = None
        if barge is not None:
            barge_audio_pcm16 = (
                (np.clip(np.asarray(barge["audio"], dtype=np.float32), -1, 1) * 32767.0)
                .astype("<i2")
                .tobytes()
            )
            barge_at_s = float(barge.get("at_s", 1.0))
        entering = False
        events_seen = 0
        while time.perf_counter() < deadline:
            now = time.perf_counter()
            if barge is not None and not barge_stopped and clock.t0 is not None:
                start = clock.t0 + barge_at_s
                if now >= start:
                    idx = int((now - start) / 0.020)
                    while barge_next_idx <= idx:
                        off = barge_next_idx * BARGE_FRAME_SAMPLES * 2
                        frame = barge_audio_pcm16[off:off + BARGE_FRAME_SAMPLES * 2]
                        if len(frame) < BARGE_FRAME_SAMPLES * 2:
                            frame = frame + b"\x00" * (BARGE_FRAME_SAMPLES * 2 - len(frame))
                        self.send_barge_frame(turn_id, frame)
                        rec.barge_sent_at_ms.append(round((time.perf_counter() - t0) * 1000.0, 1))
                        barge_next_idx += 1
                        barge_started = True
            if disconnect_after_s is not None and clock.t0 is not None and not entering:
                if clock.elapsed_s(now) >= disconnect_after_s:
                    self.close()
                    rec.extra["disconnected_after_s"] = disconnect_after_s
                    rec.played_ms = round(clock.played_ms(now), 1)
                    rec.total_ms = round((now - t0) * 1000.0, 1)
                    rec.extra["received_audio"] = True
                    return rec
            if rec.done_text is not None or rec.error is not None or barge_stopped:
                break
            stashed = self._pop_stashed_for(turn_id)
            if stashed is not None:
                now, msg = stashed
            else:
                msg = self._recv(0.02)
                if msg is None:
                    continue
                now = time.perf_counter()
            if isinstance(msg, bytes):
                if len(msg) < 4:
                    continue
                tid, = TURN_HEADER.unpack_from(msg)
                if tid != turn_id:
                    self._stash_msg(msg, now)
                    continue
                payload = msg[4:]
                if first_audio_t is None:
                    first_audio_t = now
                    rec.first_audio_ms = round((now - t0) * 1000.0, 1)
                    rec.extra["playback_started_after_send_ms"] = rec.first_audio_ms
                start_ms = round(clock.received_s * 1000.0, 1)
                clock.add_bytes(len(payload), now)
                rec.pcm.extend(payload)
                rec.audio_frames.append([round((now - t0) * 1000.0, 1), start_ms,
                                         round(clock.received_s * 1000.0, 1)])
                continue
            ev = json.loads(msg)
            events_seen += 1
            ev_turn = ev.get("turn")
            if ev_turn not in (None, turn_id):
                if ev.get("type") == "cancelled":
                    rec.cancelled.append(ev)
                    rec.cancel_received_ms = round((now - t0) * 1000.0, 1)
                else:
                    self._stash_msg(msg, now)
                continue
            etype = ev.get("type")
            if etype == "delegate":
                rec.delegate.append(ev.get("heard", ""))
                if auto_delegate:
                    self.send_speak(turn_id, delegate_reply)
                continue
            if etype == "tool":
                rec.tools.append({"name": ev.get("name"), "text": ev.get("text")})
            elif etype == "text":
                rec.text_events.append(ev.get("text", ""))
                rec.text_event_times.append(round((now - t0) * 1000.0, 1))
                rec.text_event_audio_ms.append(round(clock.received_s * 1000.0, 1))
            elif etype == "forget_pending":
                rec.forget_pending.append(ev)
            elif etype == "late":
                rec.late_events.append(ev)
            elif etype == "late_declined":
                rec.late_declined.append(ev)
            elif etype == "done":
                rec.done_text = ev.get("text")
                rec.done_ms = round((now - t0) * 1000.0, 1)
            elif etype == "error":
                rec.error = ev.get("text")
                rec.done_ms = round((now - t0) * 1000.0, 1)
            elif etype == "cancelled":
                rec.cancelled.append(ev)
                rec.cancel_received_ms = round((now - t0) * 1000.0, 1)
            elif etype == "barge":
                rec.barge.append(ev)
                rec.barge_received_ms = round((now - t0) * 1000.0, 1)
                in_ms = None if first_audio_t is None else round(clock.played_ms(now), 1)
                rec.extra["barge_played_ms"] = in_ms
                self.send_playback_stopped(turn_id, in_ms)
                rec.extra["playback_stopped_sent_ms"] = round((time.perf_counter() - t0) * 1000.0, 1)
                barge_stopped = True
                rec.done_ms = round((now - t0) * 1000.0, 1)
            rec.events.append(ev)
        ended = time.perf_counter()
        rec.audio_duration_s = round(len(rec.pcm) / 2 / self.rate, 3) if self.rate else 0.0
        rec.total_ms = round((ended - t0) * 1000.0, 1) if rec.done_ms is None else rec.done_ms
        if rec.pcm and clock.t0 is not None:
            rec.played_ms = round(clock.played_ms(ended), 1)
        # Play received audio on the real-time clock before acknowledging heard.
        if playback and rec.pcm and clock.end_time() is not None and rec.barge == []:
            wait_s = max(0.0, clock.end_time() - time.perf_counter())
            rec.playback_wait_ms = round(wait_s * 1000.0, 1)
            if wait_s > 0:
                time.sleep(wait_s)
            rec.played_ms = round(clock.received_s * 1000.0, 1)
            rec.extra["playback_completed_ms"] = round((time.perf_counter() - t0) * 1000.0, 1)
        if send_heard and rec.done_text is not None and barge is None:
            self.send_heard(turn_id)
        if rec.rate:
            rec.audio_duration_s = round(len(rec.pcm) / 2 / rec.rate, 3)
        return rec

    def run_base_interrupted(
        self,
        turn_id: int,
        audio: np.ndarray,
        *,
        at_s: float,
        interrupt_audio: np.ndarray | None = None,
        mode: str = "barge",
        timeout: float = 90.0,
        input_text: str = "",
    ) -> TurnRecord:
        """Start a reply and cut it at `at_s` seconds: barge frames or cancel.

        mode="barge": stream 320-sample barge frames of interrupt_audio starting at at_s;
        stop at the server `barge` message and send playback_stopped with played_ms. If
        the server finishes without a barge, returns the complete record (no false stop).
        mode="cancel": send cancel at at_s, wait for `cancelled`, send playback_stopped
        with played_ms, and return. The caller then sends the interrupting turn.
        """
        rec = TurnRecord(turn_id=turn_id, input_text=input_text, rate=self.rate)
        clock = PlaybackClock(self.rate)
        t0 = self.send_turn(turn_id, audio)
        first_audio_t = None
        deadline = t0 + timeout
        pcm16 = None
        if mode == "barge":
            pcm16 = (
                (np.clip(np.asarray(interrupt_audio, dtype=np.float32), -1, 1) * 32767.0)
                .astype("<i2")
                .tobytes()
            )
        triggered = False
        barge_next_idx = 0
        barge_time = None
        done_seen = False
        barge_exhausted_at = None
        last_audio_t = None
        decision_t = None
        decision_kind = None
        frames_after = 0
        while time.perf_counter() < deadline:
            now = time.perf_counter()
            if mode == "barge" and done_seen and not triggered and clock.end_time() is not None:
                if now >= clock.end_time() + 0.1:
                    break
            if barge_exhausted_at is not None and now - barge_exhausted_at > 0.35:
                break
            text_ready_s = 0.0
            if rec.text_event_times and rec.first_audio_ms is not None:
                text_ready_s = max(0.0, (rec.text_event_times[0] - rec.first_audio_ms) / 1000.0 + 0.25)
            effective_at = max(at_s, text_ready_s) if rec.text_event_times else None
            if (not triggered and clock.t0 is not None and effective_at is not None
                    and clock.elapsed_s(now) >= effective_at):
                triggered = True
                if mode == "cancel":
                    rec.cancel_sent_at_ms = round((now - t0) * 1000.0, 1)
                    self.send_cancel(turn_id)
                else:
                    rec.extra["barge_started_at_ms"] = round((now - t0) * 1000.0, 1)
            if triggered and mode == "barge" and clock.t0 is not None:
                start = clock.t0 + at_s
                idx = int((max(0.0, now - start)) / 0.020)
                while barge_next_idx <= idx:
                    off = barge_next_idx * BARGE_FRAME_SAMPLES * 2
                    if off >= len(pcm16):
                        if barge_exhausted_at is None:
                            barge_exhausted_at = now
                        break
                    frame = pcm16[off:off + BARGE_FRAME_SAMPLES * 2]
                    if len(frame) < BARGE_FRAME_SAMPLES * 2:
                        frame = frame + b"\x00" * (BARGE_FRAME_SAMPLES * 2 - len(frame))
                    self.send_barge_frame(turn_id, frame)
                    rec.barge_sent_at_ms.append(round((time.perf_counter() - t0) * 1000.0, 1))
                    barge_next_idx += 1
            msg = self._recv(0.02)
            if msg is None:
                continue
            now = time.perf_counter()
            if isinstance(msg, bytes):
                if len(msg) < 4:
                    continue
                tid, = TURN_HEADER.unpack_from(msg)
                if tid == turn_id:
                    payload = msg[4:]
                    if first_audio_t is None:
                        first_audio_t = now
                        rec.first_audio_ms = round((now - t0) * 1000.0, 1)
                    clock.add_bytes(len(payload), now)
                    rec.pcm.extend(payload)
                    last_audio_t = now
                    if decision_t is not None:
                        frames_after += 1
                continue
            ev = json.loads(msg)
            if ev.get("turn") != turn_id:
                continue
            rec.events.append(ev)
            etype = ev.get("type")
            if etype == "tool":
                rec.tools.append({"name": ev.get("name"), "text": ev.get("text")})
            elif etype == "text":
                rec.text_events.append(ev.get("text", ""))
                rec.text_event_times.append(round((now - t0) * 1000.0, 1))
                rec.text_event_audio_ms.append(round(clock.received_s * 1000.0, 1))
            elif etype == "forget_pending":
                rec.forget_pending.append(ev)
            elif etype == "done":
                rec.done_text = ev.get("text")
                rec.done_ms = round((now - t0) * 1000.0, 1)
                done_seen = True
            elif etype == "cancelled":
                rec.cancelled.append(ev)
                rec.cancel_received_ms = round((now - t0) * 1000.0, 1)
                if mode == "cancel" and triggered:
                    rec.played_ms = round(clock.played_ms(now), 1)
                    rec.extra["interrupt_played_ms"] = rec.played_ms
                    decision_t = now
                    decision_kind = "cancelled"
                    self.send_playback_stopped(turn_id, rec.played_ms)
                    break
            elif etype == "barge":
                rec.barge.append(ev)
                rec.barge_received_ms = round((now - t0) * 1000.0, 1)
                barge_time = now
                rec.played_ms = round(clock.played_ms(now), 1)
                rec.extra["barge_played_ms"] = rec.played_ms
                decision_t = now
                decision_kind = "barge"
                self.send_playback_stopped(turn_id, rec.played_ms)
                break
        if decision_t is not None:
            # Keep reading after the server's barge/cancel decision so any old-turn
            # audio already in flight is timestamped against the decision message.
            poll_until = time.perf_counter() + 0.3
            while time.perf_counter() < poll_until:
                msg = self._recv(0.01)
                if msg is None:
                    continue
                now = time.perf_counter()
                if isinstance(msg, bytes) and len(msg) >= 4:
                    tid, = TURN_HEADER.unpack_from(msg)
                    if tid == turn_id:
                        last_audio_t = now
                        frames_after += 1
            offset_ms = None if last_audio_t is None else (last_audio_t - decision_t) * 1000.0
            rec.extra["old_audio_decision"] = decision_kind
            rec.extra["old_audio_last_frame_offset_ms"] = (
                round(offset_ms, 1) if offset_ms is not None else None)
            rec.extra["old_audio_frames_after_decision"] = frames_after
            rec.extra["old_audio_after_barge_ms"] = round(max(0.0, offset_ms or 0.0), 1)
        rec.audio_duration_s = round(len(rec.pcm) / 2 / self.rate, 3)
        rec.total_ms = round((time.perf_counter() - t0) * 1000.0, 1)
        return rec

    def run_late_turn(self, turn_id: int, *, timeout: float = 60.0, decline: bool = False,
                      input_text: str = "") -> TurnRecord:
        """Wait for a late Manager answer for turn_id; accept (play, then heard) or decline."""
        rec = TurnRecord(turn_id=turn_id, input_text=input_text, rate=self.rate)
        clock = PlaybackClock(self.rate)
        deadline = time.perf_counter() + timeout
        got_late = False
        t_late = None
        while time.perf_counter() < deadline:
            got = self._recv_or_stashed(0.05)
            if got is None:
                continue
            _, msg = got
            now = time.perf_counter()
            if isinstance(msg, bytes):
                if len(msg) < 4 or not got_late:
                    continue
                tid, = TURN_HEADER.unpack_from(msg)
                if tid != turn_id:
                    continue
                payload = msg[4:]
                if rec.first_audio_ms is None:
                    rec.first_audio_ms = round((now - t_late) * 1000.0, 1)
                clock.add_bytes(len(payload), now)
                rec.pcm.extend(payload)
                continue
            ev = json.loads(msg)
            etype = ev.get("type")
            if etype == "late" and ev.get("turn") == turn_id and not got_late:
                got_late = True
                t_late = now
                rec.late_events.append(ev)
                if decline:
                    self.send_json({"type": "late_declined", "turn": turn_id})
                    rec.extra["late_declined_by_client"] = True
                    rec.total_ms = round((now - t_late) * 1000.0, 1)
                    return rec
                continue
            if not got_late or ev.get("turn") != turn_id:
                continue
            rec.events.append(ev)
            if etype == "text":
                rec.text_events.append(ev.get("text", ""))
                rec.text_event_times.append(round((now - t_late) * 1000.0, 1))
                rec.text_event_audio_ms.append(round(clock.received_s * 1000.0, 1))
            elif etype == "done":
                rec.done_text = ev.get("text")
                rec.done_ms = round((now - t_late) * 1000.0, 1)
                break
            elif etype == "error":
                rec.error = ev.get("text")
                break
        rec.audio_duration_s = round(len(rec.pcm) / 2 / self.rate, 3)
        if rec.pcm and clock.t0 is not None:
            wait_s = max(0.0, clock.end_time() - time.perf_counter())
            if wait_s > 0:
                time.sleep(wait_s)
            rec.played_ms = round(clock.received_s * 1000.0, 1)
            self.send_heard(turn_id)
        rec.total_ms = round((rec.done_ms or 0.0), 1)
        return rec

    def interrupt_with_turn(
        self,
        turn_id: int,
        audio: np.ndarray,
        *,
        at_s: float,
        new_turn_id: int,
        new_audio: np.ndarray,
        timeout: float = 60.0,
    ) -> TurnRecord:
        """Start a reply, then send a new user turn at `at_s` seconds of playback.

        This is the protocol path for a new-utterance interruption (I1 etc.):
        the server cancels the old turn and acknowledges `cancelled`; the caller
        then drives `new_turn_id` with run_turn. Returns the interrupted turn's
        record with played_ms and cancel timing.
        """
        rec = TurnRecord(turn_id=turn_id, input_text="", rate=self.rate)
        clock = PlaybackClock(self.rate)
        t0 = self.send_turn(turn_id, audio)
        sent_new = False
        deadline = t0 + timeout
        first_audio_t = None
        last_audio_t = None
        decision_t = None
        frames_after = 0
        while time.perf_counter() < deadline:
            now = time.perf_counter()
            if not sent_new and clock.t0 is not None and clock.elapsed_s(now) >= at_s:
                in_ms = clock.played_ms(now)
                rec.cancel_sent_at_ms = round((now - t0) * 1000.0, 1)
                rec.extra["interrupt_played_ms"] = round(in_ms, 1)
                self.send_cancel(turn_id)
                self.send_turn(new_turn_id, new_audio)
                sent_new = True
            msg = self._recv(0.02)
            if msg is None:
                if sent_new and rec.cancel_received_ms is not None:
                    break
                continue
            now = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = TURN_HEADER.unpack_from(msg)
                if tid == turn_id:
                    if first_audio_t is None:
                        first_audio_t = now
                        rec.first_audio_ms = round((now - t0) * 1000.0, 1)
                    clock.add_bytes(len(msg) - 4, now)
                    rec.pcm.extend(msg[4:])
                    last_audio_t = now
                    if decision_t is not None:
                        frames_after += 1
                else:
                    self._stash_msg(msg, now)
                continue
            ev = json.loads(msg)
            etype = ev.get("type")
            if ev.get("turn") != turn_id:
                self._stash_msg(msg, now)
                continue
            if ev.get("turn") == turn_id:
                rec.events.append(ev)
                if etype == "cancelled":
                    rec.cancelled.append(ev)
                    rec.cancel_received_ms = round((now - t0) * 1000.0, 1)
                    rec.played_ms = round(clock.played_ms(now), 1)
                    rec.total_ms = round((now - t0) * 1000.0, 1)
                    decision_t = now
                    self.send_playback_stopped(turn_id, rec.played_ms)
                    if sent_new:
                        break
                elif etype == "done":
                    rec.done_text = ev.get("text")
                    rec.total_ms = round((now - t0) * 1000.0, 1)
        if decision_t is not None:
            poll_until = time.perf_counter() + 0.3
            while time.perf_counter() < poll_until:
                msg = self._recv(0.01)
                if msg is None:
                    continue
                now = time.perf_counter()
                if isinstance(msg, bytes) and len(msg) >= 4:
                    tid, = TURN_HEADER.unpack_from(msg)
                    if tid == turn_id:
                        last_audio_t = now
                        frames_after += 1
                    else:
                        self._stash_msg(msg, now)
                else:
                    self._stash_msg(msg, now)
            offset_ms = None if last_audio_t is None else (last_audio_t - decision_t) * 1000.0
            rec.extra["old_audio_decision"] = "cancelled"
            rec.extra["old_audio_last_frame_offset_ms"] = (
                round(offset_ms, 1) if offset_ms is not None else None)
            rec.extra["old_audio_frames_after_decision"] = frames_after
            rec.extra["old_audio_after_barge_ms"] = round(max(0.0, offset_ms or 0.0), 1)
        rec.audio_duration_s = round(len(rec.pcm) / 2 / max(self.rate, 1), 3)
        return rec

    def run_barge(
        self,
        turn_id: int,
        audio: np.ndarray,
        *,
        interrupt_audio: np.ndarray,
        at_s: float,
        timeout: float = 30.0,
        input_text: str = "",
    ) -> TurnRecord:
        """Play a reply and stream barge frames of interrupting audio from `at_s`.

        Suite 12 builds on this; used here only as a protocol primitive.
        """
        return self.run_turn(
            turn_id,
            audio,
            input_text=input_text,
            playback=False,
            timeout=timeout,
            send_heard=False,
            barge={"at_s": at_s, "audio": interrupt_audio},
        )
