"""Shared, model-independent interruption handling for the Manager voice (plan 86 step 4).

Per-turn spoken chunk log, mapping played_ms to what the user heard, the rule-based
interruption classifier, partial history rendering and the resumable-reply stack.
Nothing here calls a model.
"""
from __future__ import annotations

from dataclasses import dataclass, field
import re
import time

from .manager_tools import is_silent_transcript

STOP = "stop"
SIDE_QUESTION = "side_question"
REDIRECT = "redirect"
NEXUS = "nexus"
BACKCHANNEL = "backchannel"
NOISE = "noise"
RESUME = "resume"

STOP_SENTENCE = "Do you want me to finish the story?"
RESUME_QUESTION = "Shall I go on with the story?"


@dataclass
class SpokenChunk:
    text: str
    start_sample: int
    end_sample: int


@dataclass
class HeardSplit:
    played_ms: float
    estimated: bool
    total_ms: float
    heard_text: str
    unheard_text: str
    cut_sentence: str = ""
    cut_words_heard: int = 0
    cut_words_total: int = 0
    heard_sentences: list[str] = field(default_factory=list)
    unheard_sentences: list[str] = field(default_factory=list)


def _split_words(text: str) -> list[str]:
    return re.findall(r"\S+", (text or "").strip())


class ChunkLog:
    """The text of each spoken chunk and its output sample range (after stretch)."""

    def __init__(self, rate: int):
        self.rate = int(rate) if rate else 24000
        self.chunks: list[SpokenChunk] = []

    def add(self, text: str, start_sample: int, end_sample: int) -> None:
        text = (text or "").strip()
        if not text:
            return
        self.chunks.append(SpokenChunk(text, int(start_sample), int(end_sample)))

    @property
    def total_samples(self) -> int:
        return self.chunks[-1].end_sample if self.chunks else 0

    @property
    def total_ms(self) -> float:
        return self.total_samples * 1000.0 / self.rate if self.rate else 0.0

    def estimate_played_ms(self, started_at: float | None, now: float | None = None) -> float:
        if started_at is None:
            return 0.0
        now = time.monotonic() if now is None else now
        return max(0.0, min(self.total_ms, (now - started_at) * 1000.0))

    def split(self, played_ms: float | None = None, *, started_at: float | None = None,
              now: float | None = None) -> HeardSplit:
        estimated = played_ms is None
        if played_ms is None:
            played_ms = self.estimate_played_ms(started_at, now)
        played_ms = max(0.0, min(float(played_ms), self.total_ms))
        pos = played_ms / 1000.0 * self.rate
        heard_sentences: list[str] = []
        unheard_sentences: list[str] = []
        cut_sentence = ""
        cut_words_heard = cut_words_total = 0
        for chunk in self.chunks:
            if chunk.end_sample <= pos:
                heard_sentences.append(chunk.text)
                continue
            if chunk.start_sample >= pos:
                unheard_sentences.append(chunk.text)
                continue
            words = _split_words(chunk.text)
            span = max(1, chunk.end_sample - chunk.start_sample)
            fraction = max(0.0, min(1.0, (pos - chunk.start_sample) / span))
            heard_n = int(fraction * len(words) + 0.5)
            cut_sentence, cut_words_total, cut_words_heard = chunk.text, len(words), heard_n
            # The cut sentence is resumed from its sentence boundary; only fully played
            # sentences are in heard_sentences, so no heard sentence is repeated.
            unheard_sentences.append(chunk.text)
        return HeardSplit(
            played_ms=round(played_ms, 1),
            estimated=estimated,
            total_ms=round(self.total_ms, 1),
            heard_text=" ".join(s.strip() for s in heard_sentences if s.strip()),
            unheard_text=" ".join(s.strip() for s in unheard_sentences if s.strip()),
            cut_sentence=cut_sentence,
            cut_words_heard=cut_words_heard,
            cut_words_total=cut_words_total,
            heard_sentences=heard_sentences,
            unheard_sentences=unheard_sentences,
        )


