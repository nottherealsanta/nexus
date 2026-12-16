import argparse
import json
import struct
import wave

import numpy as np
from websockets.sync.client import connect

parser = argparse.ArgumentParser()
parser.add_argument('wav')
parser.add_argument('--port', type=int, default=7861)
parser.add_argument('--delegate', action='store_true')
args = parser.parse_args()
with wave.open(args.wav) as wav:
    assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2
    audio = np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype('<f4') / 32768
address = f'127.0.0.1:{args.port}'
with connect(f'ws://{address}/voice', origin=f'http://{address}', max_size=None) as ws:
    print(ws.recv(), flush=True)
    ws.send(struct.pack('<I', 1) + audio.tobytes())
    delegated = False
    chunks = 0
    while True:
        message = ws.recv(timeout=180)
        if isinstance(message, bytes):
            chunks += 1
            continue
        event = json.loads(message)
        print(event, flush=True)
        if event['type'] == 'delegate':
            delegated = True
            ws.send(json.dumps({'type': 'speak', 'turn': 1, 'text': 'You have two sessions running.'}))
        if event['type'] == 'error':
            raise AssertionError(event)
        if event['type'] == 'done':
            assert delegated == args.delegate and chunks
            if delegated:
                assert event['text'] == 'You have two sessions running.'
            print(f'chunks={chunks} delegate={delegated}', flush=True)
            break
