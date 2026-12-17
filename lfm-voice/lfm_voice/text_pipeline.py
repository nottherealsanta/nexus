"""Text pipeline: Cohere transcript -> LFM3-1.7B router/chat -> Phonon TTS."""
from __future__ import annotations

import re

import mlx.core as mx
import numpy as np
from mlx_vlm import stream_generate
from mlx_vlm.generate.common import generation_stream

from .demo_tools import DemoTools, TOOL_SCHEMAS as DEMO_SCHEMAS, matches_request, parse_calls
from .manager_tools import (
    CONCIERGE_TEXT_CHAT_SYSTEM,
    CONCIERGE_TEXT_SYSTEM,
    TOOL_SCHEMAS as MANAGER_SCHEMAS,
    is_pending_reply,
    is_status_request,
    matches_manager_request,
    matches_status_update,
)
from .stretch import TimeStretcher

SHORT_REPLY_SAMPLES = 16000 * 5 // 2
SPEECH_RATE = 1.5
TEXT_MAX_TOKENS = 256
TTS_MAX_CHUNK_CHARS = 400

DEMO_TEXT_SYSTEM = """Respond with function calls when the user requests a demo action.

Use set_light to turn a named demo room light on or off, get_light_state to check one, and get_demo_weather for any weather request, including requests for a city or current weather. The result is fictional, not live. If the room is unclear, do not call a tool. A lone "hmm" or "um" isn't a request. For other requests, do not call a tool.

When you reply without a tool, answer in 1-2 short spoken sentences in plain text, with no emoji, markdown, bullets or spoken lists. Do not claim an action succeeded unless the app reports a result.

List of tools:"""

DEMO_TEXT_CHAT_SYSTEM = """Reply with plain text only, in one or two short spoken sentences. No emoji, no markdown, no bullets or spoken lists.

You're a friendly, helpful voice assistant. Answer general questions, explain topics, tell stories and converse naturally. Do not recite the Nexus status digest unless asked about status or sessions. Never claim an action succeeded unless the app reports a result. Answer the question directly: do not announce a status check, search or tool call."""


def text_chunks(text: str):
    for sentence in re.split(r"(?<=[.!?…])\s+|\n+", (text or "").strip()):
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


class TextSanitizer:
    """Strip think tags and tool-call markup from streamed output."""

    TAGS = ("<think", "</think", "<tool_call")

    def __init__(self):
        self.buf = ""
        self.in_think = False
        self.tool = False

    def feed(self, delta: str, final: bool = False) -> str:
        self.buf += delta
        out = []
        while self.buf:
            if self.tool:
                self.buf = ""
                break
            if self.in_think:
                idx = self.buf.find("</think")
                if idx == -1:
                    keep = 0
                    for n in range(min(len("</think"), len(self.buf)), 0, -1):
                        if "</think".startswith(self.buf[-n:]):
                            keep = n
                            break
                    self.buf = self.buf[-keep:] if keep else ""
                    break
                self.buf = self.buf[idx:]
                self.in_think = False
                continue
            i = self.buf.find("<")
            if i == -1:
                out.append(self.buf)
                self.buf = ""
                break
            if i > 0:
                out.append(self.buf[:i])
                self.buf = self.buf[i:]
            if any(tag.startswith(self.buf) for tag in self.TAGS):
                if final:
                    self.buf = ""
                break
            matched = next((tag for tag in self.TAGS if self.buf.startswith(tag)), None)
            if matched is None:
                out.append("<")
                self.buf = self.buf[1:]
                continue
            if matched == "</think":
                if len(self.buf) == len("</think"):
                    if final:
                        self.buf = ""
                        break
                    break
                if self.buf[len("</think")] == ">":
                    self.buf = self.buf[len("</think") + 1 :]
                else:
                    self.buf = self.buf[len("</think") :]
                continue
            j = self.buf.find(">")
            if j == -1:
                if final:
                    self.buf = ""
                break
            self.buf = self.buf[j + 1 :]
            if matched == "<tool_call":
                self.tool = True
                self.buf = ""
                break
            if matched == "<think":
                self.in_think = True
        return "".join(out)


