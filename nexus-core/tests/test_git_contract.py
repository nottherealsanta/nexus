"""Contract tests for the extended Git API: reads, actions, conflicts and output."""
import asyncio
import os
import stat
import subprocess

import pytest

from nexus import files, git_history, git_ops, worktrees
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


def git_allow(path, *args):
    return subprocess.run(["git", *args], cwd=path, capture_output=True, text=True, env=GIT_ENV, check=False)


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


def make_peer(tmp_path, repo, name):
    peer = tmp_path / name
    branch = git(repo, "branch", "--show-current").strip()
    git(tmp_path, "clone", "-q", "-b", branch, str(repo / ".." / "remote.git"), str(peer))
    git(peer, "config", "user.name", "Peer")
    git(peer, "config", "user.email", "peer@example.invalid")
    git(peer, "config", "commit.gpgsign", "false")
    return peer


async def test_status_contract_head_upstream_counts_operation_conflicts_and_existing_fields(repo, tmp_path):
    branch = git(repo, "branch", "--show-current").strip()
    (repo / "base.txt").write_text("base\nstaged\n")
    await git_ops.index(repo, repo, "stage", ["base.txt"])
    (repo / "base.txt").write_text("base\nstaged\nunstaged\n")
    status = await git_ops.status(repo, repo)
    assert status["head"] == {"branch": branch, "sha": git(repo, "rev-parse", "HEAD").strip(), "detached": False}
    assert status["upstream"] == f"origin/{branch}"
    assert status["ahead"] == 0 and status["behind"] == 0
    assert status["operation"] is None and status["conflicts"] == [] and status["stash_count"] == 0
    change = next(item for item in status["changes"] if item["path"] == "base.txt")
    assert change["staged"] is True and change["unstaged"] is True
    assert change["staged_added"] == 1 and change["staged_removed"] == 0
    assert change["unstaged_added"] == 1 and change["unstaged_removed"] == 0
    assert change["added"] == change["staged_added"] + change["unstaged_added"]
    assert change["removed"] == change["staged_removed"] + change["unstaged_removed"]
    assert change["old_path"] is None and change["status"] == "MM"
    for key in ("path", "status", "old_path", "staged", "unstaged", "added", "removed"):
        assert key in change
    diff = await git_ops.diff(repo, repo, "base.txt")
    for key in ("path", "staged", "unstaged", "staged_clipped", "unstaged_clipped"):
        assert key in diff
    assert diff["staged_id"].startswith("sha256:") and diff["unstaged_id"].startswith("sha256:")

    # One commit ahead and one behind the upstream.
    (repo / "local.txt").write_text("local\n")
    git(repo, "add", "local.txt")
    git(repo, "commit", "-qm", "local ahead")
    peer = await asyncio.to_thread(make_peer, tmp_path, repo, "peer-status")
    (peer / "remote.txt").write_text("remote\n")
    git(peer, "add", "remote.txt")
    git(peer, "commit", "-qm", "remote behind")
    await asyncio.to_thread(git, peer, "push", "-q")
    await asyncio.to_thread(git, repo, "fetch", "-q")
    status = await git_ops.status(repo, repo)
    assert status["ahead"] == 1 and status["behind"] == 1

    # Stash count and detached HEAD.
    git(repo, "stash", "push", "-m", "one")
    status = await git_ops.status(repo, repo)
    assert status["stash_count"] == 1
    head = git(repo, "rev-parse", "HEAD").strip()
    git(repo, "checkout", "-q", "--detach", "HEAD")
    status = await git_ops.status(repo, repo)
    assert status["head"] == {"branch": None, "sha": head, "detached": True}
    assert status["upstream"] is None and status["ahead"] is None and status["behind"] is None


