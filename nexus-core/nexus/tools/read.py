"""`read`: a text file with line numbers, by line window, after a `[version abcdef]` line.

Lines over 2,000 characters and output over 30,000 characters are clipped, and
the output says so.
"""
from __future__ import annotations

import hashlib
from typing import Any

from ..llmhub.types import Media, ToolSpec
from .base import Tool, ToolContext, ToolError, ToolOutput, clip, resolve
from .suggest import did_you_mean

DEFAULT_LIMIT = 2000
MAX_LINE_CHARS = 2000
_IMAGE_SIGNATURES = ((b"\x89PNG\r\n\x1a\n", "image/png"), (b"\xff\xd8\xff", "image/jpeg"),
                     (b"GIF87a", "image/gif"), (b"GIF89a", "image/gif"))


def file_version(data: bytes) -> str:
    """The first 6 hex digits of SHA-256 over the whole file; computed, never stored."""
    return hashlib.sha256(data).hexdigest()[:6]


def _image_mime(data: bytes) -> str | None:
    for signature, mime in _IMAGE_SIGNATURES:
        if data.startswith(signature):
            return mime
    return "image/webp" if data[:4] == b"RIFF" and data[8:12] == b"WEBP" else None


async def run(args: dict[str, Any], ctx: ToolContext) -> str:
    path = resolve(ctx, args.get("path"), outside=True)  # reads may leave the workspace; permission rules gate them
    display = str(path) if ctx.cwd_changed else args["path"]
    offset = int(args.get("offset") or 1)
    limit = int(args.get("limit") or DEFAULT_LIMIT)
    if offset < 1 or limit < 1:
        raise ToolError("offset and limit must be positive")
    if path.is_dir():
        entries = sorted(p.name + ("/" if p.is_dir() else "") for p in path.iterdir())
        return clip(f"{display} is a directory ({len(entries)} entries):\n" + "\n".join(entries))
    if not path.is_file():
        raise ToolError(f"{display} does not exist" + await did_you_mean(ctx, path))
    data = path.read_bytes()
    mime = _image_mime(data)
    if mime is not None:
        return _image(ctx, path, display, data, mime)
    if b"\x00" in data[:8192]:
        raise ToolError(f"{display} looks binary ({len(data)} bytes)")
    lines = data.decode("utf-8", "replace").splitlines()
    if not lines:
        return f"[version {file_version(data)}]\n{display} is empty"
    if offset > len(lines):
        raise ToolError(f"offset {offset} is past the end of {display} ({len(lines)} lines)")
    window = lines[offset - 1 : offset - 1 + limit]
    out = []
    for number, line in enumerate(window, start=offset):
        if len(line) > MAX_LINE_CHARS:
            line = line[:MAX_LINE_CHARS] + f" [… line clipped at {MAX_LINE_CHARS} of {len(line)} characters]"
        out.append(f"{number:>6}\t{line}")
    end = offset - 1 + len(window)
    footer = f"\n[lines {offset}–{end} of {len(lines)}]" if (offset > 1 or end < len(lines)) else ""
    body = "\n".join(out) + footer
    prefix = f"[version {file_version(data)}]\n"
    prefix += f"[path: {display}]\n" if ctx.cwd_changed else ""
    return clip(prefix + body)


def _image(ctx: ToolContext, path: Any, display: str, data: bytes, mime: str) -> str:
    """An image file goes to the model as an image, stored as an artifact like any tool image."""
    if ctx.save_media is None:
        where = ("a code cell cannot show images; call `read` directly, outside `code`, to see it"
                 if not ctx.model_visible else "images cannot be shown outside a session")
        raise ToolError(f"{display} is an image ({mime}, {len(data)} bytes); {where}")
    try:
        artifact = ctx.save_media(data, mime, path.name)
    except ValueError as exc:
        raise ToolError(f"{display} is an image ({mime}, {len(data)} bytes) that cannot be shown: {exc}") from exc
    prefix = f"[path: {display}]\n" if ctx.cwd_changed else ""
    return ToolOutput(f"{prefix}[image {display} ({mime}, {len(data)} bytes) saved as artifact {artifact}]",
                      (Media(artifact, mime, path.name),))


TOOL = Tool(
    ToolSpec(
        name="read",
        description="Read a text file (with line numbers), view an image file (PNG, JPEG, GIF, WebP), or list a directory. Paths are relative to the workspace. "
                    "Use `offset` and `limit` for large files. Prefer one larger read over many small slices, and use `grep` to find specific content in large files.",
        parameters={
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File or directory path."},
                "offset": {"type": "integer", "description": "First line to read, 1-based. Default 1."},
                "limit": {"type": "integer", "description": f"Number of lines. Default {DEFAULT_LIMIT}."},
            },
            "required": ["path"],
        },
    ),
    run,
)
