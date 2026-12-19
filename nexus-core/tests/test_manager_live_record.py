"""GPT-Live call recording: wav timeline, events.jsonl timestamps, gating and the 30 minute bound."""
from __future__ import annotations

import json
import re
import wave
from datetime import datetime

from nexus.manager.live.protocol import (
    ResponseEnded,
    ResponseStarted,
    SpeechStarted,
    SpeechStopped,
    parse_event,
)
from nexus.manager.live.recorder import Recorder, recording_enabled

FRAME = 480  # 20 ms at 24 kHz
WALL0 = 1_700_000_000.0


class Clock:
    def __init__(self) -> None:
        self.t = 0.0

    def mono(self) -> float:
        return 1000.0 + self.t

    def wall(self) -> float:
        return WALL0 + self.t


def read_wav(path):
    with wave.open(str(path), "rb") as handle:
        return (handle.getnchannels(), handle.getframerate(), handle.getnframes(), handle.readframes(handle.getnframes()))


def test_recording_writes_three_files_with_timeline_and_timestamps(tmp_path):
    clock = Clock()
    rec = Recorder(tmp_path, clock=clock.mono, wall=clock.wall)
    assert re.fullmatch(r"\d{8}-\d{6}-live", rec.dir.name)
    rec.audio_in(b"\x01\x00" * FRAME)
    rec.audio_out(b"\x02\x00" * FRAME)
    clock.t = 0.1
    rec.event("user.transcript", phase="done", text="hello")
    rec.event("delegation.created", id="d1", text="")
    rec.event("delegation.request", id="d1", user_text="hello")
    rec.audio_out(b"\x03\x00" * FRAME)
    clock.t = 0.12
    rec.event("speech.started")
    rec.event("model.transcript", phase="delta", text="hi")
    clock.t = 0.37
    rec.delegation_result("d1", True, None)
    rec.close("done")

    channels, rate, in_frames, in_data = read_wav(rec.dir / "input.wav")
    assert (channels, rate, in_frames) == (1, 24000, FRAME)
    assert in_data == b"\x01\x00" * FRAME

    channels, rate, out_frames, out_data = read_wav(rec.dir / "output.wav")
    assert (channels, rate, out_frames) == (1, 24000, 2880)  # 20 ms then 80 ms silence then 20 ms
    assert out_data[: FRAME * 2] == b"\x02\x00" * FRAME
    assert out_data[FRAME * 2 : 2400 * 2] == bytes((2400 - FRAME) * 2)
    assert out_data[2400 * 2 :] == b"\x03\x00" * FRAME

    events = [json.loads(line) for line in (rec.dir / "events.jsonl").read_text().splitlines()]
    assert events[0]["event"] == "call.start" and events[0]["t_rel"] == 0.0
    by_event = {item["event"]: item for item in events if item["event"] != "call.start"}
    assert by_event["user.transcript"]["t_rel"] == 0.1
    assert by_event["user.transcript"]["wall"].startswith("2023-11-14T")
    assert abs(datetime.fromisoformat(by_event["user.transcript"]["wall"]).timestamp()
               - (WALL0 + 0.1)) < 0.001
    assert by_event["speech.started"]["t_rel"] == 0.12
    assert by_event["model.transcript"]["text"] == "hi"
    assert by_event["delegation.result"]["id"] == "d1" and by_event["delegation.result"]["spoke"] is True
    assert by_event["delegation.result"]["duration_s"] == 0.27
    assert by_event["call.end"]["reason"] == "done"
    assert all(events[i]["t_rel"] <= events[i + 1]["t_rel"] for i in range(len(events) - 1))


def test_recording_is_bounded_to_thirty_minutes(tmp_path):
    clock = Clock()
    rec = Recorder(tmp_path, clock=clock.mono, wall=clock.wall, max_seconds=1.0)
    rec.audio_out(b"\x02\x00" * FRAME)
    clock.t = 2.0
    rec.audio_out(b"\x03\x00" * FRAME)
    rec.event("model.transcript", phase="delta", text="late")
    rec.close("done")
    _, _, frames, _ = read_wav(rec.dir / "output.wav")
    assert frames == FRAME
    events = [json.loads(line) for line in (rec.dir / "events.jsonl").read_text().splitlines()]
    assert [item["event"] for item in events] == ["call.start"]


def test_recording_gate_defaults_off_and_accepts_config_or_env():
    assert not recording_enabled({})
    assert recording_enabled({"record_calls": True})
    assert recording_enabled({}, {"NEXUS_MANAGER_RECORD": "1"})
    assert not recording_enabled({}, {"NEXUS_MANAGER_RECORD": "0"})


def test_live_vad_and_response_events_parse():
    assert parse_event(json.dumps({"type": "input_audio_buffer.speech_started"})) == SpeechStarted()
    assert parse_event(json.dumps({"type": "speech_stopped"})) == SpeechStopped()
    assert parse_event(json.dumps({"type": "response.created", "response": {"id": "r1"}})) == ResponseStarted("r1")
    assert parse_event(json.dumps({"type": "response.done", "response": {"id": "r1", "status": "completed"}})) == (
        ResponseEnded("r1", "completed"))
