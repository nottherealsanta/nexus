"""grep and glob: confinement, .gitignore, clipping notices."""
from __future__ import annotations

import subprocess

import pytest

from nexus import executables
from nexus.tools import DEFAULT_TOOLS, ToolContext, ToolError
from nexus.tools.glob import run as glob
from nexus.tools.grep import run as grep
from nexus.tools.read import run as read
from nexus.tools.walk import glob_match


@pytest.fixture
def ctx(tmp_path):
    (tmp_path / "src" / "deep").mkdir(parents=True)
    (tmp_path / "src" / "a.py").write_text("import os\nneedle = 1\n")
    (tmp_path / "src" / "deep" / "b.py").write_text("NEEDLE = 2\n")
    (tmp_path / "notes.md").write_text("a needle in notes\n")
    (tmp_path / ".hidden").write_text("needle hidden\n")
    (tmp_path / "bin.dat").write_bytes(b"needle\x00\x01")
    return ToolContext(tmp_path)


@pytest.fixture(params=["rg", "python"])
def engine(request, monkeypatch):
    if request.param == "python":
        monkeypatch.setattr(executables, "find", lambda name: None)
    elif not executables.find("rg"):
        pytest.skip("rg is not installed")
    return request.param


def git(root, *args):
    subprocess.run(["git", *args], cwd=root, check=True, capture_output=True,
                   env={"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
                        "GIT_COMMITTER_EMAIL": "t@t", "PATH": "/usr/bin:/bin:/opt/homebrew/bin"})


def test_registered_with_the_other_task_tools():
    names = [tool.spec.name for tool in DEFAULT_TOOLS]
    assert {"read", "grep", "glob", "patch"} <= set(names)
    assert "ls" not in names
    assert names[-1] == "code"


def test_glob_match_semantics():
    assert glob_match("src/deep/b.py", "**/*.py") and glob_match("a.py", "**/*.py")
    assert glob_match("src/a.py", "src/*.py") and not glob_match("src/deep/b.py", "src/*.py")
    assert not glob_match("src/a.pyc", "**/*.py")


async def test_grep_finds_lines_sorted_and_skips_hidden_and_binary(ctx, engine):
    out = await grep({"pattern": "needle", "case_insensitive": True}, ctx)
    assert out.splitlines() == ["notes.md:1:a needle in notes", "src/a.py:2:needle = 1", "src/deep/b.py:1:NEEDLE = 2"]
    assert (await grep({"pattern": "needle"}, ctx)).count("\n") == 1  # case sensitive: two matches
    assert ".hidden:1:needle hidden" in await grep({"pattern": "needle", "include_hidden": True}, ctx)


async def test_grep_path_glob_literal_and_no_match(ctx, engine):
    assert (await grep({"pattern": "needle", "path": "src", "glob": "*.py"}, ctx)).splitlines() == ["src/a.py:2:needle = 1"]
    assert await grep({"pattern": "a.b", "regex": False}, ctx) == "no matches"
    assert await grep({"pattern": "nothing-here"}, ctx) == "no matches"


async def test_grep_searches_a_single_file(ctx, engine):
    out = await grep({"pattern": "needle", "path": "src/a.py"}, ctx)
    assert out.splitlines() == ["[file: src/a.py]", "2:needle = 1"]
    assert await grep({"pattern": "needle", "path": "src/a.py", "regex": False}, ctx) == "[file: src/a.py]\n2:needle = 1"
    assert await grep({"pattern": "absent", "path": "notes.md"}, ctx) == "no matches"


async def test_grep_announces_clipping(ctx, engine):
    (ctx.workspace / "many.txt").write_text("hit\n" * 10)
    out = await grep({"pattern": "hit", "max_matches": 3}, ctx)
    assert out.count("many.txt:") == 3 and "there are more" in out
    (ctx.workspace / "wide.txt").write_text("w" + "x" * 5000 + "\n")
    out = await grep({"pattern": "^wx"}, ctx)
    assert "line clipped" in out or "omitted end of long line" in out


