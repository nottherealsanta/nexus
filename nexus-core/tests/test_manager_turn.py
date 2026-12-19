"""Silero VAD + Smart Turn turn detector: deterministic fake sessions and cached real-model checks."""
from __future__ import annotations

import itertools
import os

import numpy as np
import pytest

from nexus.manager.live import turn
from nexus.manager.live.turn import (
    FRAME_SAMPLES,
    SAMPLE_RATE,
    SILERO_VAD_FILE,
    SILERO_VAD_REPO,
    SILERO_VAD_REVISION,
    SMART_TURN_FILE,
    SMART_TURN_REPO,
    SMART_TURN_REVISION,
    SpeechPaused,
    SpeechProgress,
    SpeechStarted,
    TurnDetector,
    TurnEnded,
    TurnModels,
    load_turn_models,
)
from nexus.voice import hf_cache

FRAME_SECONDS = FRAME_SAMPLES / SAMPLE_RATE
_HF_CACHE = hf_cache.cache_dir()


class FakeVad:
    """Energy-threshold stand-in for Silero; state stays zero."""

    def __init__(self) -> None:
        self.calls = 0

    def run(self, _outputs, feeds):
        self.calls += 1
        chunk = feeds["input"][0]
        prob = 1.0 if float(np.sqrt(np.mean(chunk.astype(np.float64) ** 2))) > 0.1 else 0.0
        return [np.array([[prob]], dtype=np.float32), feeds["state"]]


class FakeSmartTurn:
    def __init__(self, probs: list[float] | float = 0.1) -> None:
        self.probs = [probs] if isinstance(probs, (int, float)) else list(probs)
        self.calls = 0

    def run(self, _outputs, feeds):
        assert feeds["input_features"].shape == (1, 80, 800)
        p = self.probs[min(self.calls, len(self.probs) - 1)]
        self.calls += 1
        return [np.array([[p]], dtype=np.float32)]


def make(probs: list[float] | float = 0.1, **kwargs):
    smart = FakeSmartTurn(probs)
    models = TurnModels(vad_session=FakeVad(), smart_turn_session=smart)
    return TurnDetector(models, **kwargs), smart


def frames(count: int, *, speech: bool) -> np.ndarray:
    amplitude = 0.5 if speech else 0.0
    return np.full(count * FRAME_SAMPLES, amplitude, dtype=np.float32)


def silence(seconds: float) -> np.ndarray:
    return np.zeros(int(SAMPLE_RATE * seconds), dtype=np.float32)


def speech(seconds: float, seed: int = 1) -> np.ndarray:
    """Synthetic speech-like harmonic signal: Silero detects it, Smart Turn reacts to its length."""
    rng = np.random.default_rng(seed)
    t = np.arange(int(SAMPLE_RATE * seconds)) / SAMPLE_RATE
    signal = np.zeros_like(t)
    for harmonic in range(1, 40):
        freq = 180 * harmonic
        if freq > 4000:
            break
        gain = (
            np.exp(-(((freq - 500) / 300) ** 2))
            + 0.7 * np.exp(-(((freq - 1500) / 400) ** 2))
            + 0.3 * np.exp(-(((freq - 2500) / 500) ** 2))
        )
        signal += gain * np.sin(2 * np.pi * freq * t + rng.uniform(0, 2 * np.pi))
    envelope = 0.5 * (1 + np.sin(2 * np.pi * 3 * t))
    signal = signal / np.max(np.abs(signal)) * 0.4 * envelope
    signal += rng.normal(0, 0.005, len(t))
    return signal.astype(np.float32)


def feed_all(detector: TurnDetector, audio: np.ndarray, chunk: int = 160) -> list[turn.TurnEvent]:
    events: list[turn.TurnEvent] = []
    for offset in range(0, len(audio), chunk):
        events.extend(detector.feed(audio[offset : offset + chunk]))
    return events


@pytest.fixture(scope="module")
def real_models():
    previous = os.environ.get("HF_HUB_CACHE")
    os.environ["HF_HUB_CACHE"] = str(_HF_CACHE)
    try:
        for repo, revision, name in (
            (SILERO_VAD_REPO, SILERO_VAD_REVISION, SILERO_VAD_FILE),
            (SMART_TURN_REPO, SMART_TURN_REVISION, SMART_TURN_FILE),
        ):
            if hf_cache.find(repo, revision, [name]) is None:
                pytest.skip(f"turn models not in HF cache: {repo}@{revision}/{name}")
        try:
            yield load_turn_models()
        except ImportError as exc:
            pytest.skip(f"turn model runtime not installed: {exc}")
    finally:
        if previous is None:
            os.environ.pop("HF_HUB_CACHE", None)
        else:
            os.environ["HF_HUB_CACHE"] = previous


def test_silence_emits_nothing():
    det, smart = make()
    events = det.feed(np.zeros(SAMPLE_RATE * 2, dtype=np.float32))
    assert events == []
    assert not det.in_speech
    assert det.speech_prob == 0.0
    assert smart.calls == 0


def test_blip_shorter_than_min_speech_ignored():
    det, smart = make()
    events = det.feed(frames(3, speech=True))
    events += det.feed(frames(10, speech=False))
    assert events == []
    assert smart.calls == 0
    assert not det.in_speech


