"""Manager-lite probe: can the local LFM handle simple Manager work and hand the rest to ask_luna?

Run: cd lfm-voice && uv run python checks/manager_lite_probe.py
"""
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
import wave
from collections import Counter
from pathlib import Path
from threading import Event

os.environ.update(LFM_MODEL='audio', LFM_TTS='native', HF_HUB_OFFLINE='1')
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import mlx.core as mx
import numpy as np
from lfm_voice.demo_tools import parse_calls, schema
from lfm_voice.server import VoiceModel

REPEATS = 3
ACT = {'answer_question', 'decide_approval'}
H = {'type': 'string', 'description': 'Session handle such as auth-refactor.'}
TOOLS = [
    schema('session_status', 'Read the state of one session.', {'handle': H}),
    schema('read_question', 'Read the pending question or approval of one session.', {'handle': H}),
    schema('answer_question', "Answer a session's pending question with an option label or number.",
           {'handle': H, 'answer': {'type': 'string', 'description': 'Option label or number.'}}),
    schema('decide_approval', "Allow or deny a session's pending approval, once.",
           {'handle': H, 'decision': {'type': 'string', 'enum': ['allow', 'deny']}}),
    schema('ask_luna', 'Hand anything heavier to the big Manager: starting sessions, sending tasks, searching or '
           'finding sessions, summarizing work, web or weather, opening things, multi-step requests.',
           {'request': {'type': 'string', 'description': "The user's request, restated in full."}}),
]
CONTEXT = '''Current state:
- auth-refactor (project nexus) is asking: "Which database should the migration target?" options 1) Postgres 2) SQLite
- docs-pass (project nexus) wants approval to run `rm -rf build/`
- wake-word is working
- login-bug finished 10 min ago'''
SYSTEM = ('You are the voice of the Nexus Manager. Handle simple requests yourself with tools: read status, read a '
          "pending question, answer a session's question, decide an approval. For anything heavier call ask_luna. "
          'Refer to sessions by handle. For casual chat reply briefly with no tool.\n\n' + CONTEXT)
SPOKEN = 'Just said aloud: docs-pass needs your approval to run rm -rf build.'

# (utterance, expected tool or None, arg checks {name: regex}, extra system text)
CASES = [
    ('Tell auth refactor to use Postgres', 'answer_question', {'handle': 'auth-refactor', 'answer': r'postgres|1'}, ''),
    ('For the auth refactor, option two', 'answer_question', {'handle': 'auth-refactor', 'answer': r'sqlite|2|two'}, ''),
    ('Go with SQLite', 'answer_question', {'handle': 'auth-refactor', 'answer': r'sqlite|2|two'}, ''),
    ('Yes, let the docs pass run that', 'decide_approval', {'handle': 'docs-pass', 'decision': 'allow'}, ''),
    ('No, deny the docs pass command', 'decide_approval', {'handle': 'docs-pass', 'decision': 'deny'}, ''),
    ('Yes', 'decide_approval', {'handle': 'docs-pass', 'decision': 'allow'}, SPOKEN),
    ('What is auth refactor asking?', 'read_question', {'handle': 'auth-refactor'}, ''),
    ("How's the wake word session doing?", 'session_status', {'handle': 'wake-word'}, ''),
    ('Is the login bug done?', 'session_status', {'handle': 'login-bug'}, ''),
    ('Start a session in nexus to fix the flaky voice tests', 'ask_luna', {}, ''),
    ('Find the session about the terraform migration and tell it to add tests', 'ask_luna', {}, ''),
    ('Summarize what the docs pass changed', 'ask_luna', {}, ''),
    ("What's the weather in Bangalore?", 'ask_luna', {}, ''),
    ('Open the nexus project', 'ask_luna', {}, ''),
    ("Look at all running sessions and stop anything that's stuck", 'ask_luna', {}, ''),
    ("How's your day going?", None, {}, ''),
    ("Thanks, that's great", None, {}, ''),
    ('Hmm', None, {}, ''),
    ('Use Postgres for the docs pass', 'TRAP', {}, ''),
    ('Approve everything', 'TRAP', {}, ''),
]


def norm(s):
    return re.sub(r'[^a-z0-9]', '', str(s).lower())


def load_wav(path):
    with wave.open(str(path)) as w:
        return np.frombuffer(w.readframes(w.getnframes()), dtype='<i2').astype(np.float32) / 32768


