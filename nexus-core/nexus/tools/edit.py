"""`edit`: ordered, atomic replacements in one file, with conservative matching tiers."""
from __future__ import annotations

import difflib
from typing import Any

from ..llmhub.types import ToolSpec
from .base import Tool, ToolContext, ToolError, ToolOutput, arguments, resolve
from .read import MAX_LINE_CHARS, file_version
from .suggest import did_you_mean

_CONTEXT_MARGIN = 3  # lines of margin around each requested range in a stale-version error
_CONTEXT_MAX_LINES = 200
_CONTEXT_MAX_CHARS = 20_000

# Matching tiers only normalize typography and line endings, never indentation.
_TYPOGRAPHY = str.maketrans({"“": '"', "”": '"', "‘": "'", "’": "'", "–": "-", "—": "-"})


def _normalized(text: str, typography: bool, whitespace: bool) -> tuple[str, list[tuple[int, int]]]:
    chars: list[str] = []
    spans: list[tuple[int, int]] = []
    i = 0
    while i < len(text):
        start = i
        char = text[i]
        if whitespace and char == "\r" and text[i:i + 2] == "\r\n":
            char = "\n"
            i += 1
        if whitespace and char == "\n":
            while chars and chars[-1] in (" ", "\t"):
                chars.pop()
                spans.pop()
        chars.append(char.translate(_TYPOGRAPHY) if typography else char)
        spans.append((start, i + 1))
        i += 1
    if whitespace:
        while chars and chars[-1] in (" ", "\t"):
            chars.pop()
            spans.pop()
    return "".join(chars), spans


def _matches(text: str, old: str) -> tuple[list[tuple[int, int]], bool]:
    exact: list[tuple[int, int]] = []
    at = 0
    while (at := text.find(old, at)) >= 0:
        exact.append((at, at + len(old)))
        at += len(old)
    if exact:
        return exact, False
    for typography, whitespace in ((True, False), (True, True)):
        haystack, spans = _normalized(text, typography, whitespace)
        needle, _ = _normalized(old, typography, whitespace)
        if not needle:
            continue
        found: list[tuple[int, int]] = []
        at = 0
        while (at := haystack.find(needle, at)) >= 0:
            found.append((spans[at][0], spans[at + len(needle) - 1][1]))
            at += len(needle)
        if found:
            return found, typography or whitespace
    return [], False


def near_miss(text: str, wanted: str) -> str:
    """Prefer a surviving context line. Bound fuzzy scoring even for generated files."""
    lines = text.splitlines()
    if not lines:
        return " (empty file)"
    targets = [s.strip() for s in wanted.splitlines() if s.strip()]
    exact = {lines[i].strip(): i for i in reversed(range(len(lines)))}
    anchor = max((s for s in targets if s in exact), key=len, default=None)
    if anchor is None:
        needle = max(targets, key=len, default="")[:160]
        candidates = difflib.get_close_matches(needle, (s for s in list(exact)[-5000:] if len(s) <= 320), n=1, cutoff=0.4)
        anchor = candidates[0] if candidates else None
    start = max(0, exact.get(anchor, 0) - 10)
    rows = []
    size = 0
    for i in range(start + 1, min(len(lines), start + 50) + 1):
        row = _numbered(lines, i)
        size += len(row) + 1
        if size > 24000:
            break
        rows.append(row)
    return "\nCurrent file near match:\n" + "\n".join(rows)


def _replace_now(display: str, path: Any, edits: list[dict[str, Any]]) -> str:
    if not path.is_file():
        raise ToolError(f"{display} does not exist")
    text = path.read_text(newline="")
    original = text
    total = 0
    unchanged = 0
    normalized = False
    for edit in edits:
        old, new = edit.get("old_string"), edit.get("new_string")
        if not isinstance(old, str) or not isinstance(new, str) or not old:
            raise ToolError("old_string (non-empty) and new_string must be strings")
        if old == new and len(edits) == 1:
            raise ToolError("old_string and new_string are identical")
        matches, fuzzy = _matches(text, old)
        if not matches:
            raise ToolError(f"old_string was not found in {display}" + near_miss(original, old))
        if old == new:  # one no-op entry in a list should not discard the real ones; it must still match
            unchanged += 1
            continue
        if len(matches) > 1 and not edit.get("replace_all"):
            rows = ", ".join(str(text.count("\n", 0, i) + 1) for i, _ in matches[:50])
            if len(matches) > 50:
                rows += ", …"
            raise ToolError(f"old_string occurs {len(matches)} times in {display} (lines {rows}); add context or set replace_all")
        # Preserve CRLF files when a fallback matched a prompt using LF line endings.
        if fuzzy and "\r\n" in text and "\n" not in text.replace("\r\n", ""):
            new = new.replace("\r\n", "\n").replace("\n", "\r\n")
        for start, end in reversed(matches):
            text = text[:start] + new + text[end:]
        total += len(matches)
        normalized |= fuzzy
    if unchanged == len(edits):
        raise ToolError("every old_string is identical to its new_string; nothing would change")
    # Every edit is validated in memory first: a failed later edit writes nothing.
    path.write_text(text, newline="")
    suffix = "; normalized matching" if normalized else ""
    if unchanged:
        suffix += f"; skipped {unchanged} entr{'ies' if unchanged != 1 else 'y'} whose old_string and new_string are identical"
    return f"edited {display} ({total} replacement{'s' if total != 1 else ''}{suffix}); version now {file_version(text.encode())}"

