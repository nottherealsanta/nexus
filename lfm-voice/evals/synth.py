"""Phonon-voice input synthesis for the voice evals.

Uses only cached Phonon voices (31m default, 13.3m default, 13.3m Sterling) plus
the small extra catalogue voice files under evals/out/voices/. The user approved
downloading Zoey, Juniper, Harper and Hadley; they are fetched into the
gitignored evals/out/voices/ if missing. Non-speech noise (cough, laugh, door,
keyboard, noise bursts, 10 dB / 0 dB SNR noise) is synthetic because no noise
recordings are present in the repository.
"""
from __future__ import annotations

import hashlib
import math
import os
import re
import wave
from pathlib import Path

import numpy as np

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
OUT = HERE / "out"
INPUTS = OUT / "inputs"
VOICES_DIR = OUT / "voices"
CHECKS_WAVS = LFM / "checks" / "wavs"
PHONON_VOICES_REV = "48cc4f312168a83651a71485b58640f09ad4bc36"
PHONON_VOICE_NAME = "Sterling"
PHONON_VOICE_ID = "6MFfc37kq0sBjBjy"
EXTRA_VOICES = {
    "Zoey": "NbpkqMVS3CJeq2j8",
    "Juniper": "NIWIOv5vTi5eRMj8",
    "Harper": "4SZHfMpw-p46Ywgs",
    "Hadley": "bXwrkHhURL1VFJdG",
}
BASE_VOICES = ("31m-default", "13m-default", "sterling")
# Catalogue voice files that are optional and live outside git.
EXTRA_VOICE_FILES = {
    "Zoey": VOICES_DIR / "Zoey.safetensors",
    "Juniper": VOICES_DIR / "Juniper.safetensors",
    "Harper": VOICES_DIR / "Harper.safetensors",
    "Hadley": VOICES_DIR / "Hadley.safetensors",
}
NOISE_NOTE = (
    "Non-speech inputs and 10 dB/0 dB SNR conditions use synthetic noise "
    "(broadband filtered noise, synthetic cough/laugh/door/keyboard bursts), "
    "not recorded noise files."
)
SAMPLE_RATE = 16000
_MODELS = {}
_VOICE_NOTES = []

# --synth libra reads pre-generated 16 kHz mono WAVs from evals/out/libra/.
SYNTH_MODE = "phonon"
LIBRA_CACHE = OUT / "libra"
LIBRA_VOICES = ("nina", "sofia", "aliya", "maya", "omar", "jon", "bob", "sam")
LIBRA_TONE_STYLES = {
    "excited": "excited",
    "sad": "sad",
    "annoyed": "serious",
    "sarcastic": "wry",
}
LIBRA_SEED = 20261218


def libra_voice_for(item_id) -> str:
    h = int(hashlib.sha256(str(item_id or "").encode()).hexdigest()[:8], 16)
    return LIBRA_VOICES[h % len(LIBRA_VOICES)]


def libra_style_for(tone: str | None) -> str | None:
    if not tone:
        return None
    return LIBRA_TONE_STYLES.get(str(tone).casefold())


def libra_spec(item: dict) -> dict:
    iid = item.get("id")
    text = item.get("transcript") or item.get("text") or ""
    tone = item.get("tone")
    style = libra_style_for(tone)
    voice = libra_voice_for(iid)
    pace = None
    key = hashlib.sha256(
        f"libra|{text}|{voice}|{style or 'neutral'}|{pace or 'normal'}".encode()
    ).hexdigest()[:24]
    return {
        "item_id": str(iid) if iid is not None else text,
        "text": text,
        "tone": tone,
        "voice": voice,
        "style": style,
        "pace": pace,
        "key": key,
        "seed": LIBRA_SEED,
    }


def libra_notes() -> list[str]:
    mapped = ", ".join(f"{k}->{v}" for k, v in sorted(LIBRA_TONE_STYLES.items()))
    return [
        f"Input speech in synth=libra mode comes from pre-generated Libra-TTS (MLX) 16 kHz mono WAVs "
        f"in evals/out/libra/ (rotating fixed voices {', '.join(LIBRA_VOICES)} by item id; neutral style, "
        f"normal pace, seed {LIBRA_SEED}; tone styles: {mapped}).",
    ]


