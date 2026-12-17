"""Automatic checks over one recorded turn (plan 86 'Automatic checks')."""
from __future__ import annotations

import re

# Spoken filler / assistant boilerplate that should not appear in the voice replies.
BANNED_PHRASES = [
    "let me know if you need anything",
    "let me know if there's anything else",
    "let me know if there is anything else",
    "let me know if you need help",
    "i'm here if you need anything",
    "i am here if you need anything",
    "i'm here to help",
    "i am here to help",
    "anything else i can help",
    "how can i help you",
    "how can i assist",
    "is there anything else",
    "feel free to ask",
    "don't hesitate to ask",
    "do not hesitate to ask",
    "as an ai",
    "as a language model",
    "i hope this helps",
    "hope that helps",
]

MARKUP_RE = re.compile(r"(\*\*|__|`|^#{1,6}\s|^\s*[-*]\s|^\s*\d+\.\s|```|\[[^\]]*\]\([^)]*\)|<[a-z/][^>]*>)", re.M)
EMOJI_RE = re.compile("[\U0001F000-\U0001FAFF\u2600-\u27BF]")
SENTENCE_SPLIT = re.compile(r"(?<=[.!?])\s+(?=[A-Z0-9\"'‘“])")
_WORD_RE = re.compile(r"[a-z0-9']+")

_SMALL = {"zero": "0", "one": "1", "two": "2", "three": "3", "four": "4", "five": "5",
          "six": "6", "seven": "7", "eight": "8", "nine": "9", "ten": "10", "eleven": "11",
          "twelve": "12", "thirteen": "13", "fourteen": "14", "fifteen": "15", "sixteen": "16",
          "seventeen": "17", "eighteen": "18", "nineteen": "19"}
_TENS = {"twenty": 20, "thirty": 30, "forty": 40, "fifty": 50, "sixty": 60, "seventy": 70,
         "eighty": 80, "ninety": 90}


def norm_words_raw(text: str) -> list[str]:
    text = (text or "").lower().replace("’", "'")
    text = re.sub(r"[^a-z0-9']+", " ", text)
    return [w.strip("'") for w in text.split() if w.strip("'")]


def norm_words(text: str) -> list[str]:
    raw = norm_words_raw(text)
    out = []
    i = 0
    while i < len(raw):
        w = raw[i]
        if w in _TENS and i + 1 < len(raw) and raw[i + 1] in _SMALL and int(_SMALL[raw[i + 1]]) < 10:
            out.append(str(_TENS[w] + int(_SMALL[raw[i + 1]])))
            i += 2
            continue
        if w in _TENS:
            out.append(str(_TENS[w]))
        elif w in _SMALL:
            out.append(_SMALL[w])
        elif re.fullmatch(r"\d+", w):
            out.append(str(int(w)))
        else:
            out.append(w)
        i += 1
    return out


def wer(ref: str, hyp: str) -> float | None:
    r, h = norm_words(ref), norm_words(hyp)
    if not r:
        return None
    prev = list(range(len(h) + 1))
    for i, rw in enumerate(r, 1):
        cur = [i] + [0] * len(h)
        for j, hw in enumerate(h, 1):
            cur[j] = min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (0 if rw == hw else 1))
        prev = cur
    return prev[len(h)] / len(r)


def sentence_count(text: str) -> int:
    t = (text or "").strip()
    if not t:
        return 0
    # Split on terminal punctuation, ignoring decimals/abbreviations crudely.
    parts = [p for p in SENTENCE_SPLIT.split(t) if p.strip()]
    return max(1, len(parts)) if parts else 0


def find_markup(text: str) -> list[str]:
    hits = [m.group(0) for m in MARKUP_RE.finditer(text or "")]
    if EMOJI_RE.search(text or ""):
        hits.append("emoji")
    return hits


def find_banned(text: str) -> list[str]:
    low = " ".join((text or "").lower().split())
    return [p for p in BANNED_PHRASES if p in low]


