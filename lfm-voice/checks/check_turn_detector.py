import os
from pathlib import Path
from time import perf_counter
import wave

import numpy as np

from lfm_voice.turnsense import TurnSense


def audio(name):
    with wave.open(str(Path(os.getenv('LFM_TEST_WAVS', '/Users/santosh.rajan/repos/duplex-eval/lfm3-voice')) / (name + '.wav'))) as wav:
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype='<i2').astype(np.float32) / 32768


if __name__ == '__main__':
    clips = ['test-question', 'test-followup', 'test-unrelated', 'test-first-recall',
             'test-hmm', 'test-umm', 'test-incomplete', 'test-filler-prefix']
    detector = TurnSense()
    print('TurnSense 1.1 int8', flush=True)
    for name in clips:
        pcm = audio(name)
        started = perf_counter()
        label, prob = detector.classify(pcm)
        print(f'{name:20} {label:11} p(complete)={prob:.3f} {(perf_counter() - started) * 1000:.0f}ms', flush=True)
