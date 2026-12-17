#!/usr/bin/env python3
"""Manager-voice text pipeline experiment (A current, B text two passes, C text one pass).

Run from lfm-voice:
  uv run --with 'ptts>=0.4.1,<1' python experiments/text_pipeline/run.py
"""

from __future__ import annotations

import argparse
import gc
import hashlib
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import threading
import time
import wave
from pathlib import Path
from threading import Event

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]  # lfm-voice
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(HERE))

import mlx.core as mx
import numpy as np
import psutil
import ptts
from mlx_vlm import load as load_vlm, stream_generate
from mlx_vlm.generate.common import generation_stream

from lfm_voice.demo_tools import parse_calls
from lfm_voice.manager_tools import (
    CONCIERGE_CHAT_SYSTEM,
    CONCIERGE_ROUTER_SYSTEM,
    CONCIERGE_TEXT_SYSTEM,
    TOOL_SCHEMAS as MANAGER_SCHEMAS,
    is_pending_reply,
    is_request_for_core,
    is_status_request,
    matches_manager_request,
    matches_status_update,
)
from lfm_voice.server import REPLY_MAX_TOKENS, SHORT_REPLY_SAMPLES, SPEECH_RATE, VoiceModel
from lfm_voice.stretch import TimeStretcher
from lfm_voice.text_pipeline import (
    TextSanitizer,
    guard_calls as product_guard_calls,
    safety_net as product_safety_net,
)

from testset import (
    CHAT_IDS,
    DELEGATE_ANSWER,
    DIGEST,
    EXISTING,
    ROUTES,
    SAMPLE_IDS,
    TEST_SET,
    WARMUP_CHAT_ID,
    WARMUP_TOOL_ID,
)

TEXT_MODELS = {
    "4bit": "LiquidAI/LFM3-1.7B-MLX-4bit",
    "8bit": "LiquidAI/LFM3-1.7B-MLX-8bit",
}
TTS_MODEL = "hf://gradium/phonon-31m-en"
TTS_MAX_CHUNK_CHARS = 400
OUT = HERE / "out"
SAMPLES = OUT / "samples"
WAVS = OUT / "wavs"
REPORT = ROOT.parent / "reports" / "manager-text-pipeline-2026-12-16.md"
DIGEST_MAX_TOKENS = 160
CHAT_MAX_TOKENS = 256
B_CHAT_SYSTEM = CONCIERGE_CHAT_SYSTEM.replace(
    "Respond with interleaved text and audio.",
    "Reply with plain text only, in a short spoken style: no markdown, no bullets or spoken lists.",
)
C_SYSTEM = """You are the Concierge, the warm, helpful voice of the Nexus Manager. Nexus is a coding-agent workspace with projects and sessions. Present as one assistant: say "Let me check", not "I'll ask the Manager", and speak the Manager's answers naturally as your own.

You have tools. Use ask_manager for anything about Nexus projects, sessions or status, any action, and live data or the web. Use ask_manager for details or actions: "open the nexus project", "open a session", "start recording", "open hugging face", "weather in Bangalore", "next Apple event". Use status_update for "what's up", "anything new", "anything need me", "what needs me" or "give me an update". For greetings, thanks, small talk, general questions and a lone hmm, do not call a tool: reply directly in plain text.

When you reply without a tool, answer briefly in a short spoken style, with no markdown or spoken lists. Handle small questions and chit-chat yourself. Answer general questions, explain topics, tell stories and converse naturally; give detail when asked and use context for follow-ups. Respond to voice requests without changing the subject. Never invent a result or claim an action happened unless the app reports it. If the target is unclear, ask one short question rather than inventing details. If you only hear a hesitation, leave room for the speaker to continue. Do not make up limitations on your ability to answer, explain or tell stories.

List of tools:"""
A2_SYSTEM = "Respond with interleaved text and audio.\n\n" + CONCIERGE_TEXT_SYSTEM


def status_block(digest: str) -> str:
    return f"\n\nRight now in Nexus:\n{digest[:600]}" if digest else ""


def load_wav(path: Path) -> np.ndarray:
    with wave.open(str(path)) as wav:
        assert wav.getframerate() == 16000 and wav.getnchannels() == 1 and wav.getsampwidth() == 2, path
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2").astype(np.float32) / 32768