def make_partial(split: HeardSplit, *, kind: str = "chat", reply_kind: str = "chat",
                 longform: bool = False, created_at: float | None = None,
                 turn_id: int | None = None) -> dict:
    return {
        "heard_text": split.heard_text,
        "unheard_text": split.unheard_text,
        "heard_sentences": list(split.heard_sentences),
        "kind": kind,
        "reply_kind": reply_kind,
        "interrupted": True,
        "estimated_played_ms": split.estimated,
        "played_ms": split.played_ms,
        "longform": longform,
        "created_at": time.monotonic() if created_at is None else created_at,
        "turns_since": 0,
        "turn_id": turn_id,
    }


def update_partial(partial: dict, split: HeardSplit, *, kind: str | None = None) -> None:
    partial["heard_text"] = split.heard_text
    partial["unheard_text"] = split.unheard_text
    partial["heard_sentences"] = list(split.heard_sentences)
    partial["played_ms"] = split.played_ms
    partial["estimated_played_ms"] = split.estimated
    if kind:
        partial["kind"] = kind


def history_content(answer) -> str:
    """Model-facing assistant content: heard text plus the interrupted marker."""
    if isinstance(answer, dict):
        heard = (answer.get("heard_text") or "").strip()
        unheard = (answer.get("unheard_text") or "").strip()
        if unheard:
            return f"{heard} [interrupted here; not yet said: {unheard[:300]}]".strip()
        return f"{heard} [interrupted here]".strip()
    return answer or ""


def late_intro(request: str, max_words: int = 8) -> str:
    """Short spoken intro for a late Manager answer: About <request clipped to <= 8 words>: """
    words = re.findall(r"[^\s,.;:!?]+", (request or "").strip())
    clipped = " ".join(words[:max_words])
    return f"About {clipped}: " if clipped else "About that: "


def _norm(text: str) -> str:
    s = (text or "").casefold().replace("\u2019", "'")
    s = re.sub(r"[^a-z0-9'\- ]+", " ", s)
    s = re.sub(r"\s+", " ", s).strip()
    return s


_BACKCHANNELS = {
    "mm", "mm hm", "mmhm", "mm-hm", "mm-hmm", "mhm", "mm hmm", "uh huh", "uh-huh", "uhhuh", "yeah", "yeah yeah",
    "right", "right right", "okay", "ok", "okay okay", "sure", "yep", "yes", "yes yes", "alright",
    "got it", "i see",
}

_STOP_RE = re.compile(
    r"^(?:(?:okay|ok|alright|oh|no|just|please|now)\s+)*"
    r"(?:stop(?:\s+(?:it|that|now|please|talking|the story))*|"
    r"enough|that'?s enough|that is enough|okay enough|okay that'?s enough|"
    r"never\s*mind|nevermind|shh+|shush+|be quiet|quiet|shut up|silence|"
    r"wait(?:\s+(?:a\s+)?(?:moment|minute|min|second|sec|bit))?|hold on|hold up)"
    r"(?:\s+(?:please|now|thanks|thank you|okay|ok|enough))*$"
)

_RESUME_RE = re.compile(
    r"^(?:(?:okay|ok|so|and|now|please|yes)\s+)*"
    r"(?:go on(?:\s+with\s+(?:it|the story|that))?|carry on(?:\s+with\s+(?:it|the story))?|"
    r"continue(?:\s+(?:with\s+)?(?:it|the story|please))?|keep going|go ahead|as you were|"
    r"where were you|where was i|what were you saying|you were saying|"
    r"finish (?:it|the story|that)|back to (?:the story|it)|"
    r"(?:go on|carry on|continue) from where you (?:were|left off))"
    r"(?:\s+(?:please|now))*$"
)

_REDIRECT_START_RE = re.compile(
    r"^(?:no|nope|actually|instead|make it|change it|change that|forget (?:that|it)|"
    r"don'?t|do not|stop that and|shorter|longer|more detail|less detail|too long|too short|"
    r"another one|different|tell me about|i meant|i mean)\b"
)
_REDIRECT_CONTAINS_RE = re.compile(r"\binstead\b|\bnot that\b|\bmake it\b|\btoo long\b|\bshorter\b")


