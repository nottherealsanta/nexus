import base64
import io
import random
from collections import OrderedDict

import pytest
from PIL import Image as PILImage

from nexus.llmhub import anthropic_images
from nexus.llmhub.anthropic import AnthropicProvider
from nexus.llmhub.anthropic_images import prepare_image
from nexus.llmhub.types import Image, Media, Message, ProviderError, Request, ToolResult


def data_url(image, format="PNG", **options):
    output = io.BytesIO()
    image.save(output, format=format, **options)
    mime = "jpeg" if format == "JPEG" else format.lower()
    return f"data:image/{mime};base64," + base64.b64encode(output.getvalue()).decode()


def decoded(result):
    return PILImage.open(io.BytesIO(base64.b64decode(result[1])))


@pytest.mark.parametrize("format", ["PNG", "JPEG", "GIF", "WEBP"])
def test_small_images_are_byte_for_byte_unchanged(format):
    url = data_url(PILImage.new("RGB", (80, 40), "red"), format)
    mime, data = prepare_image(url)
    assert f"data:{mime};base64,{data}" == url


def test_byte_limit_downscales_without_cropping_or_losing_alpha(monkeypatch):
    image = PILImage.frombytes("RGBA", (200, 100), random.Random(1).randbytes(200 * 100 * 4))
    url = data_url(image)
    monkeypatch.setattr(anthropic_images, "IMAGE_BASE64_LIMIT", 10_000)
    result = prepare_image(url)
    assert result[0] == "image/png" and len(result[1]) <= 10_000
    resized = decoded(result)
    assert resized.width < 200 and resized.height < 100
    assert abs(resized.width / resized.height - 2) < 0.1
    assert resized.mode == "RGBA"
    assert data_url(image) == url


def test_dimension_limit_and_exif_orientation():
    image = PILImage.new("RGB", (100, 50), "red")
    exif = PILImage.Exif()
    exif[274] = 6
    result = prepare_image(data_url(image, "JPEG", exif=exif), dimension_limit=40)
    assert decoded(result).size == (20, 40)
    assert decoded(result).getexif().get(274) is None


def test_hard_dimension_limit():
    result = prepare_image(data_url(PILImage.new("RGB", (8001, 1))))
    assert decoded(result).size == (8000, 1)


def test_transformed_images_are_cached(monkeypatch):
    url = data_url(PILImage.new("RGB", (83, 47), "blue"))
    first = prepare_image(url, dimension_limit=30)
    def fail(*args, **kwargs):
        raise AssertionError("history image should not be processed again")
    monkeypatch.setattr(anthropic_images, "_prepare_image", fail)
    assert prepare_image(url, dimension_limit=30) == first


def test_cache_is_byte_bounded_and_evicts_old_images(monkeypatch):
    monkeypatch.setattr(anthropic_images, "_cache", OrderedDict())
    monkeypatch.setattr(anthropic_images, "_cache_bytes", 0)
    monkeypatch.setattr(anthropic_images, "_CACHE_BYTE_LIMIT", 200)
    for color in ("red", "blue", "green"):
        prepare_image(data_url(PILImage.new("RGB", (80, 40), color)), dimension_limit=20)
    assert len(anthropic_images._cache) == 1
    assert anthropic_images._cache_bytes <= 200


def test_exact_byte_limit_is_unchanged(monkeypatch):
    url = data_url(PILImage.new("RGB", (80, 40), "yellow"))
    monkeypatch.setattr(anthropic_images, "IMAGE_BASE64_LIMIT", len(url.partition(",")[2]))
    mime, data = prepare_image(url)
    assert f"data:{mime};base64,{data}" == url


def test_user_tool_and_history_images_share_many_image_dimension_limit():
    url = data_url(PILImage.new("RGB", (3100, 100), "green"))
    image = Image(url)
    media = Media("image", "image/png", data_url=url)
    messages = (Message("user", (image,) * 20), Message("tool", (ToolResult("call", "screenshot", media=(media,)),)))
    provider = AnthropicProvider(None, cache=False)
    body = provider.body(Request("claude-opus-5-5", "", messages))
    blocks = body["messages"][0]["content"]
    sources = [block["source"] for block in blocks[:20]] + [blocks[20]["content"][1]["source"]]
    assert all(decoded((s["media_type"], s["data"])).width == 2000 for s in sources)  # shared wire prep runs first
    assert decoded(prepare_image(url, dimension_limit=3000)).width == 3000  # the many-image ceiling still applies
    assert messages[0].parts[0].data_url == url and messages[1].parts[0].media[0].data_url == url
    single = provider.body(Request("claude-opus-5-5", "", (Message("user", (image,)),)))
    assert decoded(("", single["messages"][0]["content"][0]["source"]["data"])).width == 2000


@pytest.mark.parametrize("url", ["https://example.com/image.png", "data:image/png;base64,!!!",
    "data:image/png;base64,AA==", "data:image/svg+xml;base64,AA=="])
@pytest.mark.asyncio
async def test_invalid_image_fails_before_auth(url):
    class Auth:
        async def headers(self):
            raise AssertionError("must not resolve credentials")
    with pytest.raises(ProviderError, match="claude: image"):
        _ = [event async for event in AnthropicProvider(Auth()).stream(
            Request("claude-opus-5-5", "", (Message("user", (Image(url),)),)))]


def test_decompression_bomb_is_rejected(monkeypatch):
    url = data_url(PILImage.new("RGB", (50, 50)))
    monkeypatch.setattr(PILImage, "MAX_IMAGE_PIXELS", 1000)
    with pytest.raises(ProviderError, match="decoded safely"):
        prepare_image(url)
