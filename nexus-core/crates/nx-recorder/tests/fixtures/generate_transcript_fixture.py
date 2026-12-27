"""Regenerate the Rust transcript parity fixture using Python's implementation.

Run from nexus-core: uv run python crates/nx-recorder/tests/fixtures/generate_transcript_fixture.py
"""
from __future__ import annotations

import json
from pathlib import Path

from nexus.recorder.transcript import Transcript, TranscriptSegment

HERE = Path(__file__).parent
inputs = [
    TranscriptSegment(1, 1, 100, 200, "provisional", raw_text="strasse fish still", window_start=75),
    TranscriptSegment(0, 1, 0, 100, "final", raw_text="Die Straße ﬁsh"),
    TranscriptSegment(1, 2, 100, 200, "final", raw_text="strasse fish again", window_start=75),
]
transcript = Transcript()
steps = []
for segment in inputs:
    result = transcript.apply(segment)
    steps.append({
        "accepted": result.accepted,
        "reason": result.reason,
        "changed": list(result.changed),
        "segment": None if result.segment is None else result.segment.as_document(),
        "documents": list(transcript.documents()),
        "text": transcript.text(),
    })
(HERE / "transcript.json").write_text(json.dumps({
    "inputs": [segment.as_document() for segment in inputs],
    "steps": steps,
}, ensure_ascii=False, separators=(",", ":")) + "\n")
