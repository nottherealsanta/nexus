import asyncio
import io
import threading

import pytest
from PIL import Image

from nexus.tools import ToolContext, ToolError
from nexus.tools.bash import run as bash
from nexus.tools.edit import run as edit
from nexus.tools.patch import run as patch_tool
from nexus.tools.read import run as read
from nexus.tools.write import run as write


@pytest.fixture
def ctx(tmp_path):
    return ToolContext(tmp_path)


async def test_write_read_round_trip(ctx):
    assert "created" in await write({"path": "a/b.txt", "content": "one\ntwo\n"}, ctx)
    out = await read({"path": "a/b.txt"}, ctx)
    assert "     1\tone" in out and "     2\ttwo" in out
    assert "[lines 2–2 of 2]" in await read({"path": "a/b.txt", "offset": 2}, ctx)


async def test_missing_paths_name_likely_ones(tmp_path):
    """Real guesses from 2026-11 sessions, in a miniature of their repo."""
    from nexus.tools.grep import run as grep

    ctx = ToolContext(tmp_path / "ws")
    (tmp_path / "neighbour").mkdir()
    for rel in ("nexus-nsh/App.tsx", "core/nexus/loop.py", "core/nexus/llmhub/types.py",
                "core/tests/test_terminals_http.py", ".agents/skills/x/SKILL.md"):
        (tmp_path / "ws" / rel).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / "ws" / rel).write_text("x\n")
    cases = [
        (read, {"path": "nexus-nsh/src/App.tsx"}, "nexus-nsh/src/App.tsx does not exist; did you mean nexus-nsh/App.tsx?"),
        (read, {"path": "core/nexus/loop/types.py"}, "did you mean core/nexus/llmhub/types.py?"),
        (grep, {"pattern": "x", "path": "core/tests/test_terminal_api.py"}, "did you mean core/tests/test_terminals_http.py?"),
        (read, {"path": "core/nexus/loop"}, "core/nexus/loop does not exist; did you mean core/nexus/loop.py?"),
        (edit, {"path": "nexus-nsh/src/App.tsx", "old_string": "a", "new_string": "b"}, "did you mean nexus-nsh/App.tsx?"),
        (patch_tool, {"patch": "*** Begin Patch\n*** Update File: src/App.tsx\n@@\n-a\n+b\n*** End Patch"},
         "Update File src/App.tsx: does not exist; did you mean nexus-nsh/App.tsx?"),
        (read, {"path": ".agents/skills/y/SKILL.md"}, "did you mean .agents/skills/x/SKILL.md?"),  # hidden, when asked for
        (read, {"path": "../neighbor"}, None),  # outside: only the parent directory is consulted
    ]
    for tool, args, expected in cases:
        with pytest.raises(ToolError) as caught:
            await tool(args, ctx)
        if expected is None:
            assert str(caught.value).endswith(f"did you mean {(tmp_path / 'neighbour').resolve()}?"), caught.value
        else:
            assert str(caught.value).endswith(expected) or expected in str(caught.value), caught.value
    with pytest.raises(ToolError, match=r"^nothing-like-it\.md does not exist$"):
        await read({"path": "nothing-like-it.md"}, ctx)


async def test_paths_outside_workspace_are_refused(ctx):
    with pytest.raises(ToolError):
        await read({"path": "../outside"}, ctx)


async def test_bash_reports_exit_code(ctx):
    assert (await bash({"command": "echo hi; exit 3"}, ctx)).startswith("[exit code 3]\nhi")


async def test_cancelling_bash_kills_its_process_group(ctx):
    task = asyncio.create_task(bash({"command": "sleep 2; touch late"}, ctx))
    await asyncio.sleep(0.1)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    await asyncio.sleep(2.2)
    assert not (ctx.workspace / "late").exists()


