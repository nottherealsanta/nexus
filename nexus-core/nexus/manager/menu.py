"""Tier 1: the candidate actions Core could run itself, and the deterministic matcher that picks one.

Core never sends this list to the LFM server. For each ``delegate`` it matches the heard transcript against the
candidate bindings (session, request, option, decision) and acts only when exactly one action matches.
"""
from __future__ import annotations

import itertools
import re
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from . import context as ctx
from . import stage as cards
from .redact import redact
from .retrieval import _fold, _token_similarity
from .tools import AFFIRMATIVE, FILLER, NEGATIVE

if TYPE_CHECKING:
    from .service import ManagerService

MAX_RELAY = 5
FIXED = (
    ("start a new session", "luna"),
    ("what's up / status update", "status"),
    ("something else: find, summarise, open, web, weather, multi-step", "luna"),
    ("just chatting, no action", "chat"),
)
ORDINALS = {1: ("one", "first"), 2: ("two", "second"), 3: ("three", "third"), 4: ("four", "fourth"),
            5: ("five", "fifth"), 6: ("six", "sixth"), 7: ("seven", "seventh"), 8: ("eight", "eighth"),
            9: ("nine", "ninth")}
SIMILARITY = 0.8
LABEL_SIMILARITY = 0.7
GENERIC = frozenset({"session", "sessions", "for", "with", "use", "new", "fix", "add"})
DENY_WORDS = NEGATIVE | {"block"}


@dataclass(frozen=True)
class Binding:
    action: str  # answer | decide | relay
    session_id: str
    handle: str
    request_id: str | None = None
    question_id: str | None = None
    option_id: str | None = None
    option_number: int | None = None
    label: str = ""
    allow: bool | None = None
    summary: str = ""
    title: str = ""


@dataclass(frozen=True)
class MenuLine:
    n: int
    text: str
    kind: str
    binding: Binding | None = field(default=None, compare=False)


@dataclass(frozen=True)
class Menu:
    lines: tuple[MenuLine, ...]


def _flat(text: str, limit: int = 80) -> str:
    out = " ".join(redact(text).split())
    return out if len(out) <= limit else out[: limit - 1].rstrip() + "…"


def build_menu(svc: ManagerService) -> Menu:
    tools = svc.tools
    runtime = svc.runtime
    rows = [r for r in svc.world() if not r.archived]
    by_column = ctx.columns(rows)
    ordered = [*by_column["needs_you"], *by_column["running"], *by_column["finished"]]
    entries: list[tuple[str, str, Binding | None]] = []
    seen: set[tuple[str, str]] = set()
    for row in ordered:
        session = svc.store.session(row.session_id)
        if session is None:
            continue
        approvals, questions = tools._pending(session)
        handle = tools._handle(session)
        for request in questions:
            if len([q for q in request.get("questions", []) if isinstance(q, dict)]) != 1:
                continue  # a multi-question request is Luna's
            for question in request.get("questions", []):
                if not isinstance(question, dict):
                    continue
                options = [o for o in question.get("options", []) if isinstance(o, dict)]
                for number, option in enumerate(options, 1):
                    label = _flat(str(option.get("label") or ""))
                    if not label or (request["id"], str(option.get("id"))) in seen:
                        continue
                    seen.add((request["id"], str(option.get("id"))))
                    entries.append((f"answer {handle}'s question: {label}", "act", Binding(
                        "answer", session.id, handle, request["id"], str(question.get("id")),
                        str(option.get("id")), number, label, title=session.title or "")))
        for request in approvals:
            approval_id = next((k for k, (sid, _, r) in runtime.approvals.items() if r is request), None)
            if approval_id is None or ("a", approval_id) in seen:
                continue
            seen.add(("a", approval_id))
            summary = _flat(cards.approval(session_id=request["session_id"], handle="", approval_id=approval_id,
                                           request=request)["summary"])
            for allow, verb in ((True, "allow"), (False, "deny")):
                entries.append((f"{verb} {handle} to {summary}", "act",
                                Binding("decide", session.id, handle, approval_id, allow=allow, summary=summary,
                                        title=session.title or "")))
    relayed = 0
    for row in ordered:
        if relayed >= MAX_RELAY:
            break
        session = svc.store.session(row.session_id)
        if session is None or session.archived:
            continue
        handle = tools._handle(session)
        entries.append((f"send your words to session {handle}", "act",
                        Binding("relay", session.id, handle, title=session.title or "")))
        relayed += 1
    for text, kind in FIXED:
        entries.append((text, kind, None))
    lines = tuple(MenuLine(i, text, kind, binding) for i, (text, kind, binding) in enumerate(entries, 1))
    return Menu(lines)


def _words(text: str) -> list[str]:
    return re.sub(r"[^\w]+", " ", _fold(text)).split()


QUANTIFIERS = frozenset({"everything", "all", "every", "any", "anything", "each"})
LEAD = (("can", "you"), ("could", "you"), ("would", "you"), ("please",), ("hey",), ("ok",), ("okay",))
OPENERS = frozenset({"ask", "tell", "remind"})
POLAR = AFFIRMATIVE | DENY_WORDS


def _like(unit: str, name: str) -> bool:
    return len(unit) >= 3 and len(name) >= 3 and _token_similarity(unit, name)[0] >= SIMILARITY


def _units(words: list[str]) -> list[str]:
    """Single words and joins of two or three neighbours ("SQ light" is one word to the model)."""
    return [*words, *("".join(words[i:i + 2]) for i in range(len(words) - 1)),
            *("".join(words[i:i + 3]) for i in range(len(words) - 2))]


