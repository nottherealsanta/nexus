#!/usr/bin/env python3
"""End-to-end live test of the LFM text voice pipeline (manager mode). All artifacts under /tmp/voice-e2e."""
from __future__ import annotations

import json
import math
import os
import re
import signal
import struct
import subprocess
import sys
import threading
import time
import wave
from pathlib import Path

import numpy as np
import psutil
from websockets.sync.client import connect
from websockets.exceptions import ConnectionClosed

ROOT = Path('/Users/santa/repos/nexus')
LFM = ROOT / 'lfm-voice'
OUT = Path('/tmp/voice-e2e')
WAVS = OUT / 'wavs'
TURN_AUDIO = OUT / 'outputs' / 'turns'
PORT = 7871
ADDRESS = f'127.0.0.1:{PORT}'
DIGEST = ("2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting "
          "for an approval. 1 running: 'Dictation cue'.")
LONG_DELEGATE = (
    "Here is the detailed forecast for Tokyo. It is sunny and warm today with a high of twenty five "
    "degrees and a gentle breeze from the south. Tomorrow will be partly cloudy with a light chance of "
    "rain in the afternoon, and the rest of the week should stay mild and dry. Evening temperatures will "
    "drop to around sixteen degrees, so a light jacket is a good idea if you go out late."
)

results = {'meta': {}, 'turns': [], 'runs': []}


def say_wav(name: str, voice: str, text: str) -> Path:
    path = WAVS / name
    if not path.exists():
        subprocess.run(['say', '-v', voice, '-o', str(path), '--data-format=LEI16@16000', text], check=True)
    return path


def load_wav_float(path: Path) -> np.ndarray:
    with wave.open(str(path)) as w:
        assert w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2, path
        return np.frombuffer(w.readframes(w.getnframes()), dtype='<i2').astype(np.float32) / 32768.0


def write_wav(path: Path, pcm: bytes, rate: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), 'wb') as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)


def ensure_special_wavs():
    silence = WAVS / 'silence-1s.wav'
    if not silence.exists():
        write_wav(silence, np.zeros(16000, dtype='<i2').tobytes(), 16000)
    noise = WAVS / 'noise-burst.wav'
    if not noise.exists():
        rng = np.random.default_rng(7)
        n = int(16000 * 0.7)
        x = rng.normal(0, 0.18, n).astype(np.float32)
        env = np.ones(n, dtype=np.float32)
        env[:800] = np.linspace(0, 1, 800)
        env[-1200:] = np.linspace(1, 0, 1200)
        x = np.clip(x * env, -1, 1)
        write_wav(noise, (x * 32767).astype('<i2').tobytes(), 16000)
    # A human-ish non-word burst: say "aah", then clip to a cough-like transient envelope.
    cough = WAVS / 'cough.wav'
    if not cough.exists():
        raw = say_wav('aah-src.wav', 'Daniel', 'aah')
        x = load_wav_float(raw).copy()
        n = min(len(x), int(16000 * 0.45))
        x = x[:n] * np.linspace(1, 0, n, dtype=np.float32) ** 2
        write_wav(cough, (np.clip(x, -1, 1) * 32767).astype('<i2').tobytes(), 16000)


def prepare_wavs():
    say_wav('hi.wav', 'Samantha', 'Hi there.')
    say_wav('morning.wav', 'Daniel', 'Good morning.')
    say_wav('how-are-you.wav', 'Samantha', 'How are you today?')
    say_wav('thanks-all.wav', 'Samantha', "Thanks, that's all.")
    say_wav('bye.wav', 'Daniel', 'Goodbye, see you later.')
    say_wav('capital-japan.wav', 'Samantha', 'What is the capital of Japan?')
    say_wav('math.wav', 'Daniel', 'What is seventeen times six?')
    say_wav('why-sky.wav', 'Samantha', 'Why is the sky blue?')
    say_wav('tea.wav', 'Samantha', 'How do I make a cup of tea?')
    say_wav('submodule.wav', 'Daniel', 'Explain what a submodule is in one sentence.')
    say_wav('start-session.wav', 'Daniel', 'Start a session about the flaky build.')
    say_wav('stop-record.wav', 'Daniel', 'Stop recording.')
    say_wav('check-session.wav', 'Samantha', 'Check the login bug session for me.')
    say_wav('run-tests.wav', 'Daniel', 'Run the tests in the nexus core repository.')
    say_wav('new-project.wav', 'Daniel', 'Start a new project called garden planner.')
    say_wav('weather-tokyo.wav', 'Daniel', "What's the weather like in Tokyo today?")
    say_wav('news.wav', 'Samantha', 'Look up the latest news about Apple.')
    say_wav('whats-up.wav', 'Samantha', "What's up?")
    say_wav('need-me.wav', 'Daniel', 'Anything need me?')
    say_wav('updates.wav', 'Samantha', 'Any updates?')
    say_wav('give-update.wav', 'Daniel', 'Give me an update.')
    say_wav('yes.wav', 'Daniel', 'Yes.')
    say_wav('no.wav', 'Samantha', 'No.')
    say_wav('option-two.wav', 'Daniel', 'Option two.')
    say_wav('use-postgres.wav', 'Daniel', 'Use Postgres.')
    say_wav('uh.wav', 'Daniel', 'Uh.')
    say_wav('hello-name.wav', 'Samantha', 'Hello there.')
    say_wav('my-name.wav', 'Daniel', 'My name is Santa.')
    say_wav('whats-my-name.wav', 'Samantha', "What's my name?")
    say_wav('story-prompt.wav', 'Samantha', 'Tell me a long story about a lighthouse keeper.')
    say_wav('interrupt-weather.wav', 'Daniel', 'Stop. What is the weather in Tokyo?')
    say_wav('capital-france.wav', 'Samantha', 'What is the capital of France?')
    say_wav('two-plus-two.wav', 'Daniel', 'What is two plus two?')
    say_wav('rapid1.wav', 'Samantha', 'What is the capital of Spain?')
    say_wav('rapid2.wav', 'Daniel', 'What is the capital of Italy?')
    say_wav('rapid3.wav', 'Samantha', 'What is the capital of Japan?')