def write_wav(path: Path, pcm: bytes, rate: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(rate)
        wav.writeframes(pcm)


def synth_one(item: dict) -> Path:
    WAVS.mkdir(parents=True, exist_ok=True)
    tag = hashlib.sha1(item["text"].encode()).hexdigest()[:8]
    path = WAVS / f"{item['id']}-{item['voice']}-{tag}.wav"
    if not path.exists():
        subprocess.run(
            ["say", "-v", item["voice"], "-o", str(path), "--data-format=LEI16@16000", item["text"]],
            check=True,
        )
    return path


def prepare_audio() -> dict[str, np.ndarray]:
    WAVS.mkdir(parents=True, exist_ok=True)
    audio = {}
    wav_dir = ROOT / "checks" / "wavs"
    for item in EXISTING:
        audio[item["id"]] = load_wav(wav_dir / item["wav"])
    for item in [item for item in TEST_SET if item["category"] != "existing"]:
        audio[item["id"]] = load_wav(synth_one(item))
    return audio


def route_of(calls: list) -> str:
    if not calls:
        return "local"
    name = calls[0].get("function", {}).get("name")
    return "status_update" if name == "status_update" else "ask_manager"


def decide_text(decoded: str):
    s = decoded.lstrip()
    while s:
        match = re.match(r"</?think[^>]*>", s)
        if match:
            s = s[match.end():].lstrip()
            continue
        if s.startswith("<think") or s.startswith("</think"):
            return None
        if s.startswith("<tool_call>"):
            return True
        if "<tool_call>".startswith(s):
            return None
        return False
    return None


def guard_calls(raw_calls: list, heard: str, digest: str, pending: int, audio: np.ndarray) -> list:
    """The manager guard logic from VoiceModel.reply, applied to transcript-based calls."""
    calls = raw_calls
    if calls:
        valid_status = any(matches_status_update(call, heard, digest) for call in calls)
        valid_manager = any(matches_manager_request(call, heard, digest) for call in calls)
        if is_status_request(heard) and digest and (valid_status or valid_manager):
            calls = [{"function": {"name": "status_update", "arguments": {}}}]
        elif is_status_request(heard) and not digest and any(
            (
                call.get("function", {}).get("name") == "status_update"
                and call.get("function", {}).get("arguments") == {}
            )
            or matches_manager_request(call, heard, "status")
            for call in calls
        ):
            calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
        else:
            calls = [call for call in calls if matches_manager_request(call, heard, digest)]
            if not calls and is_request_for_core(heard):
                calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
    if pending > 0 and not calls and len(audio) <= SHORT_REPLY_SAMPLES:
        if is_pending_reply(heard):
            calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
    return calls


def text_chunks(text: str):
    for sentence in re.split(r"(?<=[.!?…])\s+|\n+", text.strip()):
        sentence = sentence.strip()
        while len(sentence) > TTS_MAX_CHUNK_CHARS:
            cut = sentence.rfind(" ", 0, TTS_MAX_CHUNK_CHARS)
            cut = cut if cut > 0 else TTS_MAX_CHUNK_CHARS
            yield sentence[:cut]
            sentence = sentence[cut:].lstrip()
        if sentence:
            yield sentence


def words_in(text: str) -> int:
    return len(re.findall(r"[\w'][\w'-]*", text))


class SpeechChunker:
    """Yield the earliest complete sentence, clause >= 8 words, or a long unpunctuated run."""

    def __init__(self):
        self.buf = ""

    def feed(self, delta: str) -> list[str]:
        self.buf += delta
        out = []
        while True:
            match = re.search(r"[.!?…]+(?=\s)|\n+", self.buf)
            if match:
                chunk = self.buf[: match.end()].strip()
                self.buf = self.buf[match.end() :].lstrip()
                if chunk:
                    out.append(chunk)
                continue
            clause = None
            for delimiter in re.finditer(r"[,;:—–]", self.buf):
                if words_in(self.buf[: delimiter.end()]) >= 8:
                    clause = delimiter
                    break
            if clause is not None:
                chunk = self.buf[: clause.end()].strip()
                self.buf = self.buf[clause.end() :].lstrip()
                if chunk:
                    out.append(chunk)
                continue
            words = list(re.finditer(r"\S+", self.buf))
            if len(words) >= 16:
                cut = words[15].end()
                chunk = self.buf[:cut].strip()
                self.buf = self.buf[cut:].lstrip()
                if chunk:
                    out.append(chunk)
                continue
            break
        return out

    def flush(self) -> list[str]:
        chunk = self.buf.strip()
        self.buf = ""
        return [chunk] if chunk else []


class PeakRSS:
    def __init__(self):
        self.peak = 0
        self._stop = threading.Event()
        self._thread = None

    def start(self):
        proc = psutil.Process()
        self.peak = proc.memory_info().rss
        self._stop.clear()

        def poll():
            while not self._stop.wait(0.02):
                try:
                    self.peak = max(self.peak, proc.memory_info().rss)
                except psutil.Error:
                    pass

        self._thread = threading.Thread(target=poll, daemon=True)
        self._thread.start()

    def stop(self) -> int:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=1)
        return self.peak


class PhononSink:
    def __init__(self, t0: float, tts):
        self.t0 = t0
        self.tts = tts
        self.pcm = []
        self.tts_start = None
        self.tts_first_ms = None
        self.first_audio_ms = None

    def add(self, chunk: str) -> None:
        chunk = (chunk or "").strip()
        if not chunk or not re.search(r"[A-Za-z0-9]", chunk):
            return
        start = time.perf_counter()
        if self.tts_start is None:
            self.tts_start = start
        try:
            audio = np.clip(np.asarray(self.tts.synth(chunk), dtype=np.float32), -1.0, 1.0)
        except ValueError:
            cleaned = re.sub(r"[^\w\s.,!?'\-;:()]", "", chunk).strip()
            if not cleaned or not re.search(r"[A-Za-z0-9]", cleaned):
                return
            audio = np.clip(np.asarray(self.tts.synth(cleaned), dtype=np.float32), -1.0, 1.0)
        now = time.perf_counter()
        if self.tts_first_ms is None:
            self.tts_first_ms = (now - start) * 1000
        if self.first_audio_ms is None:
            self.first_audio_ms = (now - self.t0) * 1000
        self.pcm.append((audio * 32767).astype("<i2").tobytes())

    def bytes(self) -> bytes:
        return b"".join(self.pcm)


class ModelProxy:
    def __init__(self, model, state):
        self._model = model
        self._state = state

    def __getattr__(self, name):
        return getattr(self._model, name)

    def stream_slots(self, *args, **kwargs):
        rec = self._state.get("current_rec")
        first = True
        for item in self._model.stream_slots(*args, **kwargs):
            if first and rec is not None and rec.get("first_token") is None:
                rec["first_token"] = (time.perf_counter() - rec["start"]) * 1000
            first = False
            yield item


