#!/usr/bin/env python3
"""Check that relative links in tracked Markdown resolve to tracked files.

Run from anywhere in the repository:

    python3 scripts/check_md_links.py

Only files tracked by Git (including those of component submodules) are considered, so a link cannot pass by pointing at an
untracked or generated file. `CHANGELOG.md`, `references/`, `node_modules/` and
`vendor/` are skipped. Anchors are checked only for their file part; links that
leave the repository (for example to a sibling checkout) are ignored because CI
cannot resolve them.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path, PurePosixPath
from urllib.parse import unquote

SKIP_PARTS = {"references", "node_modules", "vendor"}
SKIP_NAMES = {"CHANGELOG.md"}

# Inline links/images and reference-style definitions. Fenced blocks and inline
# code are removed first, so examples do not count as links.
INLINE = re.compile(r"!?\[[^\]]*\]\(\s*(<[^>]*>|[^)\s]+)(?:\s+[^)]*)?\)")
REFERENCE = re.compile(r"^[ \t]{0,3}\[[^\]]+\]:[ \t]*(<[^>]*>|\S+)", re.MULTILINE)
FENCE = re.compile(r"^(```|~~~).*?^\1[ \t]*$", re.MULTILINE | re.DOTALL)
INLINE_CODE = re.compile(r"`+[^`]*`+")
EXTERNAL = re.compile(r"^(?:[a-zA-Z][a-zA-Z0-9+.-]*:|//|#)")


def tracked_files() -> set[str]:
    out = subprocess.check_output(["git", "ls-files", "--recurse-submodules", "-z"], text=True)
    return {name for name in out.split("\0") if name}


def markdown_files(tracked: set[str]) -> list[str]:
    files = []
    for name in sorted(tracked):
        path = PurePosixPath(name)
        if path.suffix.lower() != ".md" or path.name in SKIP_NAMES:
            continue
        if SKIP_PARTS.intersection(path.parts):
            continue
        files.append(name)
    return files


def destination(raw: str) -> str | None:
    raw = raw.strip()
    if raw.startswith("<") and raw.endswith(">"):
        raw = raw[1:-1].strip()
    if not raw or EXTERNAL.match(raw):
        return None
    # Strip an anchor or query; only the file part is checked.
    raw = raw.split("#", 1)[0].split("?", 1)[0]
    raw = unquote(raw)
    if not raw or "{" in raw or "<" in raw or "$" in raw:
        return None
    return raw


def resolve(source: str, raw: str) -> str | None:
    parts: list[str] = []
    for part in PurePosixPath(PurePosixPath(source).parent, raw).parts:
        if part == "..":
            if not parts:
                return None  # leaves the repository
            parts.pop()
        elif part not in (".", "/"):
            parts.append(part)
    return "/".join(parts)


def links(text: str):
    text = FENCE.sub("", text)
    text = INLINE_CODE.sub("", text)
    for lineno, line in enumerate(text.splitlines(), 1):
        for pattern in (INLINE, REFERENCE):
            for match in pattern.finditer(line):
                yield lineno, match.group(1)


def main() -> int:
    tracked = tracked_files()
    broken = []
    for name in markdown_files(tracked):
        text = (Path(name)).read_text(encoding="utf-8", errors="replace")
        for lineno, raw in links(text):
            dest = destination(raw)
            if dest is None:
                continue
            target = resolve(name, dest)
            if target is not None and target not in tracked:
                broken.append((name, lineno, dest, target))
    for name, lineno, dest, target in broken:
        print(f"{name}:{lineno}: {dest} -> {target} (not tracked)")
    if broken:
        print(f"\n{len(broken)} broken Markdown link(s)", file=sys.stderr)
        return 1
    print(f"Markdown links: {len(markdown_files(tracked))} files, all relative links resolve")
    return 0


if __name__ == "__main__":
    sys.exit(main())
