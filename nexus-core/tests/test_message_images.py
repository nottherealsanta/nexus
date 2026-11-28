"""A user's image is stored once, in the artifact store; the message keeps a reference (API 1.7).

The provider still receives the bytes (`Runtime.render_media`), clients fetch `GET /api/artifact/{id}`, an export
inlines them again, and older messages are moved over by retention.
"""
from __future__ import annotations

import json

from test_images import URL
from test_native_inspector import data  # noqa: F401 - the shared runtime fixture

from nexus import artifacts
from nexus.export import ExportView, markdown_export
from nexus.llmhub.types import Image, Message, Text


def _parts(s, message_id: str) -> list[dict]:
    return json.loads(s.db.execute("select parts from message where id = ?", (message_id,)).fetchone()["parts"])


def test_a_saved_image_is_a_reference_to_its_artifact(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    stored = s.append_message(sid, Message("user", (Text("look"), Image(URL, "shot.png"))))
    image = _parts(s, stored.id)[1]
    assert image == {"type": "image", "name": "shot.png", "artifact": image["artifact"], "mime": "image/png"}
    record = s.artifact(image["artifact"])
    assert record["session_id"] == sid and record["source"] == "user"
    assert artifacts.read_blob(record["sha"]) == artifacts.decode(URL)
    assert stored.message.parts[1] == Image(None, "shot.png", artifact=image["artifact"], mime="image/png")


def test_a_missing_blob_is_said_not_sent(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    stored = s.append_message(sid, Message("user", (Image(URL, "gone.png"),)))
    artifacts.remove_blob(s.artifact(stored.message.parts[0].artifact)["sha"])
    rt._data_urls.clear()
    [part] = rt.render_media(s.messages(sid)[0].message, "m").parts
    assert part == Text("[image gone.png not sent: its bytes are no longer stored]")


def test_older_inline_images_are_moved_by_retention(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    stored = s.append_message(sid, Message("user", (Text("old"),)))
    inline = [{"type": "text", "text": "old", "origin": None, "raw": None},
              {"type": "image", "data_url": URL, "name": "old.png"}]
    with s.db:  # written before images were stored by reference
        s.db.execute("update message set parts = ? where id = ?", (json.dumps(inline), stored.id))
    assert s.externalize_message_images(limit=10) == 1
    image = _parts(s, stored.id)[1]
    assert "data_url" not in image and s.artifact(image["artifact"])["bytes"] == len(artifacts.decode(URL))
    assert s.externalize_message_images(limit=10) == 0
    assert rt.render_media(s.messages(sid)[0].message, "m").parts[1].data_url == URL


def test_an_export_inlines_the_bytes_again(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    s.append_message(sid, Message("user", (Image(URL, "shot.png"),)))
    view = ExportView(s.path, sid, "session")
    try:
        text = "".join(markdown_export(view))
    finally:
        view.close()
    assert f"![Image]({URL})" in text