class SpeechStream:
    """Hold the first chunk until the output is clearly not a tool call."""

    def __init__(self):
        self.chunker = SpeechChunker()
        self.pending = None
        self.tool = False

    def clear(self):
        self.chunker.buf = ""
        self.pending = None

    def feed(self, clean: str) -> list[str]:
        if self.tool:
            return []
        out = []
        for chunk in self.chunker.feed(clean):
            if self.pending is None:
                self.pending = chunk
            else:
                out.append(self.pending)
                self.pending = None
                out.append(chunk)
        return out

    def finish(self) -> list[str]:
        if self.tool:
            return []
        out = []
        for chunk in self.chunker.flush():
            if self.pending is None:
                self.pending = chunk
            else:
                out.append(self.pending)
                self.pending = None
                out.append(chunk)
        if self.pending:
            out.append(self.pending)
            self.pending = None
        return out


class PhononSpeaker:
    def __init__(self, tts, voice, rate, cancelled, emit):
        self.tts = tts
        self.voice = voice
        self.rate = rate
        self.cancelled = cancelled
        self.emit = emit
        self.spoke = False

    def say(self, text: str):
        text = (text or "").strip()
        if not text or not re.search(r"[A-Za-z0-9]", text) or self.cancelled.is_set():
            return
        try:
            audio = np.asarray(self.tts.synth(text, voice=self.voice), dtype=np.float32)
        except ValueError:
            cleaned = re.sub(r"[^\w\s.,!?'\-;:()]", "", text).strip()
            if not cleaned or not re.search(r"[A-Za-z0-9]", cleaned):
                return
            audio = np.asarray(self.tts.synth(cleaned, voice=self.voice), dtype=np.float32)
        if self.cancelled.is_set():
            return
        stretched = TimeStretcher(SPEECH_RATE, self.rate).process(np.clip(audio, -1, 1), final=True)
        if self.cancelled.is_set():
            return
        if len(stretched):
            pcm = (np.clip(stretched, -1, 1) * 32767).astype("<i2", copy=False).tobytes()
            self.emit(pcm)
            self.spoke = True
        self.emit({"type": "text", "text": text})


