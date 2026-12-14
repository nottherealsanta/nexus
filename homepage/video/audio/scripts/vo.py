import re, sys, json
from libra_tts import LibraTTS
tts = LibraTTS()
txt = open('../SCRIPT.md').read()
lines = [re.findall(r'\| (\d+) \|.*\| "(.*)" \|$', l) for l in txt.splitlines()]
scenes = {int(m[0][0]): m[0][1] for m in lines if m}
if sys.argv[1] == 'test':
    for v in sys.argv[2:]:
        tts.save(f'vo/voice_test_{v}.wav', tts.synthesize(scenes[1], voice=v, style='cheerful', pace='fast'))
else:
    v = sys.argv[2]
    import os
    d = '.' if v == 'nina' else v
    os.makedirs(f'vo/{d}', exist_ok=True)
    only = {int(x) for x in sys.argv[3:]}
    for n, t in scenes.items():
        if only and n not in only: continue
        tts.save(f'vo/{d}/{n:02d}.wav', tts.synthesize(t, voice=v, style='cheerful', pace='fast'))