class Harness:
    def __init__(self):
        mx.set_cache_limit(256 * 1024**2)
        print(f"loading VoiceModel (LFM_MODEL={os.getenv('LFM_MODEL', 'text')})...", flush=True)
        self.engine = VoiceModel()
        self.orig_transcribe = self.engine.transcribe
        self.orig_stream_reply = self.engine.stream_reply
        self.orig_model = self.engine.model
        self.audio_rate = self.engine.output_rate
        self.tts = getattr(self.engine, "tts", None)
        self.tts_rate = int(self.tts.sample_rate) if self.tts is not None else None
        self.text_model = None
        self.tokenizer = None
        self.text_precision = None
        print("models loaded", flush=True)

    def load_text_model(self, precision: str):
        self.text_precision = precision
        print(f"loading {TEXT_MODELS[precision]}...", flush=True)
        self.text_model, self.tokenizer = load_vlm(TEXT_MODELS[precision])

    def unload_text_model(self):
        self.text_model = None
        self.tokenizer = None
        self.text_precision = None
        gc.collect()
        mx.clear_cache()

    def gen_llm(self, rec: dict, messages: list, tools, max_tokens: int):
        rec["start"] = time.perf_counter()
        rec["text"] = ""
        rec["first_token"] = None
        rec["full"] = None
        prompt = self.tokenizer.apply_chat_template(
            messages, tokenize=False, add_generation_prompt=True, enable_thinking=False, tools=tools
        )
        with mx.stream(generation_stream):
            for result in stream_generate(self.text_model, self.tokenizer, prompt, max_tokens=max_tokens, temperature=0):
                if rec["first_token"] is None:
                    rec["first_token"] = (time.perf_counter() - rec["start"]) * 1000
                rec["text"] += result.text
                yield result.text
        rec["full"] = (time.perf_counter() - rec["start"]) * 1000

    # -- Variant A: current VoiceModel.reply ---------------------------------
    def run_a(self, audio: np.ndarray, item: dict) -> dict:
        engine = self.engine
        t0 = time.perf_counter()
        state = {
            "delegated": [],
            "events": [],
            "pcm": [],
            "first_audio": None,
            "calls": [],
            "current_rec": None,
            "stt_ms": 0.0,
            "stt_calls": 0,
        }
        proxy = ModelProxy(self.orig_model, state)

        def timed_transcribe(a):
            start = time.perf_counter()
            out = self.orig_transcribe(a)
            state["stt_ms"] += (time.perf_counter() - start) * 1000
            state["stt_calls"] += 1
            return out

        def timed_stream_reply(messages, clips, cancelled, emit, *, mode, tools=None, transcript=None,
                               max_tokens=REPLY_MAX_TOKENS):
            start = time.perf_counter()
            rec = {"mode": mode, "has_tools": bool(tools), "start": start, "first_token": None,
                   "full": None, "first_pcm": None}
            state["calls"].append(rec)
            state["current_rec"] = rec

            def emit_timed(value):
                now = time.perf_counter()
                if isinstance(value, bytes):
                    if rec["first_pcm"] is None:
                        rec["first_pcm"] = (now - start) * 1000
                    if state["first_audio"] is None:
                        state["first_audio"] = (now - t0) * 1000
                    state["pcm"].append(value)
                emit(value)

            try:
                return self.orig_stream_reply(messages, clips, cancelled, emit_timed, mode=mode, tools=tools,
                                              transcript=transcript, max_tokens=max_tokens)
            finally:
                rec["full"] = (time.perf_counter() - start) * 1000
                state["current_rec"] = None

        def emit_all(value):
            if isinstance(value, dict):
                state["events"].append(value)

        def delegate(heard):
            state["delegated"].append(heard)
            return DELEGATE_ANSWER

        engine.transcribe = timed_transcribe
        engine.stream_reply = timed_stream_reply
        engine.model = proxy
        try:
            answer = engine.reply(audio, [], Event(), emit_all, None, delegate, DIGEST, item.get("pending", 0))
        finally:
            engine.transcribe = self.orig_transcribe
            engine.stream_reply = self.orig_stream_reply
            engine.model = self.orig_model

        if any(ev.get("type") == "tool" and ev.get("name") == "status_update" for ev in state["events"]):
            route = "status_update"
        elif state["delegated"]:
            route = "ask_manager"
        else:
            route = "local"
        calls = state["calls"]
        first_token = next((c["first_token"] for c in calls if c["first_token"] is not None), None)
        llm_full = sum(c["full"] or 0.0 for c in calls)
        speech = next((c for c in calls if c["mode"] in ("interleaved", "audio") and c["first_pcm"] is not None), None)
        return {
            "route": route,
            "answer": answer or "",
            "first_audio_ms": state["first_audio"],
            "stt_ms": state["stt_ms"] if state["stt_calls"] else None,
            "llm_first_token_ms": first_token,
            "llm_full_ms": llm_full,
            "tts_first_chunk_ms": speech["first_pcm"] if speech else None,
            "raw": [{"mode": c["mode"], "has_tools": c["has_tools"]} for c in calls],
            "delegated": state["delegated"],
            "events": state["events"],
            "pcm": b"".join(state["pcm"]),
            "rate": self.audio_rate,
        }

    # -- Variant T: the product text default (VoiceModel.reply, LFM_MODEL=text) --
    def run_t(self, audio: np.ndarray, item: dict) -> dict:
        t0 = time.perf_counter()
        state = {"events": [], "pcm": [], "first_audio": None, "delegated": []}

        def emit(value):
            now = time.perf_counter()
            if isinstance(value, bytes):
                if state["first_audio"] is None:
                    state["first_audio"] = (now - t0) * 1000
                state["pcm"].append(value)
            elif isinstance(value, dict):
                state["events"].append(value)

        def delegate(heard):
            state["delegated"].append(heard)
            return DELEGATE_ANSWER

        answer = self.engine.reply(audio, [], Event(), emit, None, delegate, DIGEST, item.get("pending", 0))
        raw = getattr(self.engine, "last_raw", None)
        if any(ev.get("type") == "tool" and ev.get("name") == "status_update" for ev in state["events"]):
            route = "status_update"
        elif state["delegated"]:
            route = "ask_manager"
        else:
            route = "local"
        return {
            "route": route,
            "answer": answer or "",
            "first_audio_ms": state["first_audio"],
            "stt_ms": None,
            "llm_first_token_ms": None,
            "llm_full_ms": None,
            "tts_first_chunk_ms": None,
            "raw": {"text": raw or answer or ""},
            "delegated": state["delegated"],
            "events": state["events"],
            "pcm": b"".join(state["pcm"]),
            "rate": self.audio_rate,
            "regenerated": bool(getattr(self.engine, "last_regenerated", False)),
        }

    # -- Variant A2: LFM3-Audio two passes with Cohere transcribed concurrently --
    def run_a2(self, audio: np.ndarray, item: dict, parallel: bool = True) -> dict:
        engine = self.engine
        t0 = time.perf_counter()
        pending = item.get("pending", 0)
        state = {"events": [], "pcm": [], "first_audio": None, "delegated": []}

        def emit(value):
            now = time.perf_counter()
            if isinstance(value, bytes):
                if state["first_audio"] is None:
                    state["first_audio"] = (now - t0) * 1000
                state["pcm"].append(value)
            elif isinstance(value, dict):
                state["events"].append(value)

        stt = {}

        def do_transcribe():
            start = time.perf_counter()
            try:
                stt["text"] = engine.transcribe(audio)
            except Exception as exc:  # noqa: BLE001
                stt["error"] = exc
            stt["ms"] = (time.perf_counter() - start) * 1000

        if parallel:
            thread = threading.Thread(target=do_transcribe, daemon=True)
            thread.start()
        else:
            do_transcribe()
            thread = None

        status = status_block(DIGEST)
        messages = [
            {"role": "system", "content": A2_SYSTEM + status},
            {"role": "user", "content": [{"type": "audio"}]},
        ]
        clips = [audio]
        tokenizer = engine.processor.tokenizer
        prompt = tokenizer.apply_chat_template(
            messages, tokenize=False, add_generation_prompt=True, enable_thinking=False, tools=MANAGER_SCHEMAS,
        )
        frames, tokens, sent = [], [], 0
        stretcher = TimeStretcher(SPEECH_RATE, engine.output_rate)
        llm_start = time.perf_counter()
        first_token = None
        decided, is_tool, allow_speech, heard, safety = False, False, False, None, None

        def maybe_decide():
            nonlocal decided, is_tool, allow_speech, heard, safety
            if decided:
                return
            decision = decide_text(tokenizer.decode(tokens, skip_special_tokens=True))
            if decision is None:
                return
            decided, is_tool = True, decision
            if thread is not None:
                thread.join()
            if "error" in stt:
                raise stt["error"]
            heard = stt.get("text", "")
            safety = product_safety_net(heard, DIGEST, pending, audio, SHORT_REPLY_SAMPLES)
            allow_speech = (not is_tool) and safety is None

        def send_audio(end, final=False):
            nonlocal sent
            if not allow_speech or not frames or (end <= sent and not final):
                return
            decoded = engine.codec.decode(mx.stack(frames, axis=-1))
            samples = np.asarray(decoded[sent * engine.samples_per_frame:end * engine.samples_per_frame])
            stretched = stretcher.process(samples, final=final)
            if len(stretched):
                emit((np.clip(stretched, -1, 1) * 32767).astype("<i2", copy=False).tobytes())
            sent = end

        cancelled = Event()
        with mx.stream(generation_stream):
            inputs = engine.processor(text=prompt, audio=clips)
            inputs.pop("attention_mask", None)
            for token, codes in engine.model.stream_slots(
                **inputs, **engine.model.audio_sampling, temperature=0, generation_mode="interleaved",
                max_tokens=CHAT_MAX_TOKENS,
            ):
                if cancelled.is_set():
                    break
                if codes is None:
                    tokens.append(token)
                    if first_token is None:
                        first_token = (time.perf_counter() - llm_start) * 1000
                    if not decided:
                        maybe_decide()
                        if decided and allow_speech and frames:
                            send_audio(len(frames) - 1)
                elif codes[0].item() != engine.model.config.audio_eos_code:
                    frames.append(codes)
                    if decided and allow_speech and len(frames) - sent >= (4 if not sent else 6):
                        send_audio(len(frames) - 1)
        if not decided:
            maybe_decide()
        if decided and allow_speech:
            send_audio(len(frames), final=True)
        llm_full = (time.perf_counter() - llm_start) * 1000
        if thread is not None:
            thread.join()
        if "error" in stt:
            raise stt["error"]
        heard = stt.get("text", "")
        raw = tokenizer.decode(tokens, skip_special_tokens=True).strip()
        san = TextSanitizer()
        clean_text = san.feed(raw, final=True).strip()
        raw_clean = re.sub(r"</?think[^>]*>", "", raw)
        raw_calls = parse_calls(raw_clean) if "<tool_call>" in raw_clean else []
        calls = product_guard_calls(
            raw_calls, heard, DIGEST, pending, audio, manager=True, short_reply_samples=SHORT_REPLY_SAMPLES,
        )
        if not calls:
            calls = product_safety_net(heard, DIGEST, pending, audio, SHORT_REPLY_SAMPLES) or []
        route = route_of(calls)
        if route == "status_update":
            answer = DIGEST[:600]
            state["events"].append({"type": "tool", "name": "status_update", "text": "Checking"})
        elif route == "ask_manager":
            answer = DELEGATE_ANSWER
            state["delegated"].append(heard)
        else:
            answer = clean_text or "I didn't catch that. Could you say it again?"
        if route != "local" or not state["pcm"]:
            tts = [
                {"role": "system", "content": "Perform TTS in American English using a female voice."},
                {"role": "user", "content": answer},
            ]
            engine.stream_reply(tts, [], cancelled, emit, mode="audio", transcript=answer,
                                max_tokens=REPLY_MAX_TOKENS)
        return {
            "route": route,
            "answer": answer,
            "first_audio_ms": state["first_audio"],
            "stt_ms": stt.get("ms"),
            "llm_first_token_ms": first_token,
            "llm_full_ms": llm_full,
            "tts_first_chunk_ms": None,
            "raw": {"pass1": raw},
            "delegated": state["delegated"],
            "events": state["events"],
            "pcm": b"".join(state["pcm"]),
            "rate": self.audio_rate,
            "parallel": parallel,
        }

    # -- Variant B: transcript -> LFM3-1.7B router -> LFM3-1.7B chat -> Phonon
    def run_b(self, audio: np.ndarray, item: dict) -> dict:
        t0 = time.perf_counter()
        start = time.perf_counter()
        heard = self.orig_transcribe(audio)
        stt_ms = (time.perf_counter() - start) * 1000
        pending = item.get("pending", 0)
        status = status_block(DIGEST)
        router_rec = {}
        for _ in self.gen_llm(
            router_rec,
            [{"role": "system", "content": CONCIERGE_ROUTER_SYSTEM + status},
             {"role": "user", "content": heard}],
            MANAGER_SCHEMAS,
            DIGEST_MAX_TOKENS,
        ):
            pass
        raw_router = router_rec["text"]
        raw_calls = parse_calls(raw_router) if "<tool_call>" in raw_router else []
        calls = guard_calls(raw_calls, heard, DIGEST, pending, audio)
        route = route_of(calls)
        llm_full = router_rec["full"] or 0.0
        raw_chat = ""
        chat_rec = {}
        if route == "local":
            for _ in self.gen_llm(
                chat_rec,
                [{"role": "system", "content": B_CHAT_SYSTEM + status},
                 {"role": "user", "content": heard}],
                None,
                CHAT_MAX_TOKENS,
            ):
                pass
            raw_chat = chat_rec["text"]
            llm_full += chat_rec["full"] or 0.0
        answer = (DIGEST[:600] if route == "status_update" else DELEGATE_ANSWER if route == "ask_manager"
                  else (raw_chat.strip() or "I didn't catch that. Could you say it again?"))
        sink = PhononSink(t0, self.tts)
        for chunk in text_chunks(answer):
            sink.add(chunk)
        return {
            "route": route,
            "answer": answer,
            "first_audio_ms": sink.first_audio_ms,
            "stt_ms": stt_ms,
            "llm_first_token_ms": router_rec["first_token"],
            "llm_full_ms": llm_full,
            "tts_first_chunk_ms": sink.tts_first_ms,
            "raw": {"router": raw_router, "chat": raw_chat},
            "delegated": [heard] if route == "ask_manager" else [],
            "events": [],
            "pcm": sink.bytes(),
            "rate": self.tts_rate,
        }

    # -- Variant C: transcript -> one LFM3-1.7B call (chat + routing + tools) -> Phonon
    def run_c(self, audio: np.ndarray, item: dict) -> dict:
        t0 = time.perf_counter()
        start = time.perf_counter()
        heard = self.orig_transcribe(audio)
        stt_ms = (time.perf_counter() - start) * 1000
        pending = item.get("pending", 0)
        status = status_block(DIGEST)
        rec = {}
        sink = PhononSink(t0, self.tts)
        deltas = self.gen_llm(
            rec,
            [{"role": "system", "content": C_SYSTEM + status},
             {"role": "user", "content": heard}],
            MANAGER_SCHEMAS,
            CHAT_MAX_TOKENS,
        )
        chunker = SpeechChunker()
        prefix = ""
        is_tool = None
        for delta in deltas:
            if is_tool is None:
                prefix += delta
                stripped = prefix.lstrip()
                if not stripped:
                    continue
                if stripped.startswith("<tool_call>"):
                    is_tool = True
                    continue
                if stripped.startswith("<") and "<tool_call>".startswith(stripped):
                    continue
                is_tool = False
                for chunk in chunker.feed(prefix):
                    sink.add(chunk)
                continue
            if is_tool:
                continue
            for chunk in chunker.feed(delta):
                sink.add(chunk)
        if is_tool is None:
            is_tool = False
            for chunk in chunker.feed(prefix):
                sink.add(chunk)
        raw = rec["text"]
        if not is_tool:
            for chunk in chunker.flush():
                sink.add(chunk)
            route = "local"
            answer = raw.strip() or "I didn't catch that. Could you say it again?"
        else:
            raw_calls = parse_calls(raw) if "<tool_call>" in raw else []
            calls = guard_calls(raw_calls, heard, DIGEST, pending, audio)
            route = route_of(calls)
            if route == "status_update":
                answer = DIGEST[:600]
            elif route == "ask_manager":
                answer = DELEGATE_ANSWER
            else:
                answer = "I didn't catch that. Could you say it again."
            for chunk in text_chunks(answer):
                sink.add(chunk)
        return {
            "route": route,
            "answer": answer,
            "first_audio_ms": sink.first_audio_ms,
            "stt_ms": stt_ms,
            "llm_first_token_ms": rec.get("first_token"),
            "llm_full_ms": rec.get("full") or 0.0,
            "tts_first_chunk_ms": sink.tts_first_ms,
            "raw": {"combined": raw},
            "delegated": [heard] if route == "ask_manager" else [],
            "events": [],
            "pcm": sink.bytes(),
            "rate": self.tts_rate,
        }


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    return ordered[min(len(ordered) - 1, int(round(p * (len(ordered) - 1))))]