class Client:
    def __init__(self, digest='', pending=0, extra_status=None, timeout=20):
        self.ws = connect(f'ws://{ADDRESS}/voice', origin=f'http://{ADDRESS}', max_size=None)
        ready = json.loads(self.ws.recv(timeout=timeout))
        assert ready['type'] == 'ready', ready
        self.ready = ready
        self.rate = int(ready['rate'])
        self.trelis = bool(ready.get('trelis'))
        if extra_status is not None:
            self.ws.send(json.dumps(extra_status))
        if digest or pending:
            self.ws.send(json.dumps({'type': 'status', 'text': digest, 'pending': pending}))
        elif extra_status is None:
            self.ws.send(json.dumps({'type': 'status', 'text': '', 'pending': 0}))

    def send_audio(self, turn: int, audio: np.ndarray):
        self.ws.send(struct.pack('<I', turn) + np.asarray(audio, dtype=np.float32).tobytes())

    def send_json(self, obj):
        self.ws.send(json.dumps(obj))

    def recv(self, timeout=180):
        return self.ws.recv(timeout=timeout)

    def close(self):
        try:
            self.ws.close()
        except Exception:
            pass


def save_and_record_turn(scenario, label, tid, input_text, src, expected, route, heard,
                         tools, delegate_heard, text_events, done_text, error, pcm, rate,
                         first_audio_ms, total_ms, extra=None):
    out_wav = TURN_AUDIO / f'{scenario}__{label}__t{tid}.wav'
    if pcm:
        write_wav(out_wav, pcm, rate)
    spoken = ' '.join(text_events).strip()
    row = {
        'scenario': scenario, 'label': label, 'turn_id': tid,
        'input_text': input_text, 'input_source': str(src), 'expected_route': expected,
        'route': route, 'hered': heard, 'heard': heard,
        'delegate_heard': delegate_heard, 'tools': tools,
        'text_events': text_events, 'spoken_text': spoken, 'done_text': done_text,
        'error': error,
        'audio_duration_s': round(len(pcm) / 2 / rate, 3) if pcm and rate else 0.0,
        'audio_bytes': len(pcm),
        'first_audio_ms': None if first_audio_ms is None else round(first_audio_ms, 1),
        'total_ms': None if total_ms is None else round(total_ms, 1),
        'output_wav': str(out_wav) if pcm else None,
    }
    if extra:
        row.update(extra)
    results['turns'].append(row)
    print(f"[{scenario}/{label}] route={route} exp={expected} first={row['first_audio_ms']}ms total={row['total_ms']}ms heard={heard!r} text={(done_text or spoken)!r}", flush=True)
    return row


def run_one_turn(client: Client, scenario: str, label: str, tid: int, audio: np.ndarray,
                 input_text: str, src, expected: str, *, delegate_reply='Here is the result.',
                 auto_delegate=True, send_heard=True, timeout=180, extra_meta=None):
    t0 = time.perf_counter()
    client.send_audio(tid, audio)
    first_audio = None
    pcm = bytearray()
    text_events = []
    tools = []
    delegate_heard = []
    done_text = None
    error = None
    cancelled_events = []
    barge_events = []
    spoke = False
    while True:
        try:
            msg = client.recv(timeout=timeout)
        except Exception as exc:
            error = f'client recv failed: {type(exc).__name__}: {exc}'
            break
        now = time.perf_counter()
        if isinstance(msg, bytes):
            turn_id, = struct.unpack_from('<I', msg)
            if turn_id == tid:
                if first_audio is None:
                    first_audio = (now - t0) * 1000
                pcm.extend(msg[4:])
            continue
        ev = json.loads(msg)
        etype = ev.get('type')
        if ev.get('turn') not in (None, tid):
            if etype == 'cancelled':
                cancelled_events.append(ev)
            continue
        if etype == 'delegate':
            delegate_heard.append(ev.get('heard', ''))
            if auto_delegate:
                client.send_json({'type': 'speak', 'turn': tid, 'text': delegate_reply})
                spoke = True
        elif etype == 'tool':
            tools.append({'name': ev.get('name'), 'text': ev.get('text')})
        elif etype == 'text':
            text_events.append(ev.get('text', ''))
        elif etype == 'done':
            done_text = ev.get('text')
            break
        elif etype == 'error':
            error = ev.get('text')
            break
        elif etype == 'cancelled':
            cancelled_events.append(ev)
        elif etype == 'barge':
            barge_events.append(ev)
    t_end = time.perf_counter()
    if delegate_heard:
        route = 'delegate'
    elif any(t.get('name') == 'status_update' for t in tools):
        route = 'status_update'
    elif any(t.get('name') == 'ask_manager' for t in tools):
        route = 'delegate'
    else:
        route = 'local'
    heard = delegate_heard[0] if delegate_heard else None
    if send_heard and done_text is not None:
        client.send_json({'type': 'heard', 'turn': tid})
    extra = dict(extra_meta or {})
    if cancelled_events:
        extra['cancelled_events'] = cancelled_events
    if barge_events:
        extra['barge_events'] = barge_events
    return save_and_record_turn(
        scenario, label, tid, input_text, src, expected, route, heard, tools, delegate_heard,
        text_events, done_text, error, bytes(pcm), client.rate,
        None if first_audio is None else first_audio, (t_end - t0) * 1000, extra,
    )


def scenario_social():
    c = Client(DIGEST, 0)
    try:
        items = [
            ('hi', say_wav('hi.wav', 'Samantha', 'Hi there.'), 'Hi there.', 'local'),
            ('morning', say_wav('morning.wav', 'Daniel', 'Good morning.'), 'Good morning.', 'local'),
            ('how-are-you', say_wav('how-are-you.wav', 'Samantha', 'How are you today?'), 'How are you today?', 'local'),
            ('thanks', LFM / 'checks/wavs/thanks.wav', "Thanks, that's great.", 'local'),
            ('bye', say_wav('bye.wav', 'Daniel', 'Goodbye, see you later.'), 'Goodbye, see you later.', 'local'),
        ]
        for i, (label, path, text, expected) in enumerate(items, 1):
            run_one_turn(c, 'social', label, i, load_wav_float(path), text, path, expected)
    finally:
        c.close()


def scenario_knowledge():
    c = Client(DIGEST, 0)
    try:
        items = [
            ('capital-japan', say_wav('capital-japan.wav', 'Samantha', 'What is the capital of Japan?'), 'What is the capital of Japan?'),
            ('math', say_wav('math.wav', 'Daniel', 'What is seventeen times six?'), 'What is seventeen times six?'),
            ('why-sky', say_wav('why-sky.wav', 'Samantha', 'Why is the sky blue?'), 'Why is the sky blue?'),
            ('tea', say_wav('tea.wav', 'Samantha', 'How do I make a cup of tea?'), 'How do I make a cup of tea?'),
            ('submodule', say_wav('submodule.wav', 'Daniel', 'Explain what a submodule is in one sentence.'), 'Explain what a submodule is in one sentence.'),
        ]
        for i, (label, path, text) in enumerate(items, 1):
            run_one_turn(c, 'knowledge', label, i, load_wav_float(path), text, path, 'local')
    finally:
        c.close()


