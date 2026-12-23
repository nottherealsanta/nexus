"""Offline Git control-plane primitives against disposable repositories."""
import os
import subprocess

import pytest

from nexus import git_ops, worktrees
from nexus.worktrees import WorktreeError

_GIT_ENV: dict[str, str] | None = None


@pytest.fixture(autouse=True)
def _isolated_git_environment(tmp_path_factory, monkeypatch):
    """Never inherit the developer's Git config, hooks or signing."""
    global _GIT_ENV
    home = tmp_path_factory.mktemp("git-home")
    env = {**os.environ, "HOME": str(home), "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0", "LC_ALL": "C",
           "GIT_OPTIONAL_LOCKS": "0"}
    for inherited in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_NAMESPACE"):
        env.pop(inherited, None)
    _GIT_ENV = env
    for key in ("HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM", "GIT_TERMINAL_PROMPT",
                "LC_ALL", "GIT_OPTIONAL_LOCKS"):
        monkeypatch.setitem(worktrees.ENV, key, env[key])
    yield
    _GIT_ENV = None


def git(path, *args):
    return subprocess.run(["git", *args], cwd=path, check=True, capture_output=True, text=True,
                          env=_GIT_ENV).stdout


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / "repo"
    root.mkdir()
    git(root, "init", "-q")
    git(root, "config", "user.name", "Tester")
    git(root, "config", "user.email", "test@example.invalid")
    (root / "tracked").write_text("initial\n")
    git(root, "add", "tracked")
    git(root, "commit", "-qm", "initial")
    return root


async def test_status_stage_unstage_literal_names_and_registered_checkout(repo, tmp_path):
    (repo / "tracked").write_text("changed\n")
    (repo / "[literal]").write_text("new\n")
    (repo / "l").write_text("other\n")
    before = await git_ops.status(repo, repo)
    assert {c["path"] for c in before["changes"]} == {"tracked", "[literal]", "l"}
    staged = await git_ops.index(repo, repo, "stage", ["[literal]", "tracked"])
    by_path = {c["path"]: c for c in staged["changes"]}
    assert by_path["[literal]"]["staged"] and by_path["tracked"]["staged"]
    assert not by_path["l"]["staged"]
    unstaged = await git_ops.index(repo, repo, "unstage", ["tracked"])
    by_path = {c["path"]: c for c in unstaged["changes"]}
    assert not by_path["tracked"]["staged"] and by_path["tracked"]["unstaged"]
    other = tmp_path / "other"
    other.mkdir()
    git(other, "init", "-q")
    with pytest.raises(WorktreeError, match="registered"):
        await git_ops.index(repo, other, "stage", ["tracked"])
    for path in ("../other", "/tmp/file", ".git/config", ""):
        with pytest.raises(WorktreeError):
            await git_ops.index(repo, repo, "stage", [path])


async def test_linked_worktree_is_accepted_but_subdirectory_is_not(repo, tmp_path):
    linked = tmp_path / "linked"
    git(repo, "worktree", "add", "-qb", "branch", str(linked))
    (linked / "file").write_text("worktree\n")
    result = await git_ops.index(repo, linked, "stage", ["file"])
    assert result["changes"][0]["staged"]
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "branch_delete_force", value="branch")
    (linked / "subdir").mkdir()
    with pytest.raises(WorktreeError, match="registered"):
        await git_ops.status(repo, linked / "subdir")


async def test_index_refuses_in_progress_merge(repo):
    (repo / "tracked").write_text("changed\n")
    (repo / ".git" / "MERGE_HEAD").write_text(git(repo, "rev-parse", "HEAD"))
    with pytest.raises(WorktreeError, match="in progress"):
        await git_ops.index(repo, repo, "stage", ["tracked"])
    (repo / ".git" / "MERGE_HEAD").unlink()
    assert (await git_ops.index(repo, repo, "stage", ["tracked"]))["changes"][0]["staged"]


async def test_commit_branch_switch_and_safe_delete(repo):
    (repo / "tracked").write_text("changed\n")
    await git_ops.index(repo, repo, "stage", ["tracked"])
    await git_ops.action(repo, repo, "commit", value="record work")
    assert git(repo, "log", "-1", "--format=%s").strip() == "record work"
    main = git(repo, "branch", "--show-current").strip()
    await git_ops.action(repo, repo, "branch_create", value="feature")
    await git_ops.action(repo, repo, "switch", value="feature")
    (repo / "tracked").write_text("feature\n")
    await git_ops.index(repo, repo, "stage", ["tracked"])
    await git_ops.action(repo, repo, "commit", value="feature work")
    await git_ops.action(repo, repo, "switch", value=main)
    with pytest.raises(WorktreeError, match="not fully merged"):
        await git_ops.action(repo, repo, "branch_delete", value="feature")
    for bad in ("--detach", "@{-1}", "bad..branch", "refs/heads/../escape"):
        with pytest.raises(WorktreeError):
            await git_ops.action(repo, repo, "switch", value=bad)