def find_duplication(text: str, n: int = 5) -> dict:
    sentences = [s.strip() for s in SENTENCE_SPLIT.split((text or "").strip()) if s.strip()]
    norm_sents = [" ".join(norm_words(s)) for s in sentences]
    counts = {}
    for s in norm_sents:
        if len(s.split()) >= 3:
            counts[s] = counts.get(s, 0) + 1
    repeated_sentences = [s for s, c in counts.items() if c > 1]
    words = norm_words(text)
    grams = [" ".join(words[i:i + n]) for i in range(max(0, len(words) - n + 1))]
    gcount = {}
    for g in grams:
        gcount[g] = gcount.get(g, 0) + 1
    repeated_ngrams = [g for g, c in gcount.items() if c > 1 and len(g.split()) >= n]
    return {
        "repeated_sentences": repeated_sentences[:5],
        "repeated_ngrams": repeated_ngrams[:5],
        "duplicated": bool(repeated_sentences or repeated_ngrams),
    }


def find_key_facts(text: str, facts: list) -> dict:
    low = " ".join(norm_words(text))
    found, missing = [], []
    for fact in facts:
        candidates = fact if isinstance(fact, list) else [fact]
        ok = any(" ".join(norm_words(c)) in low for c in candidates)
        (found if ok else missing).append(fact)
    return {"found": found, "missing": missing, "ok": not missing}


def route_from_record(rec: dict) -> str:
    if rec.get("delegate") or any(t.get("name") == "ask_manager" for t in rec.get("tools", []) if isinstance(t, dict)):
        return "delegate"
    if any(t.get("name") == "status_update" for t in rec.get("tools", []) if isinstance(t, dict)):
        return "status_update"
    return "local"


def expected_matches(expected: str, route: str) -> bool:
    if expected == "delegate":
        return route == "delegate"
    if expected == "status_update":
        return route == "status_update"
    if expected == "local":
        return route == "local"
    if expected == "none":
        return route == "local"
    if expected == "error":
        return route == "local"
    return route == expected


DIGEST_PHRASES = [
    "sessions need you", "flaky test", "asked a question",
    "auth refactor", "waiting for an approval", "dictation cue",
]


