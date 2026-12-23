"""Partial-line Git staging: property-style subsets and all named edge cases."""
import asyncio
import itertools
import os
import subprocess

import pytest

from nexus import git_ops, git_patch, worktrees
from nexus.worktrees import WorktreeError

GIT_ENV: dict[str, str] = {}


@pytest.fixture(autouse=True)
def _isolated_git_environment(tmp_path_factory, monkeypatch):
    home = tmp_path_factory.mktemp("git-home")
    env = {**os.environ, "HOME": str(home), "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0", "LC_ALL": "C",
           "GIT_OPTIONAL_LOCKS": "0"}
    for inherited in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_NAMESPACE"):
        env.pop(inherited, None)
    GIT_ENV.clear()
    GIT_ENV.update(env)
    for key in ("HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM", "GIT_TERMINAL_PROMPT",
                "LC_ALL", "GIT_OPTIONAL_LOCKS"):
        monkeypatch.setitem(worktrees.ENV, key, env[key])


def git(path, *args):
    return subprocess.run(["git", *args], cwd=path, check=True, capture_output=True, text=True,
                          env=GIT_ENV).stdout


async def agit(path, *args):
    return await asyncio.to_thread(git, path, *args)


def git_bytes(path, *args):
    return subprocess.run(["git", *args], cwd=path, check=True, capture_output=True,
                          env=GIT_ENV).stdout


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / "repo"
    root.mkdir()
    git(root, "init", "-q")
    git(root, "config", "user.name", "Tester")
    git(root, "config", "user.email", "test@example.invalid")
    git(root, "config", "commit.gpgsign", "false")
    remote = tmp_path / "remote.git"
    git(tmp_path, "init", "--bare", "-q", str(remote))
    git(root, "remote", "add", "origin", str(remote))
    (root / "base.txt").write_text("base\n")
    git(root, "add", "base.txt")
    git(root, "commit", "-qm", "initial")
    branch = git(root, "branch", "--show-current").strip()
    git(root, "push", "-qu", "origin", branch)
    return root


def selectable(diff_text):
    return [index for index, line in enumerate(diff_text.split("\n"))
            if line[:1] in ("+", "-") and not line.startswith("+++") and not line.startswith("---")]


def by_hand(old_text, diff_text, selected):
    """Apply selected +/- lines to old_text independently of git_patch."""
    lines = diff_text.split("\n")
    old_lines = old_text.splitlines(keepends=True)
    segments = []
    index = 0
    while index < len(lines):
        line = lines[index]
        if not line.startswith("@@"):
            index += 1
            continue
        start = int(line.split("@@")[1].strip().split()[0].split(",")[0].removeprefix("-"))
        hunk_start = sum(len(item) for item in old_lines[:start - 1])
        old_tokens = []
        inserts = {}
        pos = 0
        index += 1
        while index < len(lines) and not lines[index].startswith("@@"):
            raw = lines[index]
            if raw.startswith("\\ No newline") or not raw:
                index += 1
                continue
            no_newline = index + 1 < len(lines) and lines[index + 1].startswith("\\ No newline")
            kind, text = raw[0], raw[1:]
            if kind in (" ", "-"):
                old_tokens.append((text, not no_newline, kind == " " or index not in selected))
                pos += 1
            elif kind == "+" and index in selected:
                inserts.setdefault(pos, []).append((text, not no_newline))
            index += 1
        hunk_old = "".join(text + ("\n" if newline else "") for text, newline, _ in old_tokens)
        target = []
        for p in range(len(old_tokens) + 1):
            target.extend(inserts.get(p, []))
            if p < len(old_tokens):
                text, newline, keep = old_tokens[p]
                if keep:
                    target.append((text, newline))
        for j in range(len(target) - 1):
            if not target[j][1]:
                target[j] = (target[j][0], True)
        target_text = "".join(text + ("\n" if newline else "") for text, newline in target)
        segments.append((hunk_start, hunk_start + len(hunk_old), target_text))
    assembled = ""
    cursor = 0
    for begin, end, replacement in segments:
        assembled += old_text[cursor:begin] + replacement
        cursor = end
    return assembled + old_text[cursor:]