async def test_grep_caps_matches_per_file(ctx, engine):
    (ctx.workspace / "many.txt").write_text("".join(f"needle line {i}\n" for i in range(1, 26)))
    out = await grep({"pattern": "needle"}, ctx)
    lines = out.splitlines()
    assert lines[:10] == [f"many.txt:{i}:needle line {i}" for i in range(1, 11)]
    assert lines[10] == "… more matches in this file"
    assert lines[11:] == ["notes.md:1:a needle in notes", "src/a.py:2:needle = 1"]
    assert "more matches in this file" not in await grep({"pattern": "needle", "path": "many.txt"}, ctx)
    single = await grep({"pattern": "needle", "path": "many.txt"}, ctx)
    assert single.splitlines() == ["[file: many.txt]"] + [f"{i}:needle line {i}" for i in range(1, 26)]
    files = await grep({"pattern": "needle", "output": "files"}, ctx)
    assert files.splitlines() == ["many.txt", "notes.md", "src/a.py"]
    count = await grep({"pattern": "needle", "output": "count"}, ctx)
    assert count == "27 matching lines"

    clipped = await grep({"pattern": "needle", "max_matches": 11}, ctx)
    assert clipped.count("many.txt:") == 10
    assert "… more matches in this file" in clipped
    assert "notes.md:1:a needle in notes" in clipped
    assert "src/a.py" not in clipped
    assert "[showing the first 11 matches; there are more." in clipped

    budget = ctx.workspace / "budget"
    budget.mkdir()
    (budget / "a.txt").write_text("hit\n" * 95)
    for name in "bcde":
        (budget / f"{name}.txt").write_text("hit\n" * 5)
    out = await grep({"pattern": "hit", "path": "budget"}, ctx)
    lines = out.splitlines()
    assert lines[:10] == [f"budget/a.txt:{i}:hit" for i in range(1, 11)]
    assert lines[10] == "… more matches in this file"
    rest = lines[11:]
    for name in "bcde":
        assert [f"budget/{name}.txt:{i}:hit" for i in range(1, 6)] == [line for line in rest if line.startswith(f"budget/{name}.txt:")]
    assert "there are more" not in out


async def test_grep_refuses_bad_input(ctx, engine):
    with pytest.raises(ToolError, match="does not exist"):
        await grep({"pattern": "x", "path": "nope.md"}, ctx)
    with pytest.raises(ToolError):
        await grep({"pattern": "("}, ctx)
    assert "matches every line" in await grep({"pattern": ""}, ctx)


async def test_search_tools_read_outside_the_workspace(ctx, tmp_path_factory, engine):
    """Like `read` (2026-11-12): nexus-old is a documented reference outside the workspace, and refusals
    sent agents to `bash` grep instead. Results outside are absolute; permission rules key on that path."""
    outside = tmp_path_factory.mktemp("reference")
    (outside / "pkg").mkdir()
    (outside / "pkg" / "worker.py").write_text("class Worker:\n    pass\n")
    found = await grep({"pattern": "class Worker", "path": str(outside)}, ctx)
    assert found == f"{outside}/pkg/worker.py:1:class Worker:"
    assert await grep({"pattern": "pass", "path": str(outside / "pkg" / "worker.py")}, ctx) == f"[file: {outside}/pkg/worker.py]\n2:    pass"
    assert await glob({"pattern": "**/*.py", "path": str(outside)}, ctx) == f"{outside}/pkg/worker.py"
    assert "worker.py" in await read({"path": str(outside / "pkg")}, ctx)
    with pytest.raises(ToolError, match="did you mean"):
        await grep({"pattern": "x", "path": str(outside / "pkg" / "workr.py")}, ctx)


async def test_grep_does_not_follow_symlinks_out(ctx, tmp_path_factory, engine):
    outside = tmp_path_factory.mktemp("outside")
    (outside / "secret.txt").write_text("needle outside\n")
    (ctx.workspace / "link").symlink_to(outside)
    assert "outside" not in await grep({"pattern": "needle", "case_insensitive": True}, ctx)


@pytest.fixture
def git_workspace(ctx):
    git(ctx.workspace, "init", "-q")
    (ctx.workspace / ".gitignore").write_text("ignored/\n")
    (ctx.workspace / "ignored").mkdir()
    (ctx.workspace / "ignored" / "x.py").write_text("needle ignored\n")
    return ctx


async def test_grep_and_glob_respect_gitignore_and_see_new_files(git_workspace, engine):
    ctx = git_workspace
    out = await grep({"pattern": "needle"}, ctx)
    assert "ignored" not in out and "src/a.py" in out
    assert "ignored" not in await glob({"pattern": "**/*.py"}, ctx)
    (ctx.workspace / "fresh.py").write_text("x\n")  # untracked, written a moment ago
    assert "fresh.py" in await glob({"pattern": "*.py"}, ctx)


async def test_glob_matches_files_and_directories(ctx):
    assert (await glob({"pattern": "**/*.py"}, ctx)).splitlines() == ["src/a.py", "src/deep/b.py"]
    assert (await glob({"pattern": "*/", "path": "."}, ctx)).splitlines() == ["src/"]
    assert (await glob({"pattern": "*.py", "path": "src"}, ctx)).splitlines() == ["src/a.py"]
    assert await glob({"pattern": "*.rs"}, ctx) == "no matches"
    assert ".hidden" in await glob({"pattern": ".*", "include_hidden": True}, ctx)
    assert ".hidden" not in await glob({"pattern": "*"}, ctx)