def med(values: list[float]) -> float | None:
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


def fmt(value, digits=0) -> str:
    if value is None:
        return "—"
    if digits == 0:
        return f"{value:.0f}"
    return f"{value:.{digits}f}"


def cell(text: str) -> str:
    return " ".join(str(text).split()).replace("|", "\\|")


def run_variant(harness: Harness, name: str, fn, audio_by_id: dict[str, np.ndarray], peak_tracker=None):
    item_by_id = {item["id"]: item for item in TEST_SET}
    if peak_tracker is None:
        tracker = PeakRSS()
        mx.reset_peak_memory()
        tracker.start()
    else:
        tracker = peak_tracker
    cold = fn(audio_by_id[WARMUP_CHAT_ID], item_by_id[WARMUP_CHAT_ID])
    fn(audio_by_id[WARMUP_CHAT_ID], item_by_id[WARMUP_CHAT_ID])  # chat warm-up
    fn(audio_by_id[WARMUP_TOOL_ID], item_by_id[WARMUP_TOOL_ID])  # tool/router warm-up
    rows = []
    samples = {}
    for index, item in enumerate(TEST_SET):
        result = fn(audio_by_id[item["id"]], item)
        pcm = result.pop("pcm")
        if item["id"] in SAMPLE_IDS:
            samples[item["id"]] = (pcm, result["rate"])
        row = {
            "id": item["id"],
            "utterance": item.get("utterance") or item.get("text"),
            "category": item["category"],
            "pending": item.get("pending", 0),
            "expected": item["expected"],
            "correct": result["route"] == item["expected"],
            **result,
        }
        rows.append(row)
        latency = result["first_audio_ms"]
        latency_label = f"{latency:.0f}ms" if latency is not None else "no audio"
        print(
            f"[{name}] {index + 1:02d}/{len(TEST_SET)} {item['id']:<24} "
            f"want={item['expected']:<13} got={result['route']:<13} "
            f"first={latency_label}{' OK' if row['correct'] else ' MISS'}",
            flush=True,
        )
    peak_rss = tracker.stop()
    peak_mx = mx.get_peak_memory()
    for sample_id, (pcm, rate) in samples.items():
        write_wav(SAMPLES / f"{name}-{sample_id}.wav", pcm, rate)
    summary = {
        "name": name,
        "cold_first_audio_ms": cold["first_audio_ms"],
        "peak_rss_mb": peak_rss / 1e6,
        "peak_mx_mb": peak_mx / 1e6,
        "rows": rows,
    }
    return summary, samples


