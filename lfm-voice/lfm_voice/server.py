import asyncio
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from contextlib import asynccontextmanager
import json
import logging
import os
from pathlib import Path
import struct
import sys
import threading
import time

os.environ.setdefault("HF_HUB_OFFLINE", "1")
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

import mlx.core as mx
import numpy as np
import ptts
import uvicorn
from fastapi import FastAPI, HTTPException, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import FileResponse
from huggingface_hub import hf_hub_download, snapshot_download
from mlx_audio.stt import load as load_stt
from mlx_vlm import load
from mlx_vlm.generate.common import generation_stream
from .demo_tools import DemoTools, TOOL_SCHEMAS, matches_request, parse_calls
from .models import (
    PHONON_MODEL_ID,
    PHONON_QUANT,
    PHONON_LANG,
    PHONON_VOICE_CATALOG_ID,
    PHONON_VOICE_CATALOG_REVISION,
    PHONON_VOICE_NAME,
    PHONON_VOICE_PATH,
    TEXT_MODEL_ID,
)
from .turnsense import TurnSense, WINDOW_SAMPLES
from .smartturn import ComboTurn, SmartTurn
from .stretch import TimeStretcher
from .manager_tools import CONCIERGE_ROUTER_SYSTEM, CONCIERGE_CHAT_SYSTEM, TOOL_SCHEMAS as MANAGER_SCHEMAS, matches_manager_request, matches_status_update, is_status_request, is_request_for_core, is_pending_reply
from .text_pipeline import PhononSpeaker, reply_text, text_chunks
from .audio2_pipeline import reply_audio2, speak_tts as audio2_speak_tts
from .interrupts import (
    ChunkLog, is_stale, late_intro, make_partial, pop_resumable, push_resumable, top_resumable,
    update_partial,
)

HERE = Path(__file__).resolve().parent
PORT = int(os.getenv('LFM_PORT', '7861'))
INPUT_RATE = 16000
MAX_SECONDS = 16
SPEECH_RATE = 1.5
SHORT_REPLY_SAMPLES = int(INPUT_RATE * 2.5)
TURN_HEADER = struct.Struct("<I")
MAX_BYTES = TURN_HEADER.size + INPUT_RATE * MAX_SECONDS * 4
BARGE_TAG = 1 << 31
BARGE_PACKET_BYTES = TURN_HEADER.size + INPUT_RATE // 50 * 2
ALLOWED_ORIGINS = {f"http://127.0.0.1:{PORT}", f"http://localhost:{PORT}"}
MODEL_IDS = {
    'audio': 'LiquidAI/LFM3-Audio-2B-MLX-4bit',
    'audio2': 'LiquidAI/LFM3-Audio-2B-MLX-4bit',
    'omni': 'LiquidAI/LFM3-Omni-2B-MLX-4bit',
}
COHERE_MODEL_ID = "mlx-community/cohere-transcribe-2.0-nano-8bit"
COHERE_REVISION = "a672c2ff33b580749bd81473b4526a1a0b021e9f"
MLX_CACHE_LIMIT_MIB = 256
# Cap on speech-producing passes (interleaved chat and TTS). The reference used 384 tokens, which cut long
# replies off at roughly 15-25 s of speech; raised to 1024 (user, 2026-12-16). Override with LFM_MAX_TOKENS.
REPLY_MAX_TOKENS = int(os.getenv('LFM_MAX_TOKENS', '1024'))
ROUTER_SYSTEM = """Respond with function calls when the user requests a demo action.

Use set_light to turn a named demo room light on or off, get_light_state to check one, and get_demo_weather for any weather request, including requests for a city or current weather. The result is fictional, not live. If the room is unclear, do not call a tool. A lone "hmm" or "um" isn't a request. For other requests, do not call a tool.

List of tools:"""
CHAT_SYSTEM = """Respond with interleaved text and audio.

You're a friendly, helpful voice assistant. Answer general questions, explain topics, tell stories and converse naturally. Give detail when asked. Use conversation context for follow-ups. If the request is unclear, ask one short question rather than inventing details. Respond to voice-style requests without changing the subject. If you only hear a hesitation, leave room for the speaker to continue. Mention simulated lights or fictional demo weather only when asked about your capabilities or when relevant to a request for real devices or live data. Do not claim an action succeeded unless the app reports a result. Do not make up limitations on your ability to answer, explain or tell stories."""
log = logging.getLogger("uvicorn.error")


