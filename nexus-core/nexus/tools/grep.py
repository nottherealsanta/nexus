"""`grep`: content search under the workspace.

Adapted from old Nexus nexus/tools/builtin/grep.py. Uses `rg` when it is on
PATH (its regex engine cannot backtrack catastrophically) and otherwise a
killable Python scan over the same `.gitignore`-aware file list. Matches are
`path:line:text` with paths relative to the workspace. A grep is a search, not a
read: it records no read observation (`context` lines included), so a file still
has to be read before it is edited.
"""
from __future__ import annotations

import asyncio
import contextlib
import itertools
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

from .. import executables
from ..llmhub.types import ToolSpec
from .base import Tool, ToolContext, ToolError, arguments, clip, resolve
from .suggest import did_you_mean
from .walk import glob_match, pattern_error, search_base, walk

DEFAULT_MATCHES = 100
MAX_MATCHES = 2000
MAX_PATTERN_CHARS = 4096
MAX_LINE_CHARS = 2000
PER_FILE_MATCHES = 10
MAX_CONTEXT = 20
TIMEOUT = 20.0


async def run(args: dict[str, Any], ctx: ToolContext) -> str:
    arguments(args, "pattern path glob regex case_insensitive include_hidden max_matches context output")
    mode = args.get("output", "content")
    if mode not in ("files", "count", "content"):
        raise ToolError("output must be content, files or count")
    pattern = args.get("pattern")
    if args.get("regex", True) is not False and pattern in ("", "^", ".*", "^.*$") and mode == "content":
        return "this matches every line; use `read`"
    if not isinstance(pattern, str) or not pattern or "\x00" in pattern:
        raise ToolError("pattern must be a non-empty string")
    if len(pattern) > MAX_PATTERN_CHARS:
        raise ToolError(f"pattern is too long ({len(pattern)} characters; limit {MAX_PATTERN_CHARS})")
    file_glob = args.get("glob")
    if file_glob is not None and not isinstance(file_glob, str):
        raise ToolError("glob must be a string")
    if file_glob is not None and (problem := pattern_error(file_glob)):
        raise ToolError(f"glob {problem}")
    limit = args.get("max_matches", DEFAULT_MATCHES)
    if isinstance(limit, bool) or not isinstance(limit, int) or limit < 1:
        raise ToolError("max_matches must be a positive integer")
    limit = min(limit, MAX_MATCHES)
    context = args.get("context", 0)
    if isinstance(context, bool) or not isinstance(context, int) or not 0 <= context <= MAX_CONTEXT:
        raise ToolError(f"context must be an integer from 0 to {MAX_CONTEXT}")
    if context and mode != "content":
        raise ToolError("context works only with output=content")
    regex = args.get("regex", True) is not False
    rg = executables.find("rg")
    if regex:
        try:
            re.compile(pattern)
        except re.error as exc:
            if not rg:  # with rg the pattern is rg syntax, so only rg can judge it
                raise ToolError(f"invalid pattern: {exc}") from exc
    # A directory or a single file. Like `read`, it may leave the workspace; permission rules gate that.
    root = resolve(ctx, args.get("path") or ".", outside=True)
    if not root.exists():
        raise ToolError(f"{args.get('path')} does not exist" + await did_you_mean(ctx, root))
    outside = search_base(ctx, root)
    workspace = outside or ctx.workspace.resolve()  # the search's base; results are absolute when outside
    options = {"regex": regex, "ignore_case": bool(args.get("case_insensitive")),
               "hidden": bool(args.get("include_hidden")), "glob": file_glob}
    per_file = mode == "content" and not root.is_file()

    async def search() -> tuple[list[tuple[str, int, str]], bool, dict[str, dict[int, str]]]:
        if rg:
            matches, more = await _rg(rg, workspace, root, pattern, limit, per_file=per_file, **options)
        else:
            matches, more = await _python(workspace, root, pattern, limit, per_file=per_file, **options)
        around = await asyncio.to_thread(_around, workspace, matches, context) if context else {}
        return matches, more, around

    try:
        matches, more, around = await asyncio.wait_for(search(), TIMEOUT)
    except TimeoutError as exc:
        raise ToolError(f"the search took longer than {TIMEOUT:g}s and was stopped; simplify the pattern "
                        "or narrow `path` and `glob`") from exc
    lines = []
    single = root.is_file()
    if mode == "count":
        lines.append(f"{'at least ' if more else ''}{len(matches)} matching lines")
    seen = set()
    shown_matches = 0
    found = False
    for name, number, text in matches:
        rel = name
        if outside:
            rel = str(outside / rel)
        if number >= 0:
            found = True
        if mode == "count":
            break
        if mode == "files":
            if rel not in seen:
                lines.append(rel)
                seen.add(rel)
            continue
        if context:
            continue
        if number < 0:
            lines.append("… more matches in this file")
            continue
        shown_matches += 1
        if single and not lines:
            lines.append(f"[file: {rel}]")
        text = _clip_line(text)
        lines.append(f"{number}:{text}" if single else f"{rel}:{number}:{text}")
    if context:
        shown_matches = sum(number >= 0 for _, number, _ in matches)
        lines = _with_context(matches, around, context, outside, single)
    if more:
        lines.append(f"[showing the first {shown_matches} matches; there are more. Narrow the pattern, path or glob, "
                     "or raise max_matches]")
    elif not found and mode != "count":
        lines.append("no matches")
    prefix = f"[workspace: {ctx.workspace.resolve()}]\n" if ctx.cwd_changed and not outside else ""
    return clip(prefix + "\n".join(lines))