async def test_merge_and_rebase_status_conflicts_and_rebase_terminal_error(repo):
    branch = git(repo, "branch", "--show-current").strip()
    (repo / "conflict.txt").write_text("start\nbase\nend\n")
    git(repo, "add", "conflict.txt")
    git(repo, "commit", "-qm", "conflict base")
    git(repo, "checkout", "-qb", "side")
    (repo / "conflict.txt").write_text("start\nside\nend\n")
    git(repo, "commit", "-qam", "side")
    git(repo, "checkout", "-q", branch)
    (repo / "conflict.txt").write_text("start\nmain\nend\n")
    git(repo, "commit", "-qam", "main")
    conflict = git_allow(repo, "merge", "side")
    assert conflict.returncode != 0
    status = await git_ops.status(repo, repo)
    assert status["operation"] == "merge"
    assert status["conflicts"] == [{"path": "conflict.txt", "code": "UU"}]
    with pytest.raises(WorktreeError, match="unmerged"):
        await git_ops.action(repo, repo, "commit", value="should fail")
    git(repo, "merge", "--abort")

    # Rebase conflict: continuing or aborting is not offered; the error names the terminal.
    git(repo, "checkout", "-q", "side")
    assert git_allow(repo, "rebase", branch).returncode != 0
    status = await git_ops.status(repo, repo)
    assert status["operation"] == "rebase"
    with pytest.raises(WorktreeError, match="terminal"):
        await git_ops.action(repo, repo, "commit", value="no")
    with pytest.raises(WorktreeError, match="terminal"):
        await git_ops.action(repo, repo, "pull")
    git(repo, "rebase", "--abort")


async def test_commit_cherry_pick_revert_and_bisect_operations(repo):
    git(repo, "checkout", "-qb", "ops")
    (repo / "ops.txt").write_text("base\n")
    git(repo, "add", "ops.txt")
    git(repo, "commit", "-qm", "ops base")
    (repo / "ops.txt").write_text("side\n")
    git(repo, "commit", "-qam", "side change")
    side = git(repo, "rev-parse", "HEAD").strip()
    git(repo, "checkout", "-qb", "other", "HEAD~1")
    (repo / "ops.txt").write_text("other\n")
    git(repo, "commit", "-qam", "other change")
    conflict = git_allow(repo, "cherry-pick", side)
    assert conflict.returncode != 0
    assert (await git_ops.status(repo, repo))["operation"] == "cherry-pick"
    git(repo, "cherry-pick", "--abort")
    conflict = git_allow(repo, "revert", "--no-edit", side)
    if conflict.returncode != 0:
        assert (await git_ops.status(repo, repo))["operation"] == "revert"
        git(repo, "revert", "--abort")
    git(repo, "bisect", "start")
    assert (await git_ops.status(repo, repo))["operation"] == "bisect"
    git(repo, "bisect", "reset")


@pytest.mark.parametrize("keep", ["working", "ours", "theirs", "delete"])
async def test_resolve_each_keep_and_commit_during_merge(repo, keep):
    branch = git(repo, "branch", "--show-current").strip()
    (repo / "conflict.txt").write_text("start\nbase\nend\n")
    git(repo, "add", "conflict.txt")
    git(repo, "commit", "-qm", "conflict base")
    git(repo, "checkout", "-qb", "side")
    (repo / "conflict.txt").write_text("start\nside\nend\n")
    git(repo, "commit", "-qam", "side")
    git(repo, "checkout", "-q", branch)
    (repo / "conflict.txt").write_text("start\nmain\nend\n")
    git(repo, "commit", "-qam", "main")
    assert git_allow(repo, "merge", "side").returncode != 0
    assert git_allow(repo, "diff", "--name-only", "--diff-filter=U").stdout.strip() == "conflict.txt"
    if keep == "working":
        with pytest.raises(git_ops.GitError) as exc:
            await git_ops.action(repo, repo, "resolve", fields={"path": "conflict.txt", "keep": "working"})
        assert exc.value.code == "markers_left" and exc.value.status_code == 409
        (repo / "conflict.txt").write_text("start\nresolved\nend\n")
    result = await git_ops.action(repo, repo, "resolve", fields={"path": "conflict.txt", "keep": keep})
    assert result["status"]["conflicts"] == []
    assert (await git_ops.status(repo, repo))["operation"] == "merge"
    if keep == "ours":
        assert git(repo, "show", ":conflict.txt") == "start\nmain\nend\n"
    elif keep == "theirs":
        assert git(repo, "show", ":conflict.txt") == "start\nside\nend\n"
    elif keep == "delete":
        assert git_allow(repo, "cat-file", "-e", ":conflict.txt").returncode != 0
    if keep == "working":
        await git_ops.action(repo, repo, "commit", value="merge resolved")
        assert (await git_ops.status(repo, repo))["operation"] is None
        parents = git(repo, "rev-list", "--parents", "-n", "1", "HEAD").split()[1:]
        assert len(parents) == 2