async def test_edit_skips_a_no_op_entry_in_a_list(ctx, tmp_path):
    """Four calls in a week failed whole because one entry of several left its text unchanged."""
    (tmp_path / "f.txt").write_text("alpha\nbeta\ngamma\n")
    out = await edit({"path": "f.txt", "edits": [{"old_string": "alpha", "new_string": "ALPHA"},
                                                  {"old_string": "beta", "new_string": "beta"}]}, ctx)
    assert out.startswith("edited f.txt (1 replacement; skipped 1 entry whose old_string and new_string are identical); version now ")
    assert (tmp_path / "f.txt").read_text() == "ALPHA\nbeta\ngamma\n"
    with pytest.raises(ToolError, match="identical"):  # a lone no-op is still an error
        await edit({"path": "f.txt", "old_string": "beta", "new_string": "beta"}, ctx)
    with pytest.raises(ToolError, match="nothing would change"):
        await edit({"path": "f.txt", "edits": [{"old_string": "beta", "new_string": "beta"},
                                               {"old_string": "gamma", "new_string": "gamma"}]}, ctx)
    with pytest.raises(ToolError, match="not found"):  # a skipped entry must still match the file
        await edit({"path": "f.txt", "edits": [{"old_string": "ALPHA", "new_string": "A"},
                                               {"old_string": "delta", "new_string": "delta"}]}, ctx)
    assert (tmp_path / "f.txt").read_text() == "ALPHA\nbeta\ngamma\n"


async def test_edit_replacement_must_be_unique(ctx):
    (ctx.workspace / "f.py").write_text("x = 1\nx = 1\n")
    with pytest.raises(ToolError, match="occurs 2 times"):
        await edit({"path": "f.py", "old_string": "x = 1", "new_string": "x = 2"}, ctx)
    await edit({"path": "f.py", "old_string": "x = 1", "new_string": "x = 2", "replace_all": True}, ctx)
    assert (ctx.workspace / "f.py").read_text() == "x = 2\nx = 2\n"


async def test_patch_add_update_move_delete(ctx):
    (ctx.workspace / "keep.py").write_text("def f():\n    return 1\n\ndef g():\n    return 1\n")
    (ctx.workspace / "old.txt").write_text("a\nb\n")
    (ctx.workspace / "gone.txt").write_text("x\n")
    patch = (
        "*** Begin Patch\n"
        "*** Add File: new.txt\n+hello\n"
        "*** Update File: keep.py\n@@ def g():\n-    return 1\n+    return 2\n"
        "*** Update File: old.txt\n*** Move to: moved.txt\n@@\n a\n-b\n+c\n"
        "*** Delete File: gone.txt\n"
        "*** End Patch"
    )
    out = await patch_tool({"patch": patch}, ctx)
    assert out.count("version now ") == 3
    assert out.splitlines()[:4] == ["added new.txt (1 lines)", "updated keep.py (1 hunks)", "updated old.txt → moved.txt (1 hunks)", "deleted gone.txt"]
    assert (ctx.workspace / "keep.py").read_text() == "def f():\n    return 1\n\ndef g():\n    return 2\n"
    assert (ctx.workspace / "moved.txt").read_text() == "a\nc\n"
    assert not (ctx.workspace / "old.txt").exists() and not (ctx.workspace / "gone.txt").exists()


async def test_patch_applies_at_first_match_and_notes_later_ones(ctx):
    path = ctx.workspace / "a.py"
    path.write_text("def a():\n    return 1\nx = 1\ndef b():\n    return 1\ny = 2\n")
    patch = (
        "*** Begin Patch\n*** Update File: a.py\n@@\n-    return 1\n+    return 2\n"
        "@@\n-    return 1\n+    return 3\n*** End Patch"
    )
    out = await patch_tool({"patch": patch}, ctx)
    assert path.read_text() == "def a():\n    return 2\nx = 1\ndef b():\n    return 3\ny = 2\n"
    assert "a.py: hunk 1 context also matches lines 5; applied at line 2" in out
    assert out.splitlines()[0] == "updated a.py (2 hunks)"


async def test_patch_missing_context_still_shows_a_near_match(ctx):
    (ctx.workspace / "a.py").write_text("def a():\n    return 1\n")
    patch = "*** Begin Patch\n*** Update File: a.py\n@@\n-    return 9\n+    return 2\n*** End Patch"
    with pytest.raises(ToolError) as caught:
        await patch_tool({"patch": patch}, ctx)
    message = str(caught.value)
    assert "context not found" in message and "Current file near match:" in message
    assert "     2\t    return 1" in message


async def test_failed_patch_writes_nothing(ctx):
    patch = "*** Begin Patch\n*** Add File: a.txt\n+x\n*** Update File: missing.txt\n@@\n-y\n+z\n*** End Patch\n"
    with pytest.raises(ToolError):
        await patch_tool({"patch": patch}, ctx)
    assert not (ctx.workspace / "a.txt").exists()