def _ensure_voice_file(name: str, voice_id: str) -> Path | None:
    path = EXTRA_VOICE_FILES[name]
    if path.exists():
        return path
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        # Temporarily allow the network for the small approved voice files.
        import huggingface_hub
        from huggingface_hub import hf_hub_download

        old = huggingface_hub.constants.HF_HUB_OFFLINE
        huggingface_hub.constants.HF_HUB_OFFLINE = False
        try:
            src = hf_hub_download(
                "gradium/phonon-voices", f"voices/{voice_id}.safetensors", revision=PHONON_VOICES_REV
            )
        finally:
            huggingface_hub.constants.HF_HUB_OFFLINE = old
        path.write_bytes(Path(src).read_bytes())
        return path
    except Exception as exc:  # offline checkout without the extra voice files
        note = f"extra voice {name} unavailable ({type(exc).__name__})"
        if note not in _VOICE_NOTES:
            _VOICE_NOTES.append(note)
        return None


def available_voices() -> list[str]:
    names = list(BASE_VOICES)
    for name in EXTRA_VOICES:
        if EXTRA_VOICE_FILES[name].exists() or _ensure_voice_file(name, EXTRA_VOICES[name]):
            names.append(name)
    return names


def voice_notes() -> list[str]:
    return [*_VOICE_NOTES, NOISE_NOTE]


def _tts_for(voice: str):
    import ptts

    if voice == "31m-default":
        key, model_id, vname = "31m", "hf://gradium/phonon-31m-en", None
    elif voice == "13m-default":
        key, model_id, vname = "13m", "hf://gradium/phonon-13.3m-en", None
    elif voice == "sterling":
        key, model_id, vname = "13m", "hf://gradium/phonon-13.3m-en", PHONON_VOICE_NAME
        voice = "base:Sterling"
    else:
        key, model_id, vname = "13m", "hf://gradium/phonon-13.3m-en", voice
        voice = f"extra:{voice}"
    if key not in _MODELS:
        _MODELS[key] = ptts.TTS(model_id, lang="en", quant="q8")
    tts = _MODELS[key]
    if vname is None:
        return tts, None
    loaded = _MODELS.setdefault(f"{key}-voices", set())
    if f"extra:{vname}" not in loaded and f"base:{vname}" not in loaded:
        if vname == PHONON_VOICE_NAME:
            from huggingface_hub import hf_hub_download

            path = hf_hub_download(
                "gradium/phonon-voices",
                f"voices/{PHONON_VOICE_ID}.safetensors",
                revision=PHONON_VOICES_REV,
            )
        else:
            path = str(_ensure_voice_file(vname, EXTRA_VOICES[vname]))
        tts.add_voice(vname, path)
        loaded.add(f"extra:{vname}")
        loaded.add(f"base:{vname}")
    return tts, vname


def _synth_speech(voice: str, text: str) -> tuple[np.ndarray, int]:
    tts, vname = _tts_for(voice)
    audio = np.asarray(tts.synth(text, voice=vname, seed=None), dtype=np.float32)
    return audio, int(tts.sample_rate)