async def test_resolve_rejects_unconflicted_path(repo):
    with pytest.raises(WorktreeError, match="not conflicted"):
        await git_ops.action(repo, repo, "resolve", fields={"path": "base.txt", "keep": "ours"})
    with pytest.raises(WorktreeError, match="keep must be"):
        await git_ops.action(repo, repo, "resolve", fields={"path": "base.txt", "keep": "bad"})


async def test_log_commit_detail_diff_and_rename_follow(repo):
    (repo / "old.txt").write_text("one\ntwo\nthree\nfour\nfive\n")
    git(repo, "add", "old.txt")
    git(repo, "commit", "-qm", "add old")
    git(repo, "mv", "old.txt", "new.txt")
    (repo / "new.txt").write_text("one\nTWO\nthree\nfour\nfive\n")
    git(repo, "add", "-A")
    git(repo, "commit", "-m", "rename and edit\n\nbody line 1\nbody line 2\n")
    root = git(repo, "rev-list", "--max-parents=0", "HEAD").strip()
    tip = git(repo, "rev-parse", "HEAD").strip()

    page = await git_history.log(repo, repo, limit=1)
    assert len(page["commits"]) == 1 and page["more"] is True
    entry = page["commits"][0]
    assert entry["sha"] == tip and entry["parents"] == [git(repo, "rev-parse", "HEAD~1").strip()]
    assert entry["author"] == "Tester" and entry["email"] == "test@example.invalid"
    assert isinstance(entry["time"], int) and entry["subject"] == "rename and edit"
    assert any("HEAD ->" in label for label in entry["refs"])
    page2 = await git_history.log(repo, repo, skip=1, limit=100)
    assert page2["more"] is False and next(item["sha"] for item in page2["commits"]) == entry["parents"][0]
    followed = await git_history.log(repo, repo, path="new.txt")
    assert {item["subject"] for item in followed["commits"]} == {"add old", "rename and edit"}
    assert (await git_history.log(repo, repo, ref="HEAD~1"))["commits"][0]["sha"] == entry["parents"][0]
    with pytest.raises(WorktreeError):
        await git_history.log(repo, repo, limit=501)
    with pytest.raises(WorktreeError):
        await git_history.log(repo, repo, ref="-x")
    with pytest.raises(WorktreeError):
        await git_history.log(repo, repo, path="../escape")

    detail = await git_history.commit(repo, repo, tip)
    assert detail["commit"]["sha"] == tip and detail["commit"]["body"] == "body line 1\nbody line 2"
    assert any("HEAD ->" in label for label in detail["commit"]["refs"])
    files_by_path = {item["path"]: item for item in detail["files"]}
    assert files_by_path["new.txt"]["old_path"] == "old.txt"
    assert files_by_path["new.txt"]["status"].startswith("R")
    assert files_by_path["new.txt"]["added"] == 1 and files_by_path["new.txt"]["removed"] == 1
    diff = await git_history.commit_diff(repo, repo, tip, "new.txt")
    assert diff["path"] == "new.txt" and "+TWO" in diff["diff"] and not diff["clipped"]
    root_detail = await git_history.commit(repo, repo, root)
    assert root_detail["commit"]["parents"] == []
    assert any(item["path"] == "base.txt" and item["status"] == "A" for item in root_detail["files"])
    with pytest.raises(WorktreeError):
        await git_history.commit(repo, repo, "-n")
    with pytest.raises(WorktreeError):
        await git_history.commit(repo, repo, "deadbeef")
    with pytest.raises(WorktreeError):
        await git_history.commit_diff(repo, repo, tip, "../escape")

    # Merge commits compare with their first parent.
    branch = git(repo, "branch", "--show-current").strip()
    git(repo, "checkout", "-qb", "merge-side")
    (repo / "side-only.txt").write_text("side\n")
    git(repo, "add", "side-only.txt")
    git(repo, "commit", "-qm", "side only")
    git(repo, "checkout", "-q", branch)
    (repo / "main-only.txt").write_text("main\n")
    git(repo, "add", "main-only.txt")
    git(repo, "commit", "-qm", "main only")
    git(repo, "merge", "--no-ff", "-m", "merge side", "merge-side")
    merge_sha = git(repo, "rev-parse", "HEAD").strip()
    merge_detail = await git_history.commit(repo, repo, merge_sha)
    assert [item["path"] for item in merge_detail["files"]] == ["side-only.txt"]
    merge_file = {item["path"]: item for item in merge_detail["files"]}["side-only.txt"]
    assert merge_file["status"] == "A" and merge_file["added"] == 1

    # Large commits clip a single-file diff at the documented cap.
    (repo / "large.txt").write_text(("x" * 200 + "\n") * 6000)
    git(repo, "add", "large.txt")
    git(repo, "commit", "-qm", "large")
    large_sha = git(repo, "rev-parse", "HEAD").strip()
    large = await git_history.commit_diff(repo, repo, large_sha, "large.txt")
    assert large["clipped"] is True and len(large["diff"].encode()) <= 1024 * 1024