async def test_edit_and_patch_are_separate_tools(ctx):
    from nexus.tools import DEFAULT_TOOLS
    from nexus.tools.edit import TOOL as EDIT
    from nexus.tools.patch import TOOL as PATCH

    assert [t.spec.name for t in DEFAULT_TOOLS if t.spec.name in ("edit", "patch", "multiedit")] == ["edit", "patch"]
    assert EDIT.spec.parameters["required"] == ["path"]
    assert EDIT.spec.parameters["anyOf"] == [
        {"required": ["old_string", "new_string"]}, {"required": ["edits"]}, {"required": ["version", "lines"]}]
    assert "patch" not in EDIT.spec.parameters["properties"]
    assert PATCH.spec.parameters["required"] == ["patch"]
    (ctx.workspace / "f.py").write_text("x = 1\n")
    with pytest.raises(ToolError, match="use the `patch` tool"):
        await edit({"patch": "*** Begin Patch\n*** End Patch"}, ctx)


@pytest.mark.parametrize("original,old,new,expected", [
    ('say “hello”—now\n', 'say "hello"-now', 'done', 'done\n'),
    ('one  \r\ntwo\r\n', 'one\ntwo', 'three\nfour', 'three\r\nfour\r\n'),
    ('one  \ntwo\n', 'one\ntwo', 'done', 'done\n'),
    ('“x” and "x"\n', '"x"', 'exact', '“x” and exact\n'),
])
async def test_edit_matching_tiers_preserve_unmatched_bytes(ctx, original, old, new, expected):
    path = ctx.workspace / "f.txt"
    path.write_text(original, newline="")
    await edit({"path": "f.txt", "old_string": old, "new_string": new}, ctx)
    assert path.read_text(newline="") == expected


async def test_edit_fuzzy_ambiguity_is_refused(ctx):
    path = ctx.workspace / "f.txt"
    path.write_text('“x” and ”x“\n')
    with pytest.raises(ToolError, match="occurs 2 times"):
        await edit({"path": "f.txt", "old_string": '"x"', "new_string": 'y'}, ctx)
    assert path.read_text() == '“x” and ”x“\n'


async def test_multi_edit_is_ordered_and_atomic(ctx):
    path = ctx.workspace / "f.txt"
    path.write_text("one two\n")
    with pytest.raises(ToolError, match="not found"):
        await edit({"path": "f.txt", "edits": [
            {"old_string": "one", "new_string": "three"},
            {"old_string": "missing", "new_string": "four"},
        ]}, ctx)
    assert path.read_text() == "one two\n"
    await edit({"path": "f.txt", "edits": [
        {"old_string": "one", "new_string": "three"},
        {"old_string": "three two", "new_string": "done"},
    ]}, ctx)
    assert path.read_text() == "done\n"


buf = io.BytesIO()
Image.new("RGB", (1, 1)).save(buf, "PNG")
PNG = buf.getvalue()


async def test_read_returns_an_image_file_as_media(ctx):
    (ctx.workspace / "shot.png").write_bytes(PNG)
    saved = []

    def save(data, mime, name):
        saved.append((data, mime, name))
        return "art_1"

    out = await read({"path": "shot.png"}, ToolContext(ctx.workspace, "c1", save_media=save))
    assert saved == [(PNG, "image/png", "shot.png")]
    assert [(m.artifact, m.mime, m.name) for m in out.media] == [("art_1", "image/png", "shot.png")]
    assert "art_1" in out


async def test_read_image_without_storage_is_an_error(ctx):
    (ctx.workspace / "shot.png").write_bytes(PNG)
    with pytest.raises(ToolError, match="image"):
        await read({"path": "shot.png"}, ctx)


def _version(text: str) -> str:
    import re

    match = re.match(r"\[version ([0-9a-f]{6})\]\n", text)
    assert match, text
    return match.group(1)


def _ranges(*items):
    return [{"start": s, "end": e, "text": t} for s, e, t in items]


async def test_read_file_and_directory_work_runs_off_the_loop_thread(ctx, monkeypatch):
    import nexus.tools.read as read_module

    (ctx.workspace / "a.txt").write_text("one\ntwo\n")
    (ctx.workspace / "d").mkdir()
    (ctx.workspace / "d" / "x").write_text("x")
    original = read_module._load
    threads: list[int] = []

    def recording(*args, **kwargs):
        threads.append(threading.get_ident())
        return original(*args, **kwargs)

    monkeypatch.setattr(read_module, "_load", recording)
    loop_thread = threading.get_ident()
    text = await read({"path": "a.txt"}, ctx)
    listing = await read({"path": "d"}, ctx)
    assert text.startswith("[version ") and "     1\tone" in text
    assert "is a directory" in listing and "x" in listing
    assert len(threads) == 2 and all(tid != loop_thread for tid in threads)