def _resample(x: np.ndarray, sr: int, target: int = SAMPLE_RATE) -> np.ndarray:
    if sr == target:
        return x.astype(np.float32, copy=False)
    from scipy.signal import resample_poly

    g = math.gcd(sr, target)
    y = resample_poly(x, target // g, sr // g)
    return y.astype(np.float32)


def _noise(n: int, rng: np.random.Generator) -> np.ndarray:
    x = rng.normal(0.0, 1.0, n).astype(np.float32)
    # Smooth slightly to sound more like room/cafe noise than white hiss.
    k = np.ones(9, dtype=np.float32) / 9.0
    x = np.convolve(x, k, mode="same")
    return x


def _mix_snr(speech: np.ndarray, snr_db: float, seed: int) -> np.ndarray:
    rng = np.random.default_rng(seed)
    noise = _noise(len(speech), rng)
    sp = float(np.mean(speech.astype(np.float32) ** 2)) or 1e-6
    npow = float(np.mean(noise**2)) or 1e-6
    target = sp / (10.0 ** (snr_db / 10.0))
    noise *= math.sqrt(target / npow)
    return np.clip(speech + noise, -1.0, 1.0).astype(np.float32)


def _apply_condition(x: np.ndarray, sr: int, condition: str, seed: int) -> tuple[np.ndarray, int]:
    if condition in ("fast", "slow"):
        from scipy.signal import resample_poly

        up, down = (115, 100) if condition == "fast" else (85, 100)
        x = resample_poly(x, up, down).astype(np.float32)
        # resample_poly shortens/lengthens while preserving playback rate semantics.
        sr_eff = sr
        return x, sr_eff
    if condition == "pause":
        mid = len(x) // 2
        x = np.concatenate([x[:mid], np.zeros(sr * 2, dtype=np.float32), x[mid:]])
        return x, sr
    return x, sr


def _synthetic_nonspeech(kind: str, seed: int = 1234) -> np.ndarray:
    rng = np.random.default_rng(seed)
    sr = SAMPLE_RATE
    if kind == "silence":
        return np.zeros(sr, dtype=np.float32)
    if kind == "noise_burst":
        n = int(sr * 0.7)
        x = _noise(n, rng)
        x /= max(float(np.max(np.abs(x))), 1e-6)
        env = np.ones(n, dtype=np.float32)
        env[:800] = np.linspace(0, 1, 800)
        env[-1200:] = np.linspace(1, 0, 1200)
        return np.clip(x * env * 0.5, -1, 1).astype(np.float32)
    if kind == "cough":
        n = int(sr * 0.4)
        t = np.arange(n) / sr
        x = _noise(n, rng) * np.exp(-t * 18.0)
        x += 0.3 * np.sin(2 * np.pi * 110 * t) * np.exp(-t * 25.0)
        return np.clip(0.6 * x / max(np.max(np.abs(x)), 1e-6), -1, 1).astype(np.float32)
    if kind == "laugh":
        n = int(sr * 0.75)
        t = np.arange(n) / sr
        burst = (np.sin(2 * np.pi * 4.5 * t) > 0).astype(np.float32)
        env = np.convolve(burst, np.ones(400, dtype=np.float32) / 400.0, mode="same")
        x = _noise(n, rng) * env
        return np.clip(0.4 * x / max(np.max(np.abs(x)), 1e-6), -1, 1).astype(np.float32)
    if kind == "door":
        n = int(sr * 0.35)
        t = np.arange(n) / sr
        x = 0.8 * np.sin(2 * np.pi * 75 * t) * np.exp(-t * 22.0) + 0.25 * _noise(n, rng) * np.exp(-t * 40.0)
        return np.clip(x, -1, 1).astype(np.float32)
    if kind == "keyboard":
        n = int(sr * 0.5)
        x = np.zeros(n, dtype=np.float32)
        for k in range(7):
            at = int((0.04 + k * 0.06) * sr)
            ln = int(0.012 * sr)
            if at + ln < n:
                x[at:at + ln] += _noise(ln, rng) * np.exp(-np.arange(ln) / (0.004 * sr))
        return np.clip(0.5 * x / max(np.max(np.abs(x)), 1e-6), -1, 1).astype(np.float32)
    raise ValueError(f"unknown non-speech kind {kind}")


def write_wav16(path: Path, x: np.ndarray) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    pcm = (np.clip(x, -1, 1) * 32767.0).astype("<i2").tobytes()
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SAMPLE_RATE)
        w.writeframes(pcm)


def read_wav16(path: Path) -> np.ndarray:
    with wave.open(str(path)) as w:
        assert w.getnchannels() == 1 and w.getsampwidth() == 2, path
        x = np.frombuffer(w.readframes(w.getnframes()), dtype="<i2").astype(np.float32) / 32768.0
        return _resample(x, w.getframerate())


def load_checks_wav(name: str) -> np.ndarray:
    path = CHECKS_WAVS / name
    if not path.exists():
        raise FileNotFoundError(f"recorded wav not found: {path}")
    return read_wav16(path)