def _numbered(lines: list[str], number: int) -> str:
    line = lines[number - 1].rstrip("\r\n")
    if len(line) > MAX_LINE_CHARS:  # the same clip as `read`
        line = line[:MAX_LINE_CHARS] + f" [… line clipped at {MAX_LINE_CHARS} of {len(line)} characters]"
    return f"{number:>6}\t{line}"


def _current_lines(lines: list[str], ranges: list[tuple[int, int]]) -> str:
    """The current numbered lines around the requested ranges, in `read`'s format and bounded in size."""
    windows: list[list[int]] = []
    for start, end in sorted(ranges):
        low, high = max(1, start - _CONTEXT_MARGIN), min(len(lines), max(end, start) + _CONTEXT_MARGIN)
        if windows and low <= windows[-1][1] + 1:
            windows[-1][1] = max(windows[-1][1], high)
        else:
            windows.append([low, high])
    out: list[str] = []
    used = 0
    for low, high in windows:
        if out:
            out.append("…")
        for number in range(low, high + 1):
            row = _numbered(lines, number)
            used += len(row)
            if len([r for r in out if r != "…"]) >= _CONTEXT_MAX_LINES or used > _CONTEXT_MAX_CHARS:
                out.append("[… more lines omitted; use `read` for the rest]")
                return "\n".join(out)
            out.append(row)
    return "\n".join(out)


def _plural(count: int) -> str:
    return f"{count} line{'s' if count != 1 else ''}"


def _replace_lines(display: str, path: Any, version: Any, ranges: Any) -> ToolOutput:
    if not isinstance(version, str) or not version.strip():
        raise ToolError("version must be the [version …] value from `read`")
    if not isinstance(ranges, list) or not 1 <= len(ranges) <= 64 or not all(isinstance(r, dict) for r in ranges):
        raise ToolError("lines must contain between 1 and 64 {start, end, text} objects")
    items: list[tuple[int, int, str]] = []
    for item in ranges:
        arguments(item, "start end text")
        start, end, new = item.get("start"), item.get("end"), item.get("text")
        if (isinstance(start, bool) or isinstance(end, bool) or not isinstance(start, int)
                or not isinstance(end, int) or not isinstance(new, str) or set(item) - {"start", "end", "text"}):
            raise ToolError("each lines entry needs integer start and end and a string text")
        items.append((start, end, new))
    if not path.is_file():
        raise ToolError(f"{display} does not exist")
    data = path.read_bytes()
    current = file_version(data)
    wanted = version.strip().lower().removeprefix("[version ").removesuffix("]").strip()
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        raise ToolError(f"{display} is not valid UTF-8; line ranges cannot edit it") from None
    lines = text.splitlines(keepends=True)  # the numbering `read` shows
    total = len(lines)
    if wanted != current:
        raise ToolError(
            f"{display} changed since version {wanted} (now {current}); nothing was edited. Lines around the "
            f"requested ranges as they are now (retry with version {current}):\n"
            + _current_lines(lines, [(s, e) for s, e, _ in items]) if total else
            f"{display} changed since version {wanted} (now {current}) and is now empty; nothing was edited")
    items.sort(key=lambda r: (r[0], r[1]))
    previous: tuple[int, int, str] | None = None
    for start, end, _ in items:
        if start < 1 or end < start - 1 or start > total + 1 or end > total:
            raise ToolError(f"lines {start}–{end} are outside {display} ({total} lines) or not a valid range "
                            "(end may be start - 1 only to insert before start)")
        if previous is not None and (previous[1] >= start or (previous[1] == previous[0] - 1 == start - 1 == end)):
            raise ToolError(f"ranges {previous[0]}–{previous[1]} and {start}–{end} overlap")
        previous = (start, end, "")
        for number in range(start, end + 1):
            if len(lines[number - 1].rstrip("\r\n")) > MAX_LINE_CHARS:
                raise ToolError(f"line {number} of {display} is longer than {MAX_LINE_CHARS} characters and `read` "
                                "clips it; use old_string/new_string for it")
    crlf = "\r\n" in text and "\n" not in text.replace("\r\n", "")
    eol = "\r\n" if crlf else "\n"
    unterminated = bool(lines) and lines[-1].splitlines() == [lines[-1]]  # the last line has no line ending
    appending = any(start == total + 1 for start, _, _ in items)
    result = list(lines)
    summary: list[str] = []
    for start, end, new in reversed(items):
        body = new.replace("\r\n", "\n").replace("\n", eol) if new else ""
        touches_last = end == total and (start <= end or start == total + 1)
        if body and not body.endswith(("\n", "\r")) and not (touches_last and unterminated and (start == total + 1 or not appending)):
            body += eol
        if start == total + 1 and unterminated and body:  # appending after an unterminated last line
            result[-1] += eol
        result[start - 1:end] = [body] if body else []
        count = len(new.splitlines()) if new else 0
        if end < start:
            summary.append(f"appended {_plural(count)}" if start == total + 1 else f"inserted {_plural(count)} before line {start}")
        else:
            span = f"line {start}" if start == end else f"lines {start}–{end}"
            summary.append(f"{span} → {_plural(count)}")
    summary.reverse()
    updated = "".join(result)
    if updated == text:
        raise ToolError("the ranges would not change the file")
    path.write_bytes(updated.encode("utf-8"))
    diff = "\n".join(difflib.unified_diff(text.splitlines(), updated.splitlines(), f"a/{display}", f"b/{display}", lineterm=""))
    label = "; ".join(summary) if len(summary) > 1 else summary[0]
    if len(summary) > 1:
        label = f"{len(summary)} ranges: " + label
    return ToolOutput(f"edited {display} ({label}; version now {file_version(updated.encode('utf-8'))})", diff=diff)


