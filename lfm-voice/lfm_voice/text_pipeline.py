"""Text pipeline: Cohere transcript -> LFM3-1.7B router/chat -> Phonon TTS."""
from __future__ import annotations

import itertools
import re
import threading
import time
from difflib import SequenceMatcher

import mlx.core as mx
import numpy as np
from mlx_vlm import stream_generate
from mlx_vlm.generate.common import generation_stream

from .demo_tools import DemoTools, TOOL_SCHEMAS as DEMO_SCHEMAS, matches_request, parse_calls
from .manager_tools import (
    CONCIERGE_TEXT_CHAT_SYSTEM,
    CONCIERGE_TEXT_SYSTEM,
    TOOL_SCHEMAS as MANAGER_SCHEMAS,
    is_local_conversation,
    is_longform_request,
    is_session_question,
    is_pending_reply,
    is_silent_transcript,
    is_status_request,
    matches_manager_request,
    matches_status_update,
)
from .interrupts import (
    BACKCHANNEL,
    NEXUS,
    NOISE,
    REDIRECT,
    RESUME,
    RESUME_QUESTION,
    SIDE_QUESTION,
    STOP,
    STOP_SENTENCE,
    bridge_text,
    classify_interruption,
    filter_resumed_text,
    history_content,
    rule_kind,
    split_sentences_simple,
)
from .stretch import TimeStretcher

SHORT_REPLY_SAMPLES = 16000 * 5 // 2
SPEECH_RATE = 1.25
# Replies were too quiet (user, 2026-12-18): each spoken sentence is peak-normalised to this level, with the gain capped.
SPEECH_PEAK = 0.89
SPEECH_MAX_GAIN = 4.0
TEXT_MAX_TOKENS = 640
TTS_MAX_CHUNK_CHARS = 400
CHAT_SENTENCE_CAP = 2
LONGFORM_MAX_AUDIO_S = 45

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


_ABBREVIATIONS = {
    "dr", "mr", "mrs", "ms", "prof", "sr", "jr", "st", "vs", "etc", "e.g", "i.e",
    "no", "fig", "approx", "dept", "inc", "ltd", "co", "jan", "feb", "mar", "apr",
    "jun", "jul", "aug", "sep", "sept", "oct", "nov", "dec", "u.s", "u.k",
}


def _is_abbreviation_before(buf: str, dot_index: int) -> bool:
    match = re.search(r"([A-Za-z]+)\.?$", buf[:dot_index])
    if not match:
        return False
    word = match.group(1)
    return word.lower() in _ABBREVIATIONS or len(word) == 1


def _take_sentences(buf: str, final: bool = False):
    """Split complete sentences off a streaming buffer, respecting decimals and abbreviations."""
    sentences = []
    start = 0
    for match in re.finditer(r"[.!?…]+(?=\s|$)", buf):
        end = match.end()
        if end == len(buf) and not final:
            break
        if "." in match.group() and _is_abbreviation_before(buf, match.start()):
            continue
        piece = buf[start:end].strip()
        if piece:
            sentences.append(piece)
        start = end
    rest = buf[start:].lstrip()
    return sentences, rest