@pytest.mark.blocks_loop("runs real git subprocesses (pull, fetch) synchronously inside the loop; git ops are not threaded yet")
async def test_pull_is_fast_forward_only_with_a_local_bare_remote(repo, tmp_path):
    remote = tmp_path / "remote.git"
    git(tmp_path, "init", "--bare", "-q", str(remote))
    branch = git(repo, "branch", "--show-current").strip()
    git(repo, "remote", "add", "origin", str(remote))
    git(repo, "push", "-qu", "origin", branch)
    peer = tmp_path / "peer"
    git(tmp_path, "clone", "-q", "-b", branch, str(remote), str(peer))
    git(peer, "config", "user.name", "Tester")
    git(peer, "config", "user.email", "test@example.invalid")
    (peer / "peer").write_text("remote\n")
    git(peer, "add", "peer")
    git(peer, "commit", "-qm", "remote")
    git(peer, "push", "-q")
    await git_ops.action(repo, repo, "pull")
    assert (repo / "peer").read_text() == "remote\n"
    (repo / "local").write_text("local\n")
    git(repo, "add", "local")
    git(repo, "commit", "-qm", "local")
    (peer / "peer2").write_text("remote again\n")
    git(peer, "add", "peer2")
    git(peer, "commit", "-qm", "remote again")
    git(peer, "push", "-q")
    with pytest.raises(WorktreeError, match="fast-forward"):
        await git_ops.action(repo, repo, "pull")
    assert not (repo / "peer2").exists()
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "push")
    assert git(peer, "rev-parse", "HEAD").strip() == git(repo, "rev-parse", "origin/" + branch).strip()


async def test_unborn_checkout_can_stage_and_unstage(tmp_path):
    git(tmp_path, "init", "-q")
    (tmp_path / "new").write_text("first\n")
    staged = await git_ops.index(tmp_path, tmp_path, "stage", ["new"])
    assert staged["changes"][0]["staged"]
    unstaged = await git_ops.index(tmp_path, tmp_path, "unstage", ["new"])
    assert unstaged["changes"][0]["status"] == "??"


async def test_status_preserves_rename_paths_with_newlines(repo):
    old = repo / "tracked"
    new = repo / "new\nname"
    old.rename(new)
    git(repo, "add", "-A")
    changes = (await git_ops.status(repo, repo))["changes"]
    assert changes == [{"path": "new\nname", "old_path": "tracked", "status": "R ",
                        "staged": True, "unstaged": False, "staged_added": 0, "staged_removed": 0,
                        "unstaged_added": 0, "unstaged_removed": 0, "added": 0, "removed": 0}]


async def test_default_worktree_accepts_project_subdirectory(repo):
    subdir = repo / "nested"
    subdir.mkdir()
    assert await git_ops.default_worktree(subdir) == repo.resolve()


async def test_discard_restores_tracked_deletes_only_regular_untracked(repo, tmp_path):
    (repo / "tracked").write_text("changed\n")
    (repo / "new").write_text("untracked\n")
    result = await git_ops.discard(repo, repo, ["tracked", "new"])
    assert result["changes"] == []
    assert (repo / "tracked").read_text() == "initial\n" and not (repo / "new").exists()
    outside = tmp_path / "outside"
    outside.write_text("safe\n")
    (repo / "link").symlink_to(outside)
    with pytest.raises(WorktreeError, match="regular"):
        await git_ops.discard(repo, repo, ["link"])
    assert outside.read_text() == "safe\n" and (repo / "link").is_symlink()


async def test_upstream_proposal_requires_explicit_confirmation(repo, tmp_path):
    remote = tmp_path / "remote.git"
    git(tmp_path, "init", "--bare", "-q", str(remote))
    git(repo, "remote", "add", "origin", str(remote))
    proposal = (await git_ops.status(repo, repo))["push_upstream"]
    assert proposal == {"remote": "origin", "branch": git(repo, "branch", "--show-current").strip()}
    with pytest.raises(WorktreeError, match="explicit confirmation"):
        await git_ops.action(repo, repo, "push")
    await git_ops.action(repo, repo, "push", value="origin")
    assert (await git_ops.status(repo, repo))["push_upstream"] is None


async def test_git_output_limits_are_explicit(repo, tmp_path, monkeypatch):
    from nexus import worktrees

    fake = tmp_path / "bin"
    fake.mkdir()
    executable = fake / "git"
    executable.write_text("#!/bin/sh\nexec /usr/bin/yes x\n")
    executable.chmod(0o755)
    monkeypatch.setitem(worktrees.ENV, "PATH", str(fake))
    with pytest.raises(WorktreeError, match="stdout exceeded"):
        await worktrees._git("anything", cwd=repo)
    executable.write_text("#!/bin/sh\nexec /usr/bin/yes x 1>&2\n")
    with pytest.raises(WorktreeError, match="stderr exceeded"):
        await worktrees._git("anything", cwd=repo)
    executable.write_text("#!/bin/sh\nexec /bin/sleep 5\n")
    with pytest.raises(WorktreeError, match="timed out"):
        await worktrees._git("anything", cwd=repo, timeout=0.05)