class VoiceModel:
    def __init__(self):
        variant = os.getenv('LFM_MODEL', 'text')
        if variant not in MODEL_IDS and variant != 'text':
            raise ValueError('LFM_MODEL must be text, audio2, audio or omni')
        self.audio2_pipeline = variant == 'audio2'
        tts = os.getenv('LFM_TTS', 'native')
        if tts != 'native':
            raise ValueError('LFM_TTS must be native')
        self.text_pipeline = variant == 'text'
        self.short_reply_samples = SHORT_REPLY_SAMPLES
        self.last_heard = None
        self.asr = load_stt(str(snapshot_download(COHERE_MODEL_ID, revision=COHERE_REVISION)))
        if self.text_pipeline:
            self.model_id = TEXT_MODEL_ID
            self.model, self.processor = load(self.model_id)
            voice_path = hf_hub_download(
                PHONON_VOICE_CATALOG_ID, PHONON_VOICE_PATH, revision=PHONON_VOICE_CATALOG_REVISION,
            )
            self.tts = ptts.TTS(PHONON_MODEL_ID, lang=PHONON_LANG, quant=PHONON_QUANT)
            self.tts.add_voice(PHONON_VOICE_NAME, voice_path)
            self.tts_voice = PHONON_VOICE_NAME
            self.output_rate = int(self.tts.sample_rate)
            self.codec = None
            self.samples_per_frame = 0
        else:
            self.model_id = MODEL_IDS[variant]
            self.model, self.processor = load(self.model_id)
            self.codec = self.model.codec()
            self.samples_per_frame = self.codec.config.stft_frame_stack * self.codec.config.stft_hop_length
            self.output_rate = self.codec.config.sampling_rate

    def transcribe(self, audio):
        return self.asr.generate(np.asarray(audio, dtype=np.float32), language="en").text.strip()

    def reply(self, audio, history, cancelled, emit, demo=None, delegate=None, digest="", pending=0,
              interrupt=None):
        if getattr(self, 'text_pipeline', False):
            return reply_text(self, audio, history, cancelled, emit, demo, delegate, digest, pending,
                              interrupt=interrupt)
        if getattr(self, 'audio2_pipeline', False):
            return reply_audio2(self, audio, history, cancelled, emit, demo, delegate, digest, pending,
                                interrupt=interrupt)
        manager = delegate is not None
        status = f"\n\nRight now in Nexus:\n{digest[:600]}" if manager and digest else ""
        messages = [{"role": "system", "content": (CONCIERGE_ROUTER_SYSTEM + status) if manager else ROUTER_SYSTEM}]
        user = {"role": "user", "content": [{"type": "audio"}]}
        for _, answer, *_ in history:
            messages.append(user)
            if answer is not None:
                messages.append({"role": "assistant", "content": answer})
        messages.append(user)
        clips = [entry[0] for entry in history] + [audio]
        text, _ = self.stream_reply(messages, clips, cancelled, emit, mode="text", tools=MANAGER_SCHEMAS if manager else TOOL_SCHEMAS, max_tokens=160)
        if cancelled.is_set():
            return None

        calls = parse_calls(text) if "<tool_call>" in text else []
        heard = None
        if calls:
            # Check the current utterance, not model guesses or a request from earlier in chat.
            heard = self.transcribe(audio)
            if cancelled.is_set():
                return None
            if manager:
                valid_status = any(matches_status_update(call, heard, digest) for call in calls)
                valid_manager = any(matches_manager_request(call, heard, digest) for call in calls)
                if is_status_request(heard) and digest and (valid_status or valid_manager):
                    calls = [{"function": {"name": "status_update", "arguments": {}}}]
                elif is_status_request(heard) and not digest and any(
                        (call.get("function", {}).get("name") == "status_update"
                         and call.get("function", {}).get("arguments") == {})
                        or matches_manager_request(call, heard, "status") for call in calls):
                    calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
                else:
                    calls = [call for call in calls if matches_manager_request(call, heard, digest)]
                    if not calls and is_request_for_core(heard):
                        # The router mislabelled a real request (e.g. as status_update); Core still decides what to do.
                        calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
            else:
                calls = [call for call in calls if matches_request(call, heard)]
        if manager and pending > 0 and not calls and len(audio) <= SHORT_REPLY_SAMPLES:
            # A short bare reply ("yes", "option one") to something Core announced is an answer, not chat.
            if heard is None:
                heard = self.transcribe(audio)
                if cancelled.is_set():
                    return None
            if is_pending_reply(heard):
                calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
        if calls and manager and calls[0]["function"]["name"] == "status_update":
            emit({"type": "tool", "name": "status_update", "text": "Checking"})
            text = digest[:600]
        elif calls and manager:
            text = delegate(heard)
            if cancelled.is_set():
                return None
        elif calls:
            demo = demo if demo is not None else DemoTools()
            results = []
            for call in calls:
                if cancelled.is_set():
                    return None
                result = demo.execute(call)
                results.append(result)
                emit({"type": "tool", "name": call["function"]["name"], "text": result["summary"]})
            # Speak the validated outcome rather than letting the model invent a confirmation.
            text = " ".join(result["summary"] for result in results)
        else:
            chat_system = CONCIERGE_CHAT_SYSTEM + status if manager else CHAT_SYSTEM
            messages[0]["content"] = chat_system
            text, spoken = self.stream_reply(messages, clips, cancelled, emit, mode='interleaved')
            if spoken:
                return text
            text = text or "I didn't catch that. Could you say it again?"

        if not cancelled.is_set():
            tts = [
                {"role": "system", "content": "Perform TTS in American English using a female voice."},
                {"role": "user", "content": text},
            ]
            _, spoken = self.stream_reply(tts, [], cancelled, emit, mode="audio", transcript=text)
            if not spoken and not cancelled.is_set():
                raise ValueError("No speech was generated")
        return None if cancelled.is_set() else text

    def stream_reply(self, messages, clips, cancelled, emit, *, mode, tools=None, transcript=None, max_tokens=REPLY_MAX_TOKENS):
        tokenizer = self.processor.tokenizer
        prompt = tokenizer.apply_chat_template(
            messages, tokenize=False, add_generation_prompt=True, enable_thinking=False, tools=tools,
        )
        frames, tokens = [], []
        sent = 0
        stretcher = TimeStretcher(SPEECH_RATE, self.output_rate)

        def send_audio(end, final=False):
            nonlocal sent
            if not frames or (end <= sent and not final) or cancelled.is_set():
                return
            # Keep one codec frame of lookahead for inverse-STFT overlap at chunk joins.
            decoded = self.codec.decode(mx.stack(frames, axis=-1))
            samples = np.asarray(decoded[sent * self.samples_per_frame:end * self.samples_per_frame])
            stretched = stretcher.process(samples, final=final)
            if len(stretched):
                pcm = (np.clip(stretched, -1, 1) * 32767).astype("<i2", copy=False)
                emit(pcm.tobytes())
            sent = end
            emit({"type": "text", "text": transcript or tokenizer.decode(tokens, skip_special_tokens=True)})

        with mx.stream(generation_stream):
            inputs = self.processor(text=prompt, audio=clips)
            inputs.pop("attention_mask", None)
            for token, codes in self.model.stream_slots(
                **inputs, **self.model.audio_sampling, temperature=0, generation_mode=mode, max_tokens=max_tokens,
            ):
                if cancelled.is_set():
                    return "", False
                if codes is None:
                    tokens.append(token)
                elif codes[0].item() != self.model.config.audio_eos_code:
                    frames.append(codes)
                    if len(frames) - sent >= (4 if not sent else 6):
                        send_audio(len(frames) - 1)
            if cancelled.is_set():
                return "", False
            send_audio(len(frames), final=True)
        return tokenizer.decode(tokens, skip_special_tokens=True).strip(), bool(frames)