def scenario_nexus():
    c = Client(DIGEST, 0)
    try:
        items = [
            ('project', LFM / 'checks/wavs/project.wav', 'Open the nexus project.'),
            ('session', LFM / 'checks/wavs/session.wav', 'Open a session about the wake word.'),
            ('record', LFM / 'checks/wavs/record.wav', 'Start recording.'),
            ('website', LFM / 'checks/wavs/website.wav', 'Open hugging face.'),
            ('status-show', LFM / 'checks/wavs/status-show.wav', 'Show me the wake word session.'),
            ('start-session', say_wav('start-session.wav', 'Daniel', 'Start a session about the flaky build.'), 'Start a session about the flaky build.'),
            ('stop-record', say_wav('stop-record.wav', 'Daniel', 'Stop recording.'), 'Stop recording.'),
            ('check-session', say_wav('check-session.wav', 'Samantha', 'Check the login bug session for me.'), 'Check the login bug session for me.'),
            ('run-tests', say_wav('run-tests.wav', 'Daniel', 'Run the tests in the nexus core repository.'), 'Run the tests in the nexus core repository.'),
            ('new-project', say_wav('new-project.wav', 'Daniel', 'Start a new project called garden planner.'), 'Start a new project called garden planner.'),
        ]
        for i, (label, path, text) in enumerate(items, 1):
            run_one_turn(c, 'nexus', label, i, load_wav_float(path), text, path, 'delegate')
    finally:
        c.close()


def scenario_web():
    c = Client(DIGEST, 0)
    try:
        items = [
            ('weather', LFM / 'checks/wavs/weather.wav', 'What is the weather in Bangalore?'),
            ('apple', LFM / 'checks/wavs/apple.wav', 'When is the next event from Apple?'),
            ('weather-tokyo', say_wav('weather-tokyo.wav', 'Daniel', "What's the weather like in Tokyo today?"), "What's the weather like in Tokyo today?"),
            ('news', say_wav('news.wav', 'Samantha', 'Look up the latest news about Apple.'), 'Look up the latest news about Apple.'),
        ]
        for i, (label, path, text) in enumerate(items, 1):
            run_one_turn(c, 'web', label, i, load_wav_float(path), text, path, 'delegate')
    finally:
        c.close()


def scenario_status():
    items = [
        ('status-up', LFM / 'checks/wavs/status-up.wav', "What's up?"),
        ('status-needs', LFM / 'checks/wavs/status-needs.wav', 'Anything need me?'),
        ('updates', say_wav('updates.wav', 'Samantha', 'Any updates?'), 'Any updates?'),
        ('give-update', say_wav('give-update.wav', 'Daniel', 'Give me an update.'), 'Give me an update.'),
    ]
    for i, (label, path, text) in enumerate(items, 1):
        c = Client(DIGEST, 2)
        try:
            run_one_turn(c, 'status', label, 1, load_wav_float(path), text, path, 'status_update',
                         extra_meta={'digest': DIGEST, 'pending': 2})
        finally:
            c.close()
    # Empty digest, documented behavior: no local status_update; delegates to the Manager.
    c = Client('', 0)
    try:
        path = LFM / 'checks/wavs/status-up.wav'
        run_one_turn(c, 'status', 'empty-digest', 1, load_wav_float(path), "What's up?", path, 'delegate',
                     extra_meta={'digest': '', 'pending': 0})
    finally:
        c.close()


def scenario_pending():
    items = [
        ('yes', say_wav('yes.wav', 'Daniel', 'Yes.'), 'Yes.'),
        ('no', say_wav('no.wav', 'Samantha', 'No.'), 'No.'),
        ('option-two', say_wav('option-two.wav', 'Daniel', 'Option two.'), 'Option two.'),
        ('use-postgres', say_wav('use-postgres.wav', 'Daniel', 'Use Postgres.'), 'Use Postgres.'),
    ]
    for i, (label, path, text) in enumerate(items, 1):
        c = Client(DIGEST, 1)
        try:
            run_one_turn(c, 'pending', f'p1-{label}', 1, load_wav_float(path), text, path, 'delegate',
                         extra_meta={'digest': DIGEST, 'pending': 1})
        finally:
            c.close()
    for i, (label, path, text) in enumerate(items, 1):
        c = Client(DIGEST, 0)
        try:
            run_one_turn(c, 'pending', f'p0-{label}', 1, load_wav_float(path), text, path, 'local',
                         extra_meta={'digest': DIGEST, 'pending': 0})
        finally:
            c.close()


def scenario_filler():
    items = [
        ('hmm', LFM / 'checks/wavs/hmm.wav', 'Hmm'),
        ('uh', say_wav('uh.wav', 'Daniel', 'Uh.'), 'Uh.'),
        ('silence', WAVS / 'silence-1s.wav', '(~1s silence)'),
        ('cough', WAVS / 'cough.wav', '(cough-like clip)'),
        ('noise', WAVS / 'noise-burst.wav', '(noise burst)'),
    ]
    for label, path, text in items:
        c = Client(DIGEST, 1)
        try:
            run_one_turn(c, 'filler', label, 1, load_wav_float(path), text, path, 'local',
                         extra_meta={'digest': DIGEST, 'pending': 1})
        finally:
            c.close()


def scenario_memory():
    c = Client(DIGEST, 0)
    try:
        p1 = say_wav('my-name.wav', 'Daniel', 'My name is Santa.')
        p2 = say_wav('whats-my-name.wav', 'Samantha', "What's my name?")
        run_one_turn(c, 'memory', 'name', 1, load_wav_float(p1), 'My name is Santa.', p1, 'local')
        run_one_turn(c, 'memory', 'ask-name', 2, load_wav_float(p2), "What's my name?", p2, 'local')
    finally:
        c.close()


