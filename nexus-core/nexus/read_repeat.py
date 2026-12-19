"""A repeated identical `read` returns one short line (plan 89 W1.4).

The read runs and hashes the file as usual; only the body is replaced, and only when a full, unclipped result of
the same canonical path, version and normalized range is still in the session's live messages. Any doubt keeps
the full content.
"""
from __future__ import annotations

import json
import re
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Any

from .llmhub.types import Message, ToolCall, ToolResult
from .tools.base import ToolContext
from .tools.read import DEFAULT_LIMIT

_HEAD = re.compile(r"\[version ([0-9a-f]{6})\]\n(?:\[path: [^\n]*\]\n)?(?= *\d+\t)")
_ROW = re.compile(r"^ *(\d+)\t", re.MULTILINE)
_FOOTER = re.compile(r"\n\[lines \d+–\d+ of (\d+)(?:; continue at offset=\d+)?\]$")


def _range(args: dict[str, Any]) -> tuple[int, int] | None:
    values = []
    for key, default in (("offset", 1), ("limit", DEFAULT_LIMIT)):
        value = args.get(key)
        if value is None or value == 0:
            value = default
        if isinstance(value, bool) or not isinstance(value, int) or value < 1:
            return None
        values.append(value)
    return values[0], values[1]


def _full(output: str, offset: int, limit: int) -> tuple[str, int, int] | None:
    """(version, last line shown, total lines) of an unclipped text result, else None."""
    head = _HEAD.match(output)
    if head is None or "[… line clipped at" in output:
        return None
    rows = _ROW.findall(output)
    if not rows:
        return None
    last = int(rows[-1])
    footer = _FOOTER.search(output)
    total = int(footer.group(1)) if footer else last
    if last < min(total, offset + limit - 1):  # output clipped at 30,000 characters
        return None
    return head.group(1), last, total


def _key(args: dict[str, Any], workspace: Path) -> tuple[Path, int, int] | None:
    path, span = args.get("path"), _range(args)
    if not isinstance(path, str) or not path or span is None:
        return None
    return (workspace.resolve() / path).resolve(), *span


def unchanged_read_line(messages: list[Message], call_id: str | None, args: dict[str, Any], output: str,
                        workspace: Path) -> str | None:
    """The short line for a repeat of an earlier full read in `messages`, or None to keep `output`."""
    key = _key(args, workspace)
    if key is None or call_id is None:
        return None
    _, offset, limit = key
    now = _full(output, offset, limit)
    if now is None:
        return None
    calls: dict[str, dict[str, Any]] = {}
    found: str | None = None
    for message in messages:
        for part in message.parts:
            if isinstance(part, ToolCall) and part.name == "read":
                try:
                    data = json.loads(part.arguments or "{}")
                except json.JSONDecodeError:
                    continue
                if isinstance(data, dict):
                    calls[part.id] = data
            elif isinstance(part, ToolResult) and part.call_id in calls and part.call_id != call_id:
                if part.is_error or part.media or _key(calls[part.call_id], workspace) != key:
                    continue
                before = _full(part.output, offset, limit)
                if before is not None and before[0] == now[0]:
                    found = part.call_id
    if found is None:
        return None
    return (f"[version {now[0]}] unchanged since your read at call {found}; content omitted "
            f"(same lines {offset}–{now[1]} of {now[2]})")


def guard(run: Callable[[dict[str, Any], ToolContext], Awaitable[str]],
          messages: Callable[[], list[Message]]) -> Callable[[dict[str, Any], ToolContext], Awaitable[str]]:
    """Wrap `read` so a model-visible repeat of a read still in `messages()` returns the short line."""
    async def read(args: dict[str, Any], ctx: ToolContext) -> str:
        output = await run(args, ctx)
        if not ctx.model_visible or getattr(output, "media", ()):
            return output
        return unchanged_read_line(messages(), ctx.call_id, args, str(output), ctx.workspace) or output
    return read