def available_checks_wavs() -> list[str]:
    return sorted(p.name for p in CHECKS_WAVS.glob("*.wav")) if CHECKS_WAVS.exists() else []


def synth_item(item: dict, voice_hint: str | None = None) -> tuple[np.ndarray, Path, dict]:
    """Return (float32 16 kHz audio, cached wav path, meta) for a suite item/turn."""
    kind = (item.get("kind") or "speech").replace("-", "_")
    meta: dict = {"voice": None, "condition": item.get("condition", "clean"), "kind": kind,
                  "synthetic": False, "item_id": item.get("id")}
    if kind in ("silence", "noise_burst", "cough", "laugh", "door", "keyboard"):
        path = INPUTS / f"nonspeech__{kind}.wav"
        if not path.exists():
            write_wav16(path, _synthetic_nonspeech(kind))
        meta["synthetic"] = True
        meta["source"] = "synthetic non-speech"
        meta["input_source"] = "noise"
        return read_wav16(path), path, meta
    if SYNTH_MODE == "libra":
        spec = libra_spec(item)
        voice, text, style = libra_voice_for(item.get("id")), spec["text"], spec["style"]
        if voice_hint:
            voice = voice_hint
            key = hashlib.sha256(
                f"libra|{text}|{voice}|{style or 'neutral'}|{spec['pace'] or 'normal'}".encode()
            ).hexdigest()[:24]
        else:
            key = spec["key"]
        path = LIBRA_CACHE / f"{key}.wav"
        if not path.exists():
            raise FileNotFoundError(
                f"Libra cache entry missing for text {text!r} "
                f"(key {key}, voice {voice}, style {style}): run evals/libra_synth.py"
            )
        condition = item.get("condition", "clean")
        seed = int(hashlib.sha256(f"{voice}:{text}:{condition}".encode()).hexdigest()[:8], 16) & 0x7FFFFFFF
        x = read_wav16(path)
        x, sr = _apply_condition(x, SAMPLE_RATE, condition, seed)
        if condition in ("noise10", "noise0"):
            snr = 10.0 if condition == "noise10" else 0.0
            x = _mix_snr(x, snr, seed)
            meta["synthetic_noise"] = True
        meta.update({
            "voice": voice,
            "style": style,
            "pace": spec["pace"],
            "seed": spec["seed"],
            "tone": item.get("tone"),
            "source": f"libra/{path.name}",
            "input_source": "libra",
            "libra_key": key,
        })
        return np.asarray(x, dtype=np.float32), path, meta
    if item.get("wav"):
        name = item["wav"]
        path = CHECKED_CACHE = INPUTS / f"recorded__{Path(name).stem}.wav"
        if not path.exists():
            write_wav16(path, load_checks_wav(name))
        meta["source"] = f"checks/wavs/{name}"
        meta["input_source"] = "recorded"
        return read_wav16(path), path, meta
    text = item.get("transcript") or item.get("text") or ""
    condition = item.get("condition", "clean")
    if voice_hint:
        voice = voice_hint
    elif item.get("voice"):
        voice = item["voice"]
    else:
        voices = available_voices()
        h = int(hashlib.sha256(f"{item.get('id','')}:{text}".encode()).hexdigest()[:8], 16)
        voice = voices[h % len(voices)]
    seed = int(hashlib.sha256(f"{voice}:{text}:{condition}".encode()).hexdigest()[:8], 16) & 0x7FFFFFFF
    key = hashlib.sha256(f"v2|{voice}|{text}|{condition}".encode()).hexdigest()[:24]
    path = INPUTS / f"{voice.replace(' ', '_')}__{key}.wav"
    meta["voice"] = voice
    meta["source"] = "phonon"
    meta["input_source"] = "phonon"
    if not path.exists():
        x, sr = _synth_speech(voice, text)
        x, sr = _apply_condition(x, sr, condition, seed)
        x = _resample(x, sr)
        if condition in ("noise10", "noise0"):
            snr = 10.0 if condition == "noise10" else 0.0
            x = _mix_snr(x, snr, seed)
            meta["synthetic_noise"] = True
        write_wav16(path, x)
    x = read_wav16(path)
    if item.get("condition") == "long":
        pass
    return x, path, meta