async def test_blame_contract_revision_ranges_commits_and_clip(repo, monkeypatch):
    path = repo / "blame.txt"
    path.write_text("one\ntwo\nthree\n")
    git(repo, "add", "blame.txt")
    git(repo, "commit", "-qm", "blame one")
    first = git(repo, "rev-parse", "HEAD").strip()
    path.write_text("one\nTWO\nthree\n")
    git(repo, "commit", "-qam", "blame two")
    second = git(repo, "rev-parse", "HEAD").strip()
    path.write_text("one\nTWO\nthree\nworking\n")
    result = await git_history.blame(repo, repo, "blame.txt")
    assert result["path"] == "blame.txt"
    assert result["revision"] == files.read_file(repo, "blame.txt")["revision"]
    assert result["clipped"] is False
    assert result["ranges"] == [
        {"start": 1, "count": 1, "sha": first},
        {"start": 2, "count": 1, "sha": second},
        {"start": 3, "count": 1, "sha": first},
        {"start": 4, "count": 1, "sha": None},
    ]
    assert result["commits"][first] == {"author": "Tester", "time": int(git(repo, "show", "-s", "--format=%at", first)),
                                        "subject": "blame one"}
    assert result["commits"][second]["subject"] == "blame two" and second not in ("", None)
    with pytest.raises(WorktreeError):
        await git_history.blame(repo, repo, "../escape")
    monkeypatch.setattr(git_history, "BLAME_LIMIT", 80)
    clipped = await git_history.blame(repo, repo, "blame.txt")
    assert clipped["clipped"] is True and clipped["revision"] == result["revision"]


