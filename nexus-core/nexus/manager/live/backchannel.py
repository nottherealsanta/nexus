"""Backchannel detector for cascade barge-in (plan 91 step 3f).

Uses `pipecat-ai/backchannel-detector` (734k params, streaming 40 ms chunks, CPU ONNX): while the assistant is
speaking it decides whether overlapping user speech is a backchannel ("mm-hm", "right") or taking the floor
("wait", "no").  A short text fallback covers calls when the model cannot be loaded and turn-end STT.
"""
from __future__ import annotations

import re
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any

import numpy as np

from ...voice import hf_cache
from ...voice.store import ModelVerificationError, verify_snapshot

BACKCHANNEL_REPO = "pipecat-ai/backchannel-detector"
BACKCHANNEL_REVISION = "4896f4774cdf1a9c5b581b0cd4a0c4000e8bb854"
BACKCHANNEL_FILE = "backchannel-fp32.onnx"
BACKCHANNEL_SIZE = 3_869_783
BACKCHANNEL_SHA256 = "3e5d47740e5f75211cc78c5df701be9afe7b76c4115144212a18598766909240"

CHUNK_SAMPLES = 640  # 40 ms at 16 kHz
FRAMES_PER_CHUNK = 2
STATE_NAMES = (
    "audio_cache", "stem_cache", "block0_cache", "block1_cache", "block2_cache", "block3_cache", "gru_state",
)
BACKCHANNEL_THRESHOLD = 0.5
BACKCHANNEL_MAX_OVERLAP_S = 1.2

_BACKCHANNEL_WORDS = {
    "mm", "mhm", "mmhm", "mmhmm", "uhhuh", "yeah", "yea", "yep", "yup", "yes", "okay", "ok", "sure", "right",
    "alright", "exactly", "gotcha", "cool", "nice", "great", "hm", "hmm", "oh",
}
_BACKCHANNEL_PHRASES = {
    "mm hm", "mm hmm", "uh huh", "got it", "i see", "sounds good", "thank you", "thanks", "all right",
}


def _ensure_snapshot() -> Path:
    manifest = {BACKCHANNEL_FILE: (BACKCHANNEL_SIZE, BACKCHANNEL_SHA256)}
    directory = hf_cache.find(BACKCHANNEL_REPO, BACKCHANNEL_REVISION, [BACKCHANNEL_FILE])
    if directory is not None:
        verify_snapshot(BACKCHANNEL_REPO, directory, manifest)
        return directory
    try:
        from huggingface_hub import snapshot_download
    except ImportError as exc:
        raise ImportError(
            "downloading the backchannel model needs huggingface_hub (install the Nexus voice extra)"
        ) from exc
    snapshot_download(
        repo_id=BACKCHANNEL_REPO,
        revision=BACKCHANNEL_REVISION,
        allow_patterns=[BACKCHANNEL_FILE],
        cache_dir=str(hf_cache.cache_dir()),
        local_files_only=False,
    )
    directory = hf_cache.find(BACKCHANNEL_REPO, BACKCHANNEL_REVISION, [BACKCHANNEL_FILE])
    if directory is None:
        raise FileNotFoundError(f"backchannel model snapshot {BACKCHANNEL_REPO}@{BACKCHANNEL_REVISION} is incomplete")
    pure = PurePosixPath(BACKCHANNEL_FILE)
    if not pure.parts or pure.is_absolute() or ".." in pure.parts:
        raise ModelVerificationError("invalid backchannel model path")
    verify_snapshot(BACKCHANNEL_REPO, directory, manifest)
    return directory


def _session(path: Path) -> Any:
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.inter_op_num_threads = 1
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])


@dataclass
class BackchannelDecision:
    backchannel: float
    floor: float
    vad: float

    @property
    def is_backchannel(self) -> bool:
        return self.backchannel >= BACKCHANNEL_THRESHOLD and self.backchannel > self.floor

    @property
    def is_floor(self) -> bool:
        return self.floor >= BACKCHANNEL_THRESHOLD and self.floor > self.backchannel


