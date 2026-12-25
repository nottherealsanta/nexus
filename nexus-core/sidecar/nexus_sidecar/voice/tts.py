"""Local ptts TTS worker.

Protocol (binary stdin/stdout): each request is one JSON header line
``{"text":string,"voice":string}`` or the literal line ``stop``. For each
synthesized chunk, stdout receives a JSON header ``{"rate":N,"bytes":M}``
followed immediately by M bytes of mono little-endian PCM16. A request ends with
``{"done":true}``, or ``{"error":"<code>"}`` (including voice/model/dependency
failures); ``stop`` ends synthesis with ``done``. The parent may send the next
request after the terminal header. Stdin EOF exits even while idle or synthesizing;
a parent-PID watchdog covers owners that die without closing pipes. The verified
local directory is passed as ``NEXUS_TTS_MODEL_DIR``; this process never resolves
or downloads a model. HF is offline. Native libraries are not sandboxed.
"""
from __future__ import annotations

import json
import os
import re
import sys
import threading
from typing import Any

from ._runtime import offline_environment, parent_watchdog

MAX_AUDIO_SECONDS = 180
MAX_CHUNK_CHARS = 400
MAX_TEXT_CHARS = 20_000
_STOP = threading.Event()


def text_chunks(text: str):
    """One sentence at a time, each at most 400 characters."""
    if len(text) > MAX_TEXT_CHARS:
        raise ValueError("speech_text_too_long")
    for sentence in re.split(r"(?<=[.!?…])\s+|\n+", text.strip()):
        sentence = sentence.strip()
        while len(sentence) > MAX_CHUNK_CHARS:
            cut = sentence.rfind(" ", 0, MAX_CHUNK_CHARS)
            cut = cut if cut > 0 else MAX_CHUNK_CHARS
            yield sentence[:cut]
            sentence = sentence[cut:].lstrip()
        if sentence: yield sentence


def _emit(out: Any, header: dict[str, Any], payload: bytes = b"") -> None:
    out.write(json.dumps(header, separators=(",", ":")).encode() + b"\n" + payload)
    out.flush()


def _serve() -> int:
    import queue
    offline_environment(); parent_watchdog()
    out = sys.stdout.buffer; sys.stdout = sys.stderr
    requests: queue.Queue[str | None] = queue.Queue()
    def reader() -> None:
        for line in sys.stdin:
            if line.strip() == "stop": _STOP.set()
            else:
                _STOP.clear(); requests.put(line)
        requests.put(None)
    threading.Thread(target=reader, name="nexus-tts-stdin", daemon=True).start()
    tts = None
    while (line := requests.get()) is not None:
        try:
            request = json.loads(line)
            if not isinstance(request, dict) or not isinstance(request.get("text", ""), str):
                _emit(out, {"error": "speech_unavailable"}); continue
            text = request.get("text", "")
            voice = request.get("voice") or "default"
            if len(text) > MAX_TEXT_CHARS:
                _emit(out, {"error": "speech_text_too_long"}); continue
            if tts is None:
                model_dir = os.environ.get("NEXUS_TTS_MODEL_DIR", "")
                if not model_dir or not os.path.isdir(model_dir):
                    _emit(out, {"error": "speech_model_not_cached"}); continue
                try:
                    import numpy as np
                    import ptts
                except ImportError:
                    _emit(out, {"error": "speech_dependency_missing"}); continue
                try:
                    tts = ptts.TTS(model_dir, lang="en", quant="q8")
                except Exception:
                    _emit(out, {"error": "speech_model_not_cached" if os.environ.get("HF_HUB_OFFLINE") == "1" else "speech_model_unavailable"}); continue
            else:
                import numpy as np
            rate, seconds, failed = int(tts.sample_rate), 0.0, False
            for chunk in text_chunks(text):
                if _STOP.is_set(): break
                try: audio = tts.synth(chunk) if voice == "default" else tts.synth(chunk, voice=voice)
                except Exception:
                    if voice == "default": raise
                    _emit(out, {"error": "speech_voice_unavailable"}); failed = True; break
                audio = np.clip(np.asarray(audio, dtype=np.float32), -1.0, 1.0)
                seconds += len(audio) / rate
                if seconds > MAX_AUDIO_SECONDS: break
                pcm = (audio * 32767).astype("<i2").tobytes()
                _emit(out, {"rate": rate, "bytes": len(pcm)}, pcm)
            if not failed: _emit(out, {"done": True})
        except (TypeError, ValueError, json.JSONDecodeError):
            _emit(out, {"error": "speech_unavailable"})
        except Exception:
            _emit(out, {"error": "speech_unavailable"})
    return 0


if __name__ == "__main__": raise SystemExit(_serve())