async def test_stash_list_push_apply_pop_drop_by_sha_and_stale(repo):
    (repo / "base.txt").write_text("changed A\n")
    untracked = repo / "untracked.txt"
    untracked.write_text("untracked\n")
    await git_ops.action(repo, repo, "stash_push", fields={"message": "work in progress", "include_untracked": True})
    entries = (await git_history.stash(repo, repo))["entries"]
    assert len(entries) == 1
    entry_a = entries[0]
    assert entry_a["index"] == 0 and entry_a["sha"] == git(repo, "rev-parse", "refs/stash").strip()
    assert entry_a["message"] == "work in progress" and entry_a["branch"] == git(repo, "branch", "--show-current").strip()
    assert isinstance(entry_a["time"], int)
    assert not untracked.exists() and (await git_ops.status(repo, repo))["stash_count"] == 1

    (repo / "base.txt").write_text("changed B\n")
    await git_ops.action(repo, repo, "stash_push", fields={"message": "second"})
    entries = (await git_history.stash(repo, repo))["entries"]
    assert [item["index"] for item in entries] == [0, 1]
    entry_b, entry_a = entries
    assert entry_a["sha"] == entry_a["sha"] and entry_b["message"] == "second"

    # Apply the older stash by sha even though it moved to index 1.
    output = await git_ops.action(repo, repo, "stash_apply", fields={"sha": entry_a["sha"]})
    assert output["output"] != "" or (repo / "base.txt").read_text() == "changed A\n"
    assert (repo / "base.txt").read_text() == "changed A\n"
    assert len((await git_history.stash(repo, repo))["entries"]) == 2
    git(repo, "checkout", "--", "base.txt")
    untracked.unlink()

    # Pop the older stash by sha after the newer stash was pushed: still found by sha.
    await git_ops.action(repo, repo, "stash_pop", fields={"sha": entry_a["sha"]})
    assert (repo / "base.txt").read_text() == "changed A\n"
    remaining = (await git_history.stash(repo, repo))["entries"]
    assert [item["sha"] for item in remaining] == [entry_b["sha"]]
    git(repo, "checkout", "--", "base.txt")

    with pytest.raises(git_ops.GitError) as exc:
        await git_ops.action(repo, repo, "stash_drop", fields={"sha": entry_a["sha"]})
    assert exc.value.code == "stale_stash" and exc.value.status_code == 409
    await git_ops.action(repo, repo, "stash_drop", fields={"sha": entry_b["sha"]})
    assert (await git_history.stash(repo, repo))["entries"] == []
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "stash_apply", fields={"sha": "--help"})


async def test_stash_drop_and_pop_find_older_entry_by_sha_after_shift(repo):
    (repo / "base.txt").write_text("older\n")
    await git_ops.action(repo, repo, "stash_push", fields={"message": "older"})
    older = (await git_history.stash(repo, repo))["entries"][0]
    (repo / "base.txt").write_text("newer\n")
    await git_ops.action(repo, repo, "stash_push", fields={"message": "newer"})
    entries = (await git_history.stash(repo, repo))["entries"]
    assert [item["index"] for item in entries] == [0, 1]
    assert entries[1]["sha"] == older["sha"]
    await git_ops.action(repo, repo, "stash_drop", fields={"sha": older["sha"]})
    remaining = (await git_history.stash(repo, repo))["entries"]
    assert len(remaining) == 1 and remaining[0]["index"] == 0 and remaining[0]["message"] == "newer"
    await git_ops.action(repo, repo, "stash_pop", fields={"sha": remaining[0]["sha"]})
    assert (repo / "base.txt").read_text() == "newer\n"
    assert (await git_history.stash(repo, repo))["entries"] == []


