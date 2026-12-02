"""Wire-only image preparation shared by every dialect: downscale and re-encode oversized images.

The stored artifact never changes; only the copy placed in a request does. The result is a pure function of the
data URL and the parameters below, and is cached, so repeated requests send identical bytes (stable prompt cache).
An image already within both limits is returned untouched.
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

WIRE_LONG_EDGE = 1568
WIRE_MAX_BYTES = 1_000_000  # encoded (binary) size
_QUALITIES = (85, 75, 65, 55)
_CACHE_BYTE_LIMIT = 32 * 1024 * 1024
_cache: OrderedDict[tuple[bytes, int, int], str] = OrderedDict()
_cache_bytes = 0
_cache_lock = threading.Lock()
_FORMATS = {"image/png": "PNG", "image/jpeg": "JPEG", "image/gif": "GIF", "image/webp": "WEBP"}


def prepare_wire_image(url: str | None, *, long_edge: int = WIRE_LONG_EDGE, max_bytes: int = WIRE_MAX_BYTES) -> str | None:
    """`url` itself when small enough (or not decodable); otherwise a downscaled/re-encoded data URL."""
    global _cache_bytes
    if not url:
        return url
    header, sep, data = url.partition(",")
    if not sep or not header.startswith("data:image/") or not header.endswith(";base64") or header[5:-7] not in _FORMATS:
        return url
    key = (hashlib.sha256(url.encode()).digest(), long_edge, max_bytes)
    with _cache_lock:
        cached = _cache.get(key)
        if cached is not None:
            _cache.move_to_end(key)
            return cached
    result = _prepare(header, data, long_edge, max_bytes)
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


def _prepare(header: str, data: str, long_edge: int, max_bytes: int) -> str:
    url = f"{header},{data}"
    mime = header[5:-7]
    try:
        raw = base64.b64decode(data, validate=True)
        with warnings.catch_warnings():
            warnings.simplefilter("error", Image.DecompressionBombWarning)
            with Image.open(io.BytesIO(raw)) as original:
                if original.format != _FORMATS[mime]:
                    return url
                if len(raw) <= max_bytes and max(original.size) <= long_edge:
                    return url
                image = ImageOps.exif_transpose(original)
                image.load()
    except (ValueError, binascii.Error, OSError, UnidentifiedImageError, Image.DecompressionBombError,
            Image.DecompressionBombWarning):
        return url  # the provider reports what it cannot read
    image.thumbnail((long_edge, long_edge), Image.Resampling.LANCZOS)
    if mime != "image/jpeg":  # lossless sources stay lossless when they fit
        encoded = _encode(image, "PNG")
        if len(encoded) <= max_bytes:
            return _url("image/png", encoded)
    flat = _flatten(image)
    while True:
        for quality in _QUALITIES:
            encoded = _encode(flat, "JPEG", quality=quality)
            if len(encoded) <= max_bytes:
                return _url("image/jpeg", encoded)
        if flat.size == (1, 1):
            return _url("image/jpeg", encoded)
        flat = flat.resize(tuple(max(1, int(side * 0.85)) for side in flat.size), Image.Resampling.LANCZOS)


def _flatten(image: Image.Image) -> Image.Image:
    rgba = image.convert("RGBA")
    background = Image.new("RGBA", rgba.size, (255, 255, 255, 255))
    return Image.alpha_composite(background, rgba).convert("RGB")


def _encode(image: Image.Image, fmt: str, **options) -> bytes:
    out = io.BytesIO()
    if fmt == "PNG":
        image = image.convert("RGBA" if "A" in image.getbands() or image.mode == "P" else "RGB")
        image.save(out, format="PNG", optimize=True)
    else:
        image.save(out, format=fmt, **options)
    return out.getvalue()


def _url(mime: str, raw: bytes) -> str:
    return f"data:{mime};base64,{base64.b64encode(raw).decode('ascii')}"