@pytest.fixture
def glob_clipping_workspace(ctx):
    for i in range(250):
        (ctx.workspace / f"f{i:03}.txt").write_text("x")
    return ctx


async def test_glob_announces_clipping_and_refuses_bad_patterns(glob_clipping_workspace):
    ctx = glob_clipping_workspace
    out = await glob({"pattern": "*.txt"}, ctx)
    assert "showing 200 of 250 matches" in out
    with pytest.raises(ToolError, match="relative"):
        await glob({"pattern": "/etc/*"}, ctx)
    with pytest.raises(ToolError, match="too many"):
        await glob({"pattern": "/".join(["**"] * 6)}, ctx)


async def test_read_lists_one_directory(ctx):
    lines = (await read({"path": "."}, ctx)).splitlines()
    assert lines == [". is a directory (4 entries):", ".hidden", "bin.dat", "notes.md", "src/"]
    assert (await read({"path": "src"}, ctx)).splitlines() == ["src is a directory (2 entries):", "a.py", "deep/"]
    (ctx.workspace / "empty").mkdir()
    assert await read({"path": "empty"}, ctx) == "empty is a directory (0 entries):\n"
    with pytest.raises(ToolError):
        await read({"path": "missing"}, ctx)
    assert "needle" in await read({"path": "notes.md"}, ctx)


async def test_grep_context(tmp_path, engine):
    work = tmp_path / "work"
    work.mkdir()
    ctx = ToolContext(work)
    (work / "a.txt").write_text("one\ntwo\nthree\nhit 4\nfive\nsix\nseven\n")
    (work / "b.txt").write_text("hit 1\nb2\nb3\nb4\nhit 5\n")
    (work / "c.txt").write_bytes("α\r\nhit é🎉\r\nhit 3\r\nω\r\n\r\ny\r\nz\r\nhit 8".encode())
    (tmp_path / "out.txt").write_text("x\nhit\ny\n")
    a = {"pattern": "hit", "path": "a.txt"}
    plain = await grep(a, ctx)
    assert plain == "[file: a.txt]\n4:hit 4" and await grep({**a, "context": 0}, ctx) == plain
    cases = [
        ({**a, "context": 2}, "[file: a.txt]\n2-two\n3-three\n4:hit 4\n5-five\n6-six"),
        ({"pattern": "hit", "path": "b.txt", "context": 1}, "[file: b.txt]\n1:hit 1\n2-b2\n--\n4-b4\n5:hit 5"),
        ({"pattern": "hit", "path": "b.txt", "context": 2}, "[file: b.txt]\n1:hit 1\n2-b2\n3-b3\n4-b4\n5:hit 5"),
        ({"pattern": "hit", "context": 1},
         "a.txt-3-three\na.txt:4:hit 4\na.txt-5-five\n--\nb.txt:1:hit 1\nb.txt-2-b2\n--\nb.txt-4-b4\nb.txt:5:hit 5\n--\n"
         "c.txt-1-α\nc.txt:2:hit é🎉\nc.txt:3:hit 3\nc.txt-4-ω\n--\nc.txt-7-z\nc.txt:8:hit 8"),
        ({"pattern": "hit", "context": 1, "max_matches": 2},
         "a.txt-3-three\na.txt:4:hit 4\na.txt-5-five\n--\nb.txt:1:hit 1\nb.txt-2-b2\n"
         "[showing the first 2 matches; there are more. Narrow the pattern, path or glob, or raise max_matches]"),
        ({"pattern": "hit", "path": "../out.txt", "context": 1},
         f"[file: {tmp_path.resolve() / 'out.txt'}]\n1-x\n2:hit\n3-y"),
        ({"pattern": "absent", "context": 3}, "no matches"),
    ]
    for args, expected in cases:
        assert await grep(args, ctx) == expected, args
    # Matches past the per-file cap are plain context lines; the notice follows the file's last group.
    (work / "many.txt").write_text("".join(f"cap {i}\n" for i in range(1, 13)))
    (work / "more.txt").write_text("cap\n")
    expected = [f"many.txt:{i}:cap {i}" for i in range(1, 11)] + ["many.txt-11-cap 11", "… more matches in this file",
                                                                   "--", "more.txt:1:cap"]
    assert (await grep({"pattern": "cap", "context": 1}, ctx)).splitlines() == expected


async def test_grep_context_refusals(ctx):
    for value in (-1, 21, True, False, 1.5, 2.0, "2", None):
        with pytest.raises(ToolError, match="^context must be an integer from 0 to 20$"):
            await grep({"pattern": "x", "context": value}, ctx)
    for output in ("files", "count"):
        with pytest.raises(ToolError, match="^context works only with output=content$"):
            await grep({"pattern": "x", "context": 1, "output": output}, ctx)
    assert await grep({"pattern": "needle", "context": 0, "output": "count"}, ctx) == "2 matching lines"
