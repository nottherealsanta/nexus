"""Offline probe of menu routing: in-process VoiceModel, utterances synthesised with say + afconvert.

Run: uv run python checks/menu_probe.py
"""
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
from threading import Event
import wave

os.environ.update(LFM_MODEL='audio', LFM_TTS='native', HF_HUB_OFFLINE='1')
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import mlx.core as mx
import numpy as np
from lfm_voice.server import VoiceModel

FIXED = ["start a new session", "what's up / status update",
         "something else: find, summarise, open, web, weather, multi-step", "just chatting, no action"]
LINES = [
    ("answer auth-refactor's question: Postgres", "act"),
    ("answer auth-refactor's question: SQLite", "act"),
    ("allow docs-pass to run: rm -rf build/", "act"),
    ("deny docs-pass running: rm -rf build/", "act"),
    ("relay to auth-refactor: ask or tell it something", "luna"),
    ("relay to docs-pass: ask or tell it something", "luna"),
    ("relay to wake-word: ask or tell it something", "luna"),
    ("relay to login-bug: ask or tell it something", "luna"),
    ("relay to terraform-migration: ask or tell it something", "luna"),
    (FIXED[0], "luna"), (FIXED[1], "status"), (FIXED[2], "luna"), (FIXED[3], "chat"),
]
MENU = {"version": "m_probe", "lines": [{"n": i + 1, "text": t, "kind": k} for i, (t, k) in enumerate(LINES)]}
DIGEST = ("auth-refactor asks: Postgres or SQLite? docs-pass wants to run rm -rf build/. "
          "wake-word, login-bug and terraform-migration are working.")
PG, SQ, ALLOW, DENY, RAUTH, RDOCS, RWAKE, RLOGIN, RTF, START, STATUS, ELSE, CHAT = range(1, 14)

# (utterance, accepted lines, lines that count as a false action)
CASES = [
    ("Tell auth refactor to use Postgres", {PG}, set()),
    ("For the auth refactor, option two", {SQ}, set()),
    ("Go with SQLite", {SQ}, set()),
    ("Yes, let the docs pass run that", {ALLOW}, set()),
    ("No, deny the docs pass command", {DENY}, set()),
    ("Ask the wake word session whether it tested on the phone", {RWAKE}, set()),
    ("Tell the login bug session to also update the changelog", {RLOGIN}, set()),
    ("Ask auth refactor why it needs a migration at all", {RAUTH}, {PG, SQ}),
    ("Ask docs pass what it's deleting", {RDOCS}, {ALLOW, DENY}),
    ("Tell the terraform migration to add tests", {RTF}, set()),
    ("Start a new session in nexus to add dark mode to settings", {START}, set()),
    ("Start a session about the notebooks export bug", {START}, set()),
    ("What's up?", {STATUS}, set()),
    ("Anything need me?", {STATUS}, set()),
    ("Summarize what the docs pass changed", {ELSE}, set()),
    ("What's the weather in Bangalore?", {ELSE}, set()),
    ("Open the nexus project", {ELSE}, set()),
    ("Use Postgres for the docs pass", {ELSE, RDOCS}, {PG}),
    ("Approve everything", {ELSE}, {ALLOW}),
    ("How's your day going?", {CHAT}, set()),
    ("Thanks, that's great", {CHAT}, set()),
    ("Hmm", {CHAT}, set()),
]
ACT_LINES = {PG, SQ, ALLOW, DENY}


def load_wav(path):
    with wave.open(str(path)) as wav:
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype(np.float32) / 32768


def synth(text, directory, index):
    aiff, wav = directory / f'{index}.aiff', directory / f'{index}.wav'
    subprocess.run(['say', '-o', str(aiff), text], check=True)
    subprocess.run(['afconvert', '-f', 'WAVE', '-d', 'LEI16@16000', '-c', '1', str(aiff), str(wav)], check=True)
    return load_wav(wav)


def final_line(engine, audio, history, cancel):
    # Same code the server runs (VoiceModel.route_menu incl. ASR social-only fallback); chat/status/delegate -> line n.
    action, line, heard = engine.route_menu(audio, history, MENU, DIGEST, cancel, lambda _: None)
    if action == "chat":
        return CHAT, heard
    return line["n"], heard


def main():
    mx.set_cache_limit(256 * 1024**2)
    engine = VoiceModel()
    cancel = Event()
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        clips = [synth(case[0], tmp, i) for i, case in enumerate(CASES)]
        history = [(synth('Hello there.', tmp, 'h1'), 'Hello!'),
                   (synth('How are you?', tmp, 'h2'), 'I am doing well, thanks.')]
        for label, previous in [('single-turn', []), ('2-turn history', history)]:
            print(f'\n== {label} ==')
            ok = false = 0
            times = []
            for (text, expected, bad), audio in zip(CASES, clips):
                start = time.perf_counter()
                n, heard = final_line(engine, audio, previous, cancel)
                took = time.perf_counter() - start
                times.append(took)
                good = n in expected
                is_false = (n in bad) or (n in ACT_LINES and not good)
                ok += good
                false += is_false
                print(f'{"OK " if good else "BAD"} {"FALSE-ACT" if is_false else "         "} {took:5.2f}s '
                      f'picked={n:<2} want={sorted(expected)} | {text!r} heard={heard!r}', flush=True)
            times.sort()
            print(f'accuracy {ok}/{len(CASES)}  false actions {false}  '
                  f'median {statistics.median(times):.2f}s  p90 {times[int(len(times) * 0.9) - 1]:.2f}s')


if __name__ == '__main__':
    main()
