import json
import os
from pathlib import Path
import struct
import wave

import numpy as np
from websockets.sync.client import connect

from lfm_voice.demo_tools import DemoTools, parse_calls


def send_audio(ws, turn, filename):
    with wave.open(str(Path(os.getenv('LFM_TEST_WAVS', '/Users/santosh.rajan/repos/duplex-eval/lfm3-voice')) / filename)) as audio:
        assert audio.getframerate() == 16000 and audio.getnchannels() == 1
        pcm = np.frombuffer(audio.readframes(audio.getnframes()), dtype='<i2').astype('<f4') / 32768
    ws.send(struct.pack('<I', turn) + pcm.tobytes())


def assert_parser():
    markup = '<tool_call>\n<function=set_light>\n<parameter=room>\nkitchen\n</parameter>\n<parameter=state>\n"on"\n</parameter>\n</function>\n</tool_call>'
    assert not parse_calls('This is an example: ' + markup)
    assert not parse_calls(markup.rsplit('</tool_call>', 1)[0])
    call, = parse_calls(markup)
    tools = DemoTools()
    assert tools.execute(call)['ok'] and tools.lights['kitchen'] == 'on'
    assert DemoTools().lights['kitchen'] == 'off'
    call['function']['arguments']['room'] = 'garage'
    assert not tools.execute(call)['ok'] and 'garage' not in tools.lights


def check_spoken_tools():
    address = f'127.0.0.1:{int(os.getenv("LFM_PORT", "7861"))}'
    with connect(f'ws://{address}/voice', origin=f'http://{address}') as ws:
        assert json.loads(ws.recv(timeout=10))['type'] == 'ready'
        cases = [
            ('light-on', 'set_light', 'simulated kitchen light is now on'),
            ('light-status', 'get_light_state', 'simulated kitchen light is on'),
            ('weather', 'get_demo_weather', 'fictional demo forecast'),
        ]
        for turn, (clip, name, expected) in enumerate(cases, 1):
            send_audio(ws, turn, f'test-{clip}.wav')
            chunks, tools = 0, []
            while True:
                message = ws.recv(timeout=20)
                if isinstance(message, bytes):
                    chunks += 1
                    continue
                event = json.loads(message)
                assert event['turn'] == turn and event['type'] != 'error', event
                if event['type'] == 'tool':
                    tools.append(event['name'])
                if event['type'] == 'done':
                    break
            print(f'{clip}: tools={tools}, chunks={chunks}, reply={event["text"]}', flush=True)
            assert tools == [name] and chunks and expected in event['text'].lower()
            ws.send(json.dumps({'type': 'heard', 'turn': turn}))


if __name__ == '__main__':
    assert_parser()
    check_spoken_tools()