def _name_tokens(handle: str, title: str) -> set[str]:
    spelled = f"{handle} {title}".replace("-", " ").replace("_", " ")
    return {t for t in _words(spelled) if len(t) >= 3 and t not in FILLER and t not in GENERIC}


def named_sessions(words: list[str], world: list[tuple[str, str, str]], *, strong_only: bool = False) -> set[str]:
    """Sessions the words fuzzily name. A session whose whole name was heard outranks one named by a single word."""
    strong: set[str] = set()
    weak: set[str] = set()
    for session_id, handle, title in world:
        tokens = _name_tokens(handle, title)
        hit = {t for t in tokens if any(_like(w, t) for w in words)}
        if hit and hit == tokens:
            strong.add(session_id)
        elif hit:
            weak.add(session_id)
    return strong if strong_only else strong or weak


def _strip_lead(words: list[str]) -> list[str]:
    rest = list(words)
    while True:
        lead = next((p for p in LEAD if tuple(rest[:len(p)]) == p), None)
        if lead is None:
            return rest
        rest = rest[len(lead):]


def opens_with_request(words: list[str]) -> bool:
    """Starts like "ask ...", "tell ...", "say to ...", "let ... know", "check with ...", "remind ..."."""
    rest = _strip_lead(words)
    if not rest:
        return False
    if rest[0] in OPENERS:
        return rest[1:2] not in (["me"], ["us"], ["myself"])  # "tell me about ..." asks Luna, it does not relay
    if rest[0] == "say" and rest[1:2] == ["to"]:
        return True
    if rest[0] == "check" and rest[1:2] == ["with"]:
        return True
    return rest[0] == "let" and "know" in rest[1:]


def polarity(words: list[str]) -> str | None:
    heard = set(words)
    yes = bool(heard & AFFIRMATIVE)
    no = bool(heard & DENY_WORDS)
    if no:
        return None if yes else "no"  # "don't do it" is a no; "yes and no" is neither
    return "yes" if yes or {"do", "it"} <= heard else None


def _sound(word: str) -> str:
    return re.sub(r"gh", "", word).rstrip("e")


def _option_matches(binding: Binding, words: list[str], units: list[str], *, numbers: bool) -> bool:
    label = "".join(_words(binding.label))
    # ASR garbles a long option word ("posters" for Postgres, "SQ light" for SQLite): looser than for a session name
    floor = LABEL_SIMILARITY if len(label) >= 6 else SIMILARITY
    if label and any(len(u) >= 3 and _token_similarity(_sound(u), _sound(label), min_similarity=floor)[0] >= floor
                     for u in units):
        return True
    if not numbers:
        return False
    number = binding.option_number or 0
    cardinal, ordinal = ORDINALS.get(number, ("", ""))
    after_option = [w for prev, w in itertools.pairwise(words) if prev == "option"]
    return (str(number) in words or ordinal in words or cardinal in after_option
            or (number != 1 and cardinal in words))


def pending_count(svc: ManagerService) -> int:
    """Pending questions and approvals that have been shown to the user, so a bare "yes" could act on them."""
    try:
        ids = {b.request_id for line in build_menu(svc).lines if (b := line.binding) is not None
               and b.action in ("answer", "decide") and b.request_id in svc.presented}
    except Exception:  # noqa: BLE001 - a failed count is no pending items
        return 0
    return len(ids)


def match(svc: ManagerService, heard: str) -> Binding | None:
    """The one local action the heard words call for, or None (a normal Luna turn)."""
    try:
        bindings = [line.binding for line in build_menu(svc).lines if line.binding is not None]
        world = [(r.session_id, r.handle, r.title) for r in svc.world()]
    except Exception:  # noqa: BLE001 - no candidates, no local action
        return None
    words = _words(heard)
    if not words:
        return None
    units = _units(words)
    named = named_sessions(words, world)
    opening = opens_with_request(words)
    requests = sum(w in OPENERS for w in words)  # "tell X ... and ask Y ..." is two actions
    found: list[Binding] = []

    answers = [b for b in bindings if b.action == "answer"]
    asking = {b.session_id for b in answers}
    for b in answers:
        if (named - {b.session_id}) or (named and b.session_id not in named) or (not named and len(asking) != 1):
            continue
        if _option_matches(b, words, units, numbers=not opening):
            found.append(b)

    decisions = [b for b in bindings if b.action == "decide"]
    pole = polarity(words)
    bare = set(words) <= FILLER | {"s"}  # no session named: only a short yes or no counts
    if pole and not opening and not (set(words) & QUANTIFIERS) and (named or bare):
        approvals = {b.session_id for b in decisions if b.request_id in svc.presented}
        for b in decisions:
            if b.request_id not in svc.presented or b.allow != (pole == "yes"):
                continue
            if (named - {b.session_id}) or (named and b.session_id not in named) or (not named and len(approvals) != 1):
                continue
            found.append(b)

    strong = named_sessions(words, world, strong_only=True)  # a relay needs the whole name heard
    if not found and opening and requests <= 1 and len(named) == 1 and named <= strong:
        target = next(iter(named))
        pending = any(b.session_id == target for b in (*answers, *decisions))
        asks = _strip_lead(words)[:1] == ["ask"]
        # while something waits on that session only a question to it relays; "tell ..." may be an answer
        for b in bindings:
            if b.action == "relay" and b.session_id == target and not (pending and (not asks or set(words) & POLAR)):
                found.append(b)
    return found[0] if len(found) == 1 else None
