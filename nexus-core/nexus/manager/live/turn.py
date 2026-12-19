"""Turn detection for the Manager voice mode "cascade": Silero VAD + Smart Turn v3.2 on CPU ONNX Runtime.

The caller feeds float32 mono 16 kHz PCM in arbitrary chunks; ``feed`` emits ``TurnEvent`` objects synchronously:

    SpeechStarted -- (SpeechProgress every progress_ms while speaking)
                  -- SpeechPaused (VAD silence >= pause_ms and Smart Turn says incomplete)
                  -- TurnEnded (Smart Turn says complete, or silence reaches max_pause_ms)

An utterance's audio includes ``pre_roll_ms`` before the first speech frame and continues across short pauses.
Speech shorter than ``min_speech_ms`` is discarded. Smart Turn's log-mel features are implemented with numpy only
(no transformers dependency) and match WhisperFeatureExtractor's torch path; both models live in the standard Hugging
Face hub cache and are verified against pinned sizes and SHA-256 digests. While paused, Smart Turn is re-evaluated
as more silence (or soft speech the VAD missed) arrives, so an utterance can complete before ``max_pause_ms``.
"""
from __future__ import annotations

from collections import deque
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

import numpy as np

from ...voice import hf_cache
from ...voice.store import ModelVerificationError, verify_snapshot

SAMPLE_RATE = 16000
FRAME_SAMPLES = 512
FRAME_SECONDS = FRAME_SAMPLES / SAMPLE_RATE

SMART_TURN_REPO = "pipecat-ai/smart-turn-v3"
SMART_TURN_REVISION = "f766f81d3cfdf7737ac64aad813d91bbfd56bf93"
SMART_TURN_FILE = "smart-turn-v3.2-gpu.onnx"
SMART_TURN_SIZE = 32_411_198
SMART_TURN_SHA256 = "ab8dc64b88713f90b571c15b714bd1330e6c883cad8763dacf65c9376dc539be"

SILERO_VAD_REPO = "onnx-community/silero-vad"
SILERO_VAD_REVISION = "e71cae966052b992a7eca6b17738916ce0eca4ec"
SILERO_VAD_FILE = "onnx/model.onnx"
SILERO_VAD_SIZE = 2_243_022
SILERO_VAD_SHA256 = "a4a068cd6cf1ea8355b84327595838ca748ec29a25bc91fc82e6c299ccdc5808"

SMART_TURN_WINDOW = 8 * SAMPLE_RATE
SMART_TURN_RECHECK_SECONDS = 0.2
_FEATURE_SIZE = 80
_N_FFT = 400
_HOP_LENGTH = 160
_N_FRAMES = 800
_MEL_FLOOR = 1e-10


@dataclass(frozen=True)
class _PinnedFile:
    repo: str
    revision: str
    name: str
    size: int
    sha256: str


@dataclass(frozen=True)
class _PinnedSnapshot:
    repo: str
    revision: str
    files: tuple[_PinnedFile, ...]


PINNED_MODELS: tuple[_PinnedSnapshot, ...] = (
    _PinnedSnapshot(
        SMART_TURN_REPO,
        SMART_TURN_REVISION,
        (_PinnedFile(SMART_TURN_REPO, SMART_TURN_REVISION, SMART_TURN_FILE, SMART_TURN_SIZE, SMART_TURN_SHA256),),
    ),
    _PinnedSnapshot(
        SILERO_VAD_REPO,
        SILERO_VAD_REVISION,
        (_PinnedFile(SILERO_VAD_REPO, SILERO_VAD_REVISION, SILERO_VAD_FILE, SILERO_VAD_SIZE, SILERO_VAD_SHA256),),
    ),
)


@dataclass(frozen=True)
class SpeechStarted:
    t: float


@dataclass(frozen=True)
class SpeechProgress:
    t: float
    audio: np.ndarray


@dataclass(frozen=True)
class SpeechPaused:
    t: float
    audio: np.ndarray


@dataclass(frozen=True)
class TurnEnded:
    t: float
    audio: np.ndarray
    p_complete: float
    reason: str


TurnEvent = SpeechStarted | SpeechProgress | SpeechPaused | TurnEnded


@dataclass
class TurnModels:
    """CPU ONNX Runtime sessions for the two turn-detection models."""

    vad_session: object
    smart_turn_session: object