def _clip_line(text: str) -> str:
    if len(text) > MAX_LINE_CHARS:
        return text[:MAX_LINE_CHARS] + f" [… line clipped at {MAX_LINE_CHARS} characters]"
    return text


def _around(workspace: Path, matches: list[tuple[str, int, str]], context: int) -> dict[str, dict[int, str]]:
    """The lines of each matched file within `context` of a match, numbered as ripgrep numbers them."""
    wanted: dict[str, set[int]] = {}
    for rel, number, _ in matches:
        if number >= 0:
            wanted.setdefault(rel, set()).update(range(max(1, number - context), number + context + 1))
    around: dict[str, dict[int, str]] = {}
    for rel, numbers in wanted.items():
        path = workspace / rel
        found: dict[int, str] = {}
        last = max(numbers)
        try:
            if not path.is_file():
                continue
            with path.open("rb") as stream:
                for number, raw in enumerate(stream, 1):
                    if number in numbers:
                        found[number] = raw.removesuffix(b"\n").removesuffix(b"\r").decode("utf-8", "replace")
                    if number >= last:
                        break
        except OSError:
            continue
        around[rel] = found
    return around


def _with_context(matches: list[tuple[str, int, str]], around: dict[str, dict[int, str]], context: int,
                  outside: Path | None, single: bool) -> list[str]:
    lines: list[str] = []
    for name, group in itertools.groupby(matches, key=lambda match: match[0]):
        rel = str(outside / name) if outside else name
        found = around.get(name, {})
        hits: dict[int, str] = {}
        capped = False
        for _, number, text in group:
            if number < 0:
                capped = True
            else:
                hits[number] = text.removesuffix("\r")
        numbers = set(hits)
        for hit in hits:
            if hit in found:
                numbers.update(n for n in range(hit - context, hit + context + 1) if n in found)
        previous = None
        for number in sorted(numbers):
            if single and not lines:
                lines.append(f"[file: {rel}]")
            elif lines and (previous is None or number != previous + 1):
                lines.append("--")
            mark = ":" if number in hits else "-"
            text = _clip_line(hits[number] if number in hits else found[number])
            lines.append(f"{number}{mark}{text}" if single else f"{rel}{mark}{number}{mark}{text}")
            previous = number
        if capped:
            lines.append("… more matches in this file")
    return lines


