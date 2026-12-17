#!/usr/bin/env python3
"""Supplemental live runs: long-reply chat barge-in (5x), full delegate answer sample, overlapping rapid turns."""
from __future__ import annotations
import json, os, re, signal, struct, subprocess, time, wave
from pathlib import Path
import numpy as np
from websockets.sync.client import connect

ROOT = Path('/Users/santa/repos/nexus')
LFM = ROOT / 'lfm-voice'
OUT = Path('/tmp/voice-e2e')
WAVS = OUT / 'wavs'
TURNS = OUT / 'outputs' / 'turns'
PORT = 7871
ADDR = f'127.0.0.1:{PORT}'
DIGEST = ("2 sessions need you: 'Flaky test' asked a question; 'Auth refactor' is waiting "
          "for an approval. 1 running: 'Dictation cue'.")
LONG_DELEGATE = (
    "Here is the detailed forecast for Tokyo. It is sunny and warm today with a high of twenty five "
    "degrees and a gentle breeze from the south. Tomorrow will be partly cloudy with a light chance of "
    "rain in the afternoon, and the rest of the week should stay mild and dry. Evening temperatures will "
    "drop to around sixteen degrees, so a light jacket is a good idea if you go out late."
)
res = {'turns': [], 'runs': []}


def load(p):
    with wave.open(str(p)) as w:
        assert w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2, p
        return np.frombuffer(w.readframes(w.getnframes()), dtype='<i2').astype(np.float32) / 32768.0


def write_wav(p, pcm, rate):
    p.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(p), 'wb') as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(rate); w.writeframes(pcm)


class C:
    def __init__(self):
        self.ws = connect(f'ws://{ADDR}/voice', origin=f'http://{ADDR}', max_size=None)
        r = json.loads(self.ws.recv(timeout=20)); assert r['type'] == 'ready', r
        self.rate = int(r['rate'])
        self.ws.send(json.dumps({'type': 'status', 'text': DIGEST, 'pending': 0}))

    def send_audio(self, tid, audio):
        self.ws.send(struct.pack('<I', tid) + np.asarray(audio, dtype=np.float32).tobytes())

    def send_json(self, o):
        self.ws.send(json.dumps(o))

    def close(self):
        try: self.ws.close()
        except Exception: pass


def save_row(scenario, label, tid, input_text, expected, route, heard, tools, delegate, texts, done, pcm, rate, first, total, extra=None):
    out = TURNS / f'{scenario}__{label}__t{tid}.wav'
    if pcm:
        write_wav(out, pcm, rate)
    spoken = ' '.join(texts).strip()
    row = {'scenario': scenario, 'label': label, 'turn_id': tid, 'input_text': input_text,
           'input_source': 'say', 'expected_route': expected, 'route': route, 'heard': heard,
           'delegate_heard': delegate, 'tools': tools, 'text_events': texts,
           'spoken_text': spoken, 'done_text': done, 'error': None,
           'audio_duration_s': round(len(pcm) / 2 / rate, 3) if pcm and rate else 0.0,
           'audio_bytes': len(pcm), 'first_audio_ms': None if first is None else round(first, 1),
           'total_ms': None if total is None else round(total, 1),
           'output_wav': str(out) if pcm else None}
    if extra: row.update(extra)
    res['turns'].append(row)
    print(f'[{scenario}/{label}] route={route} heard={heard!r} first={row["first_audio_ms"]} total={row["total_ms"]} text={done or spoken!r}', flush=True)
    return row


