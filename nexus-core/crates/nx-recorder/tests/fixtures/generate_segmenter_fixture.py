"""Regenerate the Rust parity fixture with the real Python segmenter.

Run from nexus-core: uv run python crates/nx-recorder/tests/fixtures/generate_segmenter_fixture.py
"""
from __future__ import annotations

import json
import math
from array import array
from pathlib import Path

from nexus.recorder.segmenter import SegmenterConfig, segment_pcm

RATE = 16_000
HERE = Path(__file__).parent


def quiet(seconds: float) -> bytes:
    return bytes(round(seconds * RATE) * 2)


def tone(seconds: float, amplitude: int = 12_000) -> bytes:
    count = round(seconds * RATE)
    return array("h", (int(amplitude * math.sin(2 * math.pi * 220 * i / RATE)) for i in range(count))).tobytes()


def speech_like(seconds: float) -> bytes:
    period = tone(0.10) + quiet(0.05)
    count = round(seconds * RATE)
    return (period * (count // (len(period) // 2) + 1))[: count * 2]


pcm = quiet(0.2) + speech_like(2.4) + quiet(1.0)
config = SegmenterConfig(window_s=1.0, overlap_s=0.25, silence_s=0.5)
(HERE / "segmenter.pcm").write_bytes(pcm)
(HERE / "segmenter.json").write_text(json.dumps({
    "config": {"window_s": config.window_s, "overlap_s": config.overlap_s, "silence_s": config.silence_s},
    "segments": [segment.document() for segment in segment_pcm(pcm, config=config)],
}, separators=(",", ":")) + "\n")
