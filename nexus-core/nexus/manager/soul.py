"""The voice assistant's user-editable soul file: personality only, never the Manager's own prompt.

``$NEXUS10_HOME/manager/soul.md`` is injected into every voice call (Cascade and GPT-Live) at call start as
``<soul>``. It is never injected into the Manager's own context. Missing or unreadable means the Core-owned
default template is created and used.
"""
from __future__ import annotations

from pathlib import Path

from ..paths import home

MAX_SOUL_CHARS = 8000
DEFAULT_SOUL_PATH = Path(__file__).with_name("default_soul.md")


def soul_path() -> Path:
    return home() / "manager" / "soul.md"


def default_soul() -> str:
    try:
        return DEFAULT_SOUL_PATH.read_text(encoding="utf-8").strip()
    except (OSError, UnicodeError):
        return ""


def read_soul(path: Path | None = None, *, create: bool = True) -> str:
    """The soul file's text, stripped and bounded; creates the default file when absent."""
    target = path or soul_path()
    if create and not target.exists():
        try:
            text = default_soul()
            target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            target.write_text(text + "\n" if text else "", encoding="utf-8")
        except OSError:
            pass
    try:
        text = target.read_text(encoding="utf-8")
    except (FileNotFoundError, IsADirectoryError, OSError, UnicodeError):
        text = default_soul()
    text = text.strip()
    if len(text) > MAX_SOUL_CHARS:
        return text[:MAX_SOUL_CHARS - 1].rstrip() + "…\n[soul clipped]"
    return text


def write_soul(text: str, path: Path | None = None) -> str:
    """Replace the soul file with ``text``; returns the written (stripped) text."""
    target = path or soul_path()
    clean = text.strip()
    if len(clean) > MAX_SOUL_CHARS:
        raise ValueError(f"soul is {len(clean)} characters; the limit is {MAX_SOUL_CHARS}")
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    target.write_text(clean + "\n" if clean else "", encoding="utf-8")
    return clean