def barge_long(run_no):
    c = C()
    try:
        rate = c.rate
        ask = load(WAVS / 'why-sky.wav')
        intr = load(WAVS / 'interrupt-weather.wav')
        follow = load(WAVS / 'two-plus-two.wav')
        t0 = time.perf_counter(); c.send_audio(1, ask)
        pcm = {1: bytearray(), 2: bytearray(), 3: bytearray()}
        texts = {1: [], 2: [], 3: []}; tools = {1: [], 2: [], 3: []}; delegates = {1: [], 2: [], 3: []}
        done = {}; first = {1: None, 2: None, 3: None}
        t_int = None; t_ack = None; last_old = None; old_after = 0; old_between = 0; turn3_sent = False
        deadline = time.time() + 240
        while time.time() < deadline:
            try: msg = c.ws.recv(timeout=120)
            except Exception as exc: return {'run': run_no, 'error': str(exc)}
            now = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = struct.unpack_from('<I', msg)
                if tid in pcm:
                    if first[tid] is None: first[tid] = (now - t0) * 1000
                    pcm[tid].extend(msg[4:])
                if tid == 1:
                    if t_int is None:
                        last_old = now
                        if len(pcm[1]) >= rate * 2:  # 1 s PCM16
                            t_int = time.perf_counter()
                            c.send_json({'type': 'cancel', 'turn': 1})
                            c.send_audio(2, intr)
                    else:
                        if t_ack is None: old_between += 1
                        else: old_after += 1
                        last_old = now
                continue
            ev = json.loads(msg); et = ev.get('type'); turn = ev.get('turn')
            if et == 'cancelled' and turn == 1 and t_ack is None:
                t_ack = now; continue
            if et == 'delegate':
                delegates[turn].append(ev.get('heard', ''))
                c.send_json({'type': 'speak', 'turn': turn, 'text': 'It is sunny and twenty two degrees in Tokyo.' if turn == 2 else 'Four.'})
            elif et == 'tool': tools[turn].append(ev.get('name'))
            elif et == 'text': texts[turn].append(ev.get('text', ''))
            elif et == 'done':
                done[turn] = ev.get('text')
                if turn == 2 and not turn3_sent:
                    turn3_sent = True
                    c.send_json({'type': 'heard', 'turn': 2})
                    c.send_audio(3, follow)
                elif turn == 3: break
            elif et == 'error': return {'run': run_no, 'error': ev.get('text')}
        rows = []
        rows.append(save_row('barge_chat_long', f'run{run_no}-long-chat', 1, 'Why is the sky blue?', 'local',
                             'delegate' if delegates[1] else 'local', delegates[1][0] if delegates[1] else None,
                             tools[1], delegates[1], texts[1], done.get(1), bytes(pcm[1]), rate, first[1], None,
                             {'interrupted': t_int is not None, 'old_bytes_before_interrupt': min(len(pcm[1]), rate * 2)}))
        rows.append(save_row('barge_chat_long', f'run{run_no}-weather', 2, 'Stop. What is the weather in Tokyo?', 'delegate',
                             'delegate' if delegates[2] else 'local', delegates[2][0] if delegates[2] else None,
                             tools[2], delegates[2], texts[2], done.get(2), bytes(pcm[2]), rate, first[2], None))
        rows.append(save_row('barge_chat_long', f'run{run_no}-followup', 3, 'What is two plus two?', 'local',
                             'delegate' if delegates[3] else 'local', delegates[3][0] if delegates[3] else None,
                             tools[3], delegates[3], texts[3], done.get(3), bytes(pcm[3]), rate, first[3], None))
        meta = {'run': run_no, 'interrupted': t_int is not None,
                't_ack_ms_from_int': None if not (t_int and t_ack) else round((t_ack - t_int) * 1000, 1),
                'old_frames_after_ack': old_after, 'old_frames_int_to_ack': old_between,
                'old_audio_received_before_interrupt_s': round(min(len(pcm[1]), rate * 2) / 2 / rate, 3),
                'turn1_full_text': done.get(1), 'turn1_spoken_text': ' '.join(texts[1]),
                'turn2_text': done.get(2), 'turn3_text': done.get(3),
                'turn2_continues_old': bool(re.search(r'sky|blue|rayleigh|scatter|sunlight', (done.get(2) or '').lower())),
                'turn3_continues_old': bool(re.search(r'sky|blue|rayleigh|scatter|sunlight', (done.get(3) or '').lower()))}
        res['runs'].append(meta); print('BARGE LONG', meta, flush=True)
        return meta
    finally:
        c.close()


def full_delegate_answer():
    c = C()
    try:
        rate = c.rate
        ask = load(WAVS / 'weather-tokyo.wav')
        t0 = time.perf_counter(); c.send_audio(1, ask)
        pcm = bytearray(); texts = []; tools = []; delegates = []; done = None; first = None
        deadline = time.time() + 180
        while time.time() < deadline:
            msg = c.ws.recv(timeout=120); now = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = struct.unpack_from('<I', msg)
                if tid == 1:
                    if first is None: first = (now - t0) * 1000
                    pcm.extend(msg[4:])
                continue
            ev = json.loads(msg); et = ev.get('type'); turn = ev.get('turn')
            if et == 'delegate':
                delegates.append(ev.get('heard', ''))
                c.send_json({'type': 'speak', 'turn': 1, 'text': LONG_DELEGATE})
            elif et == 'tool': tools.append(ev.get('name'))
            elif et == 'text': texts.append(ev.get('text', ''))
            elif et == 'done': done = ev.get('text'); break
            elif et == 'error': raise AssertionError(ev)
        save_row('supplement', 'full-delegate-answer', 1, "What's the weather like in Tokyo today?", 'delegate',
                 'delegate' if delegates else 'local', delegates[0] if delegates else None, tools, delegates,
                 texts, done, bytes(pcm), rate, first, (time.perf_counter() - t0) * 1000)
    finally:
        c.close()


