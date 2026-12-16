"""Probe routing and actual replies without playing audio.

Run with the dependencies from start-eval.sh, e.g. uv run --no-project ... python debug/router_probe.py
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Event
import wave

os.environ.update(LFM_MODEL='audio', LFM_TTS='native', HF_HUB_OFFLINE='1')
ROOT = Path(os.getenv('LFM_TEST_WAVS', '/Users/santosh.rajan/repos/duplex-eval/lfm3-voice'))
sys.path.insert(0, str(ROOT))

import mlx.core as mx
import numpy as np
from lfm_voice.demo_tools import TOOL_SCHEMAS, matches_request, parse_calls
from lfm_voice.server import ROUTER_SYSTEM, VoiceModel

CASES = ["How's the weather?", "What's the weather like today?", "What's the weather in Paris?",
         'Turn on the kitchen light.', 'Can you switch off the living room lights?',
         'Is the bedroom light on?', "How's your day going?"]


def load_wav(path):
    with wave.open(str(path)) as wav:
        assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype(np.float32) / 32768


def synth(text, directory, index):
    aiff, wav = directory / f'{index}.aiff', directory / f'{index}.wav'
    subprocess.run(['say', '-o', str(aiff), text], check=True)
    subprocess.run(['afconvert', '-f', 'WAVE', '-d', 'LEI16@16000', '-c', '1', str(aiff), str(wav)], check=True)
    return load_wav(wav)


def main():
    mx.set_cache_limit(256 * 1024**2)
    engine = VoiceModel()
    cancel = Event()
    user = {'role': 'user', 'content': [{'type': 'audio'}]}
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        clips = [synth(text, tmp, i) for i, text in enumerate(CASES)]
        clips.append(load_wav(ROOT / 'test-weather.wav'))
        history = [(synth('Hello there.', tmp, 'h1'), 'Hello!'),
                   (synth('How are you?', tmp, 'h2'), 'I am doing well, thanks.')]
        for label, previous in [('single', []), ('history', history)]:
            for text, audio in zip(CASES + ['test-weather.wav'], clips):
                messages = [{'role': 'system', 'content': ROUTER_SYSTEM}]
                for _, answer in previous:
                    messages.extend([user, {'role': 'assistant', 'content': answer}])
                messages.append(user)
                raw, _ = engine.stream_reply(messages, [a for a, _ in previous] + [audio], cancel, lambda _: None,
                                             mode='text', tools=TOOL_SCHEMAS, max_tokens=160)
                calls = parse_calls(raw) if '<tool_call>' in raw else []
                heard, _ = engine.stream_reply([{'role': 'system', 'content': 'Perform ASR in English.'}, user],
                                                [audio], cancel, lambda _: None, mode='text', max_tokens=128)
                matches = [matches_request(call, heard) for call in calls]
                events = []
                reply = engine.reply(audio, previous, cancel, lambda event: events.append(event) if isinstance(event, dict) and event.get('type') == 'tool' else None)
                print(json.dumps({'history': label, 'utterance': text, 'router': raw, 'calls': calls,
                                  'heard': heard, 'matches': matches, 'reply': reply, 'events': events}), flush=True)


if __name__ == '__main__':
    main()