class BargeGate:
    """Minimum voiced-audio gate (Silero VAD) before a Trelis barge cuts the voice."""

    def __init__(self, prob_fn, need_ms: float = 250.0):
        self.prob_fn = prob_fn
        self.need_ms = need_ms
        self.reset()

    def reset(self):
        self._buffer = np.zeros(0, dtype=np.float32)
        self.voiced_ms = 0.0
        reset = getattr(self.prob_fn, "reset", None)
        if reset is not None:
            reset()

    def feed(self, pcm16: bytes) -> float:
        x = np.frombuffer(pcm16, dtype="<i2").astype(np.float32) / 32768.0
        self._buffer = np.concatenate([self._buffer, x])
        while len(self._buffer) >= 512:
            frame, self._buffer = self._buffer[:512], self._buffer[512:]
            try:
                prob = float(self.prob_fn(frame))
            except Exception:
                prob = 0.0
            if prob >= 0.5:
                self.voiced_ms += 32.0
        return self.voiced_ms


@asynccontextmanager
async def lifespan(app):
    mx.set_cache_limit(MLX_CACHE_LIMIT_MIB * 1024 ** 2)
    turn = os.getenv("LFM_TURN", "combo")
    if turn == "turnsense":
        detector_cls, turn_name, turn_threshold = TurnSense, "TurnSense", 0.60
    elif turn == "smartturn":
        detector_cls = SmartTurn
        turn_name = f"SmartTurn ({os.getenv('LFM_SMARTTURN_VARIANT', 'int8')})"
        turn_threshold = float(os.getenv("LFM_SMARTTURN_THRESHOLD", "0.5"))
    elif turn == "combo":
        detector_cls = ComboTurn
        turn_name = (
            f"Combo ({os.getenv('LFM_COMBO_RULE', 'or-late')}, "
            f"{os.getenv('LFM_COMBO_LATE_MS', '1200')} ms, "
            f"Smart fp32 >= {os.getenv('LFM_COMBO_SMART_THRESHOLD', '0.9')})"
        )
        turn_threshold = 0.5
    else:
        raise ValueError(f"unknown LFM_TURN {turn!r}; expected turnsense, smartturn or combo")
    with ThreadPoolExecutor(max_workers=1) as executor, ThreadPoolExecutor(max_workers=1) as detector_executor:
        loop = asyncio.get_running_loop()

        async def load_detector():
            nonlocal turn_name, turn_threshold
            try:
                return await loop.run_in_executor(detector_executor, detector_cls)
            except Exception:
                if turn != "combo":
                    raise
                log.warning("Combo turn model unavailable; falling back to TurnSense", exc_info=True)
                turn_name, turn_threshold = "TurnSense (fallback)", 0.60
                return await loop.run_in_executor(detector_executor, TurnSense)

        app.state.voice, app.state.detector = await asyncio.gather(
            loop.run_in_executor(executor, VoiceModel),
            load_detector(),
        )
        app.state.executor = executor
        app.state.detector_executor = detector_executor
        app.state.detector_lock = asyncio.Lock()
        app.state.turn_threshold = turn_threshold
        app.state.barge_factory = None
        app.state.barge_vad_factory = None
        app.state.barge_kind = os.getenv('LFM_BARGE', 'trelis')
        gate_on = os.getenv('LFM_BARGE_GATE', 'on').lower() not in ('off', '0', 'false', 'no')
        if app.state.barge_kind in ('trelis', 'bcdet'):
            from .barge_detector import load_vad_fn

            if app.state.barge_kind == 'trelis':
                from .trelis import load_trelis
                app.state.barge_factory = await loop.run_in_executor(detector_executor, load_trelis)
            else:
                from .bcdet import load_bcdet
                app.state.barge_factory = await loop.run_in_executor(detector_executor, load_bcdet)
            if gate_on:
                app.state.barge_vad_factory = load_vad_fn
        log.info("%s and %s loaded (MLX cache limit: %d MiB)", app.state.voice.model_id, turn_name, MLX_CACHE_LIMIT_MIB)
        yield