async def test_stage_all_unstage_all_amend_signoff_create_and_checkout_remote(repo, tmp_path):
    (repo / "base.txt").write_text("edited\n")
    (repo / "untracked.txt").write_text("new\n")
    (repo / "delete.txt").write_text("gone\n")
    git(repo, "add", "delete.txt")
    git(repo, "commit", "-qm", "delete base")
    (repo / "delete.txt").unlink()
    staged = await git_ops.action(repo, repo, "stage_all")
    by_path = {item["path"]: item for item in staged["status"]["changes"]}
    assert by_path["base.txt"]["staged"] and by_path["untracked.txt"]["staged"]
    assert by_path["delete.txt"]["staged"] and by_path["delete.txt"]["status"] == "D "
    unstaged = await git_ops.action(repo, repo, "unstage_all")
    assert unstaged["status"]["changes"] and all(not item["staged"] for item in unstaged["status"]["changes"])

    await git_ops.action(repo, repo, "stage_all")
    await git_ops.action(repo, repo, "commit", value="signed work", fields={"signoff": True})
    message = git(repo, "log", "-1", "--format=%B")
    assert "signed work" in message and "Signed-off-by: Tester <test@example.invalid>" in message
    await git_ops.action(repo, repo, "commit", value="", fields={"amend": True})
    assert git(repo, "log", "-1", "--format=%s").strip() == "signed work"
    await git_ops.action(repo, repo, "commit", value="amended message", fields={"amend": True})
    assert git(repo, "log", "-1", "--format=%s").strip() == "amended message"

    base = git(repo, "rev-parse", "HEAD~2").strip()
    await git_ops.action(repo, repo, "create", value="from-base", fields={"from": base})
    assert git(repo, "rev-parse", "from-base").strip() == base
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "create", value="bad", fields={"from": "-x"})
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "create", value="bad", fields={"from": "no-such-ref"})

    peer = await asyncio.to_thread(make_peer, tmp_path, repo, "peer-remote")
    git(peer, "checkout", "-qb", "remote-feature")
    (peer / "feature.txt").write_text("feature\n")
    git(peer, "add", "feature.txt")
    git(peer, "commit", "-qm", "feature")
    await asyncio.to_thread(git, peer, "push", "-qu", "origin", "remote-feature")
    await asyncio.to_thread(git, repo, "fetch", "-q")
    result = await git_ops.action(repo, repo, "checkout_remote", fields={"branch": "origin/remote-feature"})
    assert result["status"]["head"]["branch"] == "remote-feature"
    assert result["status"]["upstream"] == "origin/remote-feature"
    assert git(repo, "branch", "--format=%(upstream:short)", "--list", "remote-feature").strip() == "origin/remote-feature"
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "checkout_remote", fields={"branch": "origin/nope"})


async def test_sync_pulls_then_pushes_and_reports_which_part_failed(repo, tmp_path):
    peer = make_peer(tmp_path, repo, "peer-sync")
    (peer / "sync.txt").write_text("from peer\n")
    git(peer, "add", "sync.txt")
    git(peer, "commit", "-qm", "peer sync")
    git(peer, "push", "-q")
    synced = await git_ops.action(repo, repo, "sync")
    assert (repo / "sync.txt").read_text() == "from peer\n"
    assert git(repo, "rev-parse", "HEAD").strip() == git(peer, "rev-parse", "HEAD").strip()
    digest = synced["status"]["head"]["sha"]
    assert digest == git(peer, "rev-parse", "HEAD").strip()
    entries = (await git_ops.output(repo, repo))["entries"]
    assert [item["action"] for item in entries[-2:]] == ["sync", "sync"]
    assert entries[-2]["command"].startswith("git pull --ff-only")
    assert entries[-1]["command"].startswith("git push")

    # A failing push is reported as the push part, after the pull succeeded.
    git(repo, "config", "remote.origin.pushurl", "http://user:secret@127.0.0.1:1/repo.git")
    with pytest.raises(WorktreeError, match="sync push failed"):
        await git_ops.action(repo, repo, "sync")
    failed_push = (await git_ops.output(repo, repo))["entries"][-1]
    assert failed_push["command"].startswith("git push") and failed_push["exit"] != 0
    assert "secret" not in failed_push["output"]
    git(repo, "config", "--unset", "remote.origin.pushurl")

    # Diverge so fast-forward-only pull fails; push must not run.
    (peer / "sync2.txt").write_text("remote divergence\n")
    git(peer, "add", "sync2.txt")
    git(peer, "commit", "-qm", "remote divergence")
    git(peer, "push", "-q")
    (repo / "local.txt").write_text("local divergence\n")
    git(repo, "add", "local.txt")
    git(repo, "commit", "-qm", "local divergence")
    before = len((await git_ops.output(repo, repo))["entries"])
    with pytest.raises(WorktreeError, match="sync pull failed"):
        await git_ops.action(repo, repo, "sync")
    after = (await git_ops.output(repo, repo))["entries"]
    assert len(after) == before + 1
    assert after[-1]["action"] == "sync" and after[-1]["command"].startswith("git pull")
    assert after[-1]["exit"] != 0
    assert not any(item["command"].startswith("git push") for item in after[before:])



