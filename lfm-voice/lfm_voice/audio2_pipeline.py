"""Audio 2 pipeline: LFM3-Audio hears the raw audio and answers in one interleaved pass.

Cohere Transcribe 2 Nano transcribes the same clip for the guards, routing rules and the
`heard` delegate payload. Native pass-1 audio is spoken for local chat as soon as the text
prefix is clearly not a tool call or filler; pass 2 (native TTS) speaks only Manager
answers, the status digest and a no-speech fallback.

When a sentence is filtered (filler or beyond the sentence cap), pass-1 audio switches to
a trim pass: the rest is generated, accepted sentence spans are estimated from their word
counts and only those samples are emitted.
"""
from __future__ import annotations

import re
import threading
import time

import mlx.core as mx
import numpy as np
from mlx_vlm.generate.common import generation_stream

from .demo_tools import DemoTools, TOOL_SCHEMAS as DEMO_SCHEMAS, parse_calls
from .manager_tools import (
    CONCIERGE_TEXT_SYSTEM,
    TOOL_SCHEMAS as MANAGER_SCHEMAS,
    is_silent_transcript,
    manager_status_context,
)
from .stretch import TimeStretcher
from .text_pipeline import (
    CHAT_SENTENCE_CAP,
    DEMO_TEXT_SYSTEM,
    SPEECH_RATE,
    TextSanitizer,
    _take_sentences,
    guard_calls,
    is_filler_sentence,
    preamble_state,
    safety_net,
    words_in,
)

AUDIO2_SYSTEM = "Respond with interleaved text and audio.\n\n" + CONCIERGE_TEXT_SYSTEM
AUDIO2_DEMO_SYSTEM = "Respond with interleaved text and audio.\n\n" + DEMO_TEXT_SYSTEM
AUDIO2_MAX_TOKENS = 256
TTS_SYSTEM = "Perform TTS in American English using a female voice."
NO_SPEECH_FALLBACK = "I didn't catch that. Could you say it again?"

# Sequential Cohere won after the latency fix: parallel Cohere contended with pass 1 and
# delayed the short-circuit on Manager turns; see the plan 86 step 3 report.
PARALLEL_COHERE = False

# Text prefixes that may still turn into a filler sentence (offers, fake actions, acks).
_RISKY_STARTS = (
    "let me", "let's ", "let us", "i'll ", "i will ", "allow me", "checking", "looking", "searching",
    "one moment", "just a moment", "give me a moment", "i'm here", "im here", "feel free",
    "what's on your mind", "whats on your mind", "is there anything else", "how can i ", "what can i ",
    "anything else you", "if you need", "if you have", "sure", "okay", "ok ", "alright", "of course",
    "certainly", "happy to help", "glad to help",
)
_CLAUSE = re.compile(r"[,;:—–]")


def prefix_state(text):
    """Stream/hold decision for an incomplete sentence prefix (filler patterns are sentence-level)."""
    s = (text or "").strip()
    if not s:
        return "hold"
    if is_filler_sentence(s):
        return "hold"
    if preamble_state(s) in ("yes", "maybe"):
        return "hold"
    norm = s.casefold().replace("\u2019", "'")
    for anchor in _RISKY_STARTS:
        if anchor.startswith(norm) or norm.startswith(anchor):
            return "hold"
    words = re.findall(r"[\w']+", s)
    if len(words) >= 4 or (len(words) >= 2 and _CLAUSE.search(s)) or re.search(r"[.!?…]", s):
        return "stream"
    return "hold"


def speak_tts(engine, text, cancelled, emit):
    if cancelled.is_set():
        return
    messages = [
        {"role": "system", "content": TTS_SYSTEM},
        {"role": "user", "content": text},
    ]
    engine.stream_reply(messages, [], cancelled, emit, mode="audio", transcript=text)