class BackchannelModel:
    """Streaming ONNX detector; feed 16 kHz mono float32 and per-frame bot-state rows."""

    def __init__(self, session: Any) -> None:
        self._session = session
        self._pending = np.zeros(0, dtype=np.float32)
        self._state: dict[str, np.ndarray] = {}
        self._output_names = [o.name for o in session.get_outputs()]
        self.reset()

    def reset(self) -> None:
        self._pending = np.zeros(0, dtype=np.float32)
        self._state = {
            "audio_cache": np.zeros((1, 240), dtype=np.float32),
            "stem_cache": np.zeros((1, 80, 4), dtype=np.float32),
            "block0_cache": np.zeros((1, 128, 4), dtype=np.float32),
            "block1_cache": np.zeros((1, 128, 8), dtype=np.float32),
            "block2_cache": np.zeros((1, 128, 16), dtype=np.float32),
            "block3_cache": np.zeros((1, 128, 32), dtype=np.float32),
            "gru_state": np.zeros((2, 1, 192), dtype=np.float32),
        }
        self.latest: BackchannelDecision | None = None

    def feed(self, audio: np.ndarray, bot_state: np.ndarray) -> BackchannelDecision | None:
        samples = np.asarray(audio, dtype=np.float32).reshape(-1)
        if samples.size == 0:
            return self.latest
        buffer = np.concatenate([self._pending, samples]) if self._pending.size else samples
        offset = 0
        row = np.asarray(bot_state, dtype=np.float32).reshape(8)
        while buffer.size - offset >= CHUNK_SAMPLES:
            chunk = buffer[offset : offset + CHUNK_SAMPLES].reshape(1, CHUNK_SAMPLES)
            offset += CHUNK_SAMPLES
            state = np.stack([row, row]).reshape(1, FRAMES_PER_CHUNK, 8)
            feeds = {"chunk": chunk, "bot_state": state, **self._state}
            outputs = self._session.run(None, feeds)
            result = dict(zip(self._output_names, outputs, strict=False))
            intent = np.asarray(result["intent"], dtype=np.float32)
            vad = np.asarray(result["vad"], dtype=np.float32)
            probs = intent[0, -1]
            self.latest = BackchannelDecision(
                backchannel=float(probs[0] + probs[1]),
                floor=float(probs[2] + probs[3]),
                vad=float(vad[0, -1]),
            )
            for name in STATE_NAMES:
                out_name = f"{name}_out"
                if out_name in result:
                    self._state[name] = np.asarray(result[out_name], dtype=np.float32)
        self._pending = np.asarray(buffer[offset:], dtype=np.float32, copy=True)
        return self.latest


def load_backchannel_model() -> BackchannelModel:
    directory = _ensure_snapshot()
    return BackchannelModel(_session(directory / BACKCHANNEL_FILE))


def is_backchannel_text(text: str) -> bool:
    """Short word-list fallback on STT text of an overlapping utterance."""
    cleaned = re.sub(r"[^a-z'\s]+", " ", (text or "").lower()).replace("'", "")
    words = cleaned.split()
    if not words or len(words) > 4:
        return False
    joined = " ".join(words)
    if joined in _BACKCHANNEL_PHRASES or joined.replace(" ", "") in _BACKCHANNEL_WORDS:
        return True
    return all(word in _BACKCHANNEL_WORDS for word in words)


__all__ = [
    "BACKCHANNEL_FILE",
    "BACKCHANNEL_MAX_OVERLAP_S",
    "BACKCHANNEL_REPO",
    "BACKCHANNEL_REVISION",
    "BACKCHANNEL_SHA256",
    "BACKCHANNEL_SIZE",
    "BACKCHANNEL_THRESHOLD",
    "BackchannelDecision",
    "BackchannelModel",
    "is_backchannel_text",
    "load_backchannel_model",
]
