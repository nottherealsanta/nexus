"""Cached macOS `say` clips (16 kHz mono PCM16 WAV) with a distnoted memory watchdog.

    python scripts/spikes/voice_clips.py --warm    # fill the cache for the tier1 utterances x 4 voices
"""
from __future__ import annotations

import ast
import hashlib
import subprocess
import sys
import tempfile
import time
from pathlib import Path

CACHE = Path.home() / ".cache" / "nexus-test-clips"
VOICES = ["Samantha", "Daniel", "Karen", "Rishi"]
MAX_MB, MAX_GROWTH_MB = 1500, 500
_start_mb: float | None = None


def distnoted_mb() -> float:
    out = subprocess.run(["ps", "-axo", "rss,comm"], capture_output=True, text=True).stdout
    sizes = [int(line.split()[0]) for line in out.splitlines() if "distnoted" in line and line.split()[0].isdigit()]
    return max(sizes, default=0) / 1024


def _watchdog() -> None:
    global _start_mb
    now = distnoted_mb()
    if _start_mb is None:
        _start_mb = now
    if now > MAX_MB or now - _start_mb > MAX_GROWTH_MB:
        sys.exit(f"ABORT: distnoted at {now:.0f} MB (start {_start_mb:.0f} MB); stopping synthesis")


def clip(text: str, voice: str | None = None) -> Path:
    path = CACHE / (voice or "default") / f"{hashlib.sha1(text.encode()).hexdigest()}.wav"
    if path.exists():
        return path
    _watchdog()
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        aiff, out = Path(tmp) / "c.aiff", Path(tmp) / "c.wav"
        subprocess.run(["say", *(["-v", voice] if voice else []), "-o", str(aiff), text], check=True)
        subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(aiff), str(out)], check=True)
        out.replace(path)
    time.sleep(0.2)
    return path


def utterances() -> list[str]:
    tree = ast.parse((Path(__file__).parent / "tier1_e2e.py").read_text())
    return [e.elts[0].value for n in tree.body if isinstance(n, ast.Assign)
            and getattr(n.targets[0], "id", "") in ("CASES", "TWO_APPROVALS") for e in n.value.elts]


if __name__ == "__main__":
    if "--warm" not in sys.argv:
        sys.exit(__doc__)
    before = distnoted_mb()
    todo = [(t, v) for t in utterances() for v in VOICES]
    for t, v in todo:
        clip(t, v)
    print(f"{len(todo)} clips cached; distnoted {before:.0f} MB -> {distnoted_mb():.0f} MB; watchdog did not fire")
