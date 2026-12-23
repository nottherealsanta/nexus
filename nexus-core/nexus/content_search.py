"""Content search for the editor's find-in-files panel.

Uses `rg` when it is on PATH, exactly as the task grep tool does, and otherwise a
killable Python scan over the same visible file list. Visibility matches the
project name search: Git tracked plus untracked (not ignored), hidden entries,
`.git`, symlinks and files over 1 MiB skipped, binary files skipped. Results are
grouped by file with 1-based character columns and lengths; long lines are
clipped around their first match and say where the clipped text starts.

The scan never touches the event loop: both engines are subprocesses killed on a
10 second deadline, on cancellation (a newer request or a dropped client) and
after their match budget is filled.
"""
from __future__ import annotations

import asyncio
import contextlib
import functools
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

MAX_FILE_BYTES = 1024 * 1024
MAX_MATCHES = 2000
PER_FILE_MATCHES = 200
DEFAULT_LIMIT = 200
MAX_PATTERN_CHARS = 4096
MAX_LINE_TEXT = 300
CONTEXT_BEFORE = 80
TIMEOUT = 10.0
# rg emits one JSON line per matching line, so a near-1 MiB source line can be larger once escaped.
STREAM_LIMIT = 16 * 1024 * 1024


def _parse_globs(value: str | None) -> list[str]:
    if not value:
        return []
    return [part.strip() for part in value.split(",") if part.strip()]


def _validate(query: str, regex: bool) -> None:
    if not isinstance(query, str):
        raise TypeError("q must be a string")
    if "\x00" in query:
        raise ValueError("q must not contain a NUL byte")
    if len(query) > MAX_PATTERN_CHARS:
        raise ValueError(f"q is too long ({len(query)} characters; limit {MAX_PATTERN_CHARS})")
    if regex:
        try:
            re.compile(query)
        except re.error as exc:
            raise ValueError(f"invalid regular expression: {exc}") from exc


def clip_line(line: str, column0: int) -> tuple[str, int]:
    """The line, or a window around the match, and the 0-based character offset of the window."""
    if len(line) <= MAX_LINE_TEXT:
        return line, 0
    start = max(0, column0 - CONTEXT_BEFORE)
    end = min(len(line), start + MAX_LINE_TEXT)
    if end - start < MAX_LINE_TEXT:
        start = max(0, end - MAX_LINE_TEXT)
    return line[start:end], start


def _response(query: str, entries: list[tuple[str, int, int, int, str]], *, truncated: bool, engine: str) -> dict[str, Any]:
    files: dict[str, list[dict[str, Any]]] = {}
    clipped: dict[tuple[str, int], tuple[str, int]] = {}
    for path, line_no, column, length, line in entries:
        key = (path, line_no)
        if key not in clipped:
            clipped[key] = clip_line(line, column - 1)
        text, offset = clipped[key]
        item: dict[str, Any] = {"line": line_no, "column": column, "length": length, "text": text}
        if offset:
            item["text_offset"] = offset
        files.setdefault(path, []).append(item)
    grouped = [{"path": path, "matches": matches} for path, matches in files.items()]
    return {
        "query": query,
        "files": grouped,
        "file_count": len(grouped),
        "match_count": len(entries),
        "truncated": truncated,
        "engine": engine,
    }


def _rg_command(rg: str, query: str, *, regex: bool, case: bool, word: bool, include: list[str], exclude: list[str]) -> list[str]:
    command = [rg, "--json", "--sort", "path", "--max-filesize", "1M", "--no-messages",
               "--max-count", str(PER_FILE_MATCHES + 1), "--line-number"]
    if not regex:
        command.append("--fixed-strings")
    if not case:
        command.append("--ignore-case")
    if word:
        command.append("--word-regexp")
    for pattern in include:
        command += ["--glob", pattern]
    for pattern in exclude:
        command += ["--glob", "!" + pattern]
    command += ["-e", query, "--", "."]
    return command


