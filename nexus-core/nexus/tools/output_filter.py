"""Pure test/build output filter.

Recognizes common test and build commands and keeps only failure blocks,
summary lines and the tail of long output.  The caller decides how to store
and clip the result; this module performs no I/O.
"""
from __future__ import annotations

import re
import shlex

__all__ = ["filter_build_output"]

MIN_INPUT_CHARS = 4000
CONTEXT_BEFORE = 3
CONTEXT_AFTER = 8
TAIL_LINES = 20

_ENV_ASSIGNMENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
_PIPELINE_SEPARATORS = {"|", "||", "&&", ";", "2>&1", "1>&2", "&>"}
_IGNORED_WORDS = {"env", "time", "command"}

# Match an error token on word boundaries so a passing run that mentions a
# crate or test named `*error*` (e.g. `serde_error`, `test_error_path ... ok`)
# does not keep every line.  Real failures use `error:`, `error[...]`, or
# standalone "Error:" in npm logs.
_FAILURE_MARKERS = [
    re.compile(r"\berror\b", re.IGNORECASE),
    re.compile(r"\bFAILED\b"),
    re.compile(r"\bfailed\b", re.IGNORECASE),
    re.compile(r"\bpanicked\b"),
    re.compile(r"Traceback"),
    re.compile(r"\bassert\b"),
    re.compile(r"^\s*E "),
    re.compile(r"^---- "),
]

_SUMMARY_MARKERS = [
    re.compile(r"test result:"),
    re.compile(r"\b\d+ passed\b"),
    re.compile(r"\b\d+ failed\b"),
    re.compile(r"\bTests:"),
    re.compile(r"warning: \d+ warnings?"),
    re.compile(r"\bexit status\b"),
    re.compile(r"\bexit code\b"),
]


def _split_command(command: str) -> list[str]:
    try:
        return shlex.split(command, posix=True)
    except ValueError:
        return command.split()


def _recognize(tokens: list[str]) -> bool:
    i = 0
    n = len(tokens)
    while i < n:
        tok = tokens[i]
        if not tok or tok in _PIPELINE_SEPARATORS or tok.startswith(("1>", "2>", "<", ">")):
            break
        if _ENV_ASSIGNMENT.match(tok) or tok in _IGNORED_WORDS:
            i += 1
            continue
        if tok == "cd":
            i += 1
            while i < n and tokens[i] not in {"&&", ";", "|", "||"}:
                i += 1
            if i < n and tokens[i] == "&&":
                i += 1
                continue
            break
        if tok == "uv" and i + 1 < n and tokens[i + 1] == "run":
            i += 2
            continue
        if tok == "npx":
            i += 1
            while i < n and tokens[i].startswith("-"):
                i += 1
            continue
        break

    if i >= n:
        return False
    cmd = tokens[i]
    base = cmd.rsplit("/", 1)[-1]
    args = tokens[i + 1 :]
    first_arg = args[0] if args else ""

    if cmd == "cargo" or base == "cargo":
        return first_arg in {"test", "build", "check", "clippy", "nextest"}
    if cmd in {"pytest", "vitest", "jest", "tsc"}:
        return True
    if base in {"pytest", "vitest", "jest", "tsc"}:
        return True
    if cmd in {"python", "python3"} or base in {"python", "python3"}:
        return first_arg == "-m" and len(args) > 1 and args[1] == "pytest"
    if cmd in {"npm", "pnpm", "yarn"}:
        if first_arg == "test":
            return True
        return first_arg == "run" and len(args) > 1 and args[1] == "build"
    if cmd == "go":
        return first_arg == "test"
    if cmd == "make":
        return True
    if cmd == "nexus":
        return first_arg == "check"
    return cmd in {"scripts/nexus", "./scripts/nexus"} and first_arg == "check"


def _matches_command(command: str) -> bool:
    return _recognize(_split_command(command))


def _line_matches(line: str, patterns: list[re.Pattern[str]]) -> bool:
    return any(pattern.search(line) for pattern in patterns)


def _merge(windows: list[tuple[int, int]]) -> list[tuple[int, int]]:
    if not windows:
        return []
    windows.sort()
    merged = [windows[0]]
    for start, end in windows[1:]:
        last_start, last_end = merged[-1]
        if start <= last_end + 1:
            merged[-1] = (last_start, max(last_end, end))
        else:
            merged.append((start, end))
    return merged


def filter_build_output(command: str, text: str) -> str | None:
    """Filter test/build output, or return None when not applicable.

    Returns None when the command is not a recognized test/build command,
    when the output is at most 4000 chars, or when no failure or summary
    line matched (the caller then falls back to a plain head+tail clip).
    """
    if len(text) <= MIN_INPUT_CHARS or not _matches_command(command):
        return None

    lines = text.splitlines()
    total = len(lines)
    marker_lines: list[int] = []
    for idx, line in enumerate(lines):
        if _line_matches(line, _SUMMARY_MARKERS) or _line_matches(line, _FAILURE_MARKERS):
            marker_lines.append(idx)

    if not marker_lines:
        return None

    windows: list[tuple[int, int]] = []
    for idx in marker_lines:
        windows.append((max(0, idx - CONTEXT_BEFORE), min(total - 1, idx + CONTEXT_AFTER)))
    windows.append((max(0, total - TAIL_LINES), total - 1))
    merged = _merge(windows)

    out: list[str] = []
    cursor = 0
    for start, end in merged:
        if start > cursor:
            out.append(f"… [{start - cursor} lines omitted]")
        out.extend(lines[start : end + 1])
        cursor = end + 1
    if cursor < total:
        out.append(f"… [{total - cursor} lines omitted]")

    return "\n".join(out)