async def test_partial_staging_every_subset_and_unstage_restores_index(repo):
    path = repo / "multi.txt"
    old = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n"
    path.write_text(old)
    git(repo, "add", "multi.txt")
    await agit(repo, "commit", "-qm", "multi")
    new = "one\nTWO\nthree\nFOUR\nfive\nsix\nSEVEN\n"
    path.write_text(new)
    section = await git_ops.diff(repo, repo, "multi.txt")
    diff_text = section["unstaged"]
    choices = selectable(diff_text)
    assert len(choices) == 6
    for count in range(1, len(choices) + 1):
        for subset in itertools.combinations(choices, count):
            await agit(repo, "reset", "-q")
            lines = list(subset)
            await git_patch.patch(repo, repo, {
                "path": "multi.txt", "area": "unstaged", "op": "stage",
                "diff_id": section["unstaged_id"], "lines": lines})
            expected = by_hand(old, diff_text, set(lines))
            assert (await agit(repo, "show", ":multi.txt")) == expected
            staged = await git_ops.diff(repo, repo, "multi.txt")
            staged_lines = selectable(staged["staged"])
            assert staged_lines
            await git_patch.patch(repo, repo, {
                "path": "multi.txt", "area": "staged", "op": "unstage",
                "diff_id": staged["staged_id"], "lines": staged_lines})
            assert (await agit(repo, "show", ":multi.txt")) == old
            assert path.read_text() == new


async def test_partial_staging_without_trailing_newline(repo):
    path = repo / "eof.txt"
    path.write_text("a\nb")
    git(repo, "add", "eof.txt")
    await agit(repo, "commit", "-qm", "eof")
    path.write_text("a\nb\nc\n")
    section = await git_ops.diff(repo, repo, "eof.txt")
    # Select only the added c line: keeping b and adding c requires b's newline.
    lines = section["unstaged"].split("\n")
    added_c = next(index for index, line in enumerate(lines) if line == "+c")
    await git_patch.patch(repo, repo, {
        "path": "eof.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": [added_c]})
    assert (await agit(repo, "show", ":eof.txt")) == "a\nb\nc\n"
    other = repo / "eof2.txt"
    other.write_text("a\nb")
    git(repo, "add", "eof2.txt")
    await agit(repo, "commit", "-qm", "eof2")
    other.write_text("a\n")
    section = await git_ops.diff(repo, repo, "eof2.txt")
    removed_b = next(index for index, line in enumerate(section["unstaged"].split("\n")) if line == "-b")
    await git_patch.patch(repo, repo, {
        "path": "eof2.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": [removed_b]})
    assert (await agit(repo, "show", ":eof2.txt")) == "a\n"


async def test_partial_staging_preserves_crlf_bytes(repo):
    path = repo / "crlf.txt"
    path.write_bytes(b"one\r\ntwo\r\nthree\r\n")
    git(repo, "add", "crlf.txt")
    await agit(repo, "commit", "-qm", "crlf")
    path.write_bytes(b"one\r\nTWO\r\nthree\r\nfour\r\n")
    section = await git_ops.diff(repo, repo, "crlf.txt")
    await git_patch.patch(repo, repo, {
        "path": "crlf.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": selectable(section["unstaged"])})
    assert git_bytes(repo, "show", ":crlf.txt") == b"one\r\nTWO\r\nthree\r\nfour\r\n"


async def test_partial_staging_added_and_deleted_files(repo):
    added = repo / "added.txt"
    added.write_text("alpha\nbeta\ngamma\n")
    section = await git_ops.diff(repo, repo, "added.txt")
    lines = section["unstaged"].split("\n")
    beta = next(index for index, line in enumerate(lines) if line == "+beta")
    await git_patch.patch(repo, repo, {
        "path": "added.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": [beta]})
    assert (await agit(repo, "show", ":added.txt")) == "beta\n"
    staged = await git_ops.diff(repo, repo, "added.txt")
    await git_patch.patch(repo, repo, {
        "path": "added.txt", "area": "staged", "op": "unstage",
        "diff_id": staged["staged_id"], "lines": selectable(staged["staged"])})
    assert await asyncio.to_thread(
        lambda: subprocess.run(["git", "cat-file", "-e", ":added.txt"], cwd=repo,
                               env=GIT_ENV, capture_output=True, check=False).returncode) != 0

    tracked = repo / "gone.txt"
    tracked.write_text("one\ntwo\nthree\n")
    git(repo, "add", "gone.txt")
    await agit(repo, "commit", "-qm", "gone")
    tracked.unlink()
    section = await git_ops.diff(repo, repo, "gone.txt")
    lines = section["unstaged"].split("\n")
    two = next(index for index, line in enumerate(lines) if line == "-two")
    await git_patch.patch(repo, repo, {
        "path": "gone.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": [two]})
    assert (await agit(repo, "show", ":gone.txt")) == "one\nthree\n"