def rule_kind(heard: str, *, speaking: bool = True, resume_pending: bool = False) -> str:
    """Rule-based interruption classification (no model call)."""
    norm = _norm(heard)
    if not norm:
        return NOISE
    if _STOP_RE.match(norm):
        return STOP
    if _RESUME_RE.match(norm):
        return RESUME
    if resume_pending and norm in {"yes", "yeah", "yep", "sure", "please", "yes please", "okay", "ok", "go on"}:
        return RESUME
    if speaking and norm in _BACKCHANNELS:
        return BACKCHANNEL
    if is_silent_transcript(heard):
        return NOISE
    words = norm.split()
    if _REDIRECT_START_RE.match(norm) or (len(words) >= 2 and _REDIRECT_CONTAINS_RE.search(norm)):
        return REDIRECT
    return SIDE_QUESTION


def classify_interruption(heard: str, *, has_tool_call: bool = False, speaking: bool = True,
                          resume_pending: bool = False) -> str:
    """Classify the interrupting utterance; the normal router decides I4 via has_tool_call."""
    kind = rule_kind(heard, speaking=speaking, resume_pending=resume_pending)
    if kind == SIDE_QUESTION and has_tool_call:
        return NEXUS
    return kind


def split_sentences_simple(text: str) -> list[str]:
    parts = re.split(r"(?<=[.!?…])\s+|\n+", (text or "").strip())
    return [p.strip() for p in parts if p.strip()]


def _sentence_key(text: str) -> str:
    return " ".join(re.sub(r"[^a-z0-9 ]+", " ", (text or "").casefold()).split())


def filter_resumed_text(generated: str, heard_sentences: list[str], *, extra_seen: list[str] | None = None) -> str:
    """Drop sentences that repeat anything already heard (or an earlier resume sentence)."""
    seen = {_sentence_key(s) for s in (heard_sentences or []) if _sentence_key(s)}
    for s in extra_seen or []:
        key = _sentence_key(s)
        if key and len(key.split()) >= 3:
            seen.add(key)
    kept: list[str] = []
    for sentence in split_sentences_simple(generated):
        key = _sentence_key(sentence)
        if not key:
            continue
        keys = [key]
        stripped = _sentence_key(_BRIDGE_LEAD_RE.sub("", sentence, count=1))
        if stripped and stripped != key:
            keys.append(stripped)
        if any(k in seen for k in keys):
            continue
        if any(len(h.split()) >= 4 and k.startswith(h) for k in keys for h in seen if h):
            continue
        seen.add(key)
        kept.append(sentence)
    return " ".join(kept)


_BRIDGE_RE = re.compile(
    r"^(?:anyway|so|meanwhile|continuing|back to|as i was saying|where was i|now,? where were we|"
    r"to continue|and so|resuming|earlier|before that|where we left off)\b", re.I)
_BRIDGE_LEAD_RE = re.compile(
    r"^(?:anyway|so|meanwhile|continuing|back to|as i was saying|where was i|now,? where were we|"
    r"to continue|and so|resuming|earlier|before that|where we left off)[,;:\s-]+", re.I)


def starts_with_bridge(text: str) -> bool:
    return bool(_BRIDGE_RE.match((text or "").strip()))


def bridge_text(text: str, *, prefix: str = "Anyway, ") -> str:
    """Give a resume a short spoken bridge when the model did not add one."""
    t = (text or "").strip()
    if not t or starts_with_bridge(t):
        return t
    return prefix + t


def push_resumable(stack: list[dict], partial: dict, limit: int = 2) -> None:
    stack.append(partial)
    del stack[:-limit]


def top_resumable(stack: list[dict]) -> dict | None:
    return stack[-1] if stack else None


def pop_resumable(stack: list[dict]) -> dict | None:
    return stack.pop() if stack else None


def is_stale(partial: dict | None, *, now: float | None = None, unrelated_turns: int | None = None,
             max_age_s: float = 120.0, max_turns: int = 3) -> bool:
    if not partial:
        return False
    now = time.monotonic() if now is None else now
    created = partial.get("created_at")
    if created is not None and now - created > max_age_s:
        return True
    turns = partial.get("turns_since", 0) if unrelated_turns is None else unrelated_turns
    return turns >= max_turns
