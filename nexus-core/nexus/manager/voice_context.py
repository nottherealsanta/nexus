"""Persistent voice context shared across calls and summarised for compact voice context.

The append-only log lives at ``$NEXUS10_HOME/manager/voice/history.jsonl`` (bounded to the last ~2000
lines). Each line carries a timestamp, the call id, the kind (``user``, ``assistant``, ``delegation``,
``result``) and the text. The latest compaction summary is kept next to it in ``summary.json``.
"""
from __future__ import annotations

import json
import time
from pathlib import Path
from typing import Any

from ..paths import home

HISTORY_LIMIT = 2000
PREVIOUS_CALL_WINDOW_S = 30 * 60  # resume the previous call's messages when it ended under 30 minutes ago
PREVIOUS_CALLS_MAX_AGE_S = 24 * 60 * 60
PREVIOUS_TURNS = 8
TRANSCRIPT_MAX_CHARS = 4000
SUMMARY_MAX_CHARS = 2000


def voice_dir() -> Path:
    return home() / "manager" / "voice"


def history_path() -> Path:
    return voice_dir() / "history.jsonl"


def summary_path() -> Path:
    return voice_dir() / "summary.json"


def append_event(call_id: str, kind: str, text: str, *, ts: float | None = None) -> None:
    """Append one voice event, keeping the log bounded to the last ``HISTORY_LIMIT`` lines."""
    target = history_path()
    record = {"ts": time.time() if ts is None else float(ts), "call_id": str(call_id or ""),
              "kind": kind, "text": str(text or "")}
    try:
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            lines = target.read_text(encoding="utf-8").splitlines()
        except (FileNotFoundError, OSError, UnicodeError):
            lines = []
        lines.append(json.dumps(record, ensure_ascii=False))
        if len(lines) > HISTORY_LIMIT:
            lines = lines[-HISTORY_LIMIT:]
        target.write_text("\n".join(lines) + "\n", encoding="utf-8")
    except OSError:
        return


def read_history(*, limit: int | None = None) -> list[dict[str, Any]]:
    try:
        lines = history_path().read_text(encoding="utf-8").splitlines()
    except (FileNotFoundError, IsADirectoryError, OSError, UnicodeError):
        return []
    if limit is not None:
        lines = lines[-limit:]
    out: list[dict[str, Any]] = []
    for line in lines:
        try:
            item = json.loads(line)
        except ValueError:
            continue
        if isinstance(item, dict) and isinstance(item.get("kind"), str):
            out.append(item)
    return out


def read_summary() -> dict[str, Any] | None:
    try:
        item = json.loads(summary_path().read_text(encoding="utf-8"))
    except (FileNotFoundError, IsADirectoryError, OSError, UnicodeError, ValueError):
        return None
    if isinstance(item, dict) and isinstance(item.get("text"), str) and item["text"].strip():
        return item
    return None


def save_summary(text: str, *, call_id: str = "", ts: float | None = None) -> None:
    clean = " ".join(str(text or "").split()).strip()
    if not clean:
        return
    if len(clean) > SUMMARY_MAX_CHARS:
        clean = clean[:SUMMARY_MAX_CHARS - 1].rstrip() + "…"
    target = summary_path()
    try:
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        target.write_text(json.dumps({"ts": time.time() if ts is None else float(ts), "call_id": call_id,
                                      "text": clean}, ensure_ascii=False), encoding="utf-8")
    except OSError:
        return


def _line_for(event: dict[str, Any]) -> str | None:
    kind, text = event.get("kind"), str(event.get("text") or "").strip()
    if not text:
        return None
    if kind == "user":
        return f"User: {text}"
    if kind == "assistant":
        return f"Assistant: {text}"
    if kind == "delegation":
        return f"Delegated to Manager: {text}"
    if kind == "result":
        return f"Manager result: {text}"
    return None


def previous_calls(*, now: float | None = None, max_turns: int = PREVIOUS_TURNS) -> str:
    """A compact ``<previous_calls>`` block: the stored summary plus the last few completed turns."""
    events = read_history()
    if not events:
        return ""
    now = time.time() if now is None else now
    cutoff = now - PREVIOUS_CALLS_MAX_AGE_S
    events = [event for event in events
              if isinstance(event.get("ts"), (int, float)) and float(event["ts"]) >= cutoff]
    if not events:
        return ""
    # Only completed exchanges: a trailing user utterance with no reply is not something the model answered.
    while events and events[-1].get("kind") == "user":
        events.pop()
    summary = read_summary()
    if summary is not None and isinstance(summary.get("ts"), (int, float)) and float(summary["ts"]) < cutoff:
        summary = None
    lines: list[str] = []
    if summary is not None:
        lines.append("Summary of earlier calls: " + str(summary["text"]).strip())
    recent = [line for event in events if (line := _line_for(event)) is not None]
    recent = recent[-max_turns:]
    if recent:
        age = events[-1].get("ts")
        when = ""
        if isinstance(age, (int, float)):
            minutes = max(0, int((now - float(age)) / 60))
            when = f" (last call about {minutes} min ago)" if minutes else " (last call just now)"
        lines.append(f"Recent voice turns{when}:")
        lines.extend(recent)
    if not lines:
        return ""
    return "<previous_calls>\n" + "\n".join(lines) + "\n</previous_calls>"


def resume_messages(*, now: float | None = None, max_chars: int = 16384) -> list[dict[str, str]]:
    """The previous call's recent messages when it ended under 30 minutes ago, else ``[]``."""
    events = read_history()
    if not events:
        return []
    now = time.time() if now is None else now
    last_ts = events[-1].get("ts")
    if not isinstance(last_ts, (int, float)) or now - float(last_ts) >= PREVIOUS_CALL_WINDOW_S:
        return []
    call_id = events[-1].get("call_id")
    same = [event for event in events if event.get("call_id") == call_id]
    messages: list[dict[str, str]] = []
    for event in same:
        kind, text = event.get("kind"), str(event.get("text") or "").strip()
        if not text:
            continue
        if kind == "user":
            role, content = "user", text
        elif kind == "assistant":
            role, content = "assistant", text
        elif kind == "result":
            role, content = "user", f"[Earlier manager result]: {text}"
        else:
            continue
        if messages and messages[-1]["role"] == role:
            messages[-1]["content"] += "\n" + content
        else:
            messages.append({"role": role, "content": content})
    if not messages:
        return []
    budget = max(256, max_chars)
    total = 0
    kept: list[dict[str, str]] = []
    for message in reversed(messages):
        cost = len(message["content"]) + 16
        if kept and total + cost > budget:
            break
        total += cost
        kept.append(message)
    kept.reverse()
    if kept and kept[0]["role"] == "assistant":
        kept.insert(0, {"role": "user", "content": "[Continuing the previous voice call]"})
    return kept


def transcript_block(lines: list[tuple[str, str] | str]) -> str:
    """A capped ``<voice_transcript>`` block, saying when it was clipped."""
    rendered: list[str] = []
    for item in lines:
        if isinstance(item, tuple):
            role, text = item
            label = "User" if role == "user" else "Assistant"
            rendered.append(f"{label}: {str(text).strip()}")
        else:
            text = str(item).strip()
            if text:
                rendered.append(text)
    body = "\n".join(part for part in rendered if part.strip())
    if not body:
        return ""
    clipped = len(body) > TRANSCRIPT_MAX_CHARS
    if clipped:
        body = body[-TRANSCRIPT_MAX_CHARS:]
    note = "\n[transcript clipped to the last 4000 characters]" if clipped else ""
    return f"<voice_transcript>\n{body}{note}\n</voice_transcript>"
