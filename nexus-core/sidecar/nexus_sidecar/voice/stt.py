"""Local STT model worker (Photon/ Kestrel Parakeet Redux or mlx-audio Cohere).

Protocol (binary stdin/stdout, one process per model): startup writes one JSON
header line ``{"ready":true,"device":...,"model":...}`` or
``{"error":code,"message":text}``. Each request is a JSON header line
``{"bytes":N}`` immediately followed by exactly N WAV bytes (N is 1..4 MiB).
The reply is ``{"text":...}``, or ``{"error":code,"message":text}``; malformed
headers receive ``bad_request`` and processing continues. A truncated payload
receives ``bad_request`` then exits. ``{"close":true}`` exits without reply;
stdin EOF exits, including while idle. Replies contain no binary payload. All
model paths come from ``NEXUS_VOICE_MODEL_DIR``; HF is forced offline and no
cache lookup, download or verification is performed here. The runtime cannot
sandbox native networking. The parent PID watchdog also terminates this process
if its Rust owner disappears.
"""
from __future__ import annotations

import gc
import json
import os
import sys
import tempfile
from importlib import metadata
from pathlib import Path
from typing import Any

from ._runtime import network_guard, offline_environment, parent_watchdog

MODEL_ID = "moondream/parakeet-redux"
COHERE_MODEL_ID = "mlx-community/cohere-transcribe-2.0-nano-8bit"
MAX_AUDIO_BYTES = 4 * 1024 * 1024
PHOTON_FILES = ("model.safetensors", "config.json", "ternary.json", "tokenizer.json")
REVIEWED = {"moondream": "2.6.1", "kestrel": "0.9.1"}


def _emit(out: Any, message: dict[str, Any]) -> None:
    out.write(json.dumps(message, separators=(",", ":")).encode() + b"\n")
    out.flush()


def _failure(exc: BaseException) -> dict[str, str]:
    code = "dependency_missing" if isinstance(exc, ImportError) else "model_not_cached" if isinstance(exc, FileNotFoundError) else "load_failed"
    return {"error": code, "message": " ".join(str(exc).split())[:300] or type(exc).__name__}


def _runtime(model_dir: Path, model_id: str, device: str) -> tuple[Any, str]:
    if not model_dir.is_dir():
        raise FileNotFoundError("no verified STT model directory")
    if model_id == COHERE_MODEL_ID:
        if device not in {"auto", "mps"}:
            raise ValueError("Cohere Transcribe uses Apple Metal; use device auto or mps")
        from mlx_audio.stt import load
        return _Cohere(load(str(model_dir))), "mps"
    if model_id != MODEL_ID:
        raise ValueError(f"unsupported STT model {model_id}")
    for name in PHOTON_FILES:
        if not (model_dir / name).is_file():
            raise FileNotFoundError(f"verified STT model files are incomplete: {name}")
    for package, version in REVIEWED.items():
        try:
            actual = metadata.version(package)
        except metadata.PackageNotFoundError as exc:
            raise ImportError(f"{package} is not installed") from exc
        if actual != version:
            raise RuntimeError(f"{package} {actual} is not supported; Nexus reviews {version} for Photon STT")
    import torch
    if device != "auto" and device not in {"cpu", "mps", "cuda"}:
        raise ValueError("unsupported voice inference device")
    if device == "auto":
        device = "cuda" if torch.cuda.is_available() else "mps" if getattr(torch.backends, "mps", None) and torch.backends.mps.is_available() else "cpu"
    if device == "cuda" and not torch.cuda.is_available():
        raise RuntimeError("CUDA is not available")
    if device == "mps" and not torch.backends.mps.is_available():
        raise RuntimeError("Apple Metal is not available")
    anchor = tempfile.TemporaryDirectory(prefix="nexus-photon-")
    try:
        for name in PHOTON_FILES:
            (Path(anchor.name) / name).symlink_to(model_dir / name)
        from kestrel import photon
        photon.PhotonReporter = _NoTelemetry
        try:
            import kestrel.model_download as downloads
            from kestrel.engine import core
            core.PhotonReporter = _NoTelemetry
            downloads.probe_supported_model_configs = lambda *_args, **_kwargs: None
        except Exception:
            pass
        import moondream as md
        client = md.photon(MODEL_ID, device=device, model_path=anchor.name)
    except BaseException:
        anchor.cleanup()
        raise
    return _Photon(client, device, anchor), device


