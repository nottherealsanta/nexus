"""`read`: a text file with line numbers, by line window, after a `[version abcdef]` line.

Lines over 2,000 characters and output over 30,000 characters are clipped, and
the output says so.
"""
from __future__ import annotations

import asyncio
import hashlib
import io
from typing import Any

from PIL import Image, ImageOps

from ..llmhub.types import Media, ToolSpec
from .base import MAX_OUTPUT_CHARS, Tool, ToolContext, ToolError, ToolOutput, arguments, resolve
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
    arguments(args, "path offset limit max_dim")
    dim = args.get("max_dim", 1200)
    if isinstance(dim, bool) or not isinstance(dim, int) or not 1 <= dim <= 1800:
        raise ToolError("max_dim must be an integer from 1 to 1800")
    path = resolve(ctx, args.get("path"), outside=True)  # reads may leave the workspace; permission rules gate them
    display = str(path) if ctx.cwd_changed else args["path"]
    offset_arg, limit_arg = args.get("offset"), args.get("limit")
    if isinstance(offset_arg, bool) or isinstance(limit_arg, bool):
        raise ToolError("offset and limit must be integers")
    try:
        offset = int(offset_arg) if offset_arg is not None and offset_arg != 0 else 1
        limit = int(limit_arg) if limit_arg is not None and limit_arg != 0 else DEFAULT_LIMIT
    except (TypeError, ValueError):
        raise ToolError("offset and limit must be integers") from None
    if offset < 1 or limit < 1:
        raise ToolError("offset and limit must be positive")
    loaded = await asyncio.to_thread(_load, path, display, offset, limit, ctx.cwd_changed)
    if loaded is None:
        raise ToolError(f"{display} does not exist" + await did_you_mean(ctx, path))
    kind, payload, mime = loaded
    if kind == "image":
        return await _image(ctx, path, display, payload, mime, dim)
    return payload


def _load(path: Any, display: str, offset: int, limit: int,
          cwd_changed: bool) -> tuple[str, Any, str | None] | None:
    if path.is_dir():
        entries = sorted(p.name + ("/" if p.is_dir() else "") for p in path.iterdir())
        return "text", _page(f"{display} is a directory ({len(entries)} entries):\n", entries, offset, limit,
                             directory=True), None
    if not path.is_file():
        return None
    data = path.read_bytes()
    mime = _image_mime(data)
    if mime is not None:
        return "image", data, mime
    if b"\x00" in data[:8192]:
        raise ToolError(f"{display} looks binary ({len(data)} bytes)")
    lines = data.decode("utf-8", "replace").splitlines()
    if not lines:
        return "text", f"[version {file_version(data)}]\n{display} is empty", None
    if offset > len(lines):
        raise ToolError(f"offset {offset} is past the end of {display} ({len(lines)} lines)")
    prefix = f"[version {file_version(data)}]\n"
    prefix += f"[path: {display}]\n" if cwd_changed else ""
    return "text", _page(prefix, lines, offset, limit), None


def _page(prefix: str, lines: list[str], offset: int, limit: int, *, directory: bool = False) -> str:
    total = len(lines)
    unit = "entries" if directory else "lines"
    if offset > total and offset != 1:
        raise ToolError(f"offset {offset} is past the end ({total} {unit})")
    used = len(prefix)
    rows = []
    footer = ""
    for n in range(offset, min(total, offset + limit - 1) + 1):
        line = lines[n - 1]
        if not directory and len(line) > MAX_LINE_CHARS:
            line = line[:MAX_LINE_CHARS] + f" [… line clipped at {MAX_LINE_CHARS} of {len(line)} characters; read cannot show the rest]"
        row = line if directory else f"{n:>6}\t{line}"
        hint = f"; continue at offset={n + 1}" if n < total else ""
        suffix = f"\n[{unit} {offset}–{n} of {total}{hint}]" if offset > 1 or hint else ""
        used += len(row) + bool(rows)
        if used + len(suffix) > MAX_OUTPUT_CHARS:
            break
        rows.append(row)
        footer = suffix
    return prefix + "\n".join(rows) + footer


def _scale(data: bytes, mime: str, dim: int) -> tuple[bytes, str, str]:
    try:
        with Image.open(io.BytesIO(data)) as source:
            size = f"{source.width}×{source.height}"
            if max(source.size) <= dim:
                return data, mime, f"original {size}, sent {size}"
            image = ImageOps.exif_transpose(source).convert("RGBA")
            image.thumbnail((dim, dim), Image.Resampling.LANCZOS)
            buf = io.BytesIO()
            if mime == "image/jpeg":
                image.convert("RGB").save(buf, "JPEG", quality=90)
            else:
                mime = "image/png"
                image.save(buf, "PNG")
            return buf.getvalue(), mime, f"original {size}, sent {image.width}×{image.height} (first frame)"
    except (OSError, ValueError, Image.DecompressionBombError) as exc:
        raise ToolError(f"cannot resize image: {exc}") from exc


async def _image(ctx: ToolContext, path: Any, display: str, data: bytes, mime: str, dim: int) -> str:
    """An image file goes to the model as an image, stored as an artifact like any tool image."""
    if ctx.save_media is None:
        where = ("a code cell cannot show images; call `read` directly, outside `code`, to see it"
                 if not ctx.model_visible else "images cannot be shown outside a session")
        raise ToolError(f"{display} is an image ({mime}, {len(data)} bytes); {where}")
    data, mime, dimensions = await asyncio.to_thread(_scale, data, mime, dim)
    name = path.with_suffix(".png").name if mime == "image/png" else path.name
    try:
        artifact = ctx.save_media(data, mime, name)
    except ValueError as exc:
        raise ToolError(f"{display} is an image ({mime}, {len(data)} bytes) that cannot be shown: {exc}") from exc
    prefix = f"[path: {display}]\n" if ctx.cwd_changed else ""
    return ToolOutput(f"{prefix}[image {display} ({mime}, {len(data)} bytes; {dimensions}) saved as artifact {artifact}]",
                      (Media(artifact, mime, name),))


TOOL = Tool(
    ToolSpec(
        name="read",
        description="Read a text file (with line numbers), view an image file (PNG, JPEG, GIF, WebP), or list a directory. Paths are relative to the workspace. "
                    "Use `offset` and `limit` for large files. Prefer one larger read over many small slices, and use `grep` to find specific content in large files.",
        parameters={
            "type": "object",
            "properties": {
                "max_dim": {"type": "integer", "minimum": 1, "maximum": 1800, "default": 1200, "description": "Maximum image side in pixels."},
                "path": {"type": "string", "description": "File or directory path."},
                "offset": {"type": "integer", "description": "First line to read, 1-based. Default 1."},
                "limit": {"type": "integer", "description": f"Number of lines. Default {DEFAULT_LIMIT}."},
            },
            "required": ["path"],
        },
    ),
    run,
)