def split_sentences(text: str):
    sentences, rest = _take_sentences(text or "", final=True)
    if rest.strip():
        sentences.append(rest.strip())
    return sentences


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
    """Strip think tags and tool-call markup; treat a stray close-think as end of answer."""

    TAGS = ("<think", "</think", "<tool_call")

    def __init__(self):
        self.buf = ""
        self.in_think = False
        self.tool = False
        self.stop = False
        self.seen_text = False
        self.answer = ""
        self.attempt_reset = False

    def _stray_close_think(self):
        """Return True if generation should stop, or reset for a second attempt."""
        text = self.answer.strip()
        if not text or is_filler_sentence(text) or preamble_state(text) in ("yes", "maybe"):
            self.answer = ""
            self.attempt_reset = True
            return False
        self.stop = True
        self.buf = ""
        return True

    def feed(self, delta: str, final: bool = False) -> str:
        self.buf += delta
        out = []

        def emit(text):
            if text:
                out.append(text)
                self.answer += text
                if text.strip():
                    self.seen_text = True

        while self.buf:
            if self.tool or self.stop:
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
                self.buf = self.buf[idx + len("</think"):]
                if self.buf.startswith(">"):
                    self.buf = self.buf[1:]
                self.in_think = False
                continue
            i = self.buf.find("<")
            if i == -1:
                emit(self.buf)
                self.buf = ""
                break
            if i > 0:
                emit(self.buf[:i])
                self.buf = self.buf[i:]
            if any(len(self.buf) < len(tag) and tag.startswith(self.buf) for tag in self.TAGS):
                if final:
                    self.buf = ""
                break
            matched = next((tag for tag in self.TAGS if self.buf.startswith(tag)), None)
            if matched is None:
                emit("<")
                self.buf = self.buf[1:]
                continue
            if matched == "</think":
                if len(self.buf) == len("</think"):
                    if not final:
                        break
                    self.buf = ""
                elif self.buf[len("</think")] == ">":
                    self.buf = self.buf[len("</think") + 1:]
                else:
                    self.buf = self.buf[len("</think"):]
                if self._stray_close_think():
                    break
                continue
            j = self.buf.find(">")
            if j == -1:
                if final:
                    self.buf = ""
                break
            self.buf = self.buf[j + 1:]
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
    def __init__(self, tts, voice, rate, cancelled, emit, log=None):
        self.tts = tts
        self.voice = voice
        self.rate = rate
        self.cancelled = cancelled
        self.emit = emit
        self.log = log
        self.spoke = False
        self.output_samples = 0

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
        peak = float(np.max(np.abs(stretched))) if len(stretched) else 0.0
        if peak > 1e-4:
            stretched = stretched * min(SPEECH_MAX_GAIN, SPEECH_PEAK / peak)
        if self.cancelled.is_set():
            return
        if len(stretched):
            pcm = (np.clip(stretched, -1, 1) * 32767).astype("<i2", copy=False).tobytes()
            start = self.output_samples
            self.output_samples += len(stretched)
            if self.log is not None:
                self.log.add(text, start, self.output_samples)
            self.emit(pcm)
            self.spoke = True
        self.emit({"type": "text", "text": text})


def guard_calls(raw_calls, heard, digest, pending, audio, *, manager, short_reply_samples):
    if manager and is_silent_transcript(heard):
        return []
    if manager and digest and is_status_request(heard):
        return [{"function": {"name": "status_update", "arguments": {}}}]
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


def is_core_request(heard):
    """Delegate by default: every non-social turn goes to the Manager."""
    if not isinstance(heard, str) or is_silent_transcript(heard):
        return False
    return not is_local_conversation(heard)


def safety_net(heard, digest, pending, audio, short_reply_samples):
    if not isinstance(heard, str):
        return None
    if is_silent_transcript(heard):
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


DELEGATE_ACK_DELAY_S = 0.4
DELEGATE_ACKS = ("One moment.", "Let me check.", "Checking now.", "Give me a second.")
_ack_lock = threading.Lock()
_ack_counter = itertools.count()


def next_delegate_ack():
    with _ack_lock:
        index = next(_ack_counter)
    return DELEGATE_ACKS[index % len(DELEGATE_ACKS)]


def delegate_with_ack(heard, delegate, speak_all, cancelled, *, ack_delay=None):
    """Start the Manager request immediately; speak one short ack only if it is not quick."""
    delay = DELEGATE_ACK_DELAY_S if ack_delay is None else ack_delay
    result = {}

    def run():
        try:
            result["text"] = delegate(heard)
        except Exception as exc:  # re-raised on the turn thread
            result["error"] = exc

    worker = threading.Thread(target=run, daemon=True, name="lfm-delegate")
    worker.start()
    deadline = time.monotonic() + delay
    while worker.is_alive() and time.monotonic() < deadline:
        if cancelled.is_set():
            return None, ""
        worker.join(timeout=0.02)
    ack = ""
    if worker.is_alive() and not cancelled.is_set():
        ack = next_delegate_ack()
        speak_all(ack)
    while worker.is_alive() and not cancelled.is_set():
        worker.join(timeout=0.02)
    if cancelled.is_set():
        return None, ack
    if "error" in result:
        raise result["error"]
    return result.get("text", ""), ack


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