def _ensure_snapshot(spec: _PinnedSnapshot) -> Path:
    manifest = {item.name: (item.size, item.sha256) for item in spec.files}
    names = list(manifest)
    directory = hf_cache.find(spec.repo, spec.revision, names)
    if directory is not None:
        verify_snapshot(spec.repo, directory, manifest)
        return directory
    try:
        from huggingface_hub import snapshot_download
    except ImportError as exc:
        raise ImportError(
            "downloading the turn models needs huggingface_hub (install the Nexus voice extra)"
        ) from exc
    snapshot_download(
        repo_id=spec.repo,
        revision=spec.revision,
        allow_patterns=names,
        cache_dir=str(hf_cache.cache_dir()),
        local_files_only=False,
    )
    directory = hf_cache.find(spec.repo, spec.revision, names)
    if directory is None:
        raise FileNotFoundError(f"turn model snapshot {spec.repo}@{spec.revision} is incomplete after download")
    for name in names:
        pure = PurePosixPath(name)
        if not pure.parts or pure.is_absolute() or ".." in pure.parts:
            raise ModelVerificationError("invalid turn model manifest path")
    verify_snapshot(spec.repo, directory, manifest)
    return directory


def _session(path: Path) -> object:
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.inter_op_num_threads = 1
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])


def load_turn_models() -> TurnModels:
    """Verify (downloading when missing) the pinned snapshots and build the CPU ORT sessions."""
    paths: dict[str, Path] = {}
    for spec in PINNED_MODELS:
        directory = _ensure_snapshot(spec)
        for item in spec.files:
            paths[item.name] = directory / item.name
    return TurnModels(
        vad_session=_session(paths[SILERO_VAD_FILE]),
        smart_turn_session=_session(paths[SMART_TURN_FILE]),
    )


def _hertz_to_mel(freq: np.ndarray) -> np.ndarray:
    min_log_hertz = 1000.0
    min_log_mel = 15.0
    logstep = 27.0 / np.log(6.4)
    mels = 3.0 * freq / 200.0
    log_region = freq >= min_log_hertz
    mels = np.asarray(mels, dtype=np.float64)
    mels[log_region] = min_log_mel + np.log(freq[log_region] / min_log_hertz) * logstep
    return mels


def _mel_to_hertz(mels: np.ndarray) -> np.ndarray:
    min_log_hertz = 1000.0
    min_log_mel = 15.0
    logstep = np.log(6.4) / 27.0
    freq = 200.0 * mels / 3.0
    log_region = mels >= min_log_mel
    freq = np.asarray(freq, dtype=np.float64)
    freq[log_region] = min_log_hertz * np.exp(logstep * (mels[log_region] - min_log_mel))
    return freq


