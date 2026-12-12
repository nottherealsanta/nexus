"""Plan 74: contracts at the tool and job boundaries, no provider calls."""
import asyncio
import io
import re
import runpy
import sqlite3
import time
from pathlib import Path

import pytest
from PIL import Image

from nexus import browser, permissions
from nexus.bash_jobs import Job, Jobs
from nexus.skills import resources
from nexus.tools import ToolContext, ToolError, bash, edit, glob, grep, patch, read, write
from nexus.tools.base import MAX_OUTPUT_CHARS


async def test_read_pages_cover_every_numbered_line(tmp_path):
    lines = [f"line {n} {'x' * (n % 90)}" for n in range(2032)]
    (tmp_path / "big").write_text("\n".join(lines))
    seen = []
    while len(seen) < len(lines):
        page = await read.run({"path": "big", "offset": len(seen) + 1}, ToolContext(tmp_path))
        assert len(page) <= MAX_OUTPUT_CHARS and "clipped" not in page
        rows = re.findall(r"^ *(\d+)\t(.*)$", page, re.MULTILINE)
        assert rows
        for number, text in rows:
            assert int(number) == len(seen) + 1
            seen.append(text)
        if len(seen) < len(lines):
            assert page.endswith(f"of 2032; continue at offset={len(seen) + 1}]")
    assert seen == lines


async def test_read_and_search(tmp_path):
    ctx = ToolContext(tmp_path)
    (tmp_path / "dir").mkdir()
    for name in ("dir/a.py", "dir/b.rs", "dir/c.txt"):
        (tmp_path / name).write_text("one\ntwo\none\n")
    assert "offset=2" in await read.run({"path": "dir", "limit": 1}, ctx)
    assert (await glob.run({"pattern": "dir/**/*.{py,rs}"}, ctx)).splitlines() == ["dir/a.py", "dir/b.rs"]
    assert "dir/c.txt" in await glob.run({"pattern": "dir/**"}, ctx)
    assert len((await grep.run({"pattern": "one", "output": "files"}, ctx)).splitlines()) == 3
    assert "6 matching lines" in await grep.run({"pattern": "one", "output": "count"}, ctx)
    with pytest.raises(ToolError, match="accepted keys"):
        await grep.run({"pattern": "one", "limit": 4}, ctx)
    with pytest.raises(ToolError, match="brace"):
        await glob.run({"pattern": "{a,b}" * 7}, ctx)