_OFFER_PATTERNS = (
    re.compile(r"\blet me know if\b", re.I),
    re.compile(r"\blet me know (?:if|when|whether|what)\b", re.I),
    re.compile(r"\bi'?m here (?:and )?(?:ready )?to help\b", re.I),
    re.compile(r"\bfeel free to (?:ask|let me know|reach out)\b", re.I),
    re.compile(r"\bwhat'?s on your mind\b", re.I),
    re.compile(r"\bis there anything else (?:i can help|you need|you'?d like|i can do)\b", re.I),
    re.compile(r"\bhow can i (?:help|assist)\b", re.I),
    re.compile(r"\bwhat can i (?:do|help)[^.?]*for you\b", re.I),
    re.compile(r"\banything else you(?:'d| would) like\b", re.I),
    re.compile(r"\bif you (?:need|have) (?:anything|any other questions|more questions)\b", re.I),
)
_ACK_ONLY = {"sure", "sure thing", "of course", "certainly", "happy to help", "glad to help"}


def is_filler_sentence(sentence):
    """A generic offer or fake-action/preamble sentence that must not be spoken."""
    s = (sentence or "").strip()
    if not s or not re.search(r"[A-Za-z0-9]", s):
        return True
    if preamble_state(s) == "yes":
        return True
    if s.casefold().strip(" .!,;:") in _ACK_ONLY:
        return True
    return any(pattern.search(s) for pattern in _OFFER_PATTERNS)


def filter_spoken_text(text):
    return " ".join(sentence for sentence in split_sentences(text) if not is_filler_sentence(sentence))


class ChatSpeech:
    """Sentence-level local speech: drop filler/fake actions and cap spoken sentences/audio."""

    def __init__(self, speaker, max_sentences=CHAT_SENTENCE_CAP, max_audio_s=None):
        self.speaker = speaker
        self.max_sentences = max_sentences
        rate = getattr(speaker, "rate", None) or 24000
        self.max_samples = int(max_audio_s * rate) if max_audio_s else None
        self.buf = ""
        self.sentences = []
        self.seen_keys = set()
        self.last_sentence = None
        self.cap_reached = False

    def clear(self):
        self.buf = ""
        self.sentences = []
        self.seen_keys = set()
        self.last_sentence = None
        self.cap_reached = False

    def _say(self, sentence):
        if self.cap_reached:
            return
        if is_filler_sentence(sentence):
            return
        key = _chunk_key(sentence)
        if not key or key in self.seen_keys:
            return
        if self.last_sentence is not None and is_near_duplicate_sentence(sentence, self.last_sentence):
            return
        if self.max_samples is not None and getattr(self.speaker, "output_samples", 0) >= self.max_samples:
            self.cap_reached = True
            return
        self.seen_keys.add(key)
        self.last_sentence = sentence
        self.sentences.append(sentence)
        self.speaker.say(sentence)
        if self.max_sentences is not None and len(self.sentences) >= self.max_sentences:
            self.cap_reached = True
        if self.max_samples is not None and getattr(self.speaker, "output_samples", 0) >= self.max_samples:
            self.cap_reached = True

    def feed(self, text):
        self.buf += text
        sentences, self.buf = _take_sentences(self.buf, final=False)
        for sentence in sentences:
            self._say(sentence)

    def finish(self):
        sentences, self.buf = _take_sentences(self.buf, final=True)
        for sentence in sentences:
            self._say(sentence)
        self.buf = ""

    def text(self):
        return " ".join(self.sentences)


def dedupe_sentences(text):
    text = (text or "").strip()
    if not text:
        return ""
    parts = [part.strip() for part in re.split(r"(?<=[.!?…])(?:\s+|(?=[A-Z]))", text) if part.strip()]
    if not parts:
        return text
    seen, kept = set(), []
    for part in parts:
        key = _chunk_key(part)
        if not key or key in seen:
            continue
        if kept and is_near_duplicate_sentence(part, kept[-1]):
            continue
        seen.add(key)
        kept.append(part)
    return " ".join(kept)


def _chunk_key(chunk):
    return " ".join(re.sub(r"[^a-z0-9 ]+", " ", (chunk or "").casefold()).split())


def is_near_duplicate_sentence(first, second):
    """True for the same or almost the same sentence repeated back to back."""
    a, b = _chunk_key(first), _chunk_key(second)
    if not a or not b:
        return False
    if a == b:
        return True
    wa, wb = a.split(), b.split()
    if len(wa) < 2 or len(wb) < 2:
        return False
    if SequenceMatcher(None, wa, wb).ratio() >= 0.85:
        return True
    if SequenceMatcher(None, a, b).ratio() >= 0.85:
        return True
    return (a in b or b in a) and abs(len(wa) - len(wb)) <= 4


