"""Wire-only image preparation for the native Claude API."""
from __future__ import annotations

import base64
import binascii
import hashlib
import io
import threading
import warnings
from collections import OrderedDict

from PIL import Image, ImageOps, UnidentifiedImageError

from .types import ProviderError

IMAGE_BASE64_LIMIT = 10_000_000
IMAGE_DIMENSION_LIMIT = 8000
MANY_IMAGE_DIMENSION_LIMIT = 3000
_CACHE_BYTE_LIMIT = 32 * 1024 * 1024
_cache: OrderedDict[tuple[bytes, int, int], tuple[str, str]] = OrderedDict()
_cache_bytes = 0
_cache_lock = threading.Lock()
_FORMATS = {"image/png": "PNG", "image/jpeg": "JPEG", "image/gif": "GIF", "image/webp": "WEBP"}


def prepare_image(url: str, *, dimension_limit: int = IMAGE_DIMENSION_LIMIT) -> tuple[str, str]:
    global _cache_bytes
    key = (hashlib.sha256(url.encode()).digest(), dimension_limit, IMAGE_BASE64_LIMIT)
    with _cache_lock:
        cached = _cache.get(key)
        if cached is not None:
            _cache.move_to_end(key)
            return cached
    result = _prepare_image(url, dimension_limit=dimension_limit)
    header, _, data = url.partition(",")
    if result == (header[5:-7], data):
        return result
    size = len(result[1])
    with _cache_lock:
        if key not in _cache and size <= _CACHE_BYTE_LIMIT:
            while _cache and _cache_bytes + size > _CACHE_BYTE_LIMIT:
                _, removed = _cache.popitem(last=False)
                _cache_bytes -= len(removed[1])
            _cache[key] = result
            _cache_bytes += size
    return result


def _prepare_image(url: str, *, dimension_limit: int) -> tuple[str, str]:
    header, separator, data = url.partition(",")
    if not separator or not header.startswith("data:image/") or not header.endswith(";base64"):
        raise ProviderError("claude-direct: images must be base64 data URLs")
    mime = header[5:-7]
    if mime not in _FORMATS:
        raise ProviderError("claude-direct: images must be PNG, JPEG, GIF or WebP")
    try:
        raw = base64.b64decode(data, validate=True)
        with warnings.catch_warnings():
            warnings.simplefilter("error", Image.DecompressionBombWarning)
            with Image.open(io.BytesIO(raw)) as original:
                if original.format != _FORMATS[mime]:
                    raise ProviderError("claude-direct: image format does not match its media type")
                if len(data) <= IMAGE_BASE64_LIMIT and max(original.size) <= dimension_limit:
                    return mime, data
                image = ImageOps.exif_transpose(original)
                image.thumbnail((dimension_limit, dimension_limit), Image.Resampling.LANCZOS)
                output_format = "JPEG" if mime == "image/jpeg" else "PNG"
                image = image.convert("RGB" if output_format == "JPEG" else "RGBA")
                while True:
                    output = io.BytesIO()
                    image.save(output, format=output_format, **({"quality": 95} if output_format == "JPEG" else {}))
                    encoded = base64.b64encode(output.getvalue()).decode("ascii")
                    if len(encoded) <= IMAGE_BASE64_LIMIT:
                        return ("image/jpeg" if output_format == "JPEG" else "image/png"), encoded
                    if image.size == (1, 1):
                        raise ProviderError("claude-direct: image cannot fit the per-image size limit")
                    scale = min(0.85, (IMAGE_BASE64_LIMIT / len(encoded)) ** 0.5 * 0.95)
                    image = image.resize(tuple(max(1, int(side * scale)) for side in image.size), Image.Resampling.LANCZOS)
    except (ValueError, binascii.Error, OSError, UnidentifiedImageError,
            Image.DecompressionBombError, Image.DecompressionBombWarning) as exc:
        raise ProviderError("claude-direct: image cannot be decoded safely") from exc