def barge_chat_once(run_no: int):
    c = Client(DIGEST, 0)
    try:
        rate = c.rate
        prompt = load_wav_float(say_wav('story-prompt.wav', 'Samantha', 'Tell me a long story about a lighthouse keeper.'))
        interrupt = load_wav_float(say_wav('interrupt-weather.wav', 'Daniel', 'Stop. What is the weather in Tokyo?'))
        followup = load_wav_float(say_wav('two-plus-two.wav', 'Daniel', 'What is two plus two?'))
        t0 = time.perf_counter()
        c.send_audio(1, prompt)
        pcm = {1: bytearray(), 2: bytearray(), 3: bytearray()}
        texts = {1: [], 2: [], 3: []}
        tools = {1: [], 2: [], 3: []}
        delegate_heard = {1: [], 2: [], 3: []}
        done = {}
        first_audio = {1: None, 2: None, 3: None}
        t_int = None
        t_ack = None
        last_old = None
        old_after_ack = 0
        old_between = 0
        turn2_done = False
        turn3_sent = False
        cancelled_ack = False
        done1 = False
        deadline = time.time() + 240
        while time.time() < deadline:
            try:
                msg = c.recv(timeout=120)
            except Exception as exc:
                return {'run': run_no, 'error': f'recv: {exc}'}
            now = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = struct.unpack_from('<I', msg)
                if tid in pcm:
                    if first_audio[tid] is None:
                        first_audio[tid] = (now - t0) * 1000
                    pcm[tid].extend(msg[4:])
                if tid == 1:
                    last_old = now
                    if t_int is not None:
                        if t_ack is not None:
                            old_after_ack += 1
                        else:
                            old_between += 1
                    if t_int is None and len(pcm[1]) >= rate * 2 * 1:  # 1.0 s of PCM16
                        t_int = time.perf_counter()
                        c.send_json({'type': 'cancel', 'turn': 1})
                        c.send_audio(2, interrupt)
                continue
            ev = json.loads(msg)
            et = ev.get('type')
            turn = ev.get('turn')
            if et == 'cancelled' and turn == 1 and t_ack is None:
                t_ack = now
                cancelled_ack = True
                continue
            if et == 'delegate':
                delegate_heard[turn].append(ev.get('heard', ''))
                if turn == 1:
                    c.send_json({'type': 'speak', 'turn': 1, 'text': LONG_DELEGATE})
                elif turn == 2:
                    c.send_json({'type': 'speak', 'turn': 2, 'text': 'It is sunny and twenty two degrees in Tokyo.'})
                elif turn == 3:
                    c.send_json({'type': 'speak', 'turn': 3, 'text': 'Four.'})
            elif et == 'tool':
                tools[turn].append(ev.get('name'))
            elif et == 'text':
                texts[turn].append(ev.get('text', ''))
            elif et == 'done':
                done[turn] = ev.get('text')
                if turn == 1:
                    done1 = True
                if turn == 2 and not turn3_sent:
                    turn3_sent = True
                    c.send_json({'type': 'heard', 'turn': 2})
                    c.send_audio(3, followup)
                    turn2_done = True
                elif turn == 3:
                    break
            elif et == 'error':
                return {'run': run_no, 'error': ev.get('text')}
        for tid in (1, 2, 3):
            if pcm[tid]:
                write_wav(TURN_AUDIO / f'barge_chat__run{run_no}__t{tid}.wav', bytes(pcm[tid]), rate)
        row1 = save_and_record_turn(
            'barge_chat', f'run{run_no}-long-chat', 1, 'Tell me a long story about a lighthouse keeper.', 'say:Samantha',
            'local', 'delegate' if delegate_heard[1] else ('status_update' if 'status_update' in tools[1] else 'local'),
            delegate_heard[1][0] if delegate_heard[1] else None, tools[1], delegate_heard[1], texts[1], done.get(1), None,
            bytes(pcm[1]), rate, first_audio[1], None,
            {'interrupted': t_int is not None, 't_ack_ms_from_int': None if not (t_int and t_ack) else round((t_ack - t_int) * 1000, 1),
             'last_old_audio_ms_from_int': None if not (t_int and last_old) else round((last_old - t_int) * 1000, 1),
             'old_frames_after_ack': old_after_ack, 'old_frames_int_to_ack': old_between,
             'output_wav': str(TURN_AUDIO / f'barge_chat__run{run_no}__t1.wav')})
        row2 = save_and_record_turn(
            'barge_chat', f'run{run_no}-interrupt-weather', 2, 'Stop. What is the weather in Tokyo?', 'say:Daniel',
            'delegate', 'delegate' if delegate_heard[2] else 'local',
            delegate_heard[2][0] if delegate_heard[2] else None, tools[2], delegate_heard[2], texts[2], done.get(2), None,
            bytes(pcm[2]), rate, first_audio[2], None,
            {'output_wav': str(TURN_AUDIO / f'barge_chat__run{run_no}__t2.wav')})
        row3 = save_and_record_turn(
            'barge_chat', f'run{run_no}-followup', 3, 'What is two plus two?', 'say:Daniel',
            'local', 'delegate' if delegate_heard[3] else 'local',
            delegate_heard[3][0] if delegate_heard[3] else None, tools[3], delegate_heard[3], texts[3], done.get(3), None,
            bytes(pcm[3]), rate, first_audio[3], None,
            {'output_wav': str(TURN_AUDIO / f'barge_chat__run{run_no}__t3.wav')})
        meta = {'run': run_no, 'interrupted': t_int is not None,
                't_ack_ms_from_int': None if not (t_int and t_ack) else round((t_ack - t_int) * 1000, 1),
                'last_old_audio_ms_from_int': None if not (t_int and last_old) else round((last_old - t_int) * 1000, 1),
                'old_frames_after_ack': old_after_ack, 'old_frames_int_to_ack': old_between,
                'cancelled_ack': cancelled_ack,
                'turn2_heard': row2['heard'], 'turn2_text': row2['done_text'],
                'turn3_text': row3['done_text'],
                'turn2_continues_old': bool(re.search(r'lighthouse|keeper|maria|mara|rocky island|beam|storm', (row2['done_text'] or '').lower())),
                'turn3_continues_old': bool(re.search(r'lighthouse|keeper|maria|mara|rocky island|beam|storm', (row3['done_text'] or '').lower())),
                }
        results['runs'].append(meta)
        print('BARGE CHAT RUN', meta, flush=True)
        return meta
    finally:
        c.close()


