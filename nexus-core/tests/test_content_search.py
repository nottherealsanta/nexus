"""Content search: rg and Python fallback agree, visibility, flags, limits and the HTTP route."""
from __future__ import annotations

import asyncio
import subprocess

import httpx
import pytest
from conftest import remembering

from nexus import content_search, executables
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


@pytest.fixture
def workspace(tmp_path):
    ws = tmp_path / "ws"
    (ws / "src").mkdir(parents=True)
    (ws / "ignored").mkdir()
    (ws / ".hidden").mkdir()
    (ws / "src" / "a.py").write_text("needle here\nNEEDLE upper\nneedles plural\nmyneedle glued\n", encoding="utf-8")
    (ws / "src" / "b.txt").write_text("first\nsecond needle\n", encoding="utf-8")
    (ws / "notes.md").write_text("-e is a flag\n--pre is a flag\n", encoding="utf-8")
    (ws / ".hidden" / "h.txt").write_text("needle hidden\n", encoding="utf-8")
    (ws / "ignored" / "i.txt").write_text("needle ignored\n", encoding="utf-8")
    (ws / "bin.dat").write_bytes(b"needle\x00binary")
    (ws / "big.txt").write_bytes(b"needle\n" + b"x" * (content_search.MAX_FILE_BYTES + 1))
    (ws / "link.txt").symlink_to(ws / "src" / "a.py")
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "leak.txt").write_text("needle outside\n", encoding="utf-8")
    (ws / "escape").symlink_to(outside, target_is_directory=True)
    subprocess.run(["git", "init", "-q", str(ws)], check=True)
    (ws / ".gitignore").write_text("ignored/\nbig.txt\n", encoding="utf-8")
    return ws


@pytest.fixture(params=["rg", "python"])
def engine(request, monkeypatch):
    if request.param == "python":
        monkeypatch.setattr(executables, "find", lambda name: None)
    elif not executables.find("rg"):
        pytest.skip("rg is not installed")
    return request.param


@pytest.fixture
def cli(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    return rt, httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                 headers={"authorization": f"Bearer {TOKEN}"})


def _paths(result):
    return [f["path"] for f in result["files"]]


async def test_visibility_skips_ignored_binary_symlink_big_and_hidden(workspace, engine):
    result = await content_search.search(workspace, "needle")
    assert result["engine"] == engine
    assert _paths(result) == ["src/a.py", "src/b.txt"]
    assert result["file_count"] == 2 and result["match_count"] == 5
    assert result["truncated"] is False
    first = result["files"][0]["matches"]
    assert first[0] == {"line": 1, "column": 1, "length": 6, "text": "needle here"}
    assert first[1]["column"] == 1 and first[1]["line"] == 2


async def test_case_word_regex_and_unicode_columns(workspace, engine):
    insensitive = await content_search.search(workspace, "needle", regex=False, case=False)
    a = insensitive["files"][0]["matches"]
    assert [m["line"] for m in a] == [1, 2, 3, 4]
    sensitive = await content_search.search(workspace, "needle", regex=False, case=True)
    assert [m["line"] for m in sensitive["files"][0]["matches"]] == [1, 3, 4]
    word = await content_search.search(workspace, "needle", regex=False, case=False, word=True)
    assert [m["line"] for m in word["files"][0]["matches"]] == [1, 2]
    text = workspace / "src" / "uni.txt"
    text.write_text("é😀 target end\n", encoding="utf-8")
    regex = await content_search.search(workspace, "t.rget", regex=True)
    m = next(f for f in regex["files"] if f["path"] == "src/uni.txt")["matches"][0]
    assert m == {"line": 1, "column": 4, "length": 6, "text": "é😀 target end"}


async def test_include_exclude_and_long_line_clipping(workspace, engine):
    (workspace / "src" / "long.txt").write_text("pad " * 120 + "needle" + " tail" * 120 + "\n", encoding="utf-8")
    included = await content_search.search(workspace, "needle", include="*.txt", exclude="b*")
    assert _paths(included) == ["src/long.txt"]
    clipped = included["files"][0]["matches"][0]
    assert clipped["line"] == 1 and clipped["column"] == 481 and clipped["length"] == 6
    assert len(clipped["text"]) <= content_search.MAX_LINE_TEXT
    assert "needle" in clipped["text"]
    offset = clipped["text_offset"]
    assert clipped["text"] == ("pad " * 120 + "needle" + " tail" * 120)[offset:offset + len(clipped["text"])]
    full = await content_search.search(workspace, "here", include="a.py")
    assert full["files"][0]["matches"][0]["text"] == "needle here"
    assert "text_offset" not in full["files"][0]["matches"][0]


async def test_limits_per_file_total_and_truncated(tmp_path, engine):
    (tmp_path / "many.txt").write_text("".join(f"hit {i}\n" for i in range(250)), encoding="utf-8")
    (tmp_path / "more.txt").write_text("".join(f"hit {i}\n" for i in range(300)), encoding="utf-8")
    per_file = await content_search.search(tmp_path, "hit", limit=2000)
    counts = {f["path"]: len(f["matches"]) for f in per_file["files"]}
    assert counts == {"many.txt": 200, "more.txt": 200}
    assert per_file["truncated"] is True and per_file["match_count"] == 400
    limited = await content_search.search(tmp_path, "hit", limit=5)
    assert limited["match_count"] == 5 and limited["truncated"] is True
    exact_dir = tmp_path / "exact"
    exact_dir.mkdir()
    (exact_dir / "three.txt").write_text("hit\nhit\nhit\n", encoding="utf-8")
    exact = await content_search.search(exact_dir, "hit", limit=3)
    assert exact["match_count"] == 3 and exact["truncated"] is False
    huge = await content_search.search(tmp_path, "hit", limit=999_999)
    assert huge["match_count"] <= content_search.MAX_MATCHES and huge["truncated"] is True


