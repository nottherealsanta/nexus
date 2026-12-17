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
from .stretch import TimeStretcher
from .manager_tools import CONCIERGE_ROUTER_SYSTEM, CONCIERGE_CHAT_SYSTEM, TOOL_SCHEMAS as MANAGER_SCHEMAS, matches_manager_request, matches_status_update, is_status_request, is_request_for_core, is_pending_reply
from .text_pipeline import reply_text
from .audio2_pipeline import reply_audio2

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

    def reply(self, audio, history, cancelled, emit, demo=None, delegate=None, digest="", pending=0):
        if getattr(self, 'text_pipeline', False):
            return reply_text(self, audio, history, cancelled, emit, demo, delegate, digest, pending)
        if getattr(self, 'audio2_pipeline', False):
            return reply_audio2(self, audio, history, cancelled, emit, demo, delegate, digest, pending)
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


@asynccontextmanager
async def lifespan(app):
    mx.set_cache_limit(MLX_CACHE_LIMIT_MIB * 1024 ** 2)
    with ThreadPoolExecutor(max_workers=1) as executor, ThreadPoolExecutor(max_workers=1) as detector_executor:
        loop = asyncio.get_running_loop()
        app.state.voice, app.state.detector = await asyncio.gather(
            loop.run_in_executor(executor, VoiceModel),
            loop.run_in_executor(detector_executor, TurnSense),
        )
        app.state.executor = executor
        app.state.detector_executor = detector_executor
        app.state.detector_lock = asyncio.Lock()
        app.state.barge_factory = None
        if os.getenv('LFM_BARGE') == 'trelis':
            from .trelis import load_trelis

            app.state.barge_factory = await loop.run_in_executor(detector_executor, load_trelis)
        log.info("%s and TurnSense loaded (MLX cache limit: %d MiB)", app.state.voice.model_id, MLX_CACHE_LIMIT_MIB)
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
    async with app.state.detector_lock:
        label, score = await asyncio.get_running_loop().run_in_executor(
            app.state.detector_executor, app.state.detector.classify, np.clip(audio, -1, 1),
        )
    return {"finished": label == "complete" and score >= 0.60}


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
    await ws.send_json({"type": "ready", "rate": engine.output_rate, "trelis": detector is not None})
    opening_turn_id = None
    opening = None
    recent = deque(maxlen=3)
    turn = None
    turn_id = 0
    barge_turn = None
    audio_turn = None
    awaiting_playback = None
    manager_answer = None
    digest = ""
    pending = 0

    async def stop_turn():
        nonlocal turn, awaiting_playback, audio_turn
        if turn is not None:
            turn.cancel()
            await asyncio.gather(turn, return_exceptions=True)
            turn = None
        if detector is not None:
            detector.playback_stopped()
        audio_turn = None
        awaiting_playback = None

    def check_barge(pcm, new_reply):
        if not detector.playing:
            detector.playback_started(new_reply=new_reply)
        return next((event for event in detector.feed(pcm) if event.kind == 'barge'), None)

    async def speak(audio, current_id, previous, current_digest, current_pending=0):
        nonlocal awaiting_playback, audio_turn
        nonlocal manager_answer
        cancelled = threading.Event()
        output = asyncio.Queue()
        manager_answer = loop.create_future()
        answer_future = manager_answer

        async def wait_manager(heard):
            await ws.send_json({"type": "delegate", "turn": current_id, "heard": heard})
            await ws.send_json({"type": "tool", "name": "ask_manager", "text": "Asking the Manager", "turn": current_id})
            try:
                return await asyncio.wait_for(answer_future, float(os.getenv('LFM_DELEGATE_TIMEOUT', '90')))
            except asyncio.TimeoutError:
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
                answer = engine.reply(audio, previous, cancelled, emit, demo,
                                      delegate if os.getenv('LFM_TOOLS', 'demo') == 'manager' else None,
                                      current_digest, current_pending)
                result_meta["heard"] = engine.last_heard if getattr(engine, 'text_pipeline', False) else None
                emit({"type": "done", "text": answer})
            except Exception:
                log.exception("Live voice generation failed")
                emit({"type": "error", "text": "Could not generate speech. Try a short message."})

        worker = loop.run_in_executor(app.state.executor, run)
        try:
            while True:
                item = await output.get()
                if isinstance(item, bytes):
                    audio_turn = current_id
                    await ws.send_bytes(header + item)
                    continue
                if item["type"] == "done" and item["text"] is not None and item["text"].strip():
                    # Generation can finish well before the user hears the whole reply.
                    awaiting_playback = (current_id, audio, item["text"], result_meta.get("heard"))
                await ws.send_json({**item, "turn": current_id})
                if item["type"] in ("done", "error"):
                    return
        except (WebSocketDisconnect, OSError):
            return
        finally:
            cancelled.set()
            if not answer_future.done():
                answer_future.cancel()
            worker.cancel()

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
                if command.get("type") == "status" and isinstance(command.get("text"), str):
                    digest = command["text"][:600]
                    count = command.get("pending", 0)
                    pending = count if isinstance(count, int) and not isinstance(count, bool) and count > 0 else 0
                    continue
                if command.get("turn") != turn_id:
                    continue
                if command.get("type") == "speak" and manager_answer is not None and not manager_answer.done() and isinstance(command.get("text"), str):
                    manager_answer.set_result(command["text"])
                elif command.get("type") == "cancel":
                    await stop_turn()
                    await ws.send_json({"type": "cancelled", "turn": turn_id})
                elif command.get('type') == 'playback_stopped' and detector is not None:
                    detector.playback_stopped()
                elif command.get("type") == "heard" and awaiting_playback is not None:
                    _, audio, answer, heard = awaiting_playback
                    if turn_id == opening_turn_id:
                        opening = (audio, answer, heard)
                    else:
                        recent.append((audio, answer, heard))
                    awaiting_playback = None
                    audio_turn = None
                    if detector is not None:
                        detector.playback_stopped()
                continue
            raw = message.get("bytes")
            if raw is None or len(raw) < TURN_HEADER.size:
                continue
            current_id, = TURN_HEADER.unpack_from(raw)
            if current_id & BARGE_TAG:
                if (detector is None or audio_turn != turn_id or current_id != (turn_id | BARGE_TAG)
                        or len(raw) != BARGE_PACKET_BYTES):
                    continue
                event = await loop.run_in_executor(app.state.detector_executor, check_barge,
                                                   raw[TURN_HEADER.size:], barge_turn != turn_id)
                barge_turn = turn_id
                if event is not None:
                    await stop_turn()
                    await ws.send_json({'type': 'barge', 'turn': turn_id, 'reason': event.reason})
                continue
            if current_id <= turn_id:
                continue
            interrupted = turn is not None and not turn.done()
            previous_turn_id = turn_id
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
            turn = asyncio.create_task(speak(audio, turn_id, previous, digest, pending))
    except (WebSocketDisconnect, OSError):
        return
    finally:
        await stop_turn()


if __name__ == "__main__":
    uvicorn.run(app, host="127.0.0.1", port=PORT, ws_max_size=MAX_BYTES, access_log=False)