async def test_status_announces_omitted_rows(repo, monkeypatch):
    from nexus import worktrees

    original = worktrees._git

    async def many(*args, **kwargs):
        if "status" in args:
            return "## main\0" + "".join(f"?? file-{index}\0" for index in range(10002))
        return await original(*args, **kwargs)

    monkeypatch.setattr(worktrees, "_git", many)
    result = await git_ops.status(repo, repo)
    assert len(result["changes"]) == 10000 and result["changes_omitted"] == 2


async def test_status_reports_line_counts_for_staged_and_unstaged(repo):
    (repo / "tracked").write_text("changed\nmore\n")
    git(repo, "add", "tracked")
    (repo / "tracked").write_text("changed\nmore\nthird\n")
    (repo / "new.txt").write_text("x\n")
    by_path = {c["path"]: c for c in (await git_ops.status(repo, repo))["changes"]}
    assert (by_path["tracked"]["added"], by_path["tracked"]["removed"]) == (3, 1)
    assert (by_path["new.txt"]["added"], by_path["new.txt"]["removed"]) == (0, 0)


async def test_diff_synthesises_untracked_text_and_binary_new_file_patches(repo):
    (repo / "nested").mkdir()
    (repo / "nested" / "notes.txt").write_text("hello\nworld\n")
    result = await git_ops.diff(repo, repo, "nested/notes.txt")
    assert result["staged"] == ""
    assert "diff --git a/nested/notes.txt b/nested/notes.txt" in result["unstaged"]
    assert "new file mode" in result["unstaged"]
    assert "--- /dev/null" in result["unstaged"]
    assert "+++ b/nested/notes.txt" in result["unstaged"]
    assert "+hello\n+world\n" in result["unstaged"]
    assert not result["unstaged_clipped"]

    (repo / "blob.bin").write_bytes(b"\0binary")
    binary = await git_ops.diff(repo, repo, "blob.bin")
    assert "Binary files /dev/null and b/blob.bin differ" in binary["unstaged"]

    (repo / "large.txt").write_text("x" * (1024 * 1024 + 1))
    large = await git_ops.diff(repo, repo, "large.txt")
    assert large["unstaged_clipped"] and len(large["unstaged"].encode()) <= 1024 * 1024


async def test_file_reads_refs_and_index(repo):
    git(repo, "tag", "v1")
    branch = git(repo, "branch", "--show-current").strip()
    head = git(repo, "rev-parse", "HEAD").strip()
    (repo / "tracked").write_text("staged\n")
    git(repo, "add", "tracked")
    (repo / "tracked").write_text("working\n")
    head_file = await git_ops.file(repo, repo, "tracked", "HEAD")
    assert head_file == {"path": "tracked", "ref": "HEAD", "commit": head, "exists": True,
                         "text": "initial\n", "size": 8, "reason": None}
    for ref in ("HEAD", branch, "v1", head):
        assert (await git_ops.file(repo, repo, "tracked", ref))["text"] == "initial\n"
    index = await git_ops.file(repo, repo, "tracked", ":index")
    assert index["text"] == "staged\n" and index["commit"] == head
    assert (await git_ops.file(repo, repo, "missing", "HEAD"))["exists"] is False
    assert (await git_ops.file(repo, repo, "missing", ":index"))["exists"] is False


async def test_file_reports_binary_large_and_bad_refs(repo):
    (repo / "blob.bin").write_bytes(b"\0binary")
    git(repo, "add", "blob.bin")
    git(repo, "commit", "-qm", "binary")
    binary = await git_ops.file(repo, repo, "blob.bin", "HEAD")
    assert binary["exists"] and binary["text"] is None and binary["reason"] == "binary"
    assert binary["size"] == 7
    (repo / "large.txt").write_text("x" * (1024 * 1024 + 1))
    git(repo, "add", "large.txt")
    git(repo, "commit", "-qm", "large")
    large = await git_ops.file(repo, repo, "large.txt", "HEAD")
    assert large["text"] is None and large["reason"] == "too_large"
    for bad in ("--output=/tmp/pwn", "-p", "bad ref", "refs/heads/../escape", "HEAD\n-x", ":", ""):
        with pytest.raises(WorktreeError):
            await git_ops.file(repo, repo, "tracked", bad)
    with pytest.raises(WorktreeError, match="unknown ref"):
        await git_ops.file(repo, repo, "tracked", "no-such-branch")
    for path in ("../escape", "/etc/passwd", ".git/config", ""):
        with pytest.raises(WorktreeError):
            await git_ops.file(repo, repo, path, "HEAD")
