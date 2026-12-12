"""`glob`: workspace paths matching a shell pattern.

Adapted from old Nexus nexus/tools/builtin/glob.py. Respects `.gitignore` in a
Git work tree, skips hidden entries unless asked, and never follows symlinks.
"""
from __future__ import annotations

import re
from typing import Any

from ..llmhub.types import ToolSpec
from .base import Tool, ToolContext, ToolError, arguments, clip
from .walk import glob_match, pattern_error, resolve_dir, search_base, walk

MAX_MATCHES = 200


async def run(args: dict[str, Any], ctx: ToolContext) -> str:
    arguments(args, "pattern path include_hidden")
    pattern = args.get("pattern")
    if not isinstance(pattern, str) or not pattern.strip("/ "):
        raise ToolError("pattern must be a non-empty string")
    if pattern.startswith("/"):
        raise ToolError("pattern must be relative to the search root")
    if (problem := pattern_error(pattern)) is not None:
        raise ToolError(f"pattern {problem}")
    root = resolve_dir(ctx, args.get("path"), outside=True)  # reads may leave the workspace; permission rules gate them
    outside = search_base(ctx, root)
    base = outside or ctx.workspace.resolve()
    pattern = pattern.removeprefix("./")
    patterns = [pattern]
    while any(re.search(r"\{[^{}]*,[^{}]*\}", p) for p in patterns):
        expanded = []
        for p in patterns:
            if m := re.search(r"\{([^{}]*,[^{}]*)\}", p):
                expanded.extend(p[:m.start()] + option + p[m.end():] for option in m[1].split(","))
            else:
                expanded.append(p)
        if len(expanded) > 64:
            raise ToolError("too many brace alternatives (maximum 64)")
        patterns = expanded
    prefix = root.relative_to(base).as_posix()
    prefix = "" if prefix == "." else prefix + "/"
    entries, cut = await walk(base, root, include_hidden=bool(args.get("include_hidden")))
    matches = [(str(base / rel) if outside else rel, is_dir) for rel, is_dir in entries
               if any((is_dir or not p.endswith("/")) and glob_match(rel.removeprefix(prefix), p.rstrip("/")) for p in patterns)]
    shown = [rel + "/" if is_dir else rel for rel, is_dir in matches[:MAX_MATCHES]]
    lines = list(shown)
    if len(matches) > MAX_MATCHES or cut:
        counted = f"at least {len(matches)}" if cut else str(len(matches))
        lines.append(f"[showing {len(shown)} of {counted} matches"
                     f"{'; the walk stopped at ' + str(len(entries)) + ' entries' if cut else ''}; narrow the pattern or path]")
    elif not shown:
        lines.append("no matches")
    return clip("\n".join(lines))


TOOL = Tool(
    ToolSpec(
        name="glob",
        description="List files and directories whose path matches a shell glob such as `src/**/*.py`. "
                    "Paths are relative to the workspace (absolute when `path` is outside it); results are sorted. "
                    "Respects .gitignore and skips hidden files.",
        parameters={
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Glob relative to `path`; `**` spans directories. "
                                                              "A trailing `/` matches directories only."},
                "path": {"type": "string", "description": "Directory to search under. Default: the workspace."},
                "include_hidden": {"type": "boolean", "description": "Include dot-prefixed entries. Default false."},
            },
            "required": ["pattern"],
        },
    ),
    run,
)