def build_report(results: dict, audio_info: dict) -> str:
    names = list(results.keys())
    labels = {
        "A": "A. Current LFM3-Audio",
        "B4": "B4. Two passes (4-bit)",
        "C4": "C4. One pass (4-bit)",
        "B8": "B8. Two passes (8-bit)",
        "C8": "C8. One pass (8-bit)",
    }
    lines = []
    lines.append("# Manager voice pipeline experiment — 2026-12-16")
    lines.append("")
    lines.append("Manager-voice pipelines on the same 42-utterance audio test set: A (current LFM3-Audio), "
                 "B (text two passes) and C (text one pass), with the text model compared at 4-bit and 8-bit. "
                 "This is an experiment, not a product change: harness and test set live in "
                 "`lfm-voice/experiments/text_pipeline/`.")
    lines.append("")
    lines.append("## Setup and exact commands")
    lines.append("")
    lines.append(f"- Host: {platform.platform()} ({platform.machine()}), Python {platform.python_version()}")
    models = ", ".join(f"`{model}`" for model in TEXT_MODELS.values())
    lines.append(f"- Models: `LiquidAI/LFM3-Audio-2B-MLX-4bit`, `mlx-community/cohere-transcribe-2.0-nano-8bit`, "
                 f"{models} (mlx-vlm 0.8.0), Phonon TTS `{TTS_MODEL}` q8")
    lines.append(f"- Fixed status digest: `{DIGEST}`")
    lines.append(f"- Stub `delegate` answer: `{DELEGATE_ANSWER}`")
    lines.append("- Variant A runs the real `VoiceModel.reply` in manager mode (audio router, Cohere on tool turns, "
                 "native LFM3-Audio chat/TTS). Variants B and C run Cohere STT, LFM3-1.7B via mlx-vlm with the "
                 "same manager tool schemas in the chat template's `tools=`, the same transcript guards, and "
                 "Phonon TTS. C streams text to Phonon from the first complete sentence or clause >= 8 words.")
    lines.append("")
    lines.append("From `lfm-voice` (the ptts dependency is ephemeral; `pyproject.toml`/`uv.lock` are unchanged). "
                 "`--text-models 4bit` or `8bit` restricts which text precision is run; the default runs both "
                 "alongside A:")
    lines.append("")
    lines.append("```sh")
    lines.append("# one-time model downloads (already approved)")
    for model in TEXT_MODELS.values():
        lines.append(f"HF_HUB_OFFLINE=0 uv run python -c \"from huggingface_hub import snapshot_download; "
                     f"snapshot_download('{model}')\"")
    lines.append("# rerun everything, regenerate out/ samples and this report")
    lines.append("uv run --with 'ptts>=0.4.1,<1' python experiments/text_pipeline/run.py")
    lines.append("```")
    lines.append("")
    lines.append("The harness loads VoiceModel and Phonon once, runs one cold chat turn and two warm-up turns per "
                 "variant, then measures all 42 items warm, loading/unloading the text model between precisions so "
                 "only the active text model is resident. Timing starts at the end of the WAV (after decoding) and "
                 "first audio is the first emitted PCM sample, excluding WAV headers. Peak RSS is polled process RSS; "
                 "MLX peak is `mx.get_peak_memory()` after `mx.reset_peak_memory()` at the start of each variant.")
    lines.append("")
    lines.append("## Test set and labels")
    lines.append("")
    lines.append("Expected routes are `ask_manager`, `status_update`, or `local`. The 12 recorded WAVs in "
                 "`checks/wavs/` take their labels from the existing checks: the 8 `check_concierge.py` cases "
                 "(6 delegate = `ask_manager`, `day`/`thanks` local), `status-up`/`status-needs` = `status_update` and "
                 "`status-show` = `ask_manager` from `check_status.py`, and `hmm` = `local` from "
                 "`check_misrouted_status_live.py` pending=1 and `check_manager_guard.py`. The 30 synthesized "
                 "utterances (`say --data-format=LEI16@16000`, voices Samantha en_US and Daniel en_GB) are labelled "
                 "by category: Nexus requests/web/live data and pending replies (`pending=1`) = `ask_manager`, "
                 "status phrasing = `status_update`, social chat and general questions = `local`.")
    lines.append("")
    lines.append("| ID | Utterance | Pending | Expected | Category | Label source |")
    lines.append("|---|---|---:|---|---|---|")
    for item in TEST_SET:
        lines.append(f"| {item['id']} | {cell(item.get('utterance') or item.get('text'))} | "
                     f"{item.get('pending', 0)} | {item['expected']} | {item['category']} | "
                     f"{cell(item['label_source'])} |")
    lines.append("")
    lines.append("## Routing summary")
    lines.append("")
    lines.append("| Variant | Correct | Accuracy | False actions (local→tool) | Missed (tool→local) |")
    lines.append("|---|---:|---:|---:|---:|")
    for name in names:
        rows = results[name]["rows"]
        correct = sum(r["correct"] for r in rows)
        false_actions = sum(r["expected"] == "local" and r["route"] != "local" for r in rows)
        missed = sum(r["expected"] != "local" and r["route"] == "local" for r in rows)
        lines.append(f"| {labels[name]} | {correct}/{len(rows)} | {100 * correct / len(rows):.1f}% | "
                     f"{false_actions} | {missed} |")
    lines.append("")
    lines.append("### Confusion (expected → actual route)")
    lines.append("")
    lines.append("| Variant | Expected | → ask_manager | → status_update | → local | n |")
    lines.append("|---|---|---:|---:|---:|---:|")
    for name in names:
        rows = results[name]["rows"]
        for expected in ROUTES:
            subset = [r for r in rows if r["expected"] == expected]
            counts = [sum(r["route"] == got for r in subset) for got in ROUTES]
            lines.append(f"| {name} | {expected} | {counts[0]} | {counts[1]} | {counts[2]} | {len(subset)} |")
    lines.append("")
    lines.append("## Latency, stage timings and memory")
    lines.append("")
    lines.append("Warm latencies are over all 42 measured items after one cold chat turn and two warm-up turns "
                 "(cold is the first chat turn after model load in that variant). Stage medians are over the turns "
                 "where that stage ran; `—` means not applicable.")
    lines.append("")
    lines.append("| Variant | Cold first audio (ms) | Warm first audio median (ms) | p90 (ms) | STT median (ms, n) | "
                 "LLM first token median (ms) | LLM full median (ms) | TTS first chunk median (ms) | "
                 "Peak RSS (MB) | MLX peak (MB) |")
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for name in names:
        summary = results[name]
        rows = summary["rows"]
        latencies = [r["first_audio_ms"] for r in rows]
        stt_vals = [r["stt_ms"] for r in rows if r["stt_ms"] is not None]
        stt_text = f"{fmt(med(stt_vals))} ({len(stt_vals)})" if stt_vals else "—"
        lines.append(
            f"| {name} | {fmt(summary['cold_first_audio_ms'])} | {fmt(med(latencies))} | "
            f"{fmt(percentile(latencies, 0.9))} | {stt_text} | "
            f"{fmt(med([r['llm_first_token_ms'] for r in rows]))} | "
            f"{fmt(med([r['llm_full_ms'] for r in rows]))} | "
            f"{fmt(med([r['tts_first_chunk_ms'] for r in rows]))} | "
            f"{fmt(summary['peak_rss_mb'])} | {fmt(summary['peak_mx_mb'])} |"
        )
    lines.append("")
    if any(name.endswith("8") for name in names) and any(name.endswith("4") for name in names):
        lines.append("## 4-bit vs 8-bit comparison")
        lines.append("")
        lines.append("| Pipeline | Model | Accuracy | Warm first audio median (ms) | p90 (ms) | STT median (ms) | "
                     "LLM full median (ms) | TTS first chunk median (ms) | Peak RSS (MB) | MLX peak (MB) |")
        lines.append("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|")
        for pipeline in ("B", "C"):
            for bits in ("4", "8"):
                name = f"{pipeline}{bits}"
                if name not in results:
                    continue
                summary = results[name]
                rows = summary["rows"]
                latencies = [r["first_audio_ms"] for r in rows]
                correct = sum(r["correct"] for r in rows)
                stt_vals = [r["stt_ms"] for r in rows if r["stt_ms"] is not None]
                lines.append(
                    f"| {pipeline} ({'two passes' if pipeline == 'B' else 'one pass'}) | {bits}-bit | "
                    f"{correct}/{len(rows)} ({100 * correct / len(rows):.1f}%) | {fmt(med(latencies))} | "
                    f"{fmt(percentile(latencies, 0.9))} | {fmt(med(stt_vals))} | "
                    f"{fmt(med([r['llm_full_ms'] for r in rows]))} | "
                    f"{fmt(med([r['tts_first_chunk_ms'] for r in rows]))} | "
                    f"{fmt(summary['peak_rss_mb'])} | {fmt(summary['peak_mx_mb'])} |"
                )
        lines.append("")
        lines.append("### Chat answers: 4-bit vs 8-bit")
        lines.append("")
        lines.append("| Utterance | B 4-bit | B 8-bit | C 4-bit | C 8-bit |")
        lines.append("|---|---|---|---|---|")
        row_lookup = {name: {r["id"]: r for r in results[name]["rows"]} for name in names}
        for chat_id in CHAT_IDS:
            utterance = next(r["utterance"] for r in results[names[0]]["rows"] if r["id"] == chat_id)
            cells = []
            for name in ("B4", "B8", "C4", "C8"):
                if name not in row_lookup:
                    cells.append("—")
                    continue
                row = row_lookup[name][chat_id]
                text = cell(row["answer"])
                if len(text) > 350:
                    text = text[:347] + "…"
                if row["route"] != "local":
                    text = f"[{row['route']}] {text}"
                cells.append(text or "(empty)")
            lines.append(f"| {cell(utterance)} | {cells[0]} | {cells[1]} | {cells[2]} | {cells[3]} |")
        lines.append("")
    lines.append("## Chat answers side by side")
    lines.append("")
    lines.append("The 10 social/general-question items; answers are what the variant spoke (route in brackets when it "
                 "was not `local`).")
    lines.append("")
    lines.append("| Utterance | " + " | ".join(names) + " |")
    lines.append("|---|" + "---|" * len(names))
    row_lookup = {name: {r["id"]: r for r in results[name]["rows"]} for name in names}
    for chat_id in CHAT_IDS:
        utterance = next(r["utterance"] for r in results[names[0]]["rows"] if r["id"] == chat_id)
        cells = []
        for name in names:
            row = row_lookup[name][chat_id]
            text = cell(row["answer"])
            if len(text) > 400:
                text = text[:397] + "…"
            if row["route"] != "local":
                text = f"[{row['route']}] {text}"
            cells.append(text or "(empty)")
        lines.append(f"| {cell(utterance)} | " + " | ".join(cells) + " |")
    lines.append("")
    lines.append("## Listening samples")
    lines.append("")
    lines.append("First-audio WAV outputs for 3 chat examples per variant are generated under the gitignored "
                 "`out/samples/` directory:")
    lines.append("")
    lines.append("```")
    for name in names:
        for sample_id in SAMPLE_IDS:
            lines.append(f"lfm-voice/experiments/text_pipeline/out/samples/{name}-{sample_id}.wav")
    lines.append("```")
    lines.append("")
    lines.append("## Caveats")
    lines.append("")
    lines.append("- 30 of the 42 utterances are synthetic macOS `say` voices (Samantha en_US, Daniel en_GB); the other "
                 "12 are the recorded reference WAVs. Synthetic speech may transcribe differently from human speech.")
    lines.append("- The `delegate` stub returns a fixed short answer immediately; no real Manager latency or content "
                 "variation is measured.")
    lines.append("- Single-turn utterances with no conversation history; all variants receive the same fixed status "
                 "digest and pending count per item.")
    lines.append("- Everything runs in one process. VoiceModel (LFM3-Audio + Cohere ASR) and Phonon stay resident; the "
                 "text model is loaded per precision and unloaded before the next one, so B4/C4 and B8/C8 peak "
                 "memory each include only the active text model. Production runs one model only, so absolute RSS "
                 "is higher here, but the variants are comparable.")
    lines.append("- Cold first audio is reported once per variant on the first chat turn after each variant begins; warm "
                 "medians/p90 exclude the cold turn and the two warm-up turns. The 4-bit model was already loaded "
                 "and warmed for B4 before C4 starts, so C4's cold turn is warm-inference cold, not model-load cold.")
    lines.append("- Variant C streams text to Phonon from the first complete sentence or clause >= 8 words; its TTS "
                 "synthesis runs synchronously between token chunks, pausing generation while each chunk is "
                 "synthesized. A rejected C tool call falls back to `I didn't catch that. Could you say it again?`.")
    lines.append("- Stage medians for A's LLM first token/LLM full include the native LFM3-Audio passes; A's TTS "
                 "first chunk is the first native audio chunk of its speech pass, not Phonon.")
    lines.append("- Output is shown verbatim: the 8-bit model occasionally emits a stray `</think>` marker from the "
                 "disabled-thinking template, and C occasionally emits `<tool_call>` after preamble text that was "
                 "already streamed as local speech.")
    lines.append("")
    return "\n".join(lines)