def rapid_overlap():
    c = C()
    try:
        rate = c.rate
        audios = [load(WAVS / 'why-sky.wav'), load(WAVS / 'why-sky.wav'), load(WAVS / 'why-sky.wav')]
        t0 = time.perf_counter(); c.send_audio(1, audios[0])
        schedule = {2: t0 + 0.35, 3: t0 + 0.70}; sent = {1: True, 2: False, 3: False}
        pcm = {1: bytearray(), 2: bytearray(), 3: bytearray()}; texts = {1: [], 2: [], 3: []}
        tools = {1: [], 2: [], 3: []}; delegates = {1: [], 2: [], 3: []}; done = {}
        errors = []; cancelled = []; first = {1: None, 2: None, 3: None}; order = []; mixing = False
        deadline = time.time() + 180; idle_since = None
        while time.time() < deadline:
            now = time.perf_counter()
            for tid in (2, 3):
                if not sent[tid] and now >= schedule[tid]:
                    c.send_audio(tid, audios[tid - 1]); sent[tid] = True
            try: msg = c.ws.recv(timeout=0.05)
            except TimeoutError:
                if 3 in done and idle_since is None: idle_since = time.time()
                if idle_since and time.time() - idle_since > 1.0: break
                continue
            except Exception as exc: errors.append(str(exc)); break
            n2 = time.perf_counter()
            if isinstance(msg, bytes):
                tid, = struct.unpack_from('<I', msg)
                if tid in pcm:
                    if first[tid] is None: first[tid] = (n2 - t0) * 1000
                    pcm[tid].extend(msg[4:])
                    if order and tid < order[-1]: mixing = True
                    order.append(tid)
                continue
            ev = json.loads(msg); et = ev.get('type'); turn = ev.get('turn')
            if et == 'delegate':
                delegates[turn].append(ev.get('heard', ''))
                c.send_json({'type': 'speak', 'turn': turn, 'text': 'Answer.'})
            elif et == 'tool': tools[turn].append(ev.get('name'))
            elif et == 'text': texts[turn].append(ev.get('text', ''))
            elif et == 'done': done[turn] = ev.get('text')
            elif et == 'cancelled': cancelled.append(turn)
            elif et == 'error': errors.append(ev.get('text'))
            if 3 in done and idle_since is None: idle_since = time.time()
            if all(sent.values()) and 3 in done and idle_since and time.time() - idle_since > 0.5: break
        compact = []
        for x in order:
            if not compact or compact[-1][0] != x: compact.append([x, 1])
            else: compact[-1][1] += 1
        for tid in (1, 2, 3):
            save_row('rapid_overlap', f'turn{tid}', tid, 'Why is the sky blue?', 'local',
                     'delegate' if delegates[tid] else 'local', delegates[tid][0] if delegates[tid] else None,
                     tools[tid], delegates[tid], texts[tid], done.get(tid), bytes(pcm[tid]), rate, first[tid], None)
        meta = {'errors': errors, 'cancelled_acks': cancelled, 'done_turns': sorted(done.keys()),
                'mixing_or_backwards_frames': mixing, 'frame_sequence_compact': compact,
                'span_s': round((schedule[3] - t0), 3)}
        res['runs'].append({'rapid_overlap': meta}); print('RAPID OVERLAP', meta, flush=True)
    finally:
        c.close()


def main():
    env = {**os.environ, 'LFM_MODEL': 'text', 'LFM_TOOLS': 'manager', 'LFM_PORT': str(PORT),
           'HF_HUB_OFFLINE': '1', 'HF_HUB_DISABLE_TELEMETRY': '1', 'PYTHONUNBUFFERED': '1'}
    log = open(OUT / 'server-supplement.log', 'w')
    proc = subprocess.Popen([str(LFM / '.venv/bin/python'), '-m', 'lfm_voice', 'serve', '--tools', 'manager',
                             '--barge', 'trelis', '--port', str(PORT)], cwd=str(LFM), env=env,
                            stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    try:
        ready = False
        for _ in range(600):
            if proc.poll() is not None: raise RuntimeError('server exited')
            try:
                with connect(f'ws://{ADDR}/voice', origin=f'http://{ADDR}', max_size=None, open_timeout=2) as ws:
                    if json.loads(ws.recv(timeout=2)).get('type') == 'ready':
                        ready = True; break
            except Exception: time.sleep(0.5)
        assert ready
        for i in range(1, 6): barge_long(i)
        full_delegate_answer()
        rapid_overlap()
    finally:
        try: os.killpg(proc.pid, signal.SIGTERM)
        except Exception: pass
        try: proc.wait(timeout=15)
        except Exception:
            try: os.killpg(proc.pid, signal.SIGKILL)
            except Exception: pass
        log.close()
        (OUT / 'results_extra.json').write_text(json.dumps(res, indent=2))
        print('WROTE results_extra.json')


if __name__ == '__main__':
    main()