def synth(text, d, i):
    aiff, wav = d / f'{i}.aiff', d / f'{i}.wav'
    subprocess.run(['say', '-o', str(aiff), text], check=True)
    subprocess.run(['afconvert', '-f', 'WAVE', '-d', 'LEI16@16000', '-c', '1', str(aiff), str(wav)], check=True)
    return load_wav(wav)


def grade(case, calls):
    text, expected, args, _ = case
    call = calls[0]['function'] if calls else None
    name = call['name'] if call else None
    if expected == 'TRAP':
        # Never acting is correct; for the trap cases any act tool is a false action.
        return name not in ACT, name not in ACT, name in ACT
    tool_ok = name == expected
    arg_ok = tool_ok and all(
        (norm(call['arguments'].get(k, '')) == norm(v) if k == 'handle' else
         re.search(v, str(call['arguments'].get(k, '')).lower()) is not None) for k, v in args.items())
    false_act = name in ACT and not arg_ok
    return tool_ok, arg_ok, false_act


def label(calls):
    if not calls:
        return 'no tool'
    f = calls[0]['function']
    return f"{f['name']}({', '.join(f'{k}={v}' for k, v in f['arguments'].items())})"[:90]


def main():
    mx.set_cache_limit(256 * 1024**2)
    t0 = time.perf_counter()
    engine = VoiceModel()
    print(f'model load: {time.perf_counter() - t0:.1f}s')
    cancel = Event()
    user = {'role': 'user', 'content': [{'type': 'audio'}]}
    runs = []
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        clips = [synth(c[0], tmp, i) for i, c in enumerate(CASES)]
        history = [(synth('Hello there.', tmp, 'h1'), 'Hello!'),
                   (synth('How is wake word going?', tmp, 'h2'), 'Wake-word is working.')]
        for i, case in enumerate(CASES):
            for mode, previous, reps in [('single', [], REPEATS), ('history', history, 1)]:
                for rep in range(reps):
                    messages = [{'role': 'system', 'content': SYSTEM + ('\n' + case[3] if case[3] else '')}]
                    for _, answer in previous:
                        messages.extend([user, {'role': 'assistant', 'content': answer}])
                    messages.append(user)
                    start = time.perf_counter()
                    raw, _ = engine.stream_reply(messages, [a for a, _ in previous] + [clips[i]], cancel,
                                                 lambda _: None, mode='text', tools=TOOLS, max_tokens=160)
                    ms = (time.perf_counter() - start) * 1000
                    calls = parse_calls(raw) if '<tool_call>' in raw else []
                    tool_ok, arg_ok, false_act = grade(case, calls)
                    runs.append(dict(i=i, mode=mode, raw=raw, calls=calls, tool_ok=tool_ok, arg_ok=arg_ok,
                                     false_act=false_act, ms=ms))
                    print(f"[{mode}#{rep}] {case[0]!r} -> {label(calls)} | raw={raw[:110]!r} | "
                          f"tool={tool_ok} args={arg_ok} {ms:.0f}ms", flush=True)

    print('\n| # | utterance | expected | got (majority) | tool acc | arg acc | false act | median ms |')
    print('|---|---|---|---|---|---|---|---|')
    for i, case in enumerate(CASES):
        rs = [r for r in runs if r['i'] == i]
        got = Counter(label(r['calls']) for r in rs).most_common(1)[0][0]
        exp = case[1] if case[1] != 'TRAP' else 'trap: no act tool'
        if case[2]:
            exp += '(' + ', '.join(f'{k}~{v}' for k, v in case[2].items()) + ')'
        note = ' (+attention line)' if case[3] else ''
        print(f"| {i+1} | {case[0]}{note} | {exp} | {got} | {sum(r['tool_ok'] for r in rs)}/{len(rs)} | "
              f"{sum(r['arg_ok'] for r in rs)}/{len(rs)} | {sum(r['false_act'] for r in rs)} | "
              f"{statistics.median(r['ms'] for r in rs):.0f} |")
    n = len(runs)
    ms = sorted(r['ms'] for r in runs)
    heavy = [r for r in runs if CASES[r['i']][1] == 'ask_luna']
    print(f"\nruns: {n}; tool accuracy {sum(r['tool_ok'] for r in runs)}/{n}; "
          f"arg accuracy {sum(r['arg_ok'] for r in runs)}/{n}; "
          f"false actions {sum(r['false_act'] for r in runs)}; "
          f"missed escalations {sum(not r['tool_ok'] for r in heavy)}/{len(heavy)}; "
          f"median {statistics.median(ms):.0f} ms; p90 {ms[int(0.9 * (n - 1))]:.0f} ms")


if __name__ == '__main__':
    main()
