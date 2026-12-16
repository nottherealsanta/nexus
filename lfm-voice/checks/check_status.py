import argparse
import json
from pathlib import Path
import struct
import wave

import numpy as np
from websockets.sync.client import connect

DIGEST = "2 sessions need you: 'wake word' is waiting for an approval; 'rail diamond' asked a question. 3 running. 1 finished: 'LFM server'."
CASES = [('status-up', "What's up?", False), ('status-needs', 'Anything need me?', False),
         ('status-show', 'Show me the wake word session.', True)]
parser = argparse.ArgumentParser()
parser.add_argument('--port', type=int, default=7861)
args = parser.parse_args()
address = f'127.0.0.1:{args.port}'
failed = False
for name, utterance, expected_delegate in CASES:
    with wave.open(str(Path(__file__).parent / 'wavs' / f'{name}.wav')) as wav:
        assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2
        audio = np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype('<f4') / 32768
    with connect(f'ws://{address}/voice', origin=f'http://{address}', max_size=None) as ws:
        assert json.loads(ws.recv(timeout=20))['type'] == 'ready'
        ws.send(json.dumps({'type': 'status', 'text': 'Old status, no sessions.'}))
        ws.send(json.dumps({'type': 'status', 'text': DIGEST}))
        ws.send(struct.pack('<I', 1) + audio.tobytes())
        delegates, tools, chunks, answer = [], [], 0, ''
        while True:
            message = ws.recv(timeout=180)
            if isinstance(message, bytes):
                chunks += 1
                continue
            event = json.loads(message)
            if event['type'] == 'delegate':
                delegates.append(event.get('heard', ''))
                ws.send(json.dumps({'type': 'speak', 'turn': 1, 'text': 'Opening the session.'}))
            elif event['type'] == 'tool':
                tools.append(event['name'])
            elif event['type'] == 'error':
                raise AssertionError(event)
            elif event['type'] == 'done':
                answer = event.get('text') or ''
                break
        if expected_delegate:
            ok = len(delegates) == 1 and bool(delegates[0]) and tools == ['ask_manager'] and answer == 'Opening the session.' and chunks > 0
        else:
            ok = not delegates and not tools and chunks > 0 and 'approval' in answer.casefold() and 'question' in answer.casefold()
        failed |= not ok
        print(f'| {utterance} | {"delegate" if delegates else "local"} | {delegates[0] if delegates else answer} | {"PASS" if ok else "FAIL"} |', flush=True)
if failed:
    raise SystemExit(1)
