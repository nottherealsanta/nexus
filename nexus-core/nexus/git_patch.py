"""Partial line staging, unstaging and discarding built from a regenerated diff."""
from __future__ import annotations

import asyncio
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from nexus import git_ops, worktrees


@dataclass
class _Line:
    kind: str
    text: str
    newline: bool
    index: int


@dataclass
class _Hunk:
    old_start: int
    old_count: int
    new_start: int
    new_count: int
    lines: list[_Line]


_HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")


def _clone(line: _Line, *, newline: bool | None = None) -> _Line:
    return _Line(line.kind, line.text, line.newline if newline is None else newline, line.index)


def _parse(text: str) -> tuple[list[_Hunk], dict[str, Any], dict[int, str]]:
    raw_lines = text.split("\n")
    if raw_lines and raw_lines[-1] == "":
        raw_lines.pop()
    flags = {"new_file": False, "deleted_file": False, "binary": False, "mode_change": False,
             "new_mode": None, "deleted_mode": None, "mode": None}
    hunks: list[_Hunk] = []
    kinds: dict[int, str] = {}
    current: _Hunk | None = None
    for index, raw in enumerate(raw_lines):
        if raw.startswith("@@"):
            match = _HUNK.match(raw)
            if not match:
                raise git_ops.GitError("unrecognized diff hunk", code="invalid_diff")
            current = _Hunk(
                int(match.group(1)), int(match.group(2) or 1),
                int(match.group(3)), int(match.group(4) or 1), [])
            hunks.append(current)
            continue
        if current is None:
            if raw.startswith(("Binary files ", "GIT binary patch")):
                flags["binary"] = True
            elif raw.startswith(("old mode ", "new mode ")):
                flags["mode_change"] = True
            elif raw.startswith("new file mode "):
                flags["new_file"] = True
                flags["new_mode"] = raw.rsplit(" ", 1)[-1].strip()
            elif raw == "--- /dev/null":
                flags["new_file"] = True
            elif raw.startswith("deleted file mode "):
                flags["deleted_file"] = True
                flags["deleted_mode"] = raw.rsplit(" ", 1)[-1].strip()
            elif raw == "+++ /dev/null":
                flags["deleted_file"] = True
            elif raw.startswith("index "):
                parts = raw.rsplit(" ", 1)
                if len(parts) == 2 and re.fullmatch(r"[0-7]{6}", parts[1].strip()):
                    flags["mode"] = parts[1].strip()
            continue
        if raw.startswith("\\ No newline at end of file"):
            if current.lines:
                current.lines[-1].newline = False
            continue
        if raw[:1] in (" ", "+", "-"):
            kind = {" ": "context", "+": "plus", "-": "minus"}[raw[0]]
            line = _Line(kind, raw[1:], True, index)
            current.lines.append(line)
            if kind != "context":
                kinds[index] = kind
            continue
        if raw == "":
            continue
        raise git_ops.GitError("unrecognized diff line", code="invalid_diff")
    return hunks, flags, kinds


def _from_old(hunk: _Hunk, selected: set[int]) -> tuple[list[_Line], list[_Line]]:
    source: list[_Line] = []
    tokens: list[tuple[_Line, bool]] = []
    insertions: dict[int, list[_Line]] = {}
    old_pos = 0
    for line in hunk.lines:
        if line.kind in ("context", "minus"):
            source.append(_clone(line))
            tokens.append((_clone(line), line.kind == "context" or line.index not in selected))
            old_pos += 1
        elif line.index in selected:
            insertions.setdefault(old_pos, []).append(_clone(line))
    target: list[_Line] = []
    for pos in range(len(tokens) + 1):
        target.extend(_clone(line) for line in insertions.get(pos, []))
        if pos < len(tokens):
            line, keep = tokens[pos]
            if keep:
                target.append(_clone(line))
    for line in target[:-1]:
        line.newline = True
    return source, target


def _from_new(hunk: _Hunk, selected: set[int]) -> tuple[list[_Line], list[_Line]]:
    source: list[_Line] = []
    tokens: list[tuple[_Line, bool]] = []
    insertions: dict[int, list[_Line]] = {}
    new_pos = 0
    for line in hunk.lines:
        if line.kind in ("context", "plus"):
            source.append(_clone(line))
            tokens.append((_clone(line), line.kind == "context" or line.index not in selected))
            new_pos += 1
        elif line.index in selected:
            insertions.setdefault(new_pos, []).append(_clone(line))
    target: list[_Line] = []
    for pos in range(len(tokens) + 1):
        target.extend(_clone(line) for line in insertions.get(pos, []))
        if pos < len(tokens):
            line, keep = tokens[pos]
            if keep:
                target.append(_clone(line))
    for line in target[:-1]:
        line.newline = True
    return source, target


def _quote(prefix: str, path: str) -> str:
    data = (prefix + path).encode("utf-8", "surrogateescape")
    escaped = ['"']
    for byte in data:
        if byte == 34:
            escaped.append('\\"')
        elif byte == 92:
            escaped.append("\\\\")
        elif 32 <= byte < 127:
            escaped.append(chr(byte))
        else:
            escaped.append(f"\\{byte:03o}")
    escaped.append('"')
    return "".join(escaped)


