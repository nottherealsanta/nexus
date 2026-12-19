"""Transcript rendering for the voice handoff to the Manager.

Every new voice call starts a fresh conversation; no call history is persisted or resumed between calls.
"""
from __future__ import annotations

TRANSCRIPT_MAX_CHARS = 4000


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