async def _rg(rg: str, workspace: Path, root: Path, pattern: str, limit: int, *, regex: bool, ignore_case: bool,
              hidden: bool, glob: str | None, per_file: bool) -> tuple[list[tuple[str, int, str]], bool]:
    command = [rg, "--null", "--no-heading", "--line-number", "--color", "never", "--sort", "path",
               "--max-filesize", "2M", "--max-columns", str(MAX_LINE_CHARS), "--max-columns-preview", "--no-messages", "--with-filename"]
    if not regex:
        command.append("--fixed-strings")
    if ignore_case:
        command.append("--ignore-case")
    if hidden:
        command += ["--hidden", "--glob", "!.git"]
    if glob:
        command += ["--glob", glob]
    relative = root.relative_to(workspace).as_posix()
    if per_file:
        command += ["--max-count", str(PER_FILE_MATCHES + 1)]
    command += ["--regexp", pattern, "--", relative]
    process = await asyncio.create_subprocess_exec(
        *command, cwd=workspace, stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
    assert process.stdout is not None and process.stderr is not None
    matches: list[tuple[str, int, str]] = []
    more = False
    real = 0
    current = None
    shown = 0
    capped = False
    try:
        async for raw in process.stdout:
            path, _, rest = raw.decode("utf-8", "replace").rstrip("\n").partition("\0")
            number, _, text = rest.partition(":")
            if not number.isdigit():
                continue
            rel = path.removeprefix("./")
            if rel != current:
                current, shown, capped = rel, 0, False
            if per_file and capped:
                continue
            if real >= limit:
                more = True
                break
            if per_file and shown >= PER_FILE_MATCHES:
                capped = True
                matches.append((rel, -1, ""))
                continue
            matches.append((rel, int(number), text))
            real += 1
            shown += 1
        if more:
            process.kill()
        error = (await process.stderr.read()).decode("utf-8", "replace").strip()
        code = await process.wait()
    finally:
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
            await process.wait()
    if code == 2 and not matches:
        raise ToolError(f"rg: {error or 'search failed'}")
    return matches, more


async def _python(workspace: Path, root: Path, pattern: str, limit: int, *, regex: bool, ignore_case: bool,
                  hidden: bool, glob: str | None, per_file: bool) -> tuple[list[tuple[str, int, str]], bool]:
    if root.is_file():
        names = [root.relative_to(workspace).as_posix()]
    else:
        entries, _ = await walk(workspace, root, include_hidden=hidden)
        prefix = root.relative_to(workspace).as_posix()
        prefix = "" if prefix == "." else prefix + "/"
        names = [rel for rel, is_dir in entries
                 if not is_dir and (glob is None or glob_match(rel.removeprefix(prefix), glob)
                                    or ("/" not in glob and glob_match(rel.rsplit("/", 1)[-1], glob)))]
    request = json.dumps({"pattern": pattern, "regex": regex, "ignore_case": ignore_case,
                          "files": names, "limit": limit, "per_file": PER_FILE_MATCHES if per_file else 0})
    process = await asyncio.create_subprocess_exec(
        str(Path(sys.executable).absolute()), "-I", str(Path(__file__).with_name("_grep_scan.py")), cwd=workspace,
        env={"PATH": os.defpath},
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        start_new_session=True)
    try:
        out, err = await process.communicate(request.encode())
    finally:
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
            await process.wait()
    if process.returncode != 0:
        raise ToolError(f"search worker failed: {err.decode('utf-8', 'replace')[:200]}")
    response = json.loads(out)
    if "error" in response:
        raise ToolError(response["error"])
    return [(rel, number, text) for rel, number, text in response["matches"]], bool(response["stopped"])


TOOL = Tool(
    ToolSpec(
        name="grep",
        description="Search file contents for text or a regular expression. Returns `path:line:text` (one header then `line:text` for one file), "
                    "sorted by path. Content searches over more than one file show at most 10 matching lines per file "
                    "with a notice for the rest; searching a single file shows all matches. Set `context` to also get the "
                    "lines around each match, instead of a separate read of each place. Respects .gitignore; skips "
                    "binary and hidden files. A match is not a read: read the file before you change it.",
        parameters={
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Text or regular expression."},
                "path": {"type": "string", "description": "Directory or single file to search. Default: the workspace."},
                "glob": {"type": "string", "description": "Only search files matching this glob, e.g. `*.py`."},
                "regex": {"type": "boolean", "description": "Treat pattern as a regular expression. Default true."},
                "case_insensitive": {"type": "boolean", "description": "Default false."},
                "include_hidden": {"type": "boolean", "description": "Search dot-prefixed files. Default false."},
                "output": {"type": "string", "enum": ["content", "files", "count"], "description": "Matching lines (default), unique files or line count within max_matches."},
                "max_matches": {"type": "integer", "description": f"Default {DEFAULT_MATCHES}, at most {MAX_MATCHES}."},
                "context": {"type": "integer", "description": "Lines to show before and after each match, 0 to 20. Default 0."},
            },
            "required": ["pattern"],
        },
    ),
    run,
)