def guard_calls(raw_calls, heard, digest, pending, audio, *, manager, short_reply_samples):
    calls = list(raw_calls)
    if calls:
        if manager:
            valid_status = any(matches_status_update(call, heard, digest) for call in calls)
            valid_manager = any(matches_manager_request(call, heard, digest) for call in calls)
            if is_status_request(heard) and digest and (valid_status or valid_manager):
                calls = [{"function": {"name": "status_update", "arguments": {}}}]
            elif is_status_request(heard) and not digest and any(
                (call.get("function", {}).get("name") == "status_update"
                 and call.get("function", {}).get("arguments") == {})
                or matches_manager_request(call, heard, "status")
                for call in calls
            ):
                calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
            else:
                calls = [call for call in calls if matches_manager_request(call, heard, digest)]
                if not calls and is_core_request(heard):
                    calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
        else:
            calls = [call for call in calls if matches_request(call, heard)]
    if manager and pending > 0 and not calls and len(audio) <= short_reply_samples:
        if is_pending_reply(heard):
            calls = [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
    return calls


_ACTION_CUE = re.compile(
    r"^(?:(?:please|can you|could you|would you|let's|i want to|hey nexus)\s+)*"
    r"(?:open|start|stop|run|check|show|look up|search|find|record|close|launch|create|delete|"
    r"turn on|turn off|play|pause|resume|switch|navigate|go to|pull up|set|send|schedule|remind|"
    r"download|install|sync|ask the manager|tell the manager)\b"
)
_CORE_TERMS = (
    "nexus", "project", "projects", "session", "sessions", "workspace", "workspaces",
    "recording", "wake word", "dictation", "approval", "approvals", "permission", "permissions",
    "repository", "repositories", "repo", "repos", "pull request", "branch", "branches",
    "weather", "forecast", "news", "look up", "search", "next event", "hugging face",
    "website", "web site", "browse", "internet", "online", "stock", "stocks", "price", "prices",
    "score", "scores", "schedule",
)


def is_core_request(heard):
    """Narrow text-mode safety net: real Nexus actions, sessions/status and live/web requests."""
    if not isinstance(heard, str):
        return False
    text = heard.casefold().replace("\u2019", "'").strip()
    if _ACTION_CUE.match(text):
        return True
    return any(re.search(rf"\b{re.escape(term)}\b", text) for term in _CORE_TERMS)


def safety_net(heard, digest, pending, audio, short_reply_samples):
    if not isinstance(heard, str):
        return None
    if is_status_request(heard):
        if digest:
            return [{"function": {"name": "status_update", "arguments": {}}}]
        return [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
    if pending > 0 and len(audio) <= short_reply_samples and is_pending_reply(heard):
        return [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
    if is_core_request(heard):
        return [{"function": {"name": "ask_manager", "arguments": {"request": heard}}}]
    return None


_PREAMBLE_TARGETS = (
    "let me check", "let me look", "let me see", "let me find", "let me try", "let me verify",
    "let me search", "let me pull", "let me ask", "let me get", "let me confirm", "let me grab",
    "let me show", "let me tell", "let me read", "let me examine", "let me review",
    "let's check", "let's look", "let's see", "let's find", "let's verify", "let's search",
    "i'll check", "i'll look", "i'll see", "i'll find", "i'll verify", "i'll search",
    "i will check", "i will look", "i will see", "i will find", "i will verify", "i will search",
    "allow me to check", "allow me to look", "allow me to see", "allow me to find",
    "allow me to verify", "allow me to search", "checking", "looking", "searching",
    "one moment", "just a moment", "give me a moment",
)


def _preamble_core(text):
    if not text:
        return "maybe"
    for target in _PREAMBLE_TARGETS:
        if target.startswith(text):
            return "maybe"
        if text.startswith(target) and (len(text) == len(target) or not text[len(target)].isalnum()):
            return "yes"
    return "no"


def preamble_state(text):
    s = (text or "").strip().casefold().replace("\u2019", "'")
    if not s:
        return "maybe"
    for ack in ("sure thing", "sure", "okay", "ok", "alright"):
        if s == ack:
            return "maybe"
        if s.startswith(ack) and len(s) > len(ack) and s[len(ack)] in " ,.!-\t\n":
            return _preamble_core(s[len(ack) :].lstrip(" ,.!-\t\n"))
    return _preamble_core(s)


def dedupe_sentences(text):
    text = (text or "").strip()
    if not text:
        return ""
    parts = [part.strip() for part in re.split(r"(?<=[.!?…])(?:\s+|(?=[A-Z]))", text) if part.strip()]
    if not parts:
        return text
    seen, kept = set(), []
    for part in parts:
        key = " ".join(re.sub(r"[^a-z0-9 ]+", " ", part.casefold()).split())
        if not key or key in seen:
            continue
        seen.add(key)
        kept.append(part)
    return " ".join(kept)


def _chunk_key(chunk):
    return " ".join(re.sub(r"[^a-z0-9 ]+", " ", (chunk or "").casefold()).split())


def reply_text(engine, audio, history, cancelled, emit, demo=None, delegate=None, digest="", pending=0):
    manager = delegate is not None
    heard = engine.transcribe(audio)
    engine.last_heard = heard
    if cancelled.is_set():
        return None
    status = f"\n\nRight now in Nexus:\n{digest[:600]}" if manager and digest else ""
    system = (CONCIERGE_TEXT_SYSTEM + status) if manager else DEMO_TEXT_SYSTEM
    messages = [{"role": "system", "content": system}]
    for entry in history:
        prev_audio, answer = entry[0], entry[1]
        prev_heard = entry[2] if len(entry) > 2 else None
        if prev_heard is None and prev_audio is not None and not isinstance(prev_audio, str):
            prev_heard = engine.transcribe(prev_audio)
        if prev_heard:
            messages.append({"role": "user", "content": prev_heard})
        if answer is not None:
            messages.append({"role": "assistant", "content": answer})
    messages.append({"role": "user", "content": heard})
    schemas = MANAGER_SCHEMAS if manager else DEMO_SCHEMAS
    prompt = engine.processor.apply_chat_template(
        messages, tokenize=False, add_generation_prompt=True, enable_thinking=False, tools=schemas,
    )
    safety = safety_net(heard, digest, pending, audio, engine.short_reply_samples) if manager else None
    speak_local = safety is None
    speaker = PhononSpeaker(engine.tts, getattr(engine, "tts_voice", None), engine.output_rate, cancelled, emit)
    sanitizer = TextSanitizer()
    speech = SpeechStream()
    raw = ""
    clean_parts = []
    clean_seen = ""
    held_clean = ""
    preamble_triggered = False
    spoken_keys = set()
    engine.last_regenerated = False

    def speak_all(text):
        for chunk in text_chunks(text):
            if cancelled.is_set():
                return
            speaker.say(chunk)

    def say_local_chunk(chunk):
        chunk = (chunk or "").strip()
        if not chunk:
            return
        key = _chunk_key(chunk)
        if not key or key in spoken_keys:
            return
        spoken_keys.add(key)
        speaker.say(chunk)

    def feed_local(cleaned):
        nonlocal speak_local, held_clean, preamble_triggered
        if not speak_local:
            return
        state = preamble_state(clean_seen)
        if state == "yes":
            speak_local = False
            preamble_triggered = True
            speech.clear()
            held_clean = ""
            return
        if state == "maybe":
            held_clean += cleaned
            return
        data = held_clean + cleaned
        held_clean = ""
        for chunk in speech.feed(data):
            say_local_chunk(chunk)

    def regenerate_chat():
        engine.last_regenerated = True
        chat_system = (CONCIERGE_TEXT_CHAT_SYSTEM + status) if manager else DEMO_TEXT_CHAT_SYSTEM
        chat_messages = [{"role": "system", "content": chat_system}] + messages[1:]
        chat_prompt = engine.processor.apply_chat_template(
            chat_messages, tokenize=False, add_generation_prompt=True, enable_thinking=False,
        )
        regen_sanitizer = TextSanitizer()
        regen_speech = SpeechStream()
        regen_parts = []
        regen_keys = set()

        def say_regen(chunk):
            chunk = (chunk or "").strip()
            if not chunk:
                return
            key = _chunk_key(chunk)
            if not key or key in regen_keys:
                return
            regen_keys.add(key)
            speaker.say(chunk)

        with mx.stream(generation_stream):
            for result in stream_generate(
                engine.model, engine.processor, chat_prompt, max_tokens=TEXT_MAX_TOKENS, temperature=0,
            ):
                if cancelled.is_set():
                    return None
                cleaned = regen_sanitizer.feed(result.text)
                if regen_sanitizer.tool:
                    continue
                if cleaned:
                    regen_parts.append(cleaned)
                    for chunk in regen_speech.feed(cleaned):
                        say_regen(chunk)
        if cancelled.is_set():
            return None
        cleaned = regen_sanitizer.feed("", final=True)
        if not regen_sanitizer.tool:
            if cleaned:
                regen_parts.append(cleaned)
                for chunk in regen_speech.feed(cleaned):
                    say_regen(chunk)
            for chunk in regen_speech.finish():
                say_regen(chunk)
        return dedupe_sentences("".join(regen_parts).strip())

    with mx.stream(generation_stream):
        for result in stream_generate(
            engine.model, engine.processor, prompt, max_tokens=TEXT_MAX_TOKENS, temperature=0,
        ):
            if cancelled.is_set():
                return None
            raw += result.text
            cleaned = sanitizer.feed(result.text)
            if sanitizer.tool:
                speech.tool = True
                speech.clear()
                speak_local = False
                held_clean = ""
            else:
                clean_parts.append(cleaned)
                clean_seen += cleaned
                feed_local(cleaned)
    if cancelled.is_set():
        return None
    cleaned = sanitizer.feed("", final=True)
    if sanitizer.tool:
        speech.clear()
    else:
        clean_parts.append(cleaned)
        clean_seen += cleaned
        if speak_local:
            feed_local(cleaned)
            if speak_local and preamble_state(clean_seen) == "maybe":
                speak_local = False
                preamble_triggered = True
                speech.clear()
                held_clean = ""
            if speak_local:
                for chunk in speech.finish():
                    say_local_chunk(chunk)
    clean_text = "".join(clean_parts).strip()
    raw_clean = re.sub(r"</?think[^>]*>", "", raw).strip()
    engine.last_raw = raw_clean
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
            speak_all(answer)
            return None if cancelled.is_set() else answer
        if manager:
            text = delegate(heard)
            if cancelled.is_set():
                return None
            speak_all(text)
            return None if cancelled.is_set() else text
        demo = demo if demo is not None else DemoTools()
        results = []
        for call in calls:
            if cancelled.is_set():
                return None
            result = demo.execute(call)
            results.append(result)
            emit({"type": "tool", "name": call["function"]["name"], "text": result["summary"]})
        text = " ".join(result["summary"] for result in results)
        speak_all(text)
        return None if cancelled.is_set() else text

    had_tool_markup = sanitizer.tool or "<tool_call>" in raw_clean
    answer = dedupe_sentences(clean_text)
    usable = not had_tool_markup and not preamble_triggered and bool(answer) and speaker.spoke
    if not usable:
        regenerated = regenerate_chat()
        if cancelled.is_set():
            return None
        if regenerated:
            return None if cancelled.is_set() else regenerated
        answer = "I didn't catch that. Could you say it again?"
        if not speaker.spoke:
            speak_all(answer)
        return None if cancelled.is_set() else answer
    if not speaker.spoke:
        speak_all(answer)
    return None if cancelled.is_set() else answer