async def test_flag_injection_and_invalid_regex(workspace, engine):
    for query, expected_line in [("-e", "1"), ("--pre", "2"), ("--glob=*", None), ("!negated", None)]:
        result = await content_search.search(workspace, query, regex=False)
        if expected_line is None:
            assert result["match_count"] == 0
        else:
            assert result["files"][0]["path"] == "notes.md"
            assert result["files"][0]["matches"][0]["line"] == int(expected_line)
    with pytest.raises(ValueError, match="invalid regular expression"):
        await content_search.search(workspace, "(", regex=True)


async def test_rg_and_python_produce_the_same_result(workspace, monkeypatch):
    rg_path = executables.find("rg")
    if not rg_path:
        pytest.skip("rg is not installed")
    (workspace / "src" / "many.txt").write_text("needle needle\nxx needle, needle, needle\n", encoding="utf-8")
    for query, kwargs in [("needle", {"regex": False}), ("needle", {"regex": False, "word": True}),
                          ("n..dle", {"regex": True, "case": True, "word": True})]:
        a = await content_search.search(workspace, query, **kwargs)
        monkeypatch.setattr(executables, "find", lambda name: None)
        b = await content_search.search(workspace, query, **kwargs)
        monkeypatch.setattr(executables, "find", lambda name, path=rg_path: path)
        assert (a.pop("engine"), b.pop("engine")) == ("rg", "python")
        assert a == b, (query, kwargs)
    first = await content_search.search(workspace, "needle", regex=False, include="many.txt")
    assert [(m["line"], m["column"], m["length"]) for m in first["files"][0]["matches"]] == [
        (1, 1, 6), (1, 8, 6), (2, 4, 6), (2, 12, 6), (2, 20, 6)]
    assert first["match_count"] == 5
    word = await content_search.search(workspace, "needle", regex=False, word=True, include="many.txt")
    assert word["match_count"] == 5


async def test_long_single_line_file_match_is_found_and_clipped(tmp_path, engine):
    long_line = "a" * 250_000 + " needle " + "b" * 250_000
    (tmp_path / "long.js").write_text(long_line + "\n", encoding="utf-8")
    (tmp_path / "other.txt").write_text("other needle here\n", encoding="utf-8")
    result = await content_search.search(tmp_path, "needle", regex=False)
    assert _paths(result) == ["long.js", "other.txt"]
    assert result["match_count"] == 2
    match = result["files"][0]["matches"][0]
    assert match["line"] == 1 and match["column"] == 250_002 and match["length"] == 6
    assert len(match["text"]) == content_search.MAX_LINE_TEXT
    offset = match["text_offset"]
    assert match["text"] == long_line[offset:offset + len(match["text"])]
    assert "needle" in match["text"]
    assert result["files"][1]["matches"][0]["text"] == "other needle here"


async def test_grep_route_reply_errors_and_session_root(cli, workspace):
    rt, client = cli
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/files/grep"
    response = await client.get(base, params={"q": "needle", "case": "1", "word": "1"})
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["query"] == "needle" and body["file_count"] == 2 and body["match_count"] == 2
    assert set(body) == {"query", "files", "file_count", "match_count", "truncated", "engine"}
    bad = await client.get(base, params={"q": "(", "regex": "1"})
    assert bad.status_code == 400 and "invalid regular expression" in bad.json()["error"]
    assert (await client.get(base, params={"q": "x", "limit": "nope"})).status_code == 400
    sub = workspace / "src"
    session = (await client.post("/api/session", json={"project": project["id"]})).json()
    await client.post(f"/api/session/{session['id']}/directory", json={"directory": str(sub)})
    scoped = await client.get(base, params={"q": "needle", "session": session["id"]})
    assert scoped.status_code == 200
    assert _paths(scoped.json()) == ["a.py", "b.txt"]
    flagged = await client.get(base, params={"q": "n.edle", "regex": "1", "limit": "1"})
    assert flagged.status_code == 200 and flagged.json()["match_count"] == 1
    await rt.shutdown()
    await client.aclose()


async def test_newer_request_cancels_the_previous_search(cli, workspace, monkeypatch):
    rt, client = cli
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/files/grep"
    started = asyncio.Event()
    cancelled = asyncio.Event()

    async def slow(root, query, **kwargs):
        if query == "slow":
            started.set()
            try:
                await asyncio.sleep(30)
            except asyncio.CancelledError:
                cancelled.set()
                raise
        return {"query": query, "files": [], "file_count": 0, "match_count": 0, "truncated": False, "engine": "rg"}

    monkeypatch.setattr(content_search, "search", slow)
    first = asyncio.create_task(client.get(base, params={"q": "slow"}))
    await asyncio.wait_for(started.wait(), 2)
    second = await client.get(base, params={"q": "fast"})
    assert second.status_code == 200 and second.json()["query"] == "fast"
    stale = await asyncio.wait_for(first, 2)
    assert stale.status_code == 400 and "cancelled by a newer request" in stale.json()["error"]
    assert cancelled.is_set()
    await rt.shutdown()
    await client.aclose()