UPDATE_LABELS = {
    "A": "A. LFM3-Audio (current)",
    "A2": "A2. LFM3-Audio two-pass + parallel Cohere",
    "A2s": "A2 sequential Cohere",
    "T": "Text default (Cohere + LFM3-1.7B-4bit + Phonon Sterling)",
}


def build_update_section(results: dict) -> str:
    lines = ["<!-- 2026-12-17 update -->",
             "## 2026-12-17 update: A, A2 and the text default (fresh process per variant)", ""]
    lines.append("Each variant ran in its own fresh process containing only the models it needs: A and A2 loaded "
                 "LFM3-Audio + Cohere; the text default loaded Cohere + LFM3-1.7B-MLX-4bit + Phonon "
                 "(`hf://gradium/phonon-13.3m-en` q8, Sterling). Peak RSS was polled from process start (including "
                 "model load) and MLX peak is `mx.get_peak_memory()` since process start. The old shared-process RSS "
                 "numbers are superseded by these measurements.")
    lines.append("")
    if "A2" in results:
        rows = results["A2"]["rows"]
        lines.append(f"- A2 concurrency check: all {len(rows)}/42 items ran with Cohere and LFM3-Audio on the same "
                     f"MLX device concurrently; no crash, all produced audio ({sum(r['first_audio_ms'] is not None for r in rows)}/42).")
    if "A2" in results and "A2s" in results:
        lines.append("")
        lines.append("### A2 parallel vs sequential Cohere")
        lines.append("")
        lines.append("| A2 mode | STT median (ms) | LLM first token median (ms) | Warm first audio median (ms) | p90 (ms) | Cold first audio (ms) |")
        lines.append("|---|---:|---:|---:|---:|---:|")
        for name, label in (("A2", "Parallel (Cohere thread with pass 1)"), ("A2s", "Sequential (Cohere before pass 1)")):
            if name not in results:
                continue
            summary = results[name]
            rows = summary["rows"]
            lat = [r["first_audio_ms"] for r in rows if r["first_audio_ms"] is not None]
            lines.append(f"| {label} | {fmt(med([r['stt_ms'] for r in rows]))} | "
                         f"{fmt(med([r['llm_first_token_ms'] for r in rows]))} | {fmt(med(lat))} | "
                         f"{fmt(percentile(lat, 0.9))} | {fmt(summary['cold_first_audio_ms'])} |")
        lines.append("")
        p_rows, s_rows = results["A2"]["rows"], results["A2s"]["rows"]
        p_lat = [r["first_audio_ms"] for r in p_rows if r["first_audio_ms"] is not None]
        s_lat = [r["first_audio_ms"] for r in s_rows if r["first_audio_ms"] is not None]
        p_stt = med([r["stt_ms"] for r in p_rows])
        s_stt = med([r["stt_ms"] for r in s_rows])
        p_med, s_med = med(p_lat), med(s_lat)
        delta = s_med - p_med
        verdict = (f"Parallel saved {delta:.0f} ms warm first-audio median ({100 * delta / s_med:.0f}%)"
                   if delta > 0 else f"Parallel did not save warm first-audio time ({-delta:.0f} ms slower median)")
        lines.append(f"Parallel Cohere is safe on the same MLX device (A2: {len(p_rows)}/{len(p_rows)} items, no crash, "
                     f"all produced audio), but contention raised STT median from {s_stt:.0f} ms to {p_stt:.0f} ms "
                     f"while pass 1 first token stayed similar. {verdict}; p90 was "
                     f"{percentile(p_lat, 0.9):.0f} ms parallel vs {percentile(s_lat, 0.9):.0f} ms sequential, and cold "
                     f"first audio was {results['A2']['cold_first_audio_ms']:.0f} ms parallel vs "
                     f"{results['A2s']['cold_first_audio_ms']:.0f} ms sequential.")
        lines.append("")
    lines.append("### Routing, latency and memory (A, A2, text default)")
    lines.append("")
    lines.append("| Variant | Correct | Accuracy | False actions | Missed | Cold first audio (ms) | "
                 "Warm first audio median (ms) | p90 (ms) | Peak RSS (MB) | MLX peak (MB) |")
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for name in ("A", "A2", "T"):
        if name not in results:
            continue
        summary = results[name]
        rows = summary["rows"]
        correct = sum(r["correct"] for r in rows)
        false_actions = sum(r["expected"] == "local" and r["route"] != "local" for r in rows)
        missed = sum(r["expected"] != "local" and r["route"] == "local" for r in rows)
        lat = [r["first_audio_ms"] for r in rows if r["first_audio_ms"] is not None]
        lines.append(f"| {UPDATE_LABELS[name]} | {correct}/{len(rows)} | {100 * correct / len(rows):.1f}% | "
                     f"{false_actions} | {missed} | {fmt(summary['cold_first_audio_ms'])} | {fmt(med(lat))} | "
                     f"{fmt(percentile(lat, 0.9))} | {fmt(summary['peak_rss_mb'])} | {fmt(summary['peak_mx_mb'])} |")
    lines.append("")
    cols = [name for name in ("A", "A2", "T") if name in results]
    row_lookup = {name: {r["id"]: r for r in results[name]["rows"]} for name in cols}
    lines.append("### Chat answers (10 items)")
    lines.append("")
    lines.append("| Utterance | " + " | ".join(UPDATE_LABELS[name] for name in cols) + " |")
    lines.append("|---|" + "---|" * len(cols))
    for chat_id in CHAT_IDS:
        utterance = next(r["utterance"] for r in results[cols[0]]["rows"] if r["id"] == chat_id)
        cells = []
        for name in cols:
            row = row_lookup[name][chat_id]
            text = cell(row["answer"])
            if len(text) > 350:
                text = text[:347] + "…"
            if row["route"] != "local":
                text = f"[{row['route']}] {text}"
            cells.append(text or "(empty)")
        lines.append(f"| {cell(utterance)} | " + " | ".join(cells) + " |")
    lines.append("")
    if "T" in results:
        t_rows = [r for r in results["T"]["rows"] if r["id"] in CHAT_IDS]
        think = sum("</think" in (r["answer"] or "").lower() for r in t_rows)
        digest_fragments = ("sessions need you", "flaky test", "auth refactor", "dictation cue")
        recited = sum(any(frag in (r["answer"] or "").lower() for frag in digest_fragments) for r in t_rows)
        lines.append(f"- Text default chat answers: `</think` occurrences {think}; digest recitation {recited} of "
                     f"{len(t_rows)}.")
        affected = [r for r in results["T"]["rows"] if r.get("regenerated")]
        if affected:
            costs = ", ".join(f"{r['id']} {fmt(r['first_audio_ms'])}" for r in affected)
            vals = [r["first_audio_ms"] for r in affected if r["first_audio_ms"] is not None]
            lines.append(f"- Text chat-only regeneration ran on {len(affected)} items (first audio ms: {costs}; "
                         f"median {fmt(med(vals))} ms); these costs are included in the warm median/p90 above.")
    lines.append("")
    return "\n".join(lines)