async def test_output_log_shape_redaction_reads_not_recorded_and_cap(repo, tmp_path):
    (repo / "base.txt").write_text("changed\n")
    await git_ops.index(repo, repo, "stage", ["base.txt"])
    entries = (await git_ops.output(repo, repo))["entries"]
    assert len(entries) == 1
    entry = entries[0]
    assert set(entry) == {"time", "action", "command", "exit", "duration_ms", "output", "clipped"}
    assert entry["action"] == "stage" and entry["exit"] == 0 and entry["duration_ms"] >= 0
    assert "add" in entry["command"] and "base.txt" in entry["command"] and entry["clipped"] is False

    # Reads are not recorded.
    await git_ops.status(repo, repo)
    await git_ops.diff(repo, repo, "base.txt")
    await git_history.log(repo, repo)
    await git_history.blame(repo, repo, "base.txt")
    await git_history.stash(repo, repo)
    assert len((await git_ops.output(repo, repo))["entries"]) == 1

    origin_url = git(repo, "remote", "get-url", "origin").strip()
    git(repo, "remote", "set-url", "origin", "http://user:secret@127.0.0.1:1/repo.git")
    with pytest.raises(WorktreeError):
        await git_ops.action(repo, repo, "fetch")
    git(repo, "remote", "set-url", "origin", origin_url)
    failed = (await git_ops.output(repo, repo))["entries"][-1]
    assert failed["action"] == "fetch" and failed["exit"] != 0 and failed["clipped"] is False
    assert "secret" not in failed["output"] and "user@" not in failed["output"]
    assert "127.0.0.1:1" in failed["output"]
    assert "secret" not in failed["command"]

    # A different worktree has its own log.
    linked = tmp_path / "linked"
    git(repo, "worktree", "add", "-qb", "linked-branch", str(linked))
    repo_count = len((await git_ops.output(repo, repo))["entries"])
    assert (await git_ops.output(repo, linked))["entries"] == []
    await git_ops.index(repo, linked, "stage", ["base.txt"])
    assert len((await git_ops.output(repo, linked))["entries"]) == 1
    assert len((await git_ops.output(repo, repo))["entries"]) == repo_count

    # The in-memory log keeps only the last 100 commands.
    for index in range(105):
        (repo / "base.txt").write_text(f"toggle {index}\n")
        await git_ops.index(repo, repo, "stage" if index % 2 == 0 else "unstage", ["base.txt"])
    capped = (await git_ops.output(repo, repo))["entries"]
    assert len(capped) == 100
    assert [item["time"] for item in capped] == sorted(item["time"] for item in capped)


async def test_read_only_operations_do_not_refresh_index_or_run_external_diff(repo):
    git(repo, "config", "diff.external", "false")
    (repo / "base.txt").write_text("changed\n")
    index_path = repo / ".git" / "index"
    before = stat.S_IMODE(os.stat(index_path).st_mode), os.stat(index_path).st_mtime_ns
    await git_ops.status(repo, repo)
    await git_ops.diff(repo, repo, "base.txt")
    await git_history.log(repo, repo)
    await git_history.blame(repo, repo, "base.txt")
    head = git(repo, "rev-parse", "HEAD").strip()
    await git_history.commit(repo, repo, head)
    await git_history.commit_diff(repo, repo, head, "base.txt")
    after_stat = os.stat(index_path)
    assert (stat.S_IMODE(after_stat.st_mode), after_stat.st_mtime_ns) == before
    with pytest.raises(WorktreeError):
        await git_ops.file(repo, repo, "base.txt", "--output=/tmp/x")
    with pytest.raises(WorktreeError):
        await git_history.commit(repo, repo, "--output=/tmp/x")