def reply_text(engine, audio, history, cancelled, emit, demo=None, delegate=None, digest="", pending=0,
               max_sentences=CHAT_SENTENCE_CAP, interrupt=None):
    """Text pipeline turn. max_sentences caps spoken chat sentences; long-form requests lift the cap."""
    interrupt = interrupt or {}
    partial = interrupt.get("partial")
    speaking = bool(interrupt.get("speaking"))
    resume_pending = bool(interrupt.get("resume_pending"))
    stale = bool(interrupt.get("stale"))
    manager = delegate is not None
    engine.last_result = {
        "kind": None, "kind_of_reply": "chat", "stack_action": "none",
        "resume_pending": resume_pending, "forget_pending": False,
        "skip_history": False, "longform": False,
    }
    heard = engine.transcribe(audio)
    engine.last_heard = heard
    if cancelled.is_set():
        return None
    engine.last_regenerated = False
    speaker = None

    def speak_all(text):
        nonlocal speaker
        if speaker is None:
            speaker = PhononSpeaker(engine.tts, getattr(engine, "tts_voice", None), engine.output_rate,
                                    cancelled, emit, log=getattr(engine, "current_chunk_log", None))
        for chunk in text_chunks(text):
            if cancelled.is_set():
                return
            speaker.say(chunk)

    kind = None
    if partial is not None:
        if speaking:
            kind = rule_kind(heard, speaking=True, resume_pending=resume_pending)
        else:
            rk = rule_kind(heard, speaking=False, resume_pending=resume_pending)
            kind = rk if rk in (RESUME, STOP) else None
    else:
        rk = rule_kind(heard, speaking=False, resume_pending=resume_pending)
        kind = STOP if rk == STOP else None

    if kind == STOP:
        engine.last_result.update(kind=STOP, stack_action="keep", forget_pending=True, resume_pending=False)
        return ""

    if kind in (BACKCHANNEL, NOISE) and partial is not None and partial.get("unheard_text"):
        text = partial["unheard_text"]
        engine.last_result.update(kind=kind, kind_of_reply="resume", stack_action="pop",
                                  skip_history=True, resume_pending=False)
        speak_all(text)
        return None if cancelled.is_set() else text

    if is_silent_transcript(heard):
        if partial is not None and partial.get("unheard_text"):
            text = partial["unheard_text"]
            engine.last_result.update(kind=NOISE, kind_of_reply="resume", stack_action="pop",
                                      skip_history=True, resume_pending=False)
            speak_all(text)
            return None if cancelled.is_set() else text
        engine.last_raw = ""
        return ""

    # Local chat only handles pure social turns; it never receives Nexus session/project facts.
    status = ""
    if speaker is None:
        speaker = PhononSpeaker(engine.tts, getattr(engine, "tts_voice", None), engine.output_rate,
                                cancelled, emit, log=getattr(engine, "current_chunk_log", None))
    drop_partial = kind == REDIRECT
    if drop_partial:
        engine.last_result.update(kind=REDIRECT, stack_action="clear", resume_pending=False)

    def build_history(stop_partial=None):
        out = []
        for entry in history:
            prev_audio, answer = entry[0], entry[1]
            prev_heard = entry[2] if len(entry) > 2 else None
            if prev_heard is None and prev_audio is not None and not isinstance(prev_audio, str):
                prev_heard = engine.transcribe(prev_audio)
            if prev_heard:
                out.append({"role": "user", "content": prev_heard})
            if answer is not None:
                out.append({"role": "assistant", "content": history_content(answer)})
            if stop_partial is not None and answer is stop_partial:
                break
        return out

    def generate_resume(side_answer=None, *, speak=False):
        if not partial or not partial.get("unheard_text"):
            return ""
        partial_longform = bool(partial.get("longform"))
        cap = 6 if partial_longform else 3
        chat_system = (CONCIERGE_TEXT_CHAT_SYSTEM + status) if manager else DEMO_TEXT_CHAT_SYSTEM
        msgs = [{"role": "system", "content": chat_system}] + build_history(stop_partial=partial)
        msgs.append({"role": "user", "content": heard})
        if side_answer:
            msgs.append({"role": "assistant", "content": side_answer})
        remaining = partial["unheard_text"][:300]
        msgs.append({"role": "user", "content": (
            "Ignore any unrelated later exchange. Continue the interrupted reply above right where it "
            "stopped, starting with a short natural bridge such as 'Anyway,'. Do not repeat any "
            "sentence already spoken and do not restart. "
            f"The words still to say were: {remaining}")})
        prompt_res = engine.processor.apply_chat_template(
            msgs, tokenize=False, add_generation_prompt=True, enable_thinking=False,
        )
        res_san = TextSanitizer()
        raw_res = ""
        kept: list[str] = []
        buf = ""
        heard_sents = partial.get("heard_sentences") or split_sentences(partial.get("heard_text", ""))
        side_sents = split_sentences_simple(side_answer or "")

        def handle_sentences(sentences, final=False):
            nonlocal buf
            for sentence in sentences:
                if len(kept) >= cap:
                    return True
                filtered = filter_resumed_text(sentence, heard_sents, extra_seen=side_sents + kept)
                if not filtered:
                    continue
                text = bridge_text(filtered) if not kept else filtered
                if kept and is_near_duplicate_sentence(text, kept[-1]):
                    continue
                kept.append(text)
                if speak:
                    speak_all(text)
            return len(kept) >= cap

        with mx.stream(generation_stream):
            for result in stream_generate(
                engine.model, engine.processor, prompt_res,
                max_tokens=TEXT_MAX_TOKENS if partial_longform else 200, temperature=0,
            ):
                if cancelled.is_set():
                    return ""
                raw_res += result.text
                cleaned = res_san.feed(result.text)
                if res_san.stop:
                    break
                if cleaned:
                    buf += cleaned
                    sents, buf = _take_sentences(buf, final=False)
                    if handle_sentences(sents):
                        break
        final_clean = res_san.feed("", final=True)
        if final_clean:
            buf += final_clean
        sents, buf = _take_sentences(buf, final=True)
        if buf.strip():
            sents.append(buf.strip())
        handle_sentences(sents, final=True)
        if not kept:
            fallback = partial["unheard_text"].strip()
            gen = " ".join(split_sentences_simple(fallback)[:(4 if partial_longform else 2)]) or fallback
            gen = bridge_text(gen)
            kept.append(gen)
            if speak:
                speak_all(gen)
        return " ".join(kept)

    if kind == RESUME and partial is not None:
        if stale and not partial.get("stale_asked"):
            partial["stale_asked"] = True
            engine.last_result.update(kind=RESUME, kind_of_reply="chat", stack_action="keep", resume_pending=True)
            speak_all(STOP_SENTENCE)
            return None if cancelled.is_set() else STOP_SENTENCE
        engine.last_result.update(kind=RESUME, kind_of_reply="resume", stack_action="pop", resume_pending=False)
        text = generate_resume(speak=True)
        return None if cancelled.is_set() else text

    longform = is_longform_request(heard)
    eff_cap = None if longform else max_sentences
    eff_audio = LONGFORM_MAX_AUDIO_S if longform else None
    engine.last_result["longform"] = longform

    def nexus_followup(kind_of_reply):
        engine.last_result.update(kind=NEXUS, kind_of_reply=kind_of_reply, stack_action="keep",
                                  resume_pending=True)
        speak_all(RESUME_QUESTION)

    ask_after = partial is not None and kind in (SIDE_QUESTION, NEXUS, None)

    def manager_delegate_turn():
        text, ack = delegate_with_ack(heard, delegate, speak_all, cancelled)
        if cancelled.is_set() or text is None:
            return None
        speak_all(text)
        if ask_after:
            nexus_followup("manager")
            text = text + " " + RESUME_QUESTION
        combined = f"{ack} {text}".strip() if ack else text
        return None if cancelled.is_set() else combined

    if manager:
        if is_status_request(heard):
            if digest:
                emit({"type": "tool", "name": "status_update", "text": "Checking"})
                answer = digest[:600]
                speak_all(answer)
                if ask_after:
                    nexus_followup("status")
                    answer = answer + " " + RESUME_QUESTION
                return None if cancelled.is_set() else answer
            return manager_delegate_turn()
        if pending > 0 and len(audio) <= engine.short_reply_samples and is_pending_reply(heard):
            return manager_delegate_turn()
        if not is_local_conversation(heard):
            return manager_delegate_turn()

    side_note = ("\n\nThe user interrupted you with a side question. Answer their question in at most "
                 "two short sentences only; do not continue or repeat the interrupted reply."
                 if partial is not None and kind == SIDE_QUESTION else "")
    system = ((CONCIERGE_TEXT_SYSTEM + status) if manager else DEMO_TEXT_SYSTEM) + side_note
    messages = [{"role": "system", "content": system}] + build_history()
    messages.append({"role": "user", "content": heard})
    schemas = MANAGER_SCHEMAS if manager else DEMO_SCHEMAS
    prompt = engine.processor.apply_chat_template(
        messages, tokenize=False, add_generation_prompt=True, enable_thinking=False, tools=schemas,
    )
    safety = safety_net(heard, digest, pending, audio, engine.short_reply_samples) if manager else None
    speak_local = safety is None
    sanitizer = TextSanitizer()
    chat_speech = ChatSpeech(speaker, eff_cap, max_audio_s=eff_audio)
    raw = ""

    def regenerate_chat():
        engine.last_regenerated = True
        chat_system = ((CONCIERGE_TEXT_CHAT_SYSTEM + status) if manager else DEMO_TEXT_CHAT_SYSTEM) + side_note
        chat_messages = [{"role": "system", "content": chat_system}] + messages[1:]
        chat_prompt = engine.processor.apply_chat_template(
            chat_messages, tokenize=False, add_generation_prompt=True, enable_thinking=False,
        )
        regen_sanitizer = TextSanitizer()
        regen_speech = ChatSpeech(speaker, eff_cap, max_audio_s=eff_audio)
        with mx.stream(generation_stream):
            for result in stream_generate(
                engine.model, engine.processor, chat_prompt, max_tokens=TEXT_MAX_TOKENS, temperature=0,
            ):
                if cancelled.is_set():
                    return None
                cleaned = regen_sanitizer.feed(result.text)
                if regen_sanitizer.attempt_reset:
                    regen_sanitizer.attempt_reset = False
                    regen_speech.clear()
                    continue
                if regen_sanitizer.tool:
                    continue
                regen_speech.feed(cleaned)
                if regen_speech.cap_reached or regen_sanitizer.stop:
                    break
        if cancelled.is_set():
            return None
        cleaned = regen_sanitizer.feed("", final=True)
        if regen_sanitizer.attempt_reset:
            regen_sanitizer.attempt_reset = False
            regen_speech.clear()
        elif not regen_sanitizer.tool:
            regen_speech.feed(cleaned)
            regen_speech.finish()
        return regen_speech.text()

    with mx.stream(generation_stream):
        for result in stream_generate(
            engine.model, engine.processor, prompt, max_tokens=TEXT_MAX_TOKENS, temperature=0,
        ):
            if cancelled.is_set():
                return None
            raw += result.text
            cleaned = sanitizer.feed(result.text)
            if sanitizer.attempt_reset:
                sanitizer.attempt_reset = False
                chat_speech.clear()
                speak_local = True
                continue
            if sanitizer.tool:
                chat_speech.clear()
                speak_local = False
            elif speak_local:
                chat_speech.feed(cleaned)
            if chat_speech.cap_reached or sanitizer.stop:
                break
    if cancelled.is_set():
        return None
    cleaned = sanitizer.feed("", final=True)
    if sanitizer.attempt_reset:
        sanitizer.attempt_reset = False
        chat_speech.clear()
        speak_local = True
    elif sanitizer.tool:
        chat_speech.clear()
        speak_local = False
    elif speak_local:
        chat_speech.feed(cleaned)
        chat_speech.finish()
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
            if ask_after:
                nexus_followup("status")
                answer = answer + " " + RESUME_QUESTION
            return None if cancelled.is_set() else answer
        if manager:
            return manager_delegate_turn()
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

    def finish_local(answer_text):
        if partial is not None and kind == SIDE_QUESTION and not drop_partial:
            engine.last_result.update(kind=SIDE_QUESTION, kind_of_reply="chat", stack_action="pop",
                                      resume_pending=False)
            cont = generate_resume(side_answer=answer_text, speak=True)
            if cont:
                if cancelled.is_set():
                    return None
                answer_text = answer_text + " " + cont
        return answer_text

    had_tool_markup = sanitizer.tool or "<tool_call>" in raw_clean
    answer = chat_speech.text()
    usable = not had_tool_markup and bool(answer) and speaker.spoke
    if not usable:
        regenerated = regenerate_chat()
        if cancelled.is_set():
            return None
        if regenerated:
            out = finish_local(regenerated)
            return None if cancelled.is_set() else out
        answer = "I didn't catch that. Could you say it again?"
        if not speaker.spoke:
            speak_all(answer)
        return None if cancelled.is_set() else answer
    if not speaker.spoke:
        speak_all(answer)
    out = finish_local(answer)
    return None if cancelled.is_set() else out