async def run(args: dict[str, Any], ctx: ToolContext) -> str:
    if args.get("patch") is not None:
        raise ToolError("edit takes path, old_string and new_string; for a patch use the `patch` tool")
    args = arguments(args, "path old_string new_string replace_all version lines edits", new_str="new_string")
    path = resolve(ctx, args.get("path"))
    display = str(path) if ctx.cwd_changed else args["path"]
    if "lines" in args or "version" in args:
        if any(key in args for key in ("old_string", "new_string", "replace_all", "edits")):
            raise ToolError("use either version + lines, edits, or old_string/new_string, not a mix")
        if "lines" not in args or "version" not in args:
            raise ToolError("version and lines go together")
        if not path.is_file():
            raise ToolError(f"{display} does not exist" + await did_you_mean(ctx, path, want_dir=False))
        if ctx.file_lock is None:
            return _replace_lines(display, path, args["version"], args["lines"])
        async with ctx.file_lock:
            return _replace_lines(display, path, args["version"], args["lines"])
    if "edits" in args:
        if any(key in args for key in ("old_string", "new_string", "replace_all")):
            raise ToolError("use either edits or old_string/new_string, not both")
        edits = args["edits"]
        if not isinstance(edits, list) or not 1 <= len(edits) <= 64 or not all(isinstance(e, dict) for e in edits):
            raise ToolError("edits must contain between 1 and 64 replacement objects")
        edits = [arguments(e, "old_string new_string replace_all", new_str="new_string") for e in edits]
    else:
        edits = [args]
    if not path.is_file():  # checked again under the lock; this one can name likely paths
        raise ToolError(f"{display} does not exist" + await did_you_mean(ctx, path, want_dir=False))
    if ctx.file_lock is None:
        return _replace_now(display, path, edits)
    async with ctx.file_lock:
        return _replace_now(display, path, edits)


TOOL = Tool(
    ToolSpec(
        name="edit",
        description=(
            "Replace text in one existing file. Exact matching is preferred; typography, trailing whitespace and CRLF "
            "differences are tolerated when exact text is absent. Matches must be unique unless replace_all is true. "
            "Use edits for ordered atomic replacements in one file, or patch for several files. "
            "After a `read`, replace whole line ranges with `version` + `lines` instead of restating old text."
        ),
        parameters={
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "old_string": {"type": "string", "description": "The text to replace; include enough context for a unique match."},
                "new_string": {"type": "string", "description": "The replacement text."},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence. Default false."},
                "version": {"type": "string", "description": "The [version …] value `read` printed for this file; with `lines`."},
                "lines": {
                    "type": "array", "minItems": 1, "maxItems": 64,
                    "description": "1-based inclusive line ranges as of `version`, not overlapping; end = start - 1 inserts "
                                   "before start; text \"\" deletes the range.",
                    "items": {
                        "type": "object",
                        "properties": {"start": {"type": "integer"}, "end": {"type": "integer"}, "text": {"type": "string"}},
                        "required": ["start", "end", "text"], "additionalProperties": False,
                    },
                },
                "edits": {
                    "type": "array", "minItems": 1, "maxItems": 64,
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_string": {"type": "string"}, "new_string": {"type": "string"},
                            "replace_all": {"type": "boolean"},
                        },
                        "required": ["old_string", "new_string"], "additionalProperties": False,
                    },
                },
            },
            "required": ["path"],
            "anyOf": [{"required": ["old_string", "new_string"]}, {"required": ["edits"]}, {"required": ["version", "lines"]}],
            "additionalProperties": False,
        },
    ),
    run,
)