def _emit(lines: list[_Line], prefix: str) -> list[str]:
    out: list[str] = []
    for line in lines:
        out.append(prefix + line.text + "\n")
        if not line.newline:
            out.append("\\ No newline at end of file\n")
    return out


def _build(text: str, path: str, area: str, op: str, requested: list[int]) -> bytes:
    hunks, flags, kinds = _parse(text)
    if flags["binary"]:
        raise git_ops.GitError("binary files cannot be partially patched", code="binary")
    if flags["mode_change"]:
        raise git_ops.GitError("mode changes cannot be partially patched", code="mode_change")
    selected: set[int] = set()
    for value in requested:
        if isinstance(value, bool) or not isinstance(value, int):
            raise git_ops.GitError("lines must be integers", code="invalid_lines")
        if value not in kinds:
            raise git_ops.GitError(f"line {value} is not a + or - line in the diff", code="invalid_lines")
        selected.add(value)
    if not selected:
        raise git_ops.GitError("at least one + or - line is required", code="invalid_lines")
    from_old = op == "stage"
    source_absent = (flags["new_file"] if from_old else flags["deleted_file"])
    result_absent_flag = flags["deleted_file"] if from_old else flags["new_file"]
    built: list[tuple[int, list[_Line], list[_Line]]] = []
    for hunk in hunks:
        if not any(line.index in selected for line in hunk.lines if line.kind != "context"):
            continue
        source, target = (_from_old(hunk, selected) if from_old else _from_new(hunk, selected))
        source_start = hunk.old_start if from_old else hunk.new_start
        built.append((source_start, source, target))
    if not built:
        raise git_ops.GitError("no selected line is in a hunk", code="invalid_lines")
    result_absent = result_absent_flag and all(not target for _, _, target in built)
    old_label = "/dev/null" if source_absent else _quote("a/", path)
    new_label = "/dev/null" if result_absent else _quote("b/", path)
    out = [f"diff --git {_quote('a/', path)} {_quote('b/', path)}\n"]
    if source_absent:
        mode = flags["new_mode"] or flags["deleted_mode"] or flags["mode"] or "100644"
        out.append(f"new file mode {mode}\n")
    elif result_absent:
        mode = flags["deleted_mode"] or flags["new_mode"] or flags["mode"] or "100644"
        out.append(f"deleted file mode {mode}\n")
    out += [f"--- {old_label}\n", f"+++ {new_label}\n"]
    delta = 0
    for source_start, source, target in built:
        old_count = len(source)
        new_count = len(target)
        if source_absent:
            old_start = 0
            new_start = 1 if new_count else 0
        else:
            old_start = source_start
            if new_count == 0:
                new_start = max(0, source_start + delta - 1)
            else:
                new_start = source_start + delta
                if old_start == 0:
                    new_start = 1
        out.append(f"@@ -{old_start},{old_count} +{new_start},{new_count} @@\n")
        out.extend(_emit(source, "-"))
        out.extend(_emit(target, "+"))
        delta += new_count - old_count
    return "".join(out).encode("utf-8", "surrogateescape")


async def patch(project: str | Path, target: str | Path, body: dict[str, Any]) -> dict[str, Any]:
    """Stage, unstage or discard selected + and - lines of one file's diff."""
    root = await git_ops.registered(project, target)
    name = git_ops._path(body.get("path"))
    area = body.get("area")
    op = body.get("op")
    if area not in ("unstaged", "staged"):
        raise worktrees.WorktreeError("area must be unstaged or staged")
    if op not in ("stage", "unstage", "discard"):
        raise worktrees.WorktreeError("op must be stage, unstage or discard")
    if op == "stage" and area != "unstaged":
        raise worktrees.WorktreeError("stage requires area unstaged")
    if op == "unstage" and area != "staged":
        raise worktrees.WorktreeError("unstage requires area staged")
    if op == "discard" and area != "unstaged":
        raise worktrees.WorktreeError("discard requires area unstaged")
    diff_id = body.get("diff_id")
    if not isinstance(diff_id, str) or not diff_id:
        raise worktrees.WorktreeError("diff_id is required")
    lines = body.get("lines")
    if not isinstance(lines, list) or not lines or len(lines) > 10000:
        raise worktrees.WorktreeError("lines must contain 1 to 10000 diff line numbers")
    await git_ops._ensure_normal(root)
    text, _, current_id = await git_ops.read_diff_section(root, name, area == "staged", limit=None)
    if current_id != diff_id:
        raise git_ops.GitError("diff changed; refresh it before patching", code="stale_diff", status_code=409)
    patch_bytes = await asyncio.to_thread(_build, text, name, area, op, lines)
    cached = ("--cached",) if op in ("stage", "unstage") else ()
    base = ("--unidiff-zero", "--whitespace=nowarn")
    try:
        await git_ops._run_action(root, "patch", "apply", "--check", *cached, *base, input=patch_bytes)
    except worktrees.WorktreeError as exc:
        raise git_ops.GitError(f"patch check failed: {exc}", code="patch_check_failed") from exc
    try:
        output = await git_ops._run_action(root, "patch", "apply", *cached, *base, input=patch_bytes)
    except worktrees.WorktreeError as exc:
        raise git_ops.GitError(f"patch apply failed: {exc}", code="patch_failed") from exc
    return {"output": output, "status": await git_ops.status(project, root)}