async def test_partial_staging_renamed_file(repo):
    old = repo / "old name.txt"
    old.write_text("one\ntwo\nthree\n")
    git(repo, "add", "old name.txt")
    await agit(repo, "commit", "-qm", "rename base")
    new = repo / "new name.txt"
    await agit(repo, "mv", "old name.txt", "new name.txt")
    new.write_text("one\nTWO\nthree\n")
    section = await git_ops.diff(repo, repo, "new name.txt")
    lines = section["unstaged"].split("\n")
    added = next(index for index, line in enumerate(lines) if line == "+TWO")
    removed = next(index for index, line in enumerate(lines) if line == "-two")
    await git_patch.patch(repo, repo, {
        "path": "new name.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": [added, removed]})
    assert (await agit(repo, "show", ":new name.txt")) == "one\nTWO\nthree\n"
    await agit(repo, "add", "-A")
    rename_diff = git(repo, "diff", "--cached", "-M")
    assert "rename from old name.txt" in rename_diff
    rename_lines = rename_diff.split("\n")
    rename_added = next(index for index, line in enumerate(rename_lines) if line == "+TWO")
    rename_removed = next(index for index, line in enumerate(rename_lines) if line == "-two")
    patch_bytes = git_patch._build(rename_diff, "new name.txt", "staged", "unstage",
                                   [rename_added, rename_removed])
    await asyncio.to_thread(
        subprocess.run, ["git", "apply", "--cached", "--unidiff-zero", "--whitespace=nowarn"],
        cwd=repo, env=GIT_ENV, input=patch_bytes, capture_output=True, check=True)
    assert (await agit(repo, "show", ":new name.txt")) == "one\ntwo\nthree\n"
    assert await asyncio.to_thread(
        lambda: subprocess.run(["git", "cat-file", "-e", ":old name.txt"], cwd=repo,
                               env=GIT_ENV, capture_output=True, check=False).returncode) != 0


async def test_partial_staging_refuses_binary_and_mode_changes(repo):
    binary = repo / "blob.bin"
    binary.write_bytes(b"\0one\ntwo\n")
    git(repo, "add", "blob.bin")
    await agit(repo, "commit", "-qm", "binary")
    binary.write_bytes(b"\0one\nTWO\n")
    section = await git_ops.diff(repo, repo, "blob.bin")
    with pytest.raises(git_ops.GitError) as exc:
        await git_patch.patch(repo, repo, {
            "path": "blob.bin", "area": "unstaged", "op": "stage",
            "diff_id": section["unstaged_id"], "lines": [0]})
    assert exc.value.code == "binary"

    script = repo / "script.sh"
    script.write_text("echo one\n")
    git(repo, "add", "script.sh")
    await agit(repo, "commit", "-qm", "mode")
    script.write_text("echo two\n")
    script.chmod(0o755)
    section = await git_ops.diff(repo, repo, "script.sh")
    with pytest.raises(git_ops.GitError) as exc:
        await git_patch.patch(repo, repo, {
            "path": "script.sh", "area": "unstaged", "op": "stage",
            "diff_id": section["unstaged_id"], "lines": selectable(section["unstaged"])})
    assert exc.value.code == "mode_change"


async def test_partial_staging_paths_with_spaces_and_non_ascii(repo):
    folder = repo / "a folder"
    folder.mkdir()
    path = folder / "café file.txt"
    path.write_text("one\ntwo\n")
    git(repo, "add", "a folder/café file.txt")
    await agit(repo, "commit", "-qm", "unicode")
    path.write_text("one\nTWO\n")
    section = await git_ops.diff(repo, repo, "a folder/café file.txt")
    await git_patch.patch(repo, repo, {
        "path": "a folder/café file.txt", "area": "unstaged", "op": "stage",
        "diff_id": section["unstaged_id"], "lines": selectable(section["unstaged"])})
    assert (await agit(repo, "show", ":a folder/café file.txt")) == "one\nTWO\n"