async def _rg_search(rg: str, root: Path, query: str, *, regex: bool, case: bool, word: bool,
                     include: list[str], exclude: list[str], limit: int) -> tuple[list[tuple[str, int, int, int, str]], bool]:
    process = await asyncio.create_subprocess_exec(
        *_rg_command(rg, query, regex=regex, case=case, word=word, include=include, exclude=exclude),
        cwd=root, stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, limit=STREAM_LIMIT)
    assert process.stdout is not None and process.stderr is not None
    matches: list[tuple[str, int, int, int, str]] = []
    per_file: dict[str, int] = {}
    truncated = False
    stop = False
    try:
        async for raw in process.stdout:
            try:
                event = json.loads(raw)
            except json.JSONDecodeError:
                continue
            if event.get("type") != "match":
                continue
            data = event.get("data") or {}
            path_obj = (data.get("path") or {}).get("text")
            line_text = (data.get("lines") or {}).get("text")
            line_no = data.get("line_number")
            submatches = data.get("submatches") or []
            if not isinstance(path_obj, str) or not isinstance(line_text, str) or not line_no or not submatches:
                continue
            path = path_obj.removeprefix("./")
            line = line_text.rstrip("\n").rstrip("\r")
            raw_bytes = line_text.encode("utf-8", "replace")
            for submatch in submatches:
                if per_file.get(path, 0) >= PER_FILE_MATCHES:
                    truncated = True
                    continue
                if len(matches) >= limit:
                    truncated = True
                    stop = True
                    break
                start, end = int(submatch.get("start", 0)), int(submatch.get("end", 0))
                prefix = raw_bytes[:start].decode("utf-8", "replace")
                matched = raw_bytes[start:end].decode("utf-8", "replace")
                column = len(prefix) + 1
                length = max(0, len(matched))
                matches.append((path, int(line_no), column, length, line))
                per_file[path] = per_file.get(path, 0) + 1
            if stop:
                break
        if truncated:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
        error = (await process.stderr.read()).decode("utf-8", "replace").strip()
        code = await process.wait()
    finally:
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
            await asyncio.wait_for(process.wait(), 2.0)
    if code == 2 and not matches:
        detail = re.sub(r"^regex parse error:\s*", "", error) or "search failed"
        if re.search(r"regex|pattern|escape|repetition|unclosed|look-around|backreference", error, re.IGNORECASE):
            raise ValueError(f"invalid regular expression: {detail}")
        raise ValueError(f"search failed: {detail}")
    return matches, truncated


def _python_command() -> list[str]:
    return [sys.executable, "-I", str(Path(__file__).absolute()), "--scan"]


async def _visible_files(root: Path, include: list[str], exclude: list[str]) -> tuple[list[str], bool]:
    from nexus.tools.walk import glob_match, walk

    entries, capped = await walk(root, root)
    files: list[str] = []
    for rel, is_dir in entries:
        if is_dir:
            continue
        bare = rel.rsplit("/", 1)[-1]
        if include and not any(glob_match(rel, g) or ("/" not in g and glob_match(bare, g)) for g in include):
            continue
        if any(glob_match(rel, g) or ("/" not in g and glob_match(bare, g)) for g in exclude):
            continue
        files.append(rel)
    return files, capped


async def _python_search(root: Path, query: str, *, regex: bool, case: bool, word: bool,
                         include: list[str], exclude: list[str], limit: int) -> tuple[list[tuple[str, int, int, int, str]], bool]:
    files, walk_capped = await _visible_files(root, include, exclude)
    request = json.dumps({"root": str(root), "files": files, "pattern": query, "regex": regex,
                          "case": case, "word": word, "limit": limit, "per_file": PER_FILE_MATCHES})
    process = await asyncio.create_subprocess_exec(
        *_python_command(), cwd=root, env={"PATH": os.defpath},
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        start_new_session=True)
    assert process.stdin is not None and process.stdout is not None and process.stderr is not None
    try:
        out, err = await process.communicate(request.encode())
    finally:
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
            await asyncio.wait_for(process.wait(), 2.0)
    if process.returncode != 0:
        raise ValueError(f"search worker failed: {err.decode('utf-8', 'replace')[:200]}")
    response = json.loads(out)
    if "error" in response:
        raise ValueError(f"invalid regular expression: {response['error']}")
    matches = [(path, int(line), int(col), int(length), text) for path, line, col, length, text in response["matches"]]
    return matches, bool(response.get("truncated")) or walk_capped


