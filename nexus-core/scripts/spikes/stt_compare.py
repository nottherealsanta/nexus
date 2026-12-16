"""Throwaway: LFM ASR pass vs Core's Parakeet engine on the tier1_e2e utterances.

    cd nexus-core && .venv/bin/python scripts/spikes/stt_compare.py gen
    .venv/bin/python scripts/spikes/stt_compare.py parakeet
    cd ../lfm-voice && LFM_MODEL=audio HF_HUB_OFFLINE=1 .venv/bin/python ../nexus-core/scripts/spikes/stt_compare.py lfm
    cd ../nexus-core && .venv/bin/python scripts/spikes/stt_compare.py report
"""
import sys as _s; _s.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))
import ast, asyncio, json, re, resource, subprocess, sys, time, wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = Path("/tmp/stt_compare")
VOICES = ["Samantha", "Daniel", "Karen", "Rishi"]
KEYS = ["auth refactor", "docs pass", "wake word", "login bug", "terraform migration", "dictation cue", "Postgres", "SQLite"]


def utterances():
    tree = ast.parse((HERE / "tier1_e2e.py").read_text())
    out = []
    for node in tree.body:
        if isinstance(node, ast.Assign) and getattr(node.targets[0], "id", "") in ("CASES", "TWO_APPROVALS"):
            out += [e.elts[0].value for e in node.value.elts]
    return out


def clips():
    import voice_clips
    return [(i, v, t, voice_clips.clip(t, v)) for i, t in enumerate(utterances()) for v in VOICES]


def gen():
    print(len(clips()), "clips (cached)")


def rss(children=False):
    r = resource.getrusage(resource.RUSAGE_CHILDREN if children else resource.RUSAGE_SELF).ru_maxrss
    return r / 1e6  # macOS: bytes -> MB


def save(name, rows, mem):
    OUT.mkdir(exist_ok=True)
    (OUT / f"{name}.json").write_text(json.dumps({"rows": rows, "peak_mb": mem}))


def parakeet():
    sys.path.insert(0, str(HERE.parents[1]))
    from nexus.voice.engine import PhotonWorkerEngine
    from nexus.voice.store import ModelStore

    async def run():
        eng = PhotonWorkerEngine(ModelStore().verified_paths())
        await eng.load()
        cs = clips()
        await eng.transcribe(cs[0][3].read_bytes())
        rows = []
        for i, v, t, wav in cs:
            b = wav.read_bytes()
            s = time.perf_counter()
            text = await eng.transcribe(b)
            rows.append(dict(i=i, v=v, ref=t, hyp=text, ms=(time.perf_counter() - s) * 1000))
        await eng.close()
        return rows

    rows = asyncio.run(run())
    save("parakeet", rows, rss(True))


def lfm():
    import numpy as np
    from threading import Event
    import os
    os.environ.update(LFM_MODEL="audio", LFM_TTS="native", HF_HUB_OFFLINE="1")
    import mlx.core as mx
    from lfm_voice.server import VoiceModel
    mx.set_cache_limit(256 * 1024**2)
    eng = VoiceModel()
    user = {"role": "user", "content": [{"type": "audio"}]}
    asr = [{"role": "system", "content": "Perform ASR in English."}, user]
    cancel = Event()

    def load(p):
        with wave.open(str(p)) as w:
            return np.frombuffer(w.readframes(w.getnframes()), dtype="<i2").astype(np.float32) / 32768

    def go(a):
        return eng.stream_reply(asr, [a], cancel, lambda _: None, mode="text", max_tokens=128)[0]

    cs = clips()
    go(load(cs[0][3]))
    rows = []
    for i, v, t, wav in cs:
        a = load(wav)
        s = time.perf_counter()
        text = go(a)
        rows.append(dict(i=i, v=v, ref=t, hyp=text, ms=(time.perf_counter() - s) * 1000))
    save("lfm", rows, rss())


NUM = {"0": "zero", "1": "one", "2": "two", "3": "three", "4": "four", "5": "five"}


def norm(s):
    s = re.sub(r"[^a-z0-9 ]", " ", s.lower().replace("-", " ").replace("'", ""))
    return [NUM.get(w, w) for w in s.split()]


def wer(ref, hyp):
    r, h = norm(ref), norm(hyp)
    d = list(range(len(h) + 1))
    for i in range(1, len(r) + 1):
        p, d[0] = d[0], i
        for j in range(1, len(h) + 1):
            p, d[j] = d[j], min(d[j] + 1, d[j - 1] + 1, p + (r[i - 1] != h[j - 1]))
    return d[len(h)], len(r)


def flat(s):
    return re.sub(r"[\s\-]", "", s.lower())


def report():
    data = {n: json.loads((OUT / f"{n}.json").read_text()) for n in ("lfm", "parakeet")}
    keyhits = {n: {} for n in data}
    for n, d in data.items():
        e = w = tot = hit = 0
        for r in d["rows"]:
            a, b = wer(r["ref"], r["hyp"]); e += a; w += b
            ks = [k for k in KEYS if flat(k) in flat(r["ref"])]
            ok = {k: flat(k) in flat(r["hyp"]) for k in ks}
            keyhits[n][(r["i"], r["v"])] = ok
            tot += len(ks); hit += sum(ok.values())
        ms = sorted(r["ms"] for r in d["rows"])
        print(f"{n}: WER {100*e/w:.1f}% ({e}/{w}) names {hit}/{tot} median {ms[len(ms)//2]:.0f}ms "
              f"p90 {ms[int(len(ms)*.9)]:.0f}ms peak {d['peak_mb']:.0f}MB")
    print("\ndiffering key-word rows:")
    for a, b in zip(data["lfm"]["rows"], data["parakeet"]["rows"]):
        if keyhits["lfm"][(a["i"], a["v"])] != keyhits["parakeet"][(b["i"], b["v"])]:
            print(f"| {a['v']} | {a['ref']} | LFM: {a['hyp']} | PK: {b['hyp']} |")


if __name__ == "__main__":
    {"gen": gen, "parakeet": parakeet, "lfm": lfm, "report": report}[sys.argv[1]]()