async def test_read_starts_with_the_file_version_also_when_partial(ctx):
    import hashlib

    (ctx.workspace / "a.txt").write_bytes(b"one\ntwo\nthree\n")
    expected = hashlib.sha256(b"one\ntwo\nthree\n").hexdigest()[:6]
    full = await read({"path": "a.txt"}, ctx)
    part = await read({"path": "a.txt", "offset": 2, "limit": 1}, ctx)
    assert full.startswith(f"[version {expected}]\n     1\tone")
    assert part.startswith(f"[version {expected}]\n     2\ttwo") and "[lines 2–2 of 3; continue at offset=3]" in part
    shown = await read({"path": "a.txt"}, ToolContext(ctx.workspace, cwd_changed=True))
    assert shown.startswith(f"[version {expected}]\n[path: ")
    (ctx.workspace / "e.txt").write_text("")
    assert (await read({"path": "e.txt"}, ctx)).startswith("[version e3b0c4]\n")


async def test_read_zero_or_null_offset_and_limit_use_defaults(ctx):
    (ctx.workspace / "a.txt").write_text("one\ntwo\nthree\n")
    default = await read({"path": "a.txt"}, ctx)
    for overrides in ({"offset": 0}, {"offset": None}, {"limit": 0}, {"limit": None},
                      {"offset": 0, "limit": 0}, {"offset": None, "limit": None}):
        assert await read({"path": "a.txt", **overrides}, ctx) == default
    (ctx.workspace / "d").mkdir()
    (ctx.workspace / "d" / "x").write_text("x")
    listing = await read({"path": "d", "offset": 0, "limit": 0}, ctx)
    assert "is a directory" in listing and "x" in listing
    for bad in ("abc", [2], [], True):
        with pytest.raises(ToolError, match="must be integers"):
            await read({"path": "a.txt", "offset": bad}, ctx)
        with pytest.raises(ToolError, match="must be integers"):
            await read({"path": "a.txt", "limit": bad}, ctx)
    with pytest.raises(ToolError, match="must be positive"):
        await read({"path": "a.txt", "offset": -1}, ctx)


async def test_edit_lines_replace_insert_delete_append(ctx):
    path = ctx.workspace / "f.txt"
    path.write_text("a\nb\nc\nd\n")
    v = _version(await read({"path": "f.txt"}, ctx))
    out = await edit({"path": "f.txt", "version": v, "lines": _ranges((2, 3, "B\nC2\nC3"))}, ctx)
    assert path.read_text() == "a\nB\nC2\nC3\nd\n"
    assert out.startswith("edited f.txt (lines 2–3 → 3 lines; version now ") and out.endswith(")")
    v = out.split("version now ")[1].rstrip(")")
    assert v == _version(await read({"path": "f.txt"}, ctx))
    out = await edit({"path": "f.txt", "version": v, "lines": _ranges((1, 0, "top\n"))}, ctx)
    assert path.read_text() == "top\na\nB\nC2\nC3\nd\n" and "inserted 1 line before line 1" in out
    v = _version(await read({"path": "f.txt"}, ctx))
    out = await edit({"path": "f.txt", "version": v, "lines": _ranges((2, 3, ""))}, ctx)
    assert path.read_text() == "top\nC2\nC3\nd\n" and "lines 2–3 → 0 lines" in out
    v = _version(await read({"path": "f.txt"}, ctx))
    out = await edit({"path": "f.txt", "version": v, "lines": _ranges((5, 4, "end"))}, ctx)
    assert path.read_text() == "top\nC2\nC3\nd\nend\n" and "appended 1 line" in out


async def test_edit_lines_multiple_ranges_are_atomic_and_overlap_is_rejected(ctx):
    path = ctx.workspace / "f.txt"
    path.write_text("1\n2\n3\n4\n5\n")
    v = _version(await read({"path": "f.txt"}, ctx))
    out = await edit({"path": "f.txt", "version": v, "lines": _ranges((4, 5, "x\ny\nz\n"), (1, 1, "one"), (3, 2, "mid\n"))}, ctx)
    assert path.read_text() == "one\n2\nmid\n3\nx\ny\nz\n"
    assert out.startswith("edited f.txt (3 ranges: ")
    path.write_text("1\n2\n3\n4\n")
    v = _version(await read({"path": "f.txt"}, ctx))
    for bad in (_ranges((1, 2, "a"), (2, 3, "b")), _ranges((1, 3, "a"), (2, 1, "b")), _ranges((2, 1, "a"), (2, 1, "b")),
                _ranges((1, 1, "a"), (9, 9, "b")), _ranges((1, 1, "a"), (5, 4, "b"), (5, 6, "c"))):
        with pytest.raises(ToolError):
            await edit({"path": "f.txt", "version": v, "lines": bad}, ctx)
        assert path.read_text() == "1\n2\n3\n4\n"


