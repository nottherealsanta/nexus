import base64
import io
import random

from PIL import Image as PILImage
from PIL import ImageFilter

from nexus.llmhub.chat import chat_messages
from nexus.llmhub.image_prep import WIRE_LONG_EDGE, WIRE_MAX_BYTES, prepare_wire_image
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
    _header, raw, image = decode(url)
    assert max(image.size) <= WIRE_LONG_EDGE
    assert len(raw) <= WIRE_MAX_BYTES + 1000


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
    jpeg = url_of(PILImage.new("RGB", (2000, 100), "red"), "JPEG")
    out = prepare_wire_image(jpeg)
    assert out.startswith("data:image/jpeg") and decode(out)[2].width == WIRE_LONG_EDGE
    assert prepare_wire_image("data:image/png;base64,@@@") == "data:image/png;base64,@@@"