app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)


@app.post("/turn-check")
async def turn_check(request: Request):
    if request.headers.get("origin") not in ALLOWED_ORIGINS:
        raise HTTPException(403)
    if request.headers.get("content-type") != "application/octet-stream":
        raise HTTPException(415)
    data = bytearray()
    async for chunk in request.stream():
        if len(data) + len(chunk) > WINDOW_SAMPLES * 4:
            raise HTTPException(413)
        data.extend(chunk)
    if len(data) % 4 or len(data) < 6400:
        raise HTTPException(422, "Expected 16 kHz mono float32 audio")
    audio = np.frombuffer(data, dtype="<f4")
    if not np.isfinite(audio).all():
        raise HTTPException(422, "Invalid audio")
    if app.state.detector_lock.locked():
        raise HTTPException(503, "Detector is busy")
    trailing_ms = request.query_params.get("trailing_ms")
    try:
        trailing_ms = max(0, int(trailing_ms)) if trailing_ms is not None else None
    except ValueError:
        raise HTTPException(422, "trailing_ms must be a non-negative integer")
    detector = app.state.detector
    if isinstance(detector, ComboTurn):
        classify = lambda audio: detector.classify(audio, trailing_ms=trailing_ms)
    else:
        classify = detector.classify
    async with app.state.detector_lock:
        label, score = await asyncio.get_running_loop().run_in_executor(
            app.state.detector_executor, classify, np.clip(audio, -1, 1),
        )
    return {"finished": label == "complete" and score >= app.state.turn_threshold}


