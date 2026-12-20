"""The Manager's one user-editable memory file: facts about the user across episodes.

Each saved line is a Markdown bullet with its date and source episode, e.g.
``- Prefers metric units (2026-12-18, ses_abc)``. The file may also hold
hand-written lines without metadata; reading and forgetting keep those lines
as they are unless the user's match names them.
"""
from __future__ import annotations

import hashlib
import os
import tempfile
from datetime import datetime
from pathlib import Path

from ..paths import home

MAX_MEMORY_CHARS = 8000


def memory_path() -> Path:
    return home() / "manager" / "memory.md"


def read_memory(path: Path | None = None) -> str:
    """The file's text, stripped and bounded; missing or unreadable is empty."""
    target = path or memory_path()
    try:
        text = target.read_text(encoding="utf-8")
    except (FileNotFoundError, IsADirectoryError, OSError, UnicodeError):
        return ""
    text = text.strip()
    if len(text) > MAX_MEMORY_CHARS:
        return text[:MAX_MEMORY_CHARS - 1].rstrip() + "…\n[memory clipped]"
    return text


def memory_revision(path: Path | None = None) -> str:
    """sha256 hex of the file's bytes; a missing or unreadable file counts as empty."""
    target = path or memory_path()
    try:
        data = target.read_bytes()
    except (FileNotFoundError, IsADirectoryError, OSError):
        data = b""
    return hashlib.sha256(data).hexdigest()


def _write_atomic(target: Path, text: str) -> None:
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{target.name}.", suffix=".tmp", dir=target.parent)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(text.encode("utf-8"))
        os.replace(tmp_name, target)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def write_memory(text: str, path: Path | None = None) -> str:
    """Replace the memory file with ``text``; returns the written (stripped) text."""
    target = path or memory_path()
    clean = text.strip()
    if len(clean) > MAX_MEMORY_CHARS:
        raise ValueError(f"memory is {len(clean)} characters; the limit is {MAX_MEMORY_CHARS}")
    _write_atomic(target, clean + "\n" if clean else "")
    return clean


def _write(path: Path, lines: list[str]) -> None:
    body = "\n".join(lines).rstrip()
    _write_atomic(path, body + "\n" if body else "")


def format_line(text: str, *, episode_id: str, now: float) -> str:
    clean = " ".join(text.split()).strip()
    if clean.startswith(("- ", "* ")):
        clean = clean[2:].strip()
    match = clean
    if len(match) > 500:
        match = match[:499].rstrip() + "…"
    day = datetime.fromtimestamp(now).strftime("%Y-%m-%d")
    return f"- {match} ({day}, {episode_id})"


def add(text: str, *, episode_id: str, now: float, path: Path | None = None) -> str:
    """Append one remembered fact; returns the line written."""
    target = path or memory_path()
    line = format_line(text, episode_id=episode_id, now=now)
    try:
        existing = target.read_text(encoding="utf-8") if target.exists() else ""
    except (OSError, UnicodeError):
        existing = ""
    lines = existing.rstrip("\n").splitlines() if existing.strip() else []
    lines.append(line)
    _write(target, lines)
    return line


def forget(query: str, *, path: Path | None = None) -> list[str]:
    """Remove lines containing ``query`` (case-insensitive); returns the removed lines."""
    target = path or memory_path()
    if not target.exists():
        return []
    try:
        original = target.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return []
    needle = query.strip().casefold()
    if not needle:
        return []
    kept: list[str] = []
    removed: list[str] = []
    for line in original.splitlines():
        if needle in line.casefold():
            removed.append(line)
        else:
            kept.append(line)
    if removed:
        _write(target, kept)
    return removed