async def search(root: Path, query: str, *, regex: bool = False, case: bool = False, word: bool = False,
                 include: str | None = None, exclude: str | None = None, limit: int = DEFAULT_LIMIT) -> dict[str, Any]:
    if isinstance(limit, bool):
        raise TypeError("limit must be an integer")
    limit = max(1, min(int(limit), MAX_MATCHES))
    root = Path(root).resolve()
    if not root.is_dir():
        raise ValueError("workspace root is not a directory")
    _validate(query, regex)
    from . import executables  # not at module level: this file also runs alone as the scan worker
    rg = executables.find("rg")
    engine = "rg" if rg else "python"
    if not query:
        return _response(query, [], truncated=False, engine=engine)
    includes, excludes = _parse_globs(include), _parse_globs(exclude)
    runner = functools.partial(_rg_search, rg) if rg else _python_search
    try:
        matches, truncated = await asyncio.wait_for(
            runner(root, query, regex=regex, case=case, word=word, include=includes, exclude=excludes, limit=limit),
            TIMEOUT)
    except TimeoutError as exc:
        raise ValueError(f"the search took longer than {TIMEOUT:g}s and was stopped; narrow the pattern or add include/exclude globs") from exc
    return _response(query, matches, truncated=truncated, engine=engine)


# ----------------------------------------------------------------------------------- Python scan worker

def _is_word(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def _line_matches(compiled: re.Pattern[str], line: str, word: bool) -> list[tuple[int, int]]:
    found: list[tuple[int, int]] = []
    for match in compiled.finditer(line):
        if not word:
            found.append((match.start(), match.end()))
            continue
        before = line[match.start() - 1] if match.start() > 0 else ""
        after = line[match.end()] if match.end() < len(line) else ""
        if not (before and _is_word(before)) and not (after and _is_word(after)):
            found.append((match.start(), match.end()))
    return found


def _scan(request: dict[str, Any]) -> dict[str, Any]:
    pattern = request["pattern"] if request.get("regex") else re.escape(request["pattern"])
    flags = 0 if request.get("case") else re.IGNORECASE
    compiled = re.compile(pattern, flags)
    limit = int(request["limit"])
    per_file = int(request["per_file"])
    root = Path(request["root"])
    matches: list[list[Any]] = []
    truncated = False
    for rel in request["files"]:
        try:
            with open(root / rel, "rb") as handle:
                data = handle.read(MAX_FILE_BYTES + 1)
        except OSError:
            continue
        if len(data) > MAX_FILE_BYTES or b"\x00" in data:
            continue
        found = 0
        text = data.decode("utf-8", "replace")
        capped = False
        for number, line in enumerate(text.splitlines(), 1):
            for start, end in _line_matches(compiled, line, bool(request.get("word"))):
                if found >= per_file:
                    truncated = True
                    capped = True
                    break
                if len(matches) >= limit:
                    truncated = True
                    return {"matches": matches, "truncated": True}
                matches.append([rel, number, start + 1, end - start, line])
                found += 1
            if capped:
                break
    return {"matches": matches, "truncated": truncated}


def _main() -> int:
    try:
        response = _scan(json.load(sys.stdin))
        json.dump(response, sys.stdout)
    except re.error as exc:
        json.dump({"error": str(exc)}, sys.stdout)
    return 0


if __name__ == "__main__":  # pragma: no cover - runs as a subprocess
    raise SystemExit(_main())