@app.websocket("/voice")
async def voice(ws: WebSocket):
    if ws.headers.get("origin") not in ALLOWED_ORIGINS:
        await ws.close(code=1008)
        return
    await ws.accept()
    engine = app.state.voice
    demo = DemoTools()
    loop = asyncio.get_running_loop()
    factory = app.state.barge_factory
    detector = await loop.run_in_executor(app.state.detector_executor, factory) if factory else None
    if detector is not None:
        # Barge needs speech + classifier approval: no early-VAD reflex cut and a strict enough
        # threshold that short backchannels (right/okay/mm-hm) do not cut the voice.
        default_threshold = "0.7" if getattr(app.state, "barge_kind", "trelis") == "bcdet" else "0.68"
        detector.threshold = float(os.getenv("LFM_BARGE_THRESHOLD", default_threshold))
        if hasattr(detector, "reflex_window_ms"):
            detector.reflex_window_ms = float(os.getenv("LFM_BARGE_REFLEX_MS", "0"))
        if hasattr(detector, "set_output_rate"):
            detector.set_output_rate(engine.output_rate)
    barge_gate = None
    if detector is not None and getattr(app.state, "barge_vad_factory", None) is not None:
        try:
            prob_fn = await loop.run_in_executor(app.state.detector_executor, app.state.barge_vad_factory)
            barge_gate = BargeGate(prob_fn)
        except Exception:
            log.exception("Could not load the barge voice gate; using Trelis alone")
    await ws.send_json({"type": "ready", "rate": engine.output_rate, "trelis": detector is not None})
    opening_turn_id = None
    opening = None
    recent = deque(maxlen=3)
    turn = None
    turn_id = 0
    barge_turn = None
    barge_first_at = None
    audio_turn = None
    awaiting_playback = None
    manager_answer = None
    digest = ""
    pending = 0
    resumable: list[dict] = []
    resume_pending = False
    pending_interruption = None
    cut_meta: dict[int, dict] = {}
    current_meta = None
    pop_on_heard: set[int] = set()
    delegate_requests: dict[int, str] = {}
    unanswered_delegates: set[int] = set()
    late_queue: list[dict] = []
    late_active = None
    late_task = None
    pending_barge_event = [None]

    def store_cut_partial(meta):
        nonlocal pending_interruption, opening
        if not meta or meta.get("stored_partial"):
            return
        reply_kind = meta.get("kind") or "chat"
        if reply_kind not in ("chat", "manager", "resume"):
            meta["stored_partial"] = True
            return
        chunk_log = meta.get("log")
        if chunk_log is None or not chunk_log.chunks:
            return
        tid = meta["turn_id"]
        now = time.monotonic()
        split = chunk_log.split(None, started_at=meta.get("first_audio_at"), now=now)
        partial = make_partial(split, kind="chat", reply_kind=reply_kind,
                               longform=bool(meta.get("longform")), created_at=now, turn_id=tid)
        partial["_stored"] = True
        meta["stored_partial"] = True
        meta["partial"] = partial
        cut_meta[tid] = {"meta": meta, "partial": partial}
        push_resumable(resumable, partial)
        pending_interruption = partial
        if split.estimated:
            log.info("turn %s: playback cut without played_ms; estimated played_ms=%.0f", tid, split.played_ms)
        audio, heard = meta.get("audio"), meta.get("heard")
        if tid == opening_turn_id and opening is not None and opening[1] is None:
            opening = (audio, partial, heard)
        else:
            recent.append((audio, partial, heard))

    async def stop_turn():
        nonlocal turn, awaiting_playback, audio_turn, current_meta, pending_barge_event, barge_first_at
        meta = current_meta
        playing = meta is not None and (
            awaiting_playback is not None or audio_turn is not None
            or (turn is not None and not turn.done()))
        if turn is not None:
            turn.cancel()
            await asyncio.gather(turn, return_exceptions=True)
            turn = None
        if detector is not None:
            detector.playback_stopped()
        if barge_gate is not None:
            barge_gate.reset()
        pending_barge_event[0] = None
        barge_first_at = None
        audio_turn = None
        awaiting_playback = None
        current_meta = None
        if playing:
            store_cut_partial(meta)

    def check_barge(pcm, new_reply):
        if not detector.playing:
            detector.playback_started(new_reply=new_reply)
            if barge_gate is not None:
                barge_gate.reset()
            pending_barge_event[0] = None
        if barge_gate is not None:
            barge_gate.feed(pcm)
        for event in detector.feed(pcm):
            if event.kind == 'barge':
                if barge_gate is not None and barge_gate.voiced_ms < barge_gate.need_ms:
                    pending_barge_event[0] = event
                else:
                    return event
        if pending_barge_event[0] is not None and (
                barge_gate is None or barge_gate.voiced_ms >= barge_gate.need_ms):
            event = pending_barge_event[0]
            pending_barge_event[0] = None
            return event
        return None

    async def apply_result(res, tid, interrupt_ctx=None):
        nonlocal resume_pending
        action = res.get("stack_action", "none")
        kind = res.get("kind")
        if action == "clear":
            resumable.clear()
        elif action == "pop":
            if kind in ("side_question", "resume"):
                pop_on_heard.add(tid)
            else:
                pop_resumable(resumable)
        if "resume_pending" in res:
            resume_pending = bool(res.get("resume_pending"))
        if res.get("forget_pending"):
            pending_any = bool(unanswered_delegates) or bool(delegate_requests) or bool(late_queue)
            if pending_any:
                await ws.send_json({"type": "forget_pending"})
                unanswered_delegates.clear()
                delegate_requests.clear()
                late_queue.clear()
        if interrupt_ctx is not None and interrupt_ctx.get("partial") is not None:
            partial = interrupt_ctx["partial"]
            if not interrupt_ctx.get("speaking") and kind is None and partial in resumable:
                partial["turns_since"] = partial.get("turns_since", 0) + 1

    async def speak(audio, current_id, previous, current_digest, current_pending, interrupt_ctx):
        nonlocal awaiting_playback, audio_turn, manager_answer, current_meta
        cancelled = threading.Event()
        output = asyncio.Queue()
        manager_answer = loop.create_future()
        answer_future = manager_answer
        chunk_log = ChunkLog(engine.output_rate)
        meta = {
            "turn_id": current_id, "audio": audio, "heard": None, "log": chunk_log,
            "answer": None, "kind": "chat", "longform": False,
            "first_audio_at": None, "skip_history": False, "stored_partial": False,
        }
        current_meta = meta

        async def wait_manager(heard):
            delegate_requests[current_id] = heard
            unanswered_delegates.add(current_id)
            await ws.send_json({"type": "delegate", "turn": current_id, "heard": heard})
            await ws.send_json({"type": "tool", "name": "ask_manager", "text": "Asking the Manager", "turn": current_id})
            try:
                return await asyncio.wait_for(answer_future, float(os.getenv('LFM_DELEGATE_TIMEOUT', '90')))
            except asyncio.TimeoutError:
                unanswered_delegates.discard(current_id)
                return "The Manager didn't answer in time."

        def delegate(heard):
            future = asyncio.run_coroutine_threadsafe(wait_manager(heard), loop)
            from concurrent.futures import CancelledError, TimeoutError
            while not cancelled.is_set():
                try:
                    return future.result(timeout=0.1)
                except TimeoutError:
                    continue
                except CancelledError:
                    return ""
            future.cancel()
            return ""
        header = TURN_HEADER.pack(current_id)
        result_meta = {}

        def run():
            if cancelled.is_set():
                return
            def emit(value):
                if not cancelled.is_set():
                    loop.call_soon_threadsafe(output.put_nowait, value)
            try:
                engine.current_chunk_log = chunk_log
                answer = engine.reply(audio, previous, cancelled, emit, demo,
                                      delegate if os.getenv('LFM_TOOLS', 'demo') == 'manager' else None,
                                      current_digest, current_pending, interrupt=interrupt_ctx)
                result = dict(getattr(engine, 'last_result', {}) or {})
                result_meta["heard"] = (engine.last_heard if (getattr(engine, "text_pipeline", False)
                                                            or getattr(engine, "audio2_pipeline", False)) else None)
                result_meta["result"] = result
                meta["heard"] = result_meta["heard"]
                if answer is not None:
                    meta["answer"] = answer
                meta["kind"] = result.get("kind_of_reply", "chat")
                meta["longform"] = bool(result.get("longform"))
                meta["skip_history"] = bool(result.get("skip_history"))
                emit({"type": "done", "text": answer})
            except Exception:
                log.exception("Live voice generation failed")
                emit({"type": "error", "text": "Could not generate speech. Try a short message."})

        worker = loop.run_in_executor(app.state.executor, run)
        try:
            while True:
                item = await output.get()
                if isinstance(item, bytes):
                    if meta["first_audio_at"] is None:
                        meta["first_audio_at"] = time.monotonic()
                        if detector is not None and hasattr(detector, "bot_start"):
                            detector.bot_start(meta["first_audio_at"])
                    if detector is not None and hasattr(detector, "bot_audio"):
                        detector.bot_audio(item)
                    audio_turn = current_id
                    await ws.send_bytes(header + item)
                    continue
                if item["type"] == "done" and item["text"] is not None:
                    meta["answer"] = item["text"]
                if item["type"] == "done":
                    await apply_result(result_meta.get("result") or {}, current_id, interrupt_ctx)
                    if item["text"] is not None and item["text"].strip():
                        # Generation can finish well before the user hears the whole reply.
                        awaiting_playback = (current_id, audio, item["text"], result_meta.get("heard"), meta)
                await ws.send_json({**item, "turn": current_id})
                if item["type"] in ("done", "error"):
                    if item["type"] == "done" and (item["text"] is None or not item["text"].strip()):
                        await try_deliver_late()
                    return
        except (WebSocketDisconnect, OSError):
            return
        finally:
            cancelled.set()
            if not answer_future.done():
                answer_future.cancel()
            worker.cancel()

    async def deliver_late(entry):
        n = entry["turn"]
        cancelled = threading.Event()
        output = asyncio.Queue()
        chunk_log = ChunkLog(engine.output_rate)
        full_text = (late_intro(entry["request"]) + (entry["text"] or "").strip()).strip()
        meta = {
            "turn_id": n, "audio": "", "heard": entry["request"], "log": chunk_log,
            "answer": full_text, "kind": "manager", "longform": False,
            "first_audio_at": None, "skip_history": False, "stored_partial": False,
        }
        header = TURN_HEADER.pack(n)

        def emit(value):
            if not cancelled.is_set():
                loop.call_soon_threadsafe(output.put_nowait, value)

        def run():
            if cancelled.is_set():
                return
            if getattr(engine, "text_pipeline", False):
                speaker = PhononSpeaker(engine.tts, getattr(engine, "tts_voice", None), engine.output_rate,
                                        cancelled, emit, log=chunk_log)
                for chunk in text_chunks(full_text):
                    if cancelled.is_set():
                        return
                    speaker.say(chunk)
            else:
                engine.current_chunk_log = chunk_log
                audio2_speak_tts(engine, full_text, cancelled, emit)
            emit({"type": "done", "text": full_text})

        worker = loop.run_in_executor(app.state.executor, run)
        if late_active is not None:
            late_active["meta"] = meta
            late_active["cancelled"] = cancelled
            late_active["task"] = asyncio.current_task()
        try:
            await ws.send_json({"type": "late", "turn": n})
            while True:
                item = await output.get()
                if isinstance(item, bytes):
                    if meta["first_audio_at"] is None:
                        meta["first_audio_at"] = time.monotonic()
                        if detector is not None and hasattr(detector, "bot_start"):
                            detector.bot_start(meta["first_audio_at"])
                    if detector is not None and hasattr(detector, "bot_audio"):
                        detector.bot_audio(item)
                    await ws.send_bytes(header + item)
                    continue
                await ws.send_json({**item, "turn": n})
                if item["type"] in ("done", "error"):
                    return
        except (WebSocketDisconnect, OSError, asyncio.CancelledError):
            return
        finally:
            cancelled.set()
            worker.cancel()

    async def try_deliver_late():
        nonlocal late_active, late_task
        if late_active is not None or not late_queue:
            return
        if not ((turn is None or turn.done()) and awaiting_playback is None and audio_turn is None):
            return
        entry = late_queue.pop(0)
        entry["attempts"] = entry.get("attempts", 0) + 1
        late_active = {"turn": entry["turn"], "entry": entry, "meta": None, "cancelled": None, "task": None}
        late_task = asyncio.create_task(deliver_late(entry))

    def stop_late():
        nonlocal late_active, late_task
        if late_active is not None:
            ev = late_active.get("cancelled")
            if ev is not None:
                ev.set()
            task = late_active.get("task")
            if task is not None and not task.done():
                task.cancel()
        late_active = None
        late_task = None

    async def handle_late_heard():
        nonlocal late_active, late_task
        entry = late_active["entry"]
        full_text = (late_intro(entry["request"]) + (entry["text"] or "").strip()).strip()
        recent.append(("", full_text, entry["request"]))
        late_active = None
        late_task = None
        if detector is not None:
            detector.playback_stopped()
        await try_deliver_late()

    async def handle_late_cut(command, tid):
        nonlocal late_active, late_task, pending_interruption
        entry = late_active["entry"]
        meta = late_active.get("meta") or {}
        ev = late_active.get("cancelled")
        if ev is not None:
            ev.set()
        task = late_active.get("task")
        if task is not None and not task.done():
            task.cancel()
        late_active = None
        late_task = None
        chunk_log = meta.get("log")
        if chunk_log is not None and chunk_log.chunks:
            played = command.get("played_ms")
            if not isinstance(played, (int, float)) or isinstance(played, bool):
                played = None
                log.info("late turn %s: playback_stopped without played_ms; estimating", tid)
            split = chunk_log.split(played, started_at=meta.get("first_audio_at"), now=time.monotonic())
            partial = make_partial(split, kind="chat", reply_kind="manager", created_at=time.monotonic(), turn_id=tid)
            partial["_stored"] = True
            push_resumable(resumable, partial)
            pending_interruption = partial
            recent.append(("", partial, entry["request"]))

    try:
        while True:
            message = await ws.receive()
            if message["type"] == "websocket.disconnect":
                return
            if (control := message.get("text")) is not None:
                try:
                    command = json.loads(control)
                except ValueError:
                    continue
                if not isinstance(command, dict):
                    continue
                ctype = command.get("type")
                if ctype == "status" and isinstance(command.get("text"), str):
                    digest = command["text"][:600]
                    count = command.get("pending", 0)
                    pending = count if isinstance(count, int) and not isinstance(count, bool) and count > 0 else 0
                    continue
                if ctype == "playback_stopped":
                    tid = command.get("turn")
                    if detector is not None:
                        detector.playback_stopped()
                    if barge_gate is not None:
                        barge_gate.reset()
                    pending_barge_event[0] = None
                    if late_active is not None and tid == late_active["turn"]:
                        await handle_late_cut(command, tid)
                    elif tid in cut_meta:
                        entry = cut_meta[tid]
                        chunk_log = entry["meta"].get("log")
                        played = command.get("played_ms")
                        if chunk_log is not None and isinstance(played, (int, float)) and not isinstance(played, bool):
                            split = chunk_log.split(float(played))
                            update_partial(entry["partial"], split)
                            cut_meta.pop(tid, None)
                        else:
                            log.info("turn %s: playback_stopped without played_ms; estimated played_ms=%.0f",
                                     tid, entry["partial"].get("played_ms", 0))
                    continue
                if ctype == "late_declined":
                    tid = command.get("turn")
                    if late_active is not None and tid == late_active["turn"]:
                        entry = late_active["entry"]
                        ev = late_active.get("cancelled")
                        if ev is not None:
                            ev.set()
                        task = late_active.get("task")
                        if task is not None and not task.done():
                            task.cancel()
                        late_active = None
                        late_task = None
                        if entry.get("attempts", 0) >= 2:
                            log.info("late answer for turn %s declined twice; dropping", tid)
                        else:
                            late_queue.append(entry)
                    continue
                if ctype == "speak" and isinstance(command.get("text"), str):
                    tid = command.get("turn")
                    text = command["text"]
                    if tid == turn_id and manager_answer is not None and not manager_answer.done():
                        delegate_requests.pop(tid, None)
                        unanswered_delegates.discard(tid)
                        manager_answer.set_result(text)
                    elif tid in delegate_requests:
                        request = delegate_requests.pop(tid)
                        unanswered_delegates.discard(tid)
                        late_queue.append({"turn": tid, "text": text, "request": request, "attempts": 0})
                        await try_deliver_late()
                    continue
                if ctype == "heard" and late_active is not None and command.get("turn") == late_active["turn"]:
                    await handle_late_heard()
                    continue
                if command.get("turn") != turn_id:
                    continue
                if ctype == "cancel":
                    await stop_turn()
                    await ws.send_json({"type": "cancelled", "turn": turn_id})
                elif ctype == "heard" and awaiting_playback is not None:
                    _, audio, answer, heard, meta = awaiting_playback
                    if pop_on_heard.discard(turn_id):
                        pop_resumable(resumable)
                    if not meta.get("skip_history"):
                        if turn_id == opening_turn_id:
                            opening = (audio, answer, heard)
                        else:
                            recent.append((audio, answer, heard))
                    awaiting_playback = None
                    audio_turn = None
                    if detector is not None:
                        detector.playback_stopped()
                    await try_deliver_late()
                continue
            raw = message.get("bytes")
            if raw is None or len(raw) < TURN_HEADER.size:
                continue
            current_id, = TURN_HEADER.unpack_from(raw)
            if current_id & BARGE_TAG:
                if (detector is None or audio_turn != turn_id or current_id != (turn_id | BARGE_TAG)
                        or len(raw) != BARGE_PACKET_BYTES):
                    continue
                if barge_turn != turn_id:
                    barge_first_at = time.monotonic()
                event = await loop.run_in_executor(app.state.detector_executor, check_barge,
                                                   raw[TURN_HEADER.size:], barge_turn != turn_id)
                barge_turn = turn_id
                if event is not None:
                    latency_ms = ((time.monotonic() - barge_first_at) * 1000.0
                                  if barge_first_at is not None else 0.0)
                    log.info("barge decision turn=%s latency_ms=%.1f reason=%s",
                             turn_id, latency_ms, event.reason)
                    await stop_turn()
                    await ws.send_json({'type': 'barge', 'turn': turn_id, 'reason': event.reason})
                continue
            if current_id <= turn_id:
                continue
            interrupted = (turn is not None and not turn.done()) or awaiting_playback is not None
            previous_turn_id = turn_id
            if late_active is not None:
                stop_late()
            await stop_turn()
            if interrupted:
                await ws.send_json({"type": "cancelled", "turn": previous_turn_id})
            turn_id = current_id
            if len(raw) % 4 or not TURN_HEADER.size + 6400 <= len(raw) <= MAX_BYTES:
                await ws.send_json({"type": "error", "turn": turn_id, "text": "Speech clips must be 0.1–16 seconds."})
                continue
            audio = np.frombuffer(raw, dtype="<f4", offset=TURN_HEADER.size)
            if not np.isfinite(audio).all():
                await ws.send_json({"type": "error", "turn": turn_id, "text": "Invalid audio. Try again."})
                continue
            audio = np.clip(audio, -1, 1)
            previous = list(recent)
            if opening is None:
                # Retain the opening question even if its reply is interrupted.
                opening_turn_id, opening = turn_id, (audio, None, None)
            else:
                previous.insert(0, opening)
            just_cut = pending_interruption
            pending_interruption = None
            top = top_resumable(resumable)
            interrupt_partial = just_cut if just_cut is not None else top
            interrupt_ctx = {
                "partial": interrupt_partial,
                "speaking": just_cut is not None,
                "resume_pending": resume_pending,
                "stale": is_stale(interrupt_partial) if interrupt_partial is not None else False,
                "pending_manager": bool(unanswered_delegates),
            }
            turn = asyncio.create_task(speak(audio, turn_id, previous, digest, pending, interrupt_ctx))
    except (WebSocketDisconnect, OSError):
        return
    finally:
        stop_late()
        await stop_turn()
