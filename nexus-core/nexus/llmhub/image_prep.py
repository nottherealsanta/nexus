"""Prepare provider images using OpenCode's screenshot compression and resize policy.

The original artifact is never changed. Wire results are deterministic and cached so replay keeps a stable prefix.
"""
from __future__ import annotations

import base64
import binascii
import hashlib
import io
import threading
import warnings
from collections import OrderedDict

from PIL import Image, ImageOps, UnidentifiedImageError

WIRE_LONG_EDGE = 2000
WIRE_MAX_BASE64_BYTES = 999_900  # leave room for the data URL prefix within 1 MB
_PNG_PASSTHROUGH_MAX_BASE64_BYTES = 384 * 1024
_SMALL_PNG_MAX_PIXELS = 256 * 256
_QUALITIES = (80, 70, 55, 40)
_CACHE_BYTE_LIMIT = 32 * 1024 * 1024
_cache: OrderedDict[tuple[bytes, int, int], str] = OrderedDict()
_cache_bytes = 0
_cache_lock = threading.Lock()
_FORMATS = {"image/png": "PNG", "image/jpeg": "JPEG", "image/gif": "GIF", "image/webp": "WEBP"}


def prepare_wire_image(
    url: str | None, *, long_edge: int = WIRE_LONG_EDGE, max_base64_bytes: int = WIRE_MAX_BASE64_BYTES
) -> str | None:
    """Compress screenshots and resize oversized data URLs; leave undecodable inputs for the provider to reject."""
    global _cache_bytes
    if not url:
        return url
    header, sep, data = url.partition(",")
    if not sep or not header.startswith("data:image/") or not header.endswith(";base64") or header[5:-7] not in _FORMATS:
        return url
    key = (hashlib.sha256(url.encode()).digest(), long_edge, max_base64_bytes)
    with _cache_lock:
        cached = _cache.get(key)
        if cached is not None:
            _cache.move_to_end(key)
            return cached
    result = _prepare(header, data, long_edge, max_base64_bytes)
    if result == url:
        return url
    size = len(result)
    with _cache_lock:
        if key not in _cache and size <= _CACHE_BYTE_LIMIT:
            while _cache and _cache_bytes + size > _CACHE_BYTE_LIMIT:
                _, removed = _cache.popitem(last=False)
                _cache_bytes -= len(removed)
            _cache[key] = result
            _cache_bytes += size
    return result


def _prepare(header: str, data: str, long_edge: int, max_base64_bytes: int) -> str:
    url = f"{header},{data}"
    mime = header[5:-7]
    try:
        raw = base64.b64decode(data, validate=True)
        with warnings.catch_warnings():
            warnings.simplefilter("error", Image.DecompressionBombWarning)
            with Image.open(io.BytesIO(raw)) as original:
                if original.format != _FORMATS[mime]:
                    return url
                width, height = original.size
                fits = max(width, height) <= long_edge and len(data) <= max_base64_bytes
                small_png = len(data) <= _PNG_PASSTHROUGH_MAX_BASE64_BYTES or width * height <= _SMALL_PNG_MAX_PIXELS
                if fits and (mime != "image/png" or small_png):
                    return url
                image = ImageOps.exif_transpose(original)
                image.load()
    except (ValueError, binascii.Error, OSError, UnidentifiedImageError, Image.DecompressionBombError,
            Image.DecompressionBombWarning):
        return url

    transparent = mime != "image/jpeg" and _has_transparency(image)
    if fits:
        if transparent:
            return url
        jpeg = _encode(image, "JPEG", quality=_QUALITIES[0])
        return _url("image/jpeg", jpeg) if _base64_length(jpeg) < len(data) else url

    width, height = image.size
    scale = min(1, long_edge / width, long_edge / height)
    size = (max(1, int(width * scale + 0.5)), max(1, int(height * scale + 0.5)))
    for _ in range(32):
        resized = image if size == image.size else image.resize(size, Image.Resampling.LANCZOS)
        png_first = transparent or size[0] * size[1] <= _SMALL_PNG_MAX_PIXELS
        encoders = [("PNG", None)] + [("JPEG", quality) for quality in _QUALITIES]
        if not png_first:
            encoders = encoders[1:] + encoders[:1]
        for fmt, quality in encoders:
            encoded = _encode(resized, fmt, **({"quality": quality} if quality is not None else {}))
            if _base64_length(encoded) <= max_base64_bytes:
                return _url("image/png" if fmt == "PNG" else "image/jpeg", encoded)
        next_size = tuple(max(1, int(side * 0.75)) for side in size)
        if next_size == size:
            break
        size = next_size
    return url


def _has_transparency(image: Image.Image) -> bool:
    alpha = image.convert("RGBA").getchannel("A")
    width, height = image.size
    columns, rows = min(64, width), min(64, height)
    transparent = sum(
        alpha.getpixel((int((column + 0.5) * width / columns), int((row + 0.5) * height / rows))) < 250
        for row in range(rows) for column in range(columns)
    )
    return transparent > columns * rows * 0.05


def _encode(image: Image.Image, fmt: str, **options) -> bytes:
    out = io.BytesIO()
    if fmt == "PNG":
        image = image.convert("RGBA" if "A" in image.getbands() or "transparency" in image.info else "RGB")
        image.save(out, format="PNG", optimize=True)
    else:
        image.convert("RGB").save(out, format="JPEG", **options)
    return out.getvalue()


def _base64_length(raw: bytes) -> int:
    return ((len(raw) + 2) // 3) * 4


def _url(mime: str, raw: bytes) -> str:
    return f"data:{mime};base64,{base64.b64encode(raw).decode('ascii')}"