def _slaney_mel_filters() -> np.ndarray:
    num_frequency_bins = _N_FFT // 2 + 1
    mel_min = _hertz_to_mel(np.array(0.0))
    mel_max = _hertz_to_mel(np.array(SAMPLE_RATE / 2.0))
    mel_points = np.linspace(float(mel_min), float(mel_max), _FEATURE_SIZE + 2)
    filter_freqs = _mel_to_hertz(mel_points)
    fft_freqs = np.linspace(0, SAMPLE_RATE // 2, num_frequency_bins)
    filter_diff = np.diff(filter_freqs)
    slopes = np.expand_dims(filter_freqs, 0) - np.expand_dims(fft_freqs, 1)
    down_slopes = -slopes[:, :-2] / filter_diff[:-1]
    up_slopes = slopes[:, 2:] / filter_diff[1:]
    filters = np.maximum(np.zeros(1), np.minimum(down_slopes, up_slopes))
    enorm = 2.0 / (filter_freqs[2 : _FEATURE_SIZE + 2] - filter_freqs[: _FEATURE_SIZE])
    filters *= np.expand_dims(enorm, 0)
    return filters.astype(np.float32)


_MEL_FILTERS = _slaney_mel_filters()
_HANN_WINDOW = np.hanning(_N_FFT + 1)[:-1]


def log_mel_features(audio: np.ndarray) -> np.ndarray:
    """WhisperFeatureExtractor(chunk_length=8) features for one 8 s window: shape (80, 800), float32.

    The input is trimmed/left-padded to 8 s, zero-mean unit-variance normalized over the whole window (including the
    padding, like ``do_normalize=True``), then turned into a log-mel spectrogram and clamped to an 8-unit dynamic range.
    """
    samples = np.asarray(audio, dtype=np.float32).reshape(-1)
    if samples.size > SMART_TURN_WINDOW:
        samples = samples[-SMART_TURN_WINDOW:]
    elif samples.size < SMART_TURN_WINDOW:
        samples = np.pad(samples, (SMART_TURN_WINDOW - samples.size, 0), mode="constant")
    mean = samples.mean()
    std = np.sqrt(samples.var() + 1e-7)
    samples = ((samples - mean) / std).astype(np.float32)

    padded = np.pad(samples, (_N_FFT // 2, _N_FFT // 2), mode="reflect")
    view = np.lib.stride_tricks.sliding_window_view(padded, _N_FFT)[::_HOP_LENGTH][:_N_FRAMES]
    frames = view.astype(np.float32) * _HANN_WINDOW.astype(np.float32)
    spectrum = np.fft.rfft(frames, n=_N_FFT, axis=1)
    magnitudes = (np.abs(spectrum) ** 2).astype(np.float32).T
    mel_spec = _MEL_FILTERS.T @ magnitudes
    log_spec = np.log10(np.maximum(mel_spec, _MEL_FLOOR))
    log_spec = np.maximum(log_spec, log_spec.max() - 8.0)
    return ((log_spec + 4.0) / 4.0).astype(np.float32)


class TurnDetector:
    """Streaming VAD + Smart Turn endpoint detector."""

    def __init__(
        self,
        models: TurnModels,
        *,
        vad_threshold: float = 0.5,
        pause_ms: int = 200,
        max_pause_ms: int = 1200,
        complete_threshold: float = 0.5,
        progress_ms: int = 700,
        pre_roll_ms: int = 300,
        min_speech_ms: int = 150,
    ) -> None:
        if pause_ms <= 0 or max_pause_ms < pause_ms:
            raise ValueError("pause_ms must be positive and max_pause_ms must be >= pause_ms")
        if min_speech_ms < 0 or progress_ms <= 0 or pre_roll_ms < 0:
            raise ValueError("invalid detector timing")
        self._models = models
        self.vad_threshold = float(vad_threshold)
        self.pause_s = pause_ms / 1000.0
        self.max_pause_s = max_pause_ms / 1000.0
        self.complete_threshold = float(complete_threshold)
        self.progress_s = progress_ms / 1000.0
        self.pre_roll_ms = int(pre_roll_ms)
        self.pre_roll_frames = max(1, int(-(-pre_roll_ms // (FRAME_SECONDS * 1000.0))))
        self.min_speech_s = min_speech_ms / 1000.0
        self.reset()

    def reset(self) -> None:
        self._pending = np.zeros(0, dtype=np.float32)
        self._state = np.zeros((2, 1, 128), dtype=np.float32)
        self._pre_roll: deque[np.ndarray] = deque(maxlen=self.pre_roll_frames)
        self._utterance: list[np.ndarray] = []
        self._processed = 0
        self._speech_prob = 0.0
        self._in_speech = False
        self._phase = "idle"
        self._speech_s = 0.0
        self._silence_s = 0.0
        self._progress_s = 0.0
        self._last_p_complete = 0.0
        self._next_check_s = 0.0

    @property
    def speech_prob(self) -> float:
        """Latest smoothed VAD speech probability."""
        return self._speech_prob

    @property
    def in_speech(self) -> bool:
        """Whether the latest VAD frame is speaking (smoothed probability above the threshold)."""
        return self._in_speech

    def feed(self, pcm: np.ndarray) -> list[TurnEvent]:
        samples = np.asarray(pcm, dtype=np.float32).reshape(-1)
        events: list[TurnEvent] = []
        if samples.size == 0:
            return events
        buffer = np.concatenate([self._pending, samples]) if self._pending.size else samples
        offset = 0
        while buffer.size - offset >= FRAME_SAMPLES:
            frame = np.array(buffer[offset : offset + FRAME_SAMPLES], dtype=np.float32, copy=True)
            offset += FRAME_SAMPLES
            event = self._process_frame(frame)
            if event is not None:
                events.append(event)
        self._pending = np.array(buffer[offset:], dtype=np.float32, copy=True)
        return events

    def _audio(self) -> np.ndarray:
        return np.concatenate(self._utterance).astype(np.float32, copy=True)

    def _end_utterance(self) -> None:
        self._phase = "idle"
        self._utterance = []
        self._pre_roll.clear()
        self._speech_s = 0.0
        self._silence_s = 0.0
        self._progress_s = 0.0
        self._last_p_complete = 0.0
        self._next_check_s = 0.0

    def _classify(self, audio: np.ndarray) -> float:
        features = log_mel_features(audio)[None, :, :]
        outputs = self._models.smart_turn_session.run(None, {"input_features": features})
        return float(np.asarray(outputs[0]).reshape(-1)[0])

    def _process_frame(self, frame: np.ndarray) -> TurnEvent | None:
        outputs = self._models.vad_session.run(
            None,
            {
                "input": frame[None, :],
                "state": self._state,
                "sr": np.array(SAMPLE_RATE, dtype=np.int64),
            },
        )
        raw_prob = float(np.asarray(outputs[0]).reshape(-1)[0])
        self._state = np.asarray(outputs[1], dtype=np.float32)
        self._speech_prob = 0.5 * raw_prob + 0.5 * self._speech_prob
        speech = self._speech_prob >= self.vad_threshold
        self._in_speech = speech
        self._processed += FRAME_SAMPLES
        t = self._processed / SAMPLE_RATE

        if self._phase == "idle":
            if not speech:
                self._pre_roll.append(frame)
                return None
            self._phase = "candidate"
            self._utterance = list(self._pre_roll) + [frame]
            self._pre_roll.append(frame)
            self._speech_s = FRAME_SECONDS
            self._silence_s = 0.0
            if self._speech_s >= self.min_speech_s:
                self._phase = "active"
                self._progress_s = 0.0
                self._pre_roll.clear()
                return SpeechStarted(t=t)
            return None

        if self._phase == "candidate":
            self._utterance.append(frame)
            self._pre_roll.append(frame)
            if speech:
                self._speech_s += FRAME_SECONDS
                self._silence_s = 0.0
            else:
                self._silence_s += FRAME_SECONDS
            if self._speech_s >= self.min_speech_s:
                self._phase = "active"
                self._progress_s = 0.0
                self._silence_s = 0.0
                self._pre_roll.clear()
                return SpeechStarted(t=t)
            if self._silence_s >= self.pause_s:
                self._phase = "idle"
                self._utterance = []
                self._speech_s = 0.0
                self._silence_s = 0.0
            return None

        if self._phase == "active":
            self._utterance.append(frame)
            if speech:
                self._silence_s = 0.0
                self._progress_s += FRAME_SECONDS
                if self._progress_s >= self.progress_s:
                    self._progress_s = 0.0
                    return SpeechProgress(t=t, audio=self._audio())
                return None
            self._silence_s += FRAME_SECONDS
            if self._silence_s + 1e-9 < self.pause_s:
                return None
            audio = self._audio()
            p_complete = self._classify(audio)
            if p_complete >= self.complete_threshold:
                self._end_utterance()
                return TurnEnded(t=t, audio=audio, p_complete=p_complete, reason="smart_turn")
            self._last_p_complete = p_complete
            self._progress_s = 0.0
            self._phase = "paused"
            self._next_check_s = self._silence_s + SMART_TURN_RECHECK_SECONDS
            if self._silence_s + 1e-9 >= self.max_pause_s:
                self._end_utterance()
                return TurnEnded(t=t, audio=audio, p_complete=p_complete, reason="timeout")
            return SpeechPaused(t=t, audio=audio)

        self._utterance.append(frame)
        if speech:
            self._phase = "active"
            self._silence_s = 0.0
            self._progress_s = 0.0
            return None
        self._silence_s += FRAME_SECONDS
        if self._silence_s + 1e-9 >= self.max_pause_s:
            audio = self._audio()
            p_complete = self._classify(audio)
            if p_complete >= self.complete_threshold:
                self._end_utterance()
                return TurnEnded(t=t, audio=audio, p_complete=p_complete, reason="smart_turn")
            self._end_utterance()
            return TurnEnded(t=t, audio=audio, p_complete=p_complete, reason="timeout")
        if self._silence_s + 1e-9 >= self._next_check_s:
            audio = self._audio()
            p_complete = self._classify(audio)
            if p_complete >= self.complete_threshold:
                self._end_utterance()
                return TurnEnded(t=t, audio=audio, p_complete=p_complete, reason="smart_turn")
            self._last_p_complete = p_complete
            self._next_check_s += SMART_TURN_RECHECK_SECONDS
        return None


__all__ = [
    "PINNED_MODELS",
    "SAMPLE_RATE",
    "SILERO_VAD_FILE",
    "SILERO_VAD_REPO",
    "SILERO_VAD_REVISION",
    "SMART_TURN_FILE",
    "SMART_TURN_REPO",
    "SMART_TURN_REVISION",
    "SpeechPaused",
    "SpeechProgress",
    "SpeechStarted",
    "TurnDetector",
    "TurnEnded",
    "TurnEvent",
    "TurnModels",
    "load_turn_models",
    "log_mel_features",
]