@pytest.mark.parametrize("op", ["stage", "unstage", "discard"])
async def test_partial_patches_keep_bytes_that_are_not_utf8(repo, op):
    before, after = b"caf\xe9\none\ntwo\nna\xefve\n", b"caf\xe9\nONE\ntwo\nna\xefve \xe0\n"
    path = repo / "latin1.txt"
    path.write_bytes(before)
    git(repo, "add", "latin1.txt")
    git(repo, "commit", "-qm", "latin1")
    path.write_bytes(after)
    area = "staged" if op == "unstage" else "unstaged"
    if op == "unstage":
        git(repo, "add", "latin1.txt")
    section = await git_ops.diff(repo, repo, "latin1.txt")
    lines = section[area].split("\n")
    # Only the last line's change; its text shows as a replacement character to the client.
    chosen = [i for i in selectable(section[area]) if lines[i][1:].startswith("na")]
    assert len(chosen) == 2
    await git_patch.patch(repo, repo, {"path": "latin1.txt", "area": area, "op": op,
                                       "diff_id": section[f"{area}_id"], "lines": chosen})
    index, tree = git_bytes(repo, "show", ":latin1.txt"), path.read_bytes()
    if op == "stage":
        assert (index, tree) == (b"caf\xe9\none\ntwo\nna\xefve \xe0\n", after)
    elif op == "unstage":
        assert (index, tree) == (b"caf\xe9\nONE\ntwo\nna\xefve\n", after)
    else:
        assert (index, tree) == (before, b"caf\xe9\nONE\ntwo\nna\xefve\n")


async def test_partial_discard_touches_only_working_tree_and_check_failure_refuses(repo, monkeypatch):
    path = repo / "discard.txt"
    path.write_text("one\ntwo\nthree\n")
    git(repo, "add", "discard.txt")
    await agit(repo, "commit", "-qm", "discard base")
    path.write_text("ONE\ntwo\nthree\n")
    git(repo, "add", "discard.txt")
    await agit(repo, "commit", "-qm", "discard staged")
    path.write_text("ONE\ntwo\nTHREE\nfour\n")
    section = await git_ops.diff(repo, repo, "discard.txt")
    lines = section["unstaged"].split("\n")
    added = next(index for index, line in enumerate(lines) if line == "+four")

    original = git_ops._run_action

    async def fail_check(root, action, *args, **kwargs):
        if "apply" in args and "--check" in args:
            raise WorktreeError("simulated check failure")
        return await original(root, action, *args, **kwargs)

    monkeypatch.setattr(git_ops, "_run_action", fail_check)
    with pytest.raises(git_ops.GitError) as exc:
        await git_patch.patch(repo, repo, {
            "path": "discard.txt", "area": "unstaged", "op": "discard",
            "diff_id": section["unstaged_id"], "lines": [added]})
    assert exc.value.code == "patch_check_failed"
    assert path.read_text() == "ONE\ntwo\nTHREE\nfour\n"
    monkeypatch.setattr(git_ops, "_run_action", original)

    await git_patch.patch(repo, repo, {
        "path": "discard.txt", "area": "unstaged", "op": "discard",
        "diff_id": section["unstaged_id"], "lines": [added]})
    assert path.read_text() == "ONE\ntwo\nTHREE\n"
    assert (await agit(repo, "show", ":discard.txt")) == "ONE\ntwo\nthree\n"


async def test_patch_rejects_stale_diff_and_non_change_lines(repo):
    path = repo / "stale.txt"
    path.write_text("one\n")
    git(repo, "add", "stale.txt")
    await agit(repo, "commit", "-qm", "stale")
    path.write_text("two\n")
    section = await git_ops.diff(repo, repo, "stale.txt")
    path.write_text("three\n")
    with pytest.raises(git_ops.GitError) as exc:
        await git_patch.patch(repo, repo, {
            "path": "stale.txt", "area": "unstaged", "op": "stage",
            "diff_id": section["unstaged_id"], "lines": selectable(section["unstaged"])})
    assert exc.value.code == "stale_diff" and exc.value.status_code == 409
    assert (await agit(repo, "show", ":stale.txt")) == "one\n"
    section = await git_ops.diff(repo, repo, "stale.txt")
    for bad in ([0], selectable(section["unstaged"]) + [2]):
        with pytest.raises(git_ops.GitError) as exc:
            await git_patch.patch(repo, repo, {
                "path": "stale.txt", "area": "unstaged", "op": "stage",
                "diff_id": section["unstaged_id"], "lines": bad})
        assert exc.value.code == "invalid_lines"
