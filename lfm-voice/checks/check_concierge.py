import argparse
import json
from pathlib import Path
import struct
import wave

import numpy as np
from websockets.sync.client import connect

CASES = [
    ('project', 'Open the nexus project.', True),
    ('session', 'Open a session about the wake word.', True),
    ('record', 'Start recording.', True),
    ('weather', 'What is the weather in Bangalore?', True),
    ('apple', 'When is the next event from Apple?', True),
    ('website', 'Open hugging face.', True),
    ('day', "How's your day going?", False),
    ('thanks', "Thanks, that's great.", False),
]

parser = argparse.ArgumentParser()
parser.add_argument('--port', type=int, default=7861)
args = parser.parse_args()
address = f'127.0.0.1:{args.port}'
rows = []
for name, utterance, expected in CASES:
    with wave.open(str(Path(__file__).parent / 'wavs' / f'{name}.wav')) as wav:
        assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2
        audio = np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype('<f4') / 32768
    with connect(f'ws://{address}/voice', origin=f'http://{address}', max_size=None) as ws:
        assert json.loads(ws.recv(timeout=20))['type'] == 'ready'
        ws.send(struct.pack('<I', 1) + audio.tobytes())
        delegates, tools, chunks = [], [], 0
        error = None
        answer = None
        while True:
            message = ws.recv(timeout=180)
            if isinstance(message, bytes):
                chunks += 1
                continue
            event = json.loads(message)
            if event['type'] == 'delegate':
                delegates.append(event.get('heard', ''))
                ws.send(json.dumps({'type': 'speak', 'turn': 1, 'text': 'Here is the result.'}))
            elif event['type'] == 'tool':
                tools.append(event['name'])
            elif event['type'] == 'error':
                error = event['text']
                break
            elif event['type'] == 'done':
                answer = event.get('text')
                break
        ok = (not error and bool(chunks) and
              ((len(delegates) == 1 and bool(delegates[0].strip()) and tools == ['ask_manager'] and answer == 'Here is the result.')
               if expected else not delegates and not tools))
        rows.append((utterance, 'delegate' if expected else 'local',
                     'delegate' if delegates else 'local', delegates[0] if delegates else '', 'PASS' if ok else 'FAIL'))
        print(f'| {utterance} | {rows[-1][1]} | {rows[-1][2]} | {rows[-1][3] or "—"} | {rows[-1][4]} |', flush=True)
if any(row[-1] == 'FAIL' for row in rows):
    raise SystemExit(1)
