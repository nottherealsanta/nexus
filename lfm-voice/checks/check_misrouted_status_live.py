"""Real model, real VoiceModel.reply: misrouted status_update requests delegate; chat and status do not.

Run: uv run python checks/check_misrouted_status_live.py  (set DIAG_MODE=opening for an "What's up?" opening turn in history)
"""
import os
from pathlib import Path
import subprocess
import tempfile
from threading import Event
import wave

os.environ.update(LFM_MODEL='audio', LFM_TTS='native', HF_HUB_OFFLINE='1')
import mlx.core as mx
import numpy as np
from lfm_voice.server import VoiceModel

DIGEST = "2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting for an approval. 1 running."
# (utterance, expected: delegate | local)
CASES = [("Ask the dictation cue session whether it is still running", "delegate"),
         ("No, don't let auth refactor do that", "delegate"),
         ("For the flaky test, use SQLite", "delegate"),
         ("Yes, let auth refactor run that", "delegate"),
         ("What's up?", "local"), ("How's your day going?", "local")]
# (utterance, expected, pending): short bare replies while Core has something waiting
PENDING_CASES = [("Yes", "delegate", 1), ("No", "delegate", 1), ("Allow it", "delegate", 1), ("Option one", "delegate", 1),
                 ("Hmm", "local", 1), ("Thanks", "local", 1), ("How's your day going?", "local", 1), ("Yes", "delegate", 0)]
# pending=0 "Yes": the new pending path is off; the router emits a call and the earlier misrouted-status fallback delegates it.


def synth(text, d, i):
    a, w = d / f'{i}.aiff', d / f'{i}.wav'
    subprocess.run(['say', '-o', str(a), text], check=True)
    subprocess.run(['afconvert', '-f', 'WAVE', '-d', 'LEI16@16000', '-c', '1', str(a), str(w)], check=True)
    with wave.open(str(w)) as f:
        return np.frombuffer(f.readframes(f.getnframes()), dtype='<i2').astype(np.float32) / 32768


mx.set_cache_limit(256 * 1024**2)
engine = VoiceModel()
failed = 0
with tempfile.TemporaryDirectory() as t:
    t = Path(t)
    opening = synth("What's up?", t, 'open')
    history = [(opening, "Two sessions need you.")] if os.getenv('DIAG_MODE') == 'opening' else []
    for i, (text, want, pending) in enumerate([(t, w, 0) for t, w in CASES] + PENDING_CASES):
        for run in range(3):
            got = []
            engine.reply(synth(text, t, i), history, Event(), lambda _: None,
                         delegate=lambda heard: got.append(heard) or "ok", digest=DIGEST, pending=pending)
            result = "delegate" if got else "local"
            failed += result != want
            print(f"{'OK ' if result == want else 'BAD'} {text!r} pending={pending} run{run + 1} -> {result} heard={got}")
print("failures:", failed)
raise SystemExit(failed > 0)
