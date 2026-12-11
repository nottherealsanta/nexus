"""`GET /api/session/{id}/image`: local images a session's messages reference, guarded by those messages."""
import pytest
from test_server import setup as setup  # noqa: PLC0414

from nexus.llmhub.types import Message, Text

PNG = b"\x89PNG\r\n\x1a\n" + bytes(range(16))


async def _session(rt, client, workspace, text):
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    rt.store.append_message(sid, Message("assistant", (Text(text),)))
    return sid


@pytest.fixture
def layout(tmp_path):
    root = tmp_path / "Spiral"
    root.mkdir()
    sibling = tmp_path / "Spiral-v4-images" / "assets"
    sibling.mkdir(parents=True)
    (sibling / "preview.png").write_bytes(PNG)
    (sibling / "résumé.PNG").write_bytes(PNG)
    (sibling / "notes.txt").write_text("x")
    return root, sibling


async def test_relative_sibling_and_absolute_are_served(setup, layout):
    rt, client, _, _ = setup
    root, sibling = layout
    rel = "../Spiral-v4-images/assets/preview.png"
    absolute = str(sibling / "preview.png")
    unicode_src = "../Spiral-v4-images/assets/résumé.PNG"
    sid = await _session(rt, client, root, f"![a]({rel}) ![b]({absolute}) ![c]({unicode_src})")
    for src in (rel, absolute):
        res = await client.get(f"/api/session/{sid}/image", params={"src": src})
        assert res.status_code == 200 and res.content == PNG
        assert res.headers["content-type"] == "image/png"
        assert res.headers["x-content-type-options"] == "nosniff"
        assert res.headers["cache-control"] == "private, max-age=60"
    res = await client.get(f"/api/session/{sid}/image", params={"src": unicode_src})
    assert res.status_code == 200 and res.content == PNG


async def test_percent_encoded_and_file_scheme_sources(setup, layout):
    rt, client, _, _ = setup
    root, sibling = layout
    encoded = f"file://{sibling}/pre%76iew.png"
    sid = await _session(rt, client, root, f"![a]({encoded})")
    res = await client.get(f"/api/session/{sid}/image", params={"src": encoded})
    assert res.status_code == 200 and res.content == PNG


async def test_unreferenced_src_is_forbidden(setup, layout):
    rt, client, _, _ = setup
    root, _ = layout
    sid = await _session(rt, client, root, "no images here")
    res = await client.get(f"/api/session/{sid}/image", params={"src": "../Spiral-v4-images/assets/preview.png"})
    assert res.status_code == 403


async def test_rejections(setup, layout):
    rt, client, _, _ = setup
    root, _ = layout
    (root / "dir.png").mkdir()
    srcs = ["../Spiral-v4-images/assets/notes.txt", "../Spiral-v4-images/assets/missing.png", "dir.png",
            "https://example.com/a.png", "data:image/png;base64,AAAA"]
    sid = await _session(rt, client, root, " ".join(f"![x]({s})" for s in srcs))
    get = lambda src: client.get(f"/api/session/{sid}/image", params={"src": src})
    assert (await get(srcs[0])).status_code == 415  # non-image extension
    assert (await get(srcs[1])).status_code == 404
    assert (await get(srcs[2])).status_code == 400  # a directory is not a regular file
    assert (await get(srcs[3])).status_code == 400
    assert (await get(srcs[4])).status_code == 400
    assert (await get("")).status_code == 400
    assert (await client.get("/api/session/ses_nope/image", params={"src": "a.png"})).status_code == 404


async def test_oversize_is_413(setup, layout):
    rt, client, _, _ = setup
    root, _ = layout
    with (root / "big.png").open("wb") as f:
        f.truncate(64 * 1024 * 1024 + 1)
    sid = await _session(rt, client, root, "![x](big.png)")
    assert (await client.get(f"/api/session/{sid}/image", params={"src": "big.png"})).status_code == 413