async def test_image_dimensions(tmp_path):
    Image.new("RGB", (2400, 600)).save(tmp_path / "large.png")
    saved = []
    ctx = ToolContext(tmp_path, save_media=lambda data, *_: saved.append(data) or "art")
    for args, side in (({}, 1200), ({"max_dim": 1800}, 1800)):
        result = await read.run({"path": "large.png", **args}, ctx)
        assert f"original 2400×600, sent {side}×{side // 4}" in result
        assert Image.open(io.BytesIO(saved[-1])).size == (side, side // 4)


async def test_scratch_permission_keys_and_failure_context(tmp_path, monkeypatch):
    ctx = ToolContext(tmp_path / "workspace")
    ctx.workspace.mkdir()
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    monkeypatch.setenv("TMPDIR", str(scratch))
    path = str(scratch / "file")
    await write.run({"path": path, "file_text": "title\nx\nx\n"}, ctx)
    with pytest.raises(ToolError, match="lines 2, 3"):
        await edit.run({"path": path, "old_string": "x", "new_str": "y"}, ctx)
    out = await edit.run({"path": path, "old_string": "title", "new_str": "topic"}, ctx)
    assert out.endswith(read.file_version((scratch / "file").read_bytes()))
    args = {"input": f"*** Begin Patch\n*** Update File: {path}\n@@\n-topik\n+t\n*** End Patch"}
    assert permissions.call_keys("patch", args, ctx.workspace) == [str((scratch / 'file').resolve())]
    with pytest.raises(ToolError, match="1\\ttopic"):
        await patch.run(args, ctx)
    await patch.run({"input": args["input"].replace("topik", "topic")}, ctx)
    assert (scratch / "file").read_text() == "t\nx\nx\n"
    out = await patch.run({"input": args["input"].replace("topik", "x")}, ctx)
    assert (scratch / "file").read_text() == "t\nt\nx\n"
    assert "also matches lines 3; applied at line 2" in out
    (scratch / "link").symlink_to(tmp_path / "outside")
    if not str(tmp_path.resolve()).startswith(("/tmp/", "/private/tmp/")):
        with pytest.raises(ToolError, match="change_session_directory"):
            await write.run({"path": str(scratch / "link"), "content": "x"}, ctx)


async def test_foreground_retention_and_raw_pages(tmp_path):
    jobs = Jobs()

    def archive(**kw):
        return jobs.archive(session_id="s", root="r", directory=tmp_path, **kw)

    cmd = "printf '%040000d' 1; exit 7"
    result = await bash.run({"command": cmd, "timeout_s": 10}, ToolContext(tmp_path), archive=archive)
    assert "full output" in result and result.shell["exit_code"] == 7
    job = jobs.get(result.shell["job_id"], root="r")
    with pytest.raises(ToolError):
        jobs.get(job.id, root="other")
    assert job.silent and job.finished
    ctx = ToolContext(tmp_path, model_visible=False)
    first = await bash.read_job(job, {"capture": True}, ctx, reader="a")
    second = await bash.read_job(job, {"capture": True}, ctx, reader="a")
    assert first + second == "0" * 39999 + "1"
    assert first.shell["remaining"] == 10000 and second.shell["remaining"] == 0
    assert first == await bash.read_job(job, {"capture": True}, ctx, reader="b")
    assert first == await bash.read_job(job, {"capture": True, "offset": 0}, ctx, reader="a")
    cargo = "printf '   Compiling foo v1.2.3\\n%.0s' 1 2 3; echo 'warning: diagnostic'; echo 'test result: ok' # cargo"
    result = await bash.run({"command": cargo}, ctx, archive=archive)
    assert "3 cargo progress" in result and "warning: diagnostic\ntest result: ok" in result
    assert jobs.get(result.shell["job_id"]).output.count("Compiling") == 3
    await jobs.cancel_for({"s"})
    assert not jobs.list()


async def test_wait_data_finish_cancel_and_timeout(tmp_path):
    ctx = ToolContext(tmp_path, model_visible=False)
    job = Job("job", "s", "r", "cmd", str(tmp_path), None, time.time())
    args = {"wait": 10, "capture": True}
    readers = [asyncio.create_task(bash.read_job(job, args, ctx, reader=n)) for n in ("a", "b", "c")]
    await asyncio.sleep(0)
    readers[2].cancel()
    with pytest.raises(asyncio.CancelledError):
        await readers[2]
    job.retain(b"new")
    assert await asyncio.gather(*readers[:2]) == ["new", "new"]
    assert not await bash.read_job(job, {"timeout_s": 0.001, "capture": True}, ctx, reader="a")
    done = asyncio.create_task(bash.read_job(job, args, ctx, reader="a"))
    await asyncio.sleep(0)
    job.finished = time.time()
    job.exit_code = 0
    job.wake()
    final = await asyncio.wait_for(done, 1)
    assert not final and final.shell["status"] == "done"
    with pytest.raises(ToolError, match="600"):
        await bash.read_job(job, {"wait": 601}, ctx, reader="s")


def test_report_recovers_inserted_text_without_mutating_database(tmp_path):
    report = runpy.run_path(str(Path(__file__).parents[2] / "scripts/tool-usage-report"))["report"]
    with sqlite3.connect(":memory:") as db:
        db.executescript("""
            create table turn_tool(session_id, name, call_id, arguments, is_error, output, media, started, shell);
            create table message(session_id, created, parts);
            insert into message values('s',1,'[{"type":"tool_result","call_id":"c","output":"é"}]');
            insert into turn_tool values('s','read','c','{}',0,null,null,1,null);
            insert into turn_tool values('s','read','d','{}',0,'é',null,2,null);
            insert into turn_tool values('s','bash','e','{}',0,'secret',null,2,'{"exit_code":7}');
        """)
        stats = report(db, tmp_path, 0)
        assert stats["read"]["bytes"] == 4 and stats["read"]["repeats"] == 1
        assert stats["bash"]["nonzero"] == 1 and stats["bash"]["errors"] == 0
        assert db.total_changes == 4


def test_browser_summaries_never_echo_page_data():
    summary = browser.error_summary(browser.EXEC, "SyntaxError: 'await' outside function, line 3: TRUST ME")
    assert "line 3" in summary and "TRUST ME" not in summary and "synchronous" in summary
    assert "full=false" in browser.error_summary(browser.SCREENSHOT, "Page.captureScreenshot timed out")
    assert "Python value" in browser.error_summary(browser.EXEC, "JavaScript error")


def test_missing_skill_resource_lists_alternatives(tmp_path):
    (tmp_path / "references").mkdir()
    (tmp_path / "references/a.md").write_text("A")
    with pytest.raises(resources.ResourceError, match="references/a.md"):
        resources.read(tmp_path, "references/b.md")