async def test_edit_lines_stale_version_returns_current_numbered_lines(ctx):
    path = ctx.workspace / "f.txt"
    path.write_text("".join(f"line{i}\n" for i in range(1, 31)))
    old = _version(await read({"path": "f.txt"}, ctx))
    path.write_text("".join(f"line{i}\n" for i in range(1, 31)).replace("line10", "changed10"))
    new = _version(await read({"path": "f.txt"}, ctx))
    with pytest.raises(ToolError) as caught:
        await edit({"path": "f.txt", "version": old, "lines": _ranges((10, 11, "x"))}, ctx)
    message = str(caught.value)
    assert old in message and new in message and "nothing was edited" in message
    assert "    10\tchanged10" in message and "     7\tline7" in message and "    14\tline14" in message
    assert "line20" not in message
    assert path.read_text().count("changed10") == 1


async def test_edit_lines_refuses_a_clipped_long_line(ctx):
    path = ctx.workspace / "f.txt"
    path.write_text("a\n" + "x" * 2001 + "\nc\n")
    v = _version(await read({"path": "f.txt"}, ctx))
    with pytest.raises(ToolError, match="longer than 2000 characters"):
        await edit({"path": "f.txt", "version": v, "lines": _ranges((1, 2, "z\n"))}, ctx)
    assert path.read_text() == "a\n" + "x" * 2001 + "\nc\n"


async def test_edit_lines_preserves_crlf_and_a_missing_final_newline(ctx):
    path = ctx.workspace / "w.txt"
    path.write_bytes(b"a\r\nb\r\nc\r\n")
    v = _version(await read({"path": "w.txt"}, ctx))
    await edit({"path": "w.txt", "version": v, "lines": _ranges((2, 2, "B1\nB2"))}, ctx)
    assert path.read_bytes() == b"a\r\nB1\r\nB2\r\nc\r\n"
    path.write_bytes(b"a\nb")
    v = _version(await read({"path": "w.txt"}, ctx))
    await edit({"path": "w.txt", "version": v, "lines": _ranges((2, 2, "B"))}, ctx)
    assert path.read_bytes() == b"a\nB"
    v = _version(await read({"path": "w.txt"}, ctx))
    await edit({"path": "w.txt", "version": v, "lines": _ranges((3, 2, "c"))}, ctx)
    assert path.read_bytes() == b"a\nB\nc"
    v = _version(await read({"path": "w.txt"}, ctx))
    await edit({"path": "w.txt", "version": v, "lines": _ranges((1, 1, "A"))}, ctx)
    assert path.read_bytes() == b"A\nB\nc"


async def test_edit_lines_cannot_be_mixed_with_other_forms(ctx):
    (ctx.workspace / "f.txt").write_text("a\n")
    v = _version(await read({"path": "f.txt"}, ctx))
    lines = _ranges((1, 1, "b"))
    for extra in ({"old_string": "a", "new_string": "b"}, {"edits": [{"old_string": "a", "new_string": "b"}]}, {"replace_all": True}):
        with pytest.raises(ToolError, match="not a mix"):
            await edit({"path": "f.txt", "version": v, "lines": lines, **extra}, ctx)
    for partial in ({"lines": lines}, {"version": v}):
        with pytest.raises(ToolError, match="go together"):
            await edit({"path": "f.txt", **partial}, ctx)
    assert (ctx.workspace / "f.txt").read_text() == "a\n"


async def test_edit_lines_output_carries_a_ui_only_diff(ctx):
    (ctx.workspace / "f.txt").write_text("a\nb\nc\n")
    v = _version(await read({"path": "f.txt"}, ctx))
    out = await edit({"path": "f.txt", "version": v, "lines": _ranges((2, 2, "B"))}, ctx)
    assert out.diff == "--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c"
    assert "-b" not in str(out)
    plain = await edit({"path": "f.txt", "old_string": "a", "new_string": "A"}, ctx)
    assert getattr(plain, "diff", None) is None
