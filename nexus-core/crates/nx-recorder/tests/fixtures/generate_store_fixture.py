"""Generate a real Python RecorderStore fixture. Run from nexus-core with `uv run python ...`."""
from __future__ import annotations

import hashlib
from pathlib import Path

from nexus.recorder.store import RecorderStore

HERE = Path(__file__).parent
ROOT = HERE / "python_recordings"
RECORDING_ID = "a" * 32
store = RecorderStore(ROOT)
store.create(recording_id=RECORDING_ID, now=1_700_000_000.0,
             owner_stream_id="fixture-stream", owner_client_id="fixture-client")
body = bytes((i % 251 for i in range(320)))
store.put_chunk(RECORDING_ID, sequence=0, start=0, data=body,
                sha256=hashlib.sha256(body).hexdigest())