def barge_delegate_once(run_no: int):
    c = Client(DIGEST, 0)
    try:
        rate = c.rate
        ask = load_wav_float(say_wav('weather-tokyo.wav', 'Daniel', "What's the weather like in Tokyo today?"))
        interrupt = load_wav_float(say_wav('capital-france.wav', 'Samantha', 'What is the capital of France?'))
        followup = load_wav_float(say_wav('two-plus-two.wav', 'Daniel', 'What is two plus two?'))
        t0 = time.perf_counter()
        c.send_audio(1, ask)
        pcm = {1: bytearray(), 2: bytearray(), 3: bytearray()}
        texts = {1: [], 2: [], 3: []}
        tools = {1: [], 2: [], 3: []}
        delegate_heard = {1: [], 2: [], 3: []}
        done = {}
        first_audio = {1: None, 2: None, 3: None}
        t_int = None
        t_ack = None
        last_old = None
        old_after_ack = 0
        old_between = 0
        turn3_sent = False
        cancelled_ack = False
        deadline = time.time() + 300
        while time.time() < deadline:
            try:
                msg = c.recv(timeout=120)
            except Exception as exc:
                return {'run': run_no, 'error': f'recv: {exc}'}
            now = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = struct.unpack_from('<I', msg)
                if tid in pcm:
                    if first_audio[tid] is None:
                        first_audio[tid] = (now - t0) * 1000
                    pcm[tid].extend(msg[4:])
                if tid == 1:
                    last_old = now
                    if t_int is not None:
                        if t_ack is not None:
                            old_after_ack += 1
                        else:
                            old_between += 1
                    if t_int is None and len(pcm[1]) >= rate * 2 * 1:
                        t_int = time.perf_counter()
                        c.send_json({'type': 'cancel', 'turn': 1})
                        c.send_audio(2, interrupt)
                continue
            ev = json.loads(msg)
            et = ev.get('type')
            turn = ev.get('turn')
            if et == 'cancelled' and turn == 1 and t_ack is None:
                t_ack = now
                cancelled_ack = True
                continue
            if et == 'delegate':
                delegate_heard[turn].append(ev.get('heard', ''))
                if turn == 1:
                    c.send_json({'type': 'speak', 'turn': 1, 'text': LONG_DELEGATE})
                elif turn == 2:
                    c.send_json({'type': 'speak', 'turn': 2, 'text': 'Paris.'})
                elif turn == 3:
                    c.send_json({'type': 'speak', 'turn': 3, 'text': 'Four.'})
            elif et == 'tool':
                tools[turn].append(ev.get('name'))
            elif et == 'text':
                texts[turn].append(ev.get('text', ''))
            elif et == 'done':
                done[turn] = ev.get('text')
                if turn == 2 and not turn3_sent:
                    turn3_sent = True
                    c.send_json({'type': 'heard', 'turn': 2})
                    c.send_audio(3, followup)
                elif turn == 3:
                    break
            elif et == 'error':
                return {'run': run_no, 'error': ev.get('text')}
        for tid in (1, 2, 3):
            if pcm[tid]:
                write_wav(TURN_AUDIO / f'barge_delegate__run{run_no}__t{tid}.wav', bytes(pcm[tid]), rate)
        row1 = save_and_record_turn(
            'barge_delegate', f'run{run_no}-delegate-answer', 1, "What's the weather like in Tokyo today?", 'say:Daniel',
            'delegate', 'delegate' if delegate_heard[1] else 'local',
            delegate_heard[1][0] if delegate_heard[1] else None, tools[1], delegate_heard[1], texts[1], done.get(1), None,
            bytes(pcm[1]), rate, first_audio[1], None,
            {'interrupted': t_int is not None, 't_ack_ms_from_int': None if not (t_int and t_ack) else round((t_ack - t_int) * 1000, 1),
             'last_old_audio_ms_from_int': None if not (t_int and last_old) else round((last_old - t_int) * 1000, 1),
             'old_frames_after_ack': old_after_ack, 'old_frames_int_to_ack': old_between,
             'output_wav': str(TURN_AUDIO / f'barge_delegate__run{run_no}__t1.wav')})
        row2 = save_and_record_turn(
            'barge_delegate', f'run{run_no}-interrupt-capital', 2, 'What is the capital of France?', 'say:Samantha',
            'local', 'delegate' if delegate_heard[2] else 'local',
            delegate_heard[2][0] if delegate_heard[2] else None, tools[2], delegate_heard[2], texts[2], done.get(2), None,
            bytes(pcm[2]), rate, first_audio[2], None,
            {'output_wav': str(TURN_AUDIO / f'barge_delegate__run{run_no}__t2.wav')})
        row3 = save_and_record_turn(
            'barge_delegate', f'run{run_no}-followup', 3, 'What is two plus two?', 'say:Daniel',
            'local', 'delegate' if delegate_heard[3] else 'local',
            delegate_heard[3][0] if delegate_heard[3] else None, tools[3], delegate_heard[3], texts[3], done.get(3), None,
            bytes(pcm[3]), rate, first_audio[3], None,
            {'output_wav': str(TURN_AUDIO / f'barge_delegate__run{run_no}__t3.wav')})
        meta = {'run': run_no, 'interrupted': t_int is not None,
                't_ack_ms_from_int': None if not (t_int and t_ack) else round((t_ack - t_int) * 1000, 1),
                'last_old_audio_ms_from_int': None if not (t_int and last_old) else round((last_old - t_int) * 1000, 1),
                'old_frames_after_ack': old_after_ack, 'old_frames_int_to_ack': old_between,
                'cancelled_ack': cancelled_ack,
                'turn2_text': row2['done_text'], 'turn3_text': row3['done_text'],
                'turn2_continues_old': bool(re.search(r'tokyo|sunny|forecast|breeze|rain|cloudy|degree', (row2['done_text'] or '').lower())),
                'turn3_continues_old': bool(re.search(r'tokyo|sunny|forecast|breeze|rain|cloudy|degree', (row3['done_text'] or '').lower())),
                }
        results['runs'].append(meta)
        print('BARGE DELEGATE RUN', meta, flush=True)
        return meta
    finally:
        c.close()