def reply_audio2(engine, audio, history, cancelled, emit, demo=None, delegate=None, digest="", pending=0,
                 max_sentences=CHAT_SENTENCE_CAP):
    """Audio 2 turn. max_sentences caps spoken chat sentences; None lifts the cap for long-form."""
    manager = delegate is not None
    stt = {}
    stt_done = threading.Event()

    def do_transcribe():
        start = time.perf_counter()
        try:
            stt["text"] = engine.transcribe(audio)
        except Exception as exc:  # noqa: BLE001
            stt["error"] = exc
        stt["ms"] = (time.perf_counter() - start) * 1000
        stt_done.set()

    if PARALLEL_COHERE:
        thread = threading.Thread(target=do_transcribe, daemon=True)
        thread.start()
    else:
        do_transcribe()
        thread = None

    status = manager_status_context("", digest) if manager else ""
    system = (AUDIO2_SYSTEM + status) if manager else AUDIO2_DEMO_SYSTEM
    messages = [{"role": "system", "content": system}]
    clips = []
    for entry in history:
        prev_audio, answer = entry[0], entry[1]
        prev_heard = entry[2] if len(entry) > 2 else None
        if prev_audio is not None:
            messages.append({"role": "user", "content": [{"type": "audio"}]})
            clips.append(prev_audio)
        elif prev_heard:
            messages.append({"role": "user", "content": prev_heard})
        if answer is not None:
            messages.append({"role": "assistant", "content": answer})
    messages.append({"role": "user", "content": [{"type": "audio"}]})
    clips.append(audio)
    schemas = MANAGER_SCHEMAS if manager else DEMO_SCHEMAS
    tokenizer = engine.processor.tokenizer
    prompt = tokenizer.apply_chat_template(
        messages, tokenize=False, add_generation_prompt=True, enable_thinking=False, tools=schemas,
    )

    frames = []
    chunks = []  # accepted streaming chunks {"sentence": str|None, "end": int, "text_sent": bool}
    sentences = []  # all completed sentences {"sentence", "accepted", "words", "text_sent"}
    emit_cursor = 0
    claimed_upto = 0
    sent_any = False
    spoken = []
    cap_reached = False
    last_sentence_accepted = None
    speech_allowed = False
    decided = False
    is_tool = False
    stop_generation = False
    trim_mode = False
    state = None  # None | "hold" | "stream"
    current_chunk = None
    heard = None
    safety = None
    short_circuit = False
    engine.last_regenerated = False
    engine.last_heard = None
    engine.last_raw = ""

    stretcher = TimeStretcher(SPEECH_RATE, engine.output_rate)
    sanitizer = TextSanitizer()
    sentence_buf = ""
    raw = ""

    def emit_samples(samples, final=False):
        nonlocal sent_any
        stretched = stretcher.process(samples, final=final)
        if len(stretched):
            pcm = (np.clip(stretched, -1, 1) * 32767).astype("<i2", copy=False)
            emit(pcm.tobytes())
            sent_any = True

    def send_audio(end, final=False):
        nonlocal emit_cursor
        if end <= emit_cursor and not final:
            return
        if not sent_any and end <= 0:
            return
        if end > emit_cursor:
            decoded = engine.codec.decode(mx.stack(frames[:end], axis=-1))
            samples = np.asarray(decoded[emit_cursor * engine.samples_per_frame:end * engine.samples_per_frame])
            emit_cursor = end
        else:
            samples = np.empty(0, dtype=np.float32)
        emit_samples(samples, final=final)

    def flush(final=False):
        if not speech_allowed or trim_mode or cancelled.is_set():
            return
        target = chunks[-1]["end"] if chunks else 0
        if not final and len(frames) > 0:
            # Keep one codec frame of lookahead for inverse-STFT overlap at chunk joins.
            target = min(target, len(frames) - 1)
        if target > emit_cursor and (final or target - emit_cursor >= 4):
            send_audio(target, final=final)
        elif final and sent_any:
            send_audio(target, final=True)
        for chunk in chunks:
            if (not chunk["text_sent"] and chunk["sentence"] is not None
                    and chunk["end"] <= emit_cursor):
                chunk["text_sent"] = True
                emit({"type": "text", "text": chunk["sentence"]})

    def add_sentence(sentence, accepted, text_sent):
        sentences.append({
            "sentence": sentence, "accepted": accepted, "text_sent": text_sent,
            "words": max(1, words_in(sentence)),
        })

    def reset_speech():
        nonlocal chunks, sentences, emit_cursor, claimed_upto, spoken, cap_reached, last_sentence_accepted
        nonlocal sentence_buf, speech_allowed, decided, is_tool, state, current_chunk, trim_mode
        chunks = []
        sentences = []
        emit_cursor = len(frames)
        claimed_upto = len(frames)
        spoken = []
        cap_reached = False
        last_sentence_accepted = None
        sentence_buf = ""
        decided = False
        is_tool = False
        speech_allowed = False
        trim_mode = False
        state = None
        current_chunk = None

    def maybe_allow_speech():
        nonlocal speech_allowed
        if decided and not is_tool and heard is not None and not short_circuit:
            if (manager and safety is None) or not manager:
                speech_allowed = True
                flush()

    def apply_stt():
        nonlocal heard, safety, short_circuit, stop_generation
        if not stt_done.is_set():
            return
        if "error" in stt:
            raise stt["error"]
        heard = stt.get("text", "")
        engine.last_heard = heard
        if is_silent_transcript(heard):
            short_circuit = True
            stop_generation = True
            return
        if manager:
            safety = safety_net(heard, digest, pending, audio, engine.short_reply_samples)
            if safety is not None:
                short_circuit = True
                stop_generation = True
                return
        maybe_allow_speech()

    def on_frame():
        nonlocal claimed_upto
        if trim_mode:
            return
        if state == "stream" and current_chunk is not None:
            current_chunk["end"] = len(frames)
            claimed_upto = len(frames)
            flush()
        elif state is None:
            if last_sentence_accepted and chunks:
                chunks[-1]["end"] = len(frames)
                claimed_upto = len(frames)
                flush()
            elif last_sentence_accepted is False:
                claimed_upto = len(frames)

    def evaluate_prefix():
        nonlocal state, current_chunk, trim_mode, claimed_upto
        if trim_mode or state == "stream" or not sentence_buf.strip():
            return
        if cap_reached:
            trim_mode = True
            state = "hold"
            return
        if prefix_state(sentence_buf) == "stream":
            current_chunk = {"sentence": None, "end": len(frames), "text_sent": False}
            chunks.append(current_chunk)
            claimed_upto = len(frames)
            state = "stream"
            flush()
        else:
            state = "hold"

    def finalize_stream(full):
        nonlocal state, current_chunk, last_sentence_accepted, cap_reached, claimed_upto
        chunk = current_chunk
        if chunk is None:
            state = None
            return
        chunk["sentence"] = full
        spoken.append(full)
        add_sentence(full, True, True)
        last_sentence_accepted = True
        claimed_upto = len(frames)
        state = None
        current_chunk = None
        if max_sentences is not None and len(spoken) >= max_sentences:
            cap_reached = True
        flush()

    def handle_complete_sentence(full):
        nonlocal state, current_chunk, last_sentence_accepted, cap_reached, claimed_upto, trim_mode
        if not full.strip():
            return
        if trim_mode:
            accepted = not cap_reached and not is_filler_sentence(full)
            if accepted:
                spoken.append(full)
                add_sentence(full, True, False)
                if max_sentences is not None and len(spoken) >= max_sentences:
                    cap_reached = True
            else:
                add_sentence(full, False, True)
            return
        if cap_reached or is_filler_sentence(full):
            trim_mode = True
            add_sentence(full, False, True)
            state = None
            current_chunk = None
            last_sentence_accepted = False
            return
        chunks.append({"sentence": full, "end": len(frames), "text_sent": False})
        spoken.append(full)
        add_sentence(full, True, True)
        claimed_upto = len(frames)
        last_sentence_accepted = True
        state = None
        current_chunk = None
        if max_sentences is not None and len(spoken) >= max_sentences:
            cap_reached = True
        flush()

    def handle_sentence(sentence):
        if state == "stream" and not trim_mode:
            finalize_stream(sentence)
        else:
            handle_complete_sentence(sentence)

    def handle_text(piece):
        nonlocal sentence_buf, raw, decided, is_tool, speech_allowed, stop_generation
        raw += piece
        cleaned = sanitizer.feed(piece)
        if sanitizer.attempt_reset:
            sanitizer.attempt_reset = False
            reset_speech()
            return
        if sanitizer.tool:
            is_tool = True
            decided = True
            speech_allowed = False
            chunks.clear()
            return
        if cleaned.strip() and not decided:
            decided = True
            maybe_allow_speech()
        if sanitizer.stop:
            stop_generation = True
            return
        if not decided:
            return
        sentence_buf += cleaned
        complete, sentence_buf = _take_sentences(sentence_buf, final=False)
        for sentence in complete:
            if stop_generation:
                break
            handle_sentence(sentence)
        if not stop_generation:
            evaluate_prefix()

    def finish_text():
        nonlocal sentence_buf, decided, is_tool, speech_allowed, last_sentence_accepted, claimed_upto
        if not stop_generation:
            cleaned = sanitizer.feed("", final=True)
            if sanitizer.attempt_reset:
                sanitizer.attempt_reset = False
                reset_speech()
                cleaned = ""
            elif sanitizer.tool:
                is_tool = True
                decided = True
                speech_allowed = False
                chunks.clear()
                return
            sentence_buf += cleaned
            complete, sentence_buf = _take_sentences(sentence_buf, final=True)
            for sentence in complete:
                if stop_generation:
                    break
                handle_sentence(sentence)
            if sentence_buf.strip() and not stop_generation:
                handle_sentence(sentence_buf.strip())
                sentence_buf = ""
        if sanitizer.tool:
            is_tool = True
            decided = True
            speech_allowed = False
            chunks.clear()
            return
        if not decided and not is_tool:
            decided = True
            maybe_allow_speech()
        if not trim_mode and last_sentence_accepted and chunks and claimed_upto < len(frames):
            chunks[-1]["end"] = len(frames)
            claimed_upto = len(frames)

    def emit_trim():
        nonlocal emit_cursor
        if not speech_allowed or cancelled.is_set():
            return
        records = [record for record in sentences if record["words"] > 0]
        total_words = sum(record["words"] for record in records)
        if not total_words or not frames:
            return
        total_frames = len(frames)
        decoded = np.asarray(engine.codec.decode(mx.stack(frames, axis=-1)))
        spf = engine.samples_per_frame
        cumulative = 0
        for record in records:
            start = int(round(cumulative / total_words * total_frames))
            cumulative += record["words"]
            end = int(round(cumulative / total_words * total_frames))
            if not record["accepted"]:
                continue
            lo = max(start, emit_cursor)
            if end > lo:
                emit_samples(decoded[lo * spf:end * spf])
                emit_cursor = end
        for chunk in chunks:
            if not chunk["text_sent"] and chunk["sentence"] is not None:
                chunk["text_sent"] = True
                emit({"type": "text", "text": chunk["sentence"]})
        for record in records:
            if record["accepted"] and not record["text_sent"]:
                record["text_sent"] = True
                emit({"type": "text", "text": record["sentence"]})
        if sent_any:
            emit_samples(np.empty(0, dtype=np.float32), final=True)

    if not PARALLEL_COHERE:
        apply_stt()

    if not stop_generation and not cancelled.is_set():
        with mx.stream(generation_stream):
            inputs = engine.processor(text=prompt, audio=clips)
            inputs.pop("attention_mask", None)
            for token, codes in engine.model.stream_slots(
                **inputs, **engine.model.audio_sampling, temperature=0,
                generation_mode="interleaved", max_tokens=AUDIO2_MAX_TOKENS,
            ):
                if cancelled.is_set():
                    return None
                if heard is None:
                    apply_stt()
                    if stop_generation:
                        break
                if codes is None:
                    piece = tokenizer.decode([token], skip_special_tokens=True)
                    handle_text(piece)
                    if cancelled.is_set():
                        return None
                elif codes[0].item() != engine.model.config.audio_eos_code:
                    frames.append(codes)
                    on_frame()
                if heard is None:
                    apply_stt()
                    if stop_generation:
                        break
                if stop_generation:
                    break
        if cancelled.is_set():
            return None
        if heard is None:
            if thread is not None:
                thread.join()
            apply_stt()
        if not short_circuit and not cancelled.is_set():
            finish_text()
            if trim_mode:
                emit_trim()
            else:
                flush(final=True)
        if cancelled.is_set():
            return None

    if thread is not None:
        thread.join()
    if "error" in stt:
        raise stt["error"]
    if heard is None:
        heard = stt.get("text", "")
        engine.last_heard = heard

    raw_clean = re.sub(r"</?think[^>]*>", "", raw).strip()
    engine.last_raw = raw_clean
    if short_circuit and is_silent_transcript(heard):
        return ""

    if short_circuit:
        calls = guard_calls(
            [], heard, digest, pending, audio, manager=manager,
            short_reply_samples=engine.short_reply_samples,
        )
        if manager and not calls:
            calls = safety_net(heard, digest, pending, audio, engine.short_reply_samples) or []
    else:
        calls = parse_calls(raw_clean) if "<tool_call>" in raw_clean else []
        if calls or manager:
            calls = guard_calls(
                calls, heard, digest, pending, audio, manager=manager,
                short_reply_samples=engine.short_reply_samples,
            )
            if manager and not calls:
                calls = safety_net(heard, digest, pending, audio, engine.short_reply_samples) or []

    if calls:
        first = calls[0].get("function", {}).get("name")
        if manager and first == "status_update":
            emit({"type": "tool", "name": "status_update", "text": "Checking"})
            answer = digest[:600]
            speak_tts(engine, answer, cancelled, emit)
            return None if cancelled.is_set() else answer
        if manager:
            text = delegate(heard)
            if cancelled.is_set():
                return None
            speak_tts(engine, text, cancelled, emit)
            return None if cancelled.is_set() else text
        demo = demo if demo is not None else DemoTools()
        results = []
        for call in calls:
            if cancelled.is_set():
                return None
            result = demo.execute(call)
            results.append(result)
            emit({"type": "tool", "name": call["function"]["name"], "text": result["summary"]})
        text = " ".join(result["summary"] for result in results) or NO_SPEECH_FALLBACK
        speak_tts(engine, text, cancelled, emit)
        return None if cancelled.is_set() else text

    answer = " ".join(spoken)
    if not sent_any:
        if not answer:
            answer = NO_SPEECH_FALLBACK
        speak_tts(engine, answer, cancelled, emit)
    return None if cancelled.is_set() else answer
