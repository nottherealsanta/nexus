import argparse
import json
import struct
import wave

import numpy as np
from websockets.sync.client import connect

parser = argparse.ArgumentParser()
parser.add_argument('wav')
parser.add_argument('--port', type=int, default=7861)
parser.add_argument('--expect', choices=('delegate', 'none', 'report', 'timeout', 'cancel'), default='none')
parser.add_argument('--second-wav', help='second turn used for the cancellation test')
args = parser.parse_args()


def load_audio(path):
    with wave.open(path) as wav:
        assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2
        return (np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype('<f4') / 32768).tobytes()


def send_audio(ws, turn, audio):
    ws.send(struct.pack('<I', turn) + audio)


audio = load_audio(args.wav)
second_audio = load_audio(args.second_wav) if args.second_wav else audio
address = f'127.0.0.1:{args.port}'
with connect(f'ws://{address}/voice', origin=f'http://{address}', max_size=None) as ws:
    print(ws.recv(), flush=True)
    send_audio(ws, 1, audio)
    delegated = False
    cancelled = False
    chunks = {1: 0, 2: 0}
    while True:
        message = ws.recv(timeout=180)
        if isinstance(message, bytes):
            turn, = struct.unpack_from('<I', message)
            chunks[turn] += 1
            if args.expect == 'cancel':
                assert turn != 1, 'cancelled turn emitted audio'
            continue
        event = json.loads(message)
        print(event, flush=True)
        turn = event.get('turn')
        if event['type'] == 'delegate':
            if turn == 1:
                delegated = True
                if args.expect == 'cancel':
                    send_audio(ws, 2, second_audio)
                elif args.expect != 'timeout':
                    ws.send(json.dumps({'type': 'speak', 'turn': 1, 'text': 'You have two sessions running.'}))
            else:
                ws.send(json.dumps({'type': 'speak', 'turn': turn, 'text': 'Second turn answer.'}))
        if event['type'] == 'cancelled' and turn == 1:
            cancelled = True
        if event['type'] == 'error':
            raise AssertionError(event)
        if event['type'] == 'done':
            if args.expect == 'cancel':
                assert turn == 2 and cancelled and delegated and chunks[2], (event, cancelled, chunks)
                print(f'cancelled={cancelled} first_chunks={chunks[1]} second_chunks={chunks[2]}', flush=True)
                break
            assert chunks[1]
            if args.expect in ('delegate', 'timeout'):
                assert delegated
            elif args.expect == 'none':
                assert not delegated, 'unexpected delegation'
            if args.expect == 'timeout':
                assert event['text'] == "The Manager didn't answer in time."
            elif delegated:
                assert event['text'] == 'You have two sessions running.'
            print(f'chunks={chunks[1]} delegate={delegated}', flush=True)
            break