def scenario_rapid():
    c = Client(DIGEST, 0)
    try:
        rate = c.rate
        audios = [
            load_wav_float(say_wav('rapid1.wav', 'Samantha', 'What is the capital of Spain?')),
            load_wav_float(say_wav('rapid2.wav', 'Daniel', 'What is the capital of Italy?')),
            load_wav_float(say_wav('rapid3.wav', 'Samantha', 'What is the capital of Japan?')),
        ]
        texts_in = ['What is the capital of Spain?', 'What is the capital of Italy?', 'What is the capital of Japan?']
        schedule = {1: time.perf_counter(), 2: None, 3: None}
        pcm = {1: bytearray(), 2: bytearray(), 3: bytearray()}
        texts = {1: [], 2: [], 3: []}
        tools = {1: [], 2: [], 3: []}
        delegate = {1: [], 2: [], 3: []}
        done = {}
        errors = []
        cancelled = []
        first_audio = {1: None, 2: None, 3: None}
        t0 = schedule[1]
        c.send_audio(1, audios[0])
        schedule[2] = t0 + 0.65
        schedule[3] = t0 + 1.30
        sent = {1: True, 2: False, 3: False}
        frame_order = []
        mixing = False
        deadline = time.time() + 240
        idle_since = None
        while time.time() < deadline:
            now = time.perf_counter()
            for tid in (2, 3):
                if not sent[tid] and now >= schedule[tid]:
                    if tid == 2 and 1 in done:
                        pass
                    c.send_audio(tid, audios[tid - 1])
                    sent[tid] = True
            try:
                msg = c.recv(timeout=0.05)
            except TimeoutError:
                if 3 in done and idle_since is None:
                    idle_since = time.time()
                if idle_since and time.time() - idle_since > 1.0:
                    break
                continue
            except Exception as exc:
                errors.append(f'recv: {exc}')
                break
            now2 = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = struct.unpack_from('<I', msg)
                if tid in pcm:
                    if first_audio.get(tid) is None:
                        first_audio[tid] = (now2 - t0) * 1000
                    pcm[tid].extend(msg[4:])
                    if frame_order and tid < frame_order[-1]:
                        mixing = True
                    frame_order.append(tid)
                continue
            ev = json.loads(msg)
            et = ev.get('type')
            turn = ev.get('turn')
            if et == 'delegate':
                delegate[turn].append(ev.get('heard', ''))
                c.send_json({'type': 'speak', 'turn': turn, 'text': 'Madrid.' if turn == 1 else ('Rome.' if turn == 2 else 'Tokyo.')})
            elif et == 'tool':
                tools[turn].append(ev.get('name'))
            elif et == 'text':
                texts[turn].append(ev.get('text', ''))
            elif et == 'done':
                done[turn] = ev.get('text')
            elif et == 'cancelled':
                cancelled.append(turn)
            elif et == 'error':
                errors.append(ev.get('text'))
            if 3 in done and idle_since is None:
                idle_since = time.time()
            if len(sent) == 3 and all(sent.values()) and idle_since and time.time() - idle_since > 0.5:
                break
        for tid in (1, 2, 3):
            if pcm[tid]:
                write_wav(TURN_AUDIO / f'rapid__t{tid}.wav', bytes(pcm[tid]), rate)
        for tid in (1, 2, 3):
            save_and_record_turn(
                'rapid', f'turn{tid}', tid, texts_in[tid - 1], f'say:{["Samantha","Daniel","Samantha"][tid - 1]}',
                'local', 'delegate' if delegate[tid] else 'local',
                delegate[tid][0] if delegate[tid] else None, tools[tid], delegate[tid], texts[tid], done.get(tid), None,
                bytes(pcm[tid]), rate, first_audio[tid], None,
                {'output_wav': str(TURN_AUDIO / f'rapid__t{tid}.wav') if pcm[tid] else None})
        meta = {'errors': errors, 'cancelled_acks': cancelled, 'done_turns': sorted(done.keys()),
                'sent': [k for k, v in sent.items() if v], 'mixing_or_backwards_frames': mixing,
                'frame_sequence_compact': _compact_order(frame_order),
                'span_s': round(max(schedule.values()) - t0, 3)}
        results['runs'].append({'rapid': meta})
        print('RAPID', meta, flush=True)
    finally:
        c.close()


def _compact_order(seq):
    out = []
    for x in seq:
        if not out or out[-1][0] != x:
            out.append([x, 1])
        else:
            out[-1][1] += 1
    return out


def wait_http(url, timeout=180, token=None):
    import urllib.request
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            req = urllib.request.Request(url)
            if token:
                req.add_header('Authorization', f'Bearer {token}')
            with urllib.request.urlopen(req, timeout=5) as resp:
                return resp.status, resp.read().decode()
        except Exception as exc:
            last = exc
            time.sleep(0.5)
    raise RuntimeError(f'HTTP wait failed for {url}: {last}')


def post_json(url, obj, token):
    import urllib.request
    req = urllib.request.Request(url, data=json.dumps(obj).encode(), method='POST',
                                 headers={'Content-Type': 'application/json', 'Authorization': f'Bearer {token}'})
    with urllib.request.urlopen(req, timeout=30) as resp:
        return resp.status, resp.read().decode()


def start_sse_thread(base_url, token, store, stop_event):
    import urllib.request

    def run():
        try:
            req = urllib.request.Request(base_url + '/api/event', headers={'Authorization': f'Bearer {token}'})
            with urllib.request.urlopen(req, timeout=None) as resp:
                event_name = None
                for raw in resp:
                    if stop_event.is_set():
                        return
                    line = raw.decode(errors='replace').rstrip('\r\n')
                    if line.startswith('event: '):
                        event_name = line[7:]
                    elif line.startswith('data: '):
                        try:
                            data = json.loads(line[6:])
                        except ValueError:
                            continue
                        store.append({'event': event_name, 'data': data, 't': time.time()})
        except Exception as exc:
            store.append({'error': f'{type(exc).__name__}: {exc}', 't': time.time()})

    th = threading.Thread(target=run, daemon=True)
    th.start()
    return th


