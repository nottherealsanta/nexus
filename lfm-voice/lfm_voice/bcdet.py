"""Pipecat backchannel detector streaming wrapper (BSD-2-Clause model card).

One instance per microphone stream, like Trelis's BargeDetector. Buffers two 20 ms
barge frames into one 40 ms chunk and keeps the ONNX recurrent state per playback
turn. Bot activity comes from the server's own output timeline (assumed real-time
playback from first audio); a >=200 ms silent run in the sent output is a bot pause.
"""
from __future__ import annotations

import time

import numpy as np

from .barge_detector import BargeEvent, SAMPLE_RATE

MODEL_ID = "pipecat-ai/backchannel-detector"
MODEL_REVISION = "4896f4774cdf1a9c5b581b0cd4a0c4000e8bb854"
ONNX_FILE = "backchannel-fp32.onnx"
CHUNK_SAMPLES = 640
FRAME_MS = 20.0
SILENCE_FRAMES = 10
SILENCE_RMS = 0.005


class BotTimeline:
    """Bot output as the user would hear it on a real-time playback clock."""

    def __init__(self, rate: int = 24000):
        self.rate = int(rate or 24000)
        self.first_audio_at: float | None = None
        self.samples = 0
        self._frame_samples = max(1, int(self.rate * FRAME_MS / 1000.0))
        self._pending = np.zeros(0, dtype=np.float32)
        self._silent: list[bool] = []

    def reset(self, first_audio_at: float | None = None):
        self.first_audio_at = first_audio_at
        self.samples = 0
        self._pending = np.zeros(0, dtype=np.float32)
        self._silent = []

    def set_rate(self, rate: int):
        self.rate = int(rate or 24000)
        self.reset(self.first_audio_at)

    def add(self, pcm16: bytes):
        if not pcm16:
            return
        x = np.frombuffer(pcm16, dtype="<i2").astype(np.float32) / 32768.0
        self.samples += len(x)
        buf = np.concatenate([self._pending, x])
        n = self._frame_samples
        while len(buf) >= n:
            frame, buf = buf[:n], buf[n:]
            rms = float(np.sqrt(np.mean(frame * frame)))
            self._silent.append(rms < SILENCE_RMS)
        self._pending = buf

    @property
    def duration_s(self) -> float:
        return self.samples / self.rate

    def _last_pause_s(self, upto_s: float) -> float:
        n = min(len(self._silent), int(upto_s / (FRAME_MS / 1000.0)))
        last = 0.0
        run = 0
        for i in range(n):
            if self._silent[i]:
                run += 1
                if run >= SILENCE_FRAMES:
                    last = (i + 1) * FRAME_MS / 1000.0
            else:
                run = 0
        return last

    def state(self, now: float | None = None) -> tuple[float, ...]:
        now = time.monotonic() if now is None else now
        t0 = self.first_audio_at if self.first_audio_at is not None else now
        elapsed = max(0.0, now - t0)
        dur = self.duration_s
        speaking = 1.0 if elapsed < dur else 0.0
        since_onset = min(elapsed, 5.0) / 5.0
        since_pause = min(max(0.0, elapsed - self._last_pause_s(elapsed)), 5.0) / 5.0
        since_stop = min(max(0.0, elapsed - dur), 5.0) / 5.0 if elapsed >= dur else 0.0
        # [bot speaking, since onset, since last >=200 ms pause, since stop, filler, 0, 0, 0]
        return (speaking, since_onset, since_pause, since_stop, 0.0, 0.0, 0.0, 0.0)


def _load_model():
    import onnxruntime as ort
    from huggingface_hub import hf_hub_download

    model_path = hf_hub_download(MODEL_ID, ONNX_FILE, revision=MODEL_REVISION)
    options = ort.SessionOptions()
    options.inter_op_num_threads = options.intra_op_num_threads = 1
    session = ort.InferenceSession(str(model_path), sess_options=options, providers=["CPUExecutionProvider"])
    state_inputs = {}
    for inp in session.get_inputs():
        if inp.name in ("chunk", "bot_state"):
            continue
        state_inputs[inp.name] = inp.shape
    return session, state_inputs


def load_bcdet():
    session, state_inputs = _load_model()
    return lambda: BcdetDetector(session=session, state_inputs=state_inputs)


class BcdetDetector:
    """Streaming wrapper with the same playback/feed contract as Trelis's BargeDetector."""

    def __init__(self, *, session=None, state_inputs=None, threshold: float = 0.7):
        if session is None:
            session, state_inputs = _load_model()
        self.session = session
        self.state_inputs = state_inputs or {}
        self.threshold = threshold
        self.playing = False
        self.timeline = BotTimeline()
        self.last_intent = [0.0] * 5
        self.last_p_floor = 0.0
        self.last_p_backchannel = 0.0
        self._reset()

    def set_output_rate(self, rate: int):
        self.timeline.set_rate(rate)

    def _reset(self):
        self._buffer = np.zeros(0, dtype=np.float32)
        self._state = {
            name: np.zeros(shape, dtype=np.float32) for name, shape in self.state_inputs.items()
        }
        self._elapsed = 0.0
        self._fired = False

    def bot_start(self, first_audio_at: float):
        self.timeline.reset(first_audio_at)

    def bot_audio(self, pcm16: bytes):
        self.timeline.add(pcm16)

    def playback_started(self, *, new_reply: bool = True):
        self._reset()
        self.playing = True

    def playback_stopped(self):
        self.playing = False
        self._reset()

    def feed(self, pcm16: bytes) -> list[BargeEvent]:
        if len(pcm16) % 2:
            raise ValueError("PCM16 must contain an even number of bytes")
        if not self.playing:
            return []
        samples = np.frombuffer(pcm16, dtype="<i2").astype(np.float32) / 32768.0
        self._buffer = np.concatenate([self._buffer, samples])
        events = []
        while len(self._buffer) >= CHUNK_SAMPLES:
            chunk, self._buffer = self._buffer[:CHUNK_SAMPLES], self._buffer[CHUNK_SAMPLES:]
            events.extend(self._step(chunk))
        return events

    def _step(self, chunk: np.ndarray) -> list[BargeEvent]:
        self._elapsed += CHUNK_SAMPLES * 1000.0 / SAMPLE_RATE
        now = time.monotonic()
        frame_state = np.asarray([
            self.timeline.state(now - FRAME_MS / 1000.0),
            self.timeline.state(now),
        ], dtype=np.float32).reshape(1, 2, 8)
        feeds = {"chunk": chunk.reshape(1, CHUNK_SAMPLES).astype(np.float32), "bot_state": frame_state}
        feeds.update(self._state)
        outputs = self.session.run(None, feeds)
        named = {out.name: value for out, value in zip(self.session.get_outputs(), outputs)}
        for name in self._state:
            self._state[name] = named[f"{name}_out"]
        intent = np.asarray(named["intent"], dtype=np.float32)[0, -1]
        self.last_intent = [float(v) for v in intent]
        p_floor = float(intent[2] + intent[3])
        p_backchannel = float(intent[0] + intent[1])
        self.last_p_floor = p_floor
        self.last_p_backchannel = p_backchannel
        events = []
        if not self._fired and p_floor >= self.threshold:
            self._fired = True
            events.append(BargeEvent("barge", self._elapsed, self._elapsed, p_floor,
                                     f"bcdet floor={p_floor:.3f}"))
        return events