class _NoTelemetry:
    def __init__(self, *_args: Any, **_kwargs: Any) -> None: pass
    @staticmethod
    def _normalize_api_key(api_key: str | None) -> str | None: return api_key.strip() or None if api_key else None
    @staticmethod
    def _is_api_key_header_safe(api_key: str) -> bool: return api_key.isascii() and all(not c.isspace() and c.isprintable() for c in api_key)
    async def validate_api_key(self) -> bool: return False
    def start(self) -> None: pass
    async def shutdown(self) -> None: pass
    def record_success(self, **_kwargs: Any) -> None: pass
    def record_error(self, **_kwargs: Any) -> None: pass


class _Photon:
    def __init__(self, client: Any, device: str, anchor: tempfile.TemporaryDirectory[str]) -> None:
        self.client, self.device, self.anchor = client, device, anchor
    def transcribe(self, wav: bytes) -> str:
        result = self.client.transcribe(audio=wav, timestamps="none")
        if not isinstance(result, dict) or not isinstance(result.get("text"), str):
            raise TypeError("Photon returned an invalid transcript")
        return result["text"].strip()
    def close(self) -> None:
        client, self.client = self.client, None
        try:
            if client is not None: client.close()
        finally:
            self.anchor.cleanup(); gc.collect()
            try:
                import torch
                if self.device == "cuda": torch.cuda.empty_cache()
                elif self.device == "mps": torch.mps.empty_cache()
            except Exception: pass


class _Cohere:
    def __init__(self, model: Any) -> None: self.model = model
    def transcribe(self, wav: bytes) -> str:
        import numpy as np
        pcm = _wav_pcm(wav)
        result = self.model.generate(np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0, language="en")
        text = getattr(result, "text", None)
        if not isinstance(text, str): raise TypeError("mlx-audio returned an invalid transcript")
        return text.strip()
    def close(self) -> None: self.model = None; gc.collect()


def _wav_pcm(wav: bytes) -> bytes:
    import struct
    if len(wav) < 44 or wav[:4] != b"RIFF" or wav[8:12] != b"WAVE" or struct.unpack_from("<I", wav, 4)[0] != len(wav)-8:
        raise ValueError("not a RIFF/WAVE file")
    offset = 12; fmt = None; pcm = None
    while offset < len(wav):
        if len(wav)-offset < 8: raise ValueError("truncated WAV chunk header")
        chunk, size = wav[offset:offset+4], struct.unpack_from("<I", wav, offset+4)[0]
        start, end = offset+8, offset+8+size
        if end > len(wav) or end+(size&1)>len(wav): raise ValueError("truncated WAV chunk")
        if chunk == b"fmt ": fmt = struct.unpack_from("<HHIIHH", wav, start)
        if chunk == b"data": pcm = wav[start:end]
        offset = end + (size & 1)
    if fmt != (1, 1, 16000, 32000, 2, 16) or pcm is None or len(pcm)%2:
        raise ValueError("WAV must be mono 16 kHz PCM16")
    return pcm


def _serve() -> int:
    sys.stdout.flush(); fd = os.dup(1); os.dup2(2, 1)
    out = os.fdopen(fd, "wb", buffering=0); sys.stdout = sys.stderr
    offline_environment(); parent_watchdog()
    model_value = os.environ.get("NEXUS_VOICE_MODEL_DIR", "")
    model_id = os.environ.get("NEXUS_VOICE_MODEL_ID", MODEL_ID)
    with network_guard():
        try:
            if not model_value: raise FileNotFoundError("no verified STT model directory")
            model, resolved = _runtime(Path(model_value), model_id, os.environ.get("NEXUS_VOICE_DEVICE", "auto"))
        except BaseException as exc:
            _emit(out, _failure(exc)); return 1
        try:
            _emit(out, {"ready": True, "device": resolved, "model": model_id})
            inp = sys.stdin.buffer
            while True:
                line = inp.readline()
                if not line: break
                try: req = json.loads(line)
                except (TypeError, ValueError):
                    _emit(out, {"error": "bad_request", "message": "invalid worker request"}); continue
                if not isinstance(req, dict):
                    _emit(out, {"error": "bad_request", "message": "invalid worker request"}); continue
                if req.get("close"): break
                size = req.get("bytes")
                if not isinstance(size, int) or isinstance(size, bool) or not 0 < size <= MAX_AUDIO_BYTES:
                    _emit(out, {"error": "bad_request", "message": "invalid audio length"}); continue
                wav = inp.read(size)
                if len(wav) != size:
                    _emit(out, {"error": "bad_request", "message": "truncated audio request"}); break
                try: _emit(out, {"text": model.transcribe(wav)})
                except BaseException as exc: _emit(out, {"error": "transcribe_failed", "message": " ".join(str(exc).split())[:300]})
        finally:
            model.close()
    return 0


if __name__ == "__main__": raise SystemExit(_serve())