def run_single(name: str):
    variant = "text" if name == "T" else "audio"
    os.environ["LFM_MODEL"] = variant
    tracker = PeakRSS()
    tracker.start()
    harness = Harness()
    if name == "A":
        fn = harness.run_a
    elif name == "A2":
        fn = lambda audio, item: harness.run_a2(audio, item, True)
    elif name == "A2s":
        fn = lambda audio, item: harness.run_a2(audio, item, False)
    elif name == "T":
        fn = harness.run_t
    else:
        raise SystemExit(f"unknown variant {name}")
    audio = prepare_audio()
    summary, _ = run_variant(harness, name, fn, audio, peak_tracker=tracker)
    serializable = {
        **{k: v for k, v in summary.items() if k != "rows"},
        "rows": [{k: v for k, v in row.items() if k != "pcm"} for row in summary["rows"]],
    }
    (OUT / f"results-{name}.json").write_text(json.dumps(serializable, indent=2))
    print(f"[{name}] done: cold={summary['cold_first_audio_ms']:.0f}ms "
          f"rss_peak={summary['peak_rss_mb']:.0f}MB mx_peak={summary['peak_mx_mb']:.0f}MB", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--single", help="internal: run one variant in this process")
    parser.add_argument("--variants", default="A,A2,A2s,T",
                        help="comma-separated variants to run, each in its own fresh process (default A,A2,A2s,T)")
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    SAMPLES.mkdir(parents=True, exist_ok=True)
    if args.single:
        run_single(args.single)
        return
    names = [name.strip() for name in args.variants.split(",") if name.strip()]
    for name in names:
        if name not in ("A", "A2", "A2s", "T"):
            raise SystemExit(f"unknown variant {name!r}")
    results = {}
    for name in names:
        env = {**os.environ, "LFM_MODEL": "text" if name == "T" else "audio"}
        subprocess.run([sys.executable, __file__, "--single", name], cwd=str(ROOT), env=env, check=True)
        results[name] = json.loads((OUT / f"results-{name}.json").read_text())
    (OUT / "results-new.json").write_text(json.dumps(results, indent=2))
    section = build_update_section(results)
    report = REPORT.read_text() if REPORT.exists() else "# Manager voice pipeline experiment — 2026-12-16\n"
    marker = "<!-- 2026-12-17 update -->"
    if marker in report:
        report = report.split(marker)[0].rstrip()
    REPORT.write_text(report.rstrip() + "\n\n" + section + "\n")
    print(f"wrote {OUT / 'results-new.json'} and updated {REPORT}", flush=True)


if __name__ == "__main__":
    main()
