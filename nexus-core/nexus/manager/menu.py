"""The tier-1 action menu Core sends to the local LFM voice, and the resolution of a pick from it.

Every line has a private binding (session, request, option, decision) that is never sent. The LFM only
returns ``{version, n}``; Core re-resolves that against a freshly built menu, so a stale pick is a Luna turn.
"""
from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any

from . import context as ctx
from . import stage as cards
from .redact import redact
from .retrieval import _fold, _token_similarity, _tokens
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
RELAY_SIMILARITY = 0.8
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

    def wire(self) -> dict[str, Any]:
        return {"n": self.n, "text": self.text, "kind": self.kind}


@dataclass(frozen=True)
class Menu:
    version: str
    lines: tuple[MenuLine, ...]

    def wire(self) -> dict[str, Any]:
        return {"type": "menu", "version": self.version, "lines": [line.wire() for line in self.lines]}

    def line(self, n: Any) -> MenuLine | None:
        if not isinstance(n, int) or isinstance(n, bool):
            return None
        return next((line for line in self.lines if line.n == n), None)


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
    digest = hashlib.sha256(json.dumps([[line.n, line.text, line.kind] for line in lines]).encode()).hexdigest()[:12]
    return Menu(f"m_{digest}", lines)


def _words(text: str) -> list[str]:
    return re.sub(r"[^\w]+", " ", _fold(text)).split()


def _name_tokens(handle: str, title: str) -> set[str]:
    spelled = f"{handle} {title}".replace("-", " ").replace("_", " ")
    return {t for t in _words(spelled) if len(t) >= 3 and t not in FILLER and t not in GENERIC}


def _names(words: list[str], names: set[str]) -> bool:
    return any(_token_similarity(w, n)[0] >= RELAY_SIMILARITY for w in words if len(w) >= 3 for n in names)


def names_other_session(binding: Binding, heard: str, world: list[tuple[str, str, str]]) -> bool:
    """Whether the heard words fuzzily name a session other than the binding's target."""
    words = _words(heard)
    mine = _name_tokens(binding.handle, binding.title)
    for session_id, handle, title in world:
        if session_id == binding.session_id:
            continue
        theirs = _name_tokens(handle, title) - mine
        if theirs and _names(words, theirs):
            return True
    return False


def guard(binding: Binding, heard: str, world: list[tuple[str, str, str]] | None = None) -> bool:
    """Cheap words check before Core acts on the LFM's pick."""
    if world and names_other_session(binding, heard, world):
        return False
    words = _words(heard)
    if binding.action == "answer":
        label = _words(binding.label)
        if label and any(words[i:i + len(label)] == label for i in range(len(words) - len(label) + 1)):
            return True
        number = binding.option_number or 0
        names = ORDINALS.get(number, ())
        return str(number) in words or any(name in words for name in names)
    if binding.action == "relay":
        names = [t for t in (*_words(binding.handle.replace("-", " ").replace("_", " ")), *_words(binding.title))
                 if len(t) >= 3]
        return any(_token_similarity(w, n)[0] >= RELAY_SIMILARITY for w in words if len(w) >= 3 for n in names)
    if binding.action == "decide":
        heard_set = set(_tokens(heard))
        says_yes = bool(heard_set & AFFIRMATIVE) or {"do", "it"} <= heard_set
        says_no = bool(heard_set & DENY_WORDS)
        return (says_no and not says_yes) if binding.allow is False else (says_yes and not says_no)
    return True


def resolve(svc: ManagerService, choice: Any, heard: str) -> Binding | None:
    """The local action for a delegate's ``choice``, or None for a normal Luna turn."""
    if not isinstance(choice, dict):
        return None
    try:
        menu = build_menu(svc)
    except Exception:  # noqa: BLE001 - no menu, no local action
        return None
    if choice.get("version") != menu.version:
        return None
    line = menu.line(choice.get("n"))
    if line is None or line.kind != "act" or line.binding is None:
        return None
    world = [(r.session_id, r.handle, r.title) for r in svc.world()]
    return line.binding if guard(line.binding, heard, world) else None