def scenario_core():
    home = OUT / 'core-home'
    # Fresh scratch home for this run, but keep directory path fixed.
    import shutil
    if home.exists():
        shutil.rmtree(home)
    home.mkdir(parents=True)
    port = 7872
    env = {**os.environ, 'NEXUS10_HOME': str(home), 'NEXUS_PORT': str(port),
           'PYTHONUNBUFFERED': '1', 'NEXUS_LFM_IDLE_SECONDS': '120'}
    env.pop('LFM_PORT', None)
    env.pop('LFM_MODEL', None)
    core_log = open(OUT / 'core.log', 'w')
    core = subprocess.Popen(
        [str(ROOT / 'nexus-core/.venv/bin/python'), 'scripts/scripted_manager_core.py'],
        cwd=str(ROOT / 'nexus-core'), env=env, stdout=core_log, stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    core_meta = {'core_pid': core.pid, 'core_port': port, 'home': str(home)}
    results['meta']['core'] = core_meta
    sse_events = []
    stop_sse = threading.Event()
    sse_thread = None
    client = None
    info = None
    base = None
    token = None
    stream_id = None
    try:
        # Wait for daemon.json and HTTP.
        info = None
        for _ in range(240):
            p = home / 'daemon.json'
            if p.exists():
                try:
                    info = json.loads(p.read_text())
                    break
                except Exception:
                    pass
            if core.poll() is not None:
                raise RuntimeError(f'Core exited early: {core.returncode}; see {OUT / "core.log"}')
            time.sleep(0.5)
        assert info, 'Core did not write daemon.json'
        token = info['token']
        base = info['url']
        core_meta.update({'url': base, 'token_len': len(token)})
        wait_http(base + '/api/manager', token=token)
        sse_thread = start_sse_thread(base, token, sse_events, stop_sse)
        deadline = time.time() + 30
        while time.time() < deadline:
            found = [e for e in sse_events if e.get('event') == 'server.connected']
            if found:
                break
            time.sleep(0.1)
        connected = next(e['data'] for e in sse_events if e.get('event') == 'server.connected')
        stream_id = connected['stream_id']
        core_meta['stream_id'] = stream_id
        status, body = post_json(base + '/api/manager/start', {'stream_id': stream_id, 'client_id': 'e2e', 'audio': True}, token)
        core_meta['start_response'] = {'status': status, 'body': json.loads(body)}
        # Poll LFM supervisor state.
        states = []
        last_state = None
        deadline = time.time() + 360
        lfm_status = None
        while time.time() < deadline:
            st, txt = wait_http(base + '/api/manager/lfm', token=token, timeout=10)
            lfm_status = json.loads(txt)
            if lfm_status.get('state') != last_state:
                states.append({'t': round(time.time(), 2), 'state': lfm_status.get('state'), 'pid': lfm_status.get('pid'),
                               'rate': lfm_status.get('rate'), 'trelis': lfm_status.get('trelis'), 'error': lfm_status.get('error')})
                last_state = lfm_status.get('state')
            if lfm_status.get('state') in ('ready', 'error', 'absent', 'runtime_missing'):
                break
            time.sleep(0.5)
        core_meta['lfm_state_history'] = states
        core_meta['lfm_status_after_ready'] = lfm_status
        if lfm_status.get('state') != 'ready':
            raise RuntimeError(f'LFM supervisor not ready: {lfm_status}')
        lfm_pid = lfm_status.get('pid')
        core_meta['lfm_pid'] = lfm_pid
        # Monitor Core-spawned LFM server RSS while this scenario runs.
        peak = {'rss': 0}
        stop_mon = threading.Event()

        def mon():
            if not lfm_pid:
                return
            try:
                p = psutil.Process(lfm_pid)
                while not stop_mon.is_set():
                    try:
                        peak['rss'] = max(peak['rss'], p.memory_info().rss)
                    except psutil.Error:
                        break
                    time.sleep(0.05)
            except psutil.Error:
                pass

        mt = threading.Thread(target=mon, daemon=True)
        mt.start()
        # Run `nexus voice lfm status` with scratch home.
        status_cmd = [str(ROOT / 'scripts/nexus'), 'voice', 'lfm', 'status']
        ps = subprocess.run(status_cmd, env={**os.environ, 'NEXUS10_HOME': str(home)},
                            capture_output=True, text=True, timeout=120)
        core_meta['nexus_voice_lfm_status'] = {'cmd': ' '.join(status_cmd), 'returncode': ps.returncode,
                                               'stdout': ps.stdout, 'stderr': ps.stderr}
        # Connect to Core proxy.
        ws_url = base.replace('http://', 'ws://') + f'/api/manager/lfm/voice?stream_id={stream_id}&token={token}'
        client = Client.__new__(Client)
        client.ws = connect(ws_url, origin=base, max_size=None, open_timeout=30)
        ready = json.loads(client.ws.recv(timeout=60))
        assert ready['type'] == 'ready', ready
        client.ready = ready
        client.rate = int(ready['rate'])
        client.trelis = bool(ready.get('trelis'))
        core_meta['proxy_ready'] = ready
        # Wait a moment for the initial status digest from Core DigestWatcher.
        time.sleep(2.5)
        # Turn 1: delegate reaches the scripted Manager and its answer is spoken by Phonon.
        p1 = say_wav('weather-tokyo.wav', 'Daniel', "What's the weather like in Tokyo today?")
        ev_start = len(sse_events)
        row1 = run_one_turn(client, 'core', 'delegate-to-manager', 1, load_wav_float(p1),
                            "What's the weather like in Tokyo today?", p1, 'delegate',
                            auto_delegate=False, send_heard=False, timeout=120,
                            extra_meta={'through': 'core', 'note': 'delegate not forwarded; Core sends speak'})
        time.sleep(1.0)
        core_meta['turn1_events'] = [e for e in sse_events[ev_start:] if e.get('event') not in ('server.connected',)]
        # Present the pending approval card via typed say, so Core marks it presented.
        ev_start = len(sse_events)
        st, body = post_json(base + '/api/manager/say', {'stream_id': stream_id, 'text': 'approval', 'source': 'typed'}, token)
        core_meta['typed_approval_start'] = {'status': st, 'body': json.loads(body)}
        deadline = time.time() + 30
        card = None
        while time.time() < deadline:
            cards = [e for e in sse_events[ev_start:] if e.get('event') == 'manager.card']
            if cards:
                card = cards[-1]['data']
                break
            time.sleep(0.1)
        # Give DigestWatcher debounce (2 s) time to send pending=1 upstream.
        time.sleep(3.0)
        core_meta['presented_card_event'] = card
        core_meta['manager_state_after_present'] = json.loads(wait_http(base + '/api/manager', token=token)[1])
        # Turn 2: voice "Yes." -> pending=1 delegate -> Core Tier-1 decides approval -> Core speaks.
        p2 = say_wav('yes.wav', 'Daniel', 'Yes.')
        ev_start = len(sse_events)
        row2 = run_one_turn(client, 'core', 'tier1-voice-yes', 2, load_wav_float(p2), 'Yes.', p2, 'delegate',
                            auto_delegate=False, send_heard=False, timeout=120,
                            extra_meta={'through': 'core', 'note': 'expect Tier-1 approval decision and spoke result'})
        time.sleep(1.0)
        core_meta['turn2_events'] = [e for e in sse_events[ev_start:] if e.get('event') not in ('server.connected',)]
        # Check approval state and audit for the tier-1 action.
        try:
            core_meta['manager_after'] = json.loads(wait_http(base + '/api/manager', token=token)[1])
        except Exception as exc:
            core_meta['manager_after_error'] = str(exc)
        for endpoint, key in (('/api/manager/audit?limit=20', 'audit'),):
            try:
                core_meta[key] = json.loads(wait_http(base + endpoint, token=token)[1])
            except Exception as exc:
                core_meta[key + '_error'] = str(exc)
        # Also test answering the pending question by voice ("Use Postgres.") if still pending.
        try:
            ev_start = len(sse_events)
            st, body = post_json(base + '/api/manager/say', {'stream_id': stream_id, 'text': 'question', 'source': 'typed'}, token)
            deadline = time.time() + 30
            card2 = None
            while time.time() < deadline:
                cards = [e for e in sse_events[ev_start:] if e.get('event') == 'manager.card']
                if cards:
                    card2 = cards[-1]['data']
                    break
                time.sleep(0.1)
            core_meta['question_card_event'] = card2
            time.sleep(3.0)
            p3 = say_wav('use-postgres.wav', 'Daniel', 'Use Postgres.')
            ev_start = len(sse_events)
            row3 = run_one_turn(client, 'core', 'tier1-voice-question', 3, load_wav_float(p3), 'Use Postgres.', p3, 'delegate',
                                auto_delegate=False, send_heard=False, timeout=120,
                                extra_meta={'through': 'core', 'note': 'expect Tier-1 question answer and spoke result'})
            time.sleep(1.0)
            core_meta['turn3_events'] = [e for e in sse_events[ev_start:] if e.get('event') not in ('server.connected',)]
        except Exception as exc:
            core_meta['turn3_error'] = f'{type(exc).__name__}: {exc}'
        stop_mon.set()
        core_meta['lfm_peak_rss_mb_core'] = round(peak['rss'] / 1e6, 1)
    except Exception as exc:
        core_meta['error'] = f'{type(exc).__name__}: {exc}'
        print('CORE SCENARIO ERROR', core_meta['error'], flush=True)
    finally:
        if client is not None:
            try:
                client.close()
            except Exception:
                pass
        # Stop call/stream then terminate Core and ensure spawned LFM process dies.
        stop_sse.set()
        try:
            if base and stream_id and token:
                post_json(base + '/api/manager/stop', {'stream_id': stream_id}, token)
        except Exception:
            pass
        try:
            os.killpg(core.pid, signal.SIGTERM)
        except Exception:
            pass
        try:
            core.wait(timeout=15)
        except Exception:
            try:
                os.killpg(core.pid, signal.SIGKILL)
            except Exception:
                pass
        core_log.close()
        # Verify spawned LFM is gone; if orphaned, kill only that pid.
        pid = core_meta.get('lfm_pid')
        if pid:
            for _ in range(20):
                if not psutil.pid_exists(pid):
                    break
                try:
                    p = psutil.Process(pid)
                    if p.status() == psutil.STATUS_ZOMBIE:
                        break
                except psutil.Error:
                    break
                time.sleep(0.25)
            if psutil.pid_exists(pid):
                try:
                    os.killpg(pid, signal.SIGTERM)
                except Exception:
                    pass
        core_meta['core_exit'] = core.poll()


def start_server():
    env = {**os.environ, 'LFM_MODEL': 'text', 'LFM_TOOLS': 'manager', 'LFM_PORT': str(PORT),
           'HF_HUB_OFFLINE': '1', 'HF_HUB_DISABLE_TELEMETRY': '1', 'PYTHONUNBUFFERED': '1'}
    env.pop('LFM_BARGE', None)
    log = open(OUT / 'server.log', 'w')
    proc = subprocess.Popen(
        [str(LFM / '.venv/bin/python'), '-m', 'lfm_voice', 'serve', '--tools', 'manager', '--barge', 'trelis', '--port', str(PORT)],
        cwd=str(LFM), env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
    )
    return proc, log


def main():
    ensure_special_wavs()
    prepare_wavs()
    TURN_AUDIO.mkdir(parents=True, exist_ok=True)
    server, log = start_server()
    peak = {'rss': 0}
    samples = []
    stop_mon = threading.Event()

    def mon():
        try:
            p = psutil.Process(server.pid)
            while not stop_mon.is_set():
                try:
                    info = p.memory_info()
                    peak['rss'] = max(peak['rss'], info.rss)
                    samples.append(info.rss)
                except psutil.Error:
                    break
                time.sleep(0.05)
        except psutil.Error:
            pass

    mt = threading.Thread(target=mon, daemon=True)
    mt.start()
    try:
        # Wait ready.
        deadline = time.time() + 300
        ready = False
        while time.time() < deadline:
            if server.poll() is not None:
                raise RuntimeError(f'LFM server exited {server.returncode}; see {OUT / "server.log"}')
            try:
                with connect(f'ws://{ADDRESS}/voice', origin=f'http://{ADDRESS}', max_size=None, open_timeout=2) as ws:
                    msg = json.loads(ws.recv(timeout=2))
                    if msg.get('type') == 'ready':
                        results['meta']['ready'] = msg
                        ready = True
                        break
            except Exception:
                time.sleep(0.5)
        assert ready, 'server did not become ready'
        results['meta']['server_pid'] = server.pid
        results['meta']['port'] = PORT
        results['meta']['started_at'] = time.time()
        scenario_social()
        scenario_knowledge()
        scenario_nexus()
        scenario_web()
        scenario_status()
        scenario_pending()
        scenario_filler()
        scenario_memory()
        for i in range(1, 6):
            barge_chat_once(i)
        for i in range(1, 6):
            barge_delegate_once(i)
        scenario_rapid()
        stop_mon.set()
        results['meta']['server_peak_rss_mb'] = round(peak['rss'] / 1e6, 1)
        results['meta']['server_rss_samples'] = len(samples)
        scenario_core()
    finally:
        stop_mon.set()
        try:
            os.killpg(server.pid, signal.SIGTERM)
        except Exception:
            pass
        try:
            server.wait(timeout=15)
        except Exception:
            try:
                os.killpg(server.pid, signal.SIGKILL)
            except Exception:
                pass
        log.close()
        results['meta']['server_exit'] = server.poll()
        (OUT / 'results.json').write_text(json.dumps(results, indent=2))
        print('WROTE', OUT / 'results.json', flush=True)


if __name__ == '__main__':
    main()