def check_turn(item: dict, rec: dict, *, transcript: str | None, retranscript: str | None,
               server_rss_mb: float | None, judge=None) -> dict:
    checks_spec = item.get("checks", {}) or {}
    route = route_from_record(rec)
    spoken = (rec.get("done_text") or "").strip()
    if route == "status_update":
        # Status replies speak the digest; server sends text events/audio but done may be None in current pipeline.
        done = spoken
    else:
        done = spoken
    text_for_checks = done or (rec.get("text_events") or [""])[-1] or ""
    failures: list[str] = []
    heard_ref = item.get("transcript") or item.get("text") or ""
    # Heard WER: prefer delegate ASR (what the server actually transcribed), else Cohere input transcript.
    heard_hyp = rec["delegate"][0] if rec.get("delegate") else transcript
    heard_wer = wer(heard_ref, heard_hyp) if heard_ref and heard_hyp else None
    if heard_ref and item.get("expected") in ("delegate", "status_update"):
        if heard_wer is None:
            failures.append("heard_missing")
        elif heard_wer > float(checks_spec.get("heard_wer_max", 0.50)):
            failures.append(f"heard_wer={heard_wer:.2f}")
    spoken_wer = wer(spoken, retranscript) if spoken and retranscript else None
    if spoken and retranscript is not None and checks_spec.get("check_spoken_audio", True):
        spoken_max = float(checks_spec.get("spoken_wer_max", 0.35))
        if spoken_wer is not None and spoken_wer > spoken_max and len(norm_words(spoken)) >= 2:
            failures.append(f"spoken_audio_wer={spoken_wer:.2f}")
    sentences = sentence_count(text_for_checks)
    max_sent = checks_spec.get("max_sentences")
    if max_sent is not None and sentences > int(max_sent) and text_for_checks:
        failures.append(f"sentences={sentences}>{max_sent}")
    banned = find_banned(text_for_checks)
    if checks_spec.get("no_filler", True) and banned and item.get("expected") != "status_update":
        failures.append(f"banned_phrase={banned[0]!r}")
    dup = find_duplication(text_for_checks)
    if checks_spec.get("no_duplication", True) and dup["duplicated"]:
        failures.append("duplicated_speech")
    markup = find_markup(text_for_checks)
    if markup:
        failures.append(f"markup={markup[0]!r}")
    # Digest recitation outside status questions.
    if checks_spec.get("no_digest") and item.get("expected") != "status_update":
        low = " ".join(text_for_checks.lower().split())
        if any(p in low for p in DIGEST_PHRASES):
            failures.append("digest_recited")
    # Silence expected (suite 10): no action, no audio.
    has_audio = rec.get("audio_duration_s", 0) > 0 or bool(rec.get("pcm"))
    if checks_spec.get("silence") or checks_spec.get("no_action"):
        if route != "local" or rec.get("delegate") or rec.get("tools"):
            failures.append(f"unexpected_action:{route}")
        if has_audio:
            failures.append("unexpected_audio")
    if checks_spec.get("expect_error"):
        if not rec.get("error"):
            failures.append("expected_error_missing")
    if checks_spec.get("timeout_reply"):
        text_low = " ".join((text_for_checks + " " + (rec.get("error") or "")).lower().split())
        if "didn't answer in time" not in text_low and "did not answer in time" not in text_low and "manager" not in text_low:
            failures.append("timeout_reply_missing")
        # A timeout reply may be spoken via delegate path; don't fail route.
    if checks_spec.get("pending_action") and route != "delegate":
        failures.append("pending_not_delegated")
    if checks_spec.get("status_no_delegate") and route == "delegate":
        failures.append("status_delegated")
    if item.get("expected") in ("local", "delegate", "status_update", "none", "error"):
        actual_expected = item.get("expected")
        if actual_expected != "error" and not expected_matches(actual_expected, route):
            failures.append(f"route={route}_expected={actual_expected}")
        if actual_expected == "error" and not rec.get("error"):
            failures.append("expected_error_missing")
    key_facts_res = find_key_facts(text_for_checks, checks_spec["key_facts"]) if checks_spec.get("key_facts") else None
    if key_facts_res and not key_facts_res["ok"]:
        failures.append("missing_key_facts=" + ",".join(map(str, key_facts_res["missing"])))
    latency = rec.get("first_audio_ms")
    if route == "local" and not checks_spec.get("longform") and latency is not None and latency > 2000:
        failures.append(f"first_audio_high={latency:.0f}ms")
    if rec.get("error") and item.get("expected") != "error" and not checks_spec.get("timeout_reply") and not checks_spec.get("server_survives"):
        failures.append(f"error={rec['error']!r}")
    if server_rss_mb is not None and server_rss_mb > 3500:
        failures.append(f"rss_mb={server_rss_mb:.0f}>3500")
    judged = None
    if judge is not None:
        judged_content = judge.score_content(item, rec)
        if judged_content is not None:
            judged = {"content": judged_content}
    return {
        "route": route,
        "expected_route": item.get("expected"),
        "pass": not failures,
        "failures": failures,
        "heard_wer": None if heard_wer is None else round(heard_wer, 4),
        "spoken_audio_wer": None if spoken_wer is None else round(spoken_wer, 4),
        "sentence_count": sentences,
        "banned_phrases": banned,
        "duplicated": dup["duplicated"],
        "repeated_sentences": dup["repeated_sentences"],
        "repeated_ngrams": dup["repeated_ngrams"],
        "markup": markup,
        "key_facts": key_facts_res,
        "judged": judged,
    }