def test_speech_pause_speech_is_one_utterance():
    det, smart = make(probs=[0.1, 0.1, 0.9])
    events = []
    events += det.feed(frames(10, speech=True))
    events += det.feed(frames(7, speech=False))
    assert any(isinstance(e, SpeechPaused) for e in events)
    assert det.in_speech is False
    events += det.feed(frames(10, speech=False))
    events += det.feed(frames(10, speech=True))
    events += det.feed(frames(7, speech=False))
    started = [e for e in events if isinstance(e, SpeechStarted)]
    pauses = [e for e in events if isinstance(e, SpeechPaused)]
    ended = [e for e in events if isinstance(e, TurnEnded)]
    assert len(started) == 1
    assert len(pauses) == 1
    assert len(ended) == 1
    assert ended[0].reason == "smart_turn"
    assert ended[0].p_complete == pytest.approx(0.9)
    assert smart.calls == 3
    # 10 speech + 7 pause + 10 waiting + 10 resumed speech + 7 pause frames (no silence preceded the speech).
    assert ended[0].audio.size == 44 * FRAME_SAMPLES


def test_progress_cadence_and_partial_feed():
    det, _ = make()
    pcm = frames(70, speech=True)
    events = []
    for offset in range(0, pcm.size, 300):
        events.extend(det.feed(pcm[offset : offset + 300]))
    started = [e for e in events if isinstance(e, SpeechStarted)]
    progress = [e for e in events if isinstance(e, SpeechProgress)]
    assert len(started) == 1
    assert len(progress) >= 2
    for before, after in itertools.pairwise(progress):
        assert after.t - before.t == pytest.approx(700 / 1000.0, abs=FRAME_SECONDS)
    for event in progress:
        assert event.audio.dtype == np.float32
        assert event.audio.size > 0


def test_max_pause_timeout():
    det, smart = make(probs=0.2)
    events = []
    events += det.feed(frames(10, speech=True))
    events += det.feed(frames(50, speech=False))
    pauses = [e for e in events if isinstance(e, SpeechPaused)]
    ended = [e for e in events if isinstance(e, TurnEnded)]
    assert len(pauses) == 1
    assert len(ended) == 1
    assert ended[0].reason == "timeout"
    assert ended[0].p_complete == pytest.approx(0.2)
    assert ended[0].t == pytest.approx(pauses[0].t + 1.0, abs=FRAME_SECONDS)
    assert smart.calls >= 2


def test_smart_turn_rechecked_during_pause():
    det, smart = make(probs=[0.1, 0.1, 0.9])
    events = det.feed(frames(10, speech=True))
    events += det.feed(frames(40, speech=False))
    pauses = [e for e in events if isinstance(e, SpeechPaused)]
    ended = [e for e in events if isinstance(e, TurnEnded)]
    assert len(pauses) == 1
    assert len(ended) == 1
    assert ended[0].reason == "smart_turn"
    assert ended[0].p_complete == pytest.approx(0.9)
    assert ended[0].t < pauses[0].t + 1.0
    assert smart.calls >= 3


def test_pre_roll_included_in_utterance():
    det, _ = make(probs=0.9)
    det.feed(frames(20, speech=False))
    det.feed(frames(10, speech=True))
    events = det.feed(frames(7, speech=False))
    ended = [e for e in events if isinstance(e, TurnEnded)]
    assert ended
    # pre-roll is capped at ~300 ms (10 frames), plus 10 speech and 7 pause frames
    assert ended[0].audio.size == 27 * FRAME_SAMPLES
    assert np.any(ended[0].audio != 0)


def test_reset_clears_state():
    det, _ = make()
    det.feed(frames(10, speech=True))
    assert det.in_speech
    det.reset()
    assert not det.in_speech
    assert det.speech_prob == 0.0
    assert det.feed(frames(10, speech=False)) == []
    started = [e for e in det.feed(frames(10, speech=True)) if isinstance(e, SpeechStarted)]
    assert len(started) == 1
    # reset restarts the audio timeline: 10 silence frames + 5 speech frames to confirm
    assert started[0].t == pytest.approx(15 * FRAME_SECONDS)


def test_log_mel_features_shape():
    features = turn.log_mel_features(speech(0.5))
    assert features.shape == (80, 800)
    assert features.dtype == np.float32
    assert np.isfinite(features).all()
    assert features.min() >= -10.0 and features.max() <= 3.0


def test_real_models_end_to_end(real_models):
    # Short synthetic phrase: Smart Turn says complete at the first pause.
    det = TurnDetector(real_models)
    events = feed_all(det, np.concatenate([silence(0.5), speech(0.4, seed=1), silence(0.5)]))
    assert [type(e).__name__ for e in events] == ["SpeechStarted", "TurnEnded"]
    assert events[1].reason == "smart_turn"
    assert events[1].p_complete >= det.complete_threshold

    # A phrase Smart Turn rejects: paused at 200 ms, timed out at 1200 ms.
    det = TurnDetector(real_models)
    events = feed_all(det, np.concatenate([silence(0.5), speech(0.6, seed=1), silence(1.5)]))
    assert [type(e).__name__ for e in events] == ["SpeechStarted", "SpeechPaused", "TurnEnded"]
    assert events[2].reason == "timeout"
    assert events[2].p_complete < det.complete_threshold

    # Resumed speech stays one utterance; each audio is a prefix of the next.
    det = TurnDetector(real_models)
    audio = np.concatenate([silence(0.4), speech(0.6, seed=1), silence(0.26), speech(0.6, seed=2), silence(1.6)])
    events = feed_all(det, audio)
    started = [e for e in events if isinstance(e, SpeechStarted)]
    ended = [e for e in events if isinstance(e, TurnEnded)]
    assert len(started) == 1 and len(ended) == 1
    for event in events:
        if hasattr(event, "audio"):
            assert np.array_equal(ended[0].audio[: len(event.audio)], event.audio)
