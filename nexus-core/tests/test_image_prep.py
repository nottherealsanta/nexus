import base64
import io
import random

from PIL import Image as PILImage
from PIL import ImageFilter

from nexus.llmhub.anthropic import AnthropicProvider
from nexus.llmhub.chat import chat_messages
from nexus.llmhub.claude import conversation
from nexus.llmhub.image_prep import WIRE_LONG_EDGE, WIRE_MAX_BASE64_BYTES, prepare_wire_image
from nexus.llmhub.responses import ResponsesQuirks, input_items
from nexus.llmhub.types import Image, Media, Message, Request, ToolResult


def url_of(image, fmt="PNG", **options):
    out = io.BytesIO()
    image.save(out, format=fmt, **options)
    return f"data:image/{fmt.lower()};base64," + base64.b64encode(out.getvalue()).decode()


def decode(url):
    header, _, data = url.partition(",")
    raw = base64.b64decode(data)
    return header, raw, PILImage.open(io.BytesIO(raw))


def big_png():
    rng = random.Random(7)
    tile = PILImage.frombytes("RGB", (100, 67), rng.randbytes(100 * 67 * 3)).filter(ImageFilter.GaussianBlur(1))
    return url_of(tile.resize((2400, 1600), PILImage.Resampling.BICUBIC))


def check(url):
    _header, _raw, image = decode(url)
    assert max(image.size) <= WIRE_LONG_EDGE
    assert len(url.partition(",")[2]) <= WIRE_MAX_BASE64_BYTES
    assert len(url.encode()) < 1_000_000


def test_big_png_is_prepared_in_chat_and_responses_requests():
    url = big_png()
    assert 1_500_000 < len(url) < 2_700_000
    msg = Message("user", (Image(url, "a.png"),))
    tool = Message("tool", (ToolResult("c1", "ok", False, (Media("a", "image/png", "s.png", url),)),))
    req = Request(model="m", instructions="", messages=(msg, tool))
    wire = chat_messages(req, origin="x")
    check(wire[0]["content"][0]["image_url"]["url"])
    check(wire[2]["content"][1]["image_url"]["url"])
    items = input_items(req.messages, origin="x", quirks=ResponsesQuirks())
    check(items[0]["content"][0]["image_url"])
    check(items[1]["output"][1]["image_url"])


def test_preparing_twice_is_identical_and_small_is_untouched():
    url = big_png()
    first = prepare_wire_image(url)
    assert first != url and prepare_wire_image(url) == first
    check(first)
    small = url_of(PILImage.new("RGB", (80, 40), "red"))
    assert prepare_wire_image(small) is small
    jpeg = url_of(PILImage.new("RGB", (2500, 100), "red"), "JPEG")
    out = prepare_wire_image(jpeg)
    assert out.startswith("data:image/jpeg") and decode(out)[2].width == WIRE_LONG_EDGE
    assert prepare_wire_image("data:image/png;base64,@@@") == "data:image/png;base64,@@@"


def test_screenshot_sized_history_is_compressed_for_all_dialects():
    image = PILImage.frombytes("RGB", (600, 400), random.Random(9).randbytes(600 * 400 * 3))
    url = url_of(image)
    assert 384 * 1024 < len(url.partition(",")[2]) < WIRE_MAX_BASE64_BYTES
    media = Media("image", "image/png", "screenshot.png", url)
    messages = (Message("user", (Image(url),)),) + tuple(
        Message("tool", (ToolResult(f"call{i}", "screenshot", media=(media,)),)) for i in range(4)
    )
    req = Request(model="m", instructions="", messages=messages)
    chat = chat_messages(req, origin="x")
    prepared = [chat[0]["content"][0]["image_url"]["url"]] + [
        entry["content"][1]["image_url"]["url"] for entry in chat[2::2]
    ]
    items = input_items(messages, origin="x", quirks=ResponsesQuirks())
    response_images = [items[0]["content"][0]["image_url"]] + [
        item["output"][1]["image_url"] for item in items[1:]
    ]
    assert len(prepared) == len(response_images) == 5
    assert all(result == prepared[0] for result in prepared + response_images)
    assert prepared[0].startswith("data:image/jpeg;base64,")
    assert all(len(result) < len(url) for result in prepared)
    assert all(len(result.encode()) < 1_000_000 for result in prepared)
    _, sdk_images = conversation(req)
    sdk_sources = [block["source"] for group in sdk_images for block in group if block["type"] == "image"]
    native = AnthropicProvider(None, cache=False).body(req)["messages"][0]["content"]
    native_sources = [native[0]["source"]] + [block["content"][1]["source"] for block in native[1:]]
    assert len(sdk_sources) == len(native_sources) == 5
    for source in sdk_sources + native_sources:
        assert f'data:{source["media_type"]};base64,{source["data"]}' == prepared[0]
    assert messages[0].parts[0].data_url == url and media.data_url == url


def test_opencode_png_passthrough_and_transparency_policy():
    small = url_of(PILImage.new("RGBA", (80, 80), (255, 0, 0, 0)))
    assert prepare_wire_image(small) == small
    efficient = url_of(PILImage.new("RGB", (800, 800), "red"))
    assert prepare_wire_image(efficient) == efficient
    rng = random.Random(33)
    pixels = bytearray(rng.randbytes(400 * 400 * 4))
    pixels[3::4] = bytes([0]) * (400 * 400)
    transparent = url_of(PILImage.frombytes("RGBA", (400, 400), bytes(pixels)))
    assert 384 * 1024 < len(transparent.partition(",")[2]) < WIRE_MAX_BASE64_BYTES
    assert prepare_wire_image(transparent) == transparent


def test_oversized_transparent_png_prefers_png_and_obeys_base64_limit():
    image = PILImage.new("RGBA", (2500, 500), (255, 0, 0, 100))
    output = prepare_wire_image(url_of(image))
    header, _, resized = decode(output)
    assert header == "data:image/png;base64"
    assert resized.size == (2000, 400)
    assert resized.getpixel((0, 0))[3] == 100
    check(output)
