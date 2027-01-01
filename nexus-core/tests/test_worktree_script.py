"""`nexus worktree` and the Core part of `nexus sweep`, on scratch repositories with one submodule."""

import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="needs POSIX")


def git(cwd: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(cwd), *args], check=True, capture_output=True, text=True).stdout.strip()


def commit(repo: Path, name: str) -> None:
    (repo / name).write_text(name)
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", name)


@pytest.fixture
def repo(tmp_path, monkeypatch):
    for key, value in {
        "GIT_ALLOW_PROTOCOL": "file", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t",
        "CARGO_HOME": str(tmp_path / "cargo"),
    }.items():
        monkeypatch.setenv(key, value)
    part = tmp_path / "part"
    git(tmp_path, "init", "-qb", "main", str(part))
    commit(part, "part.txt")
    main = tmp_path / "nexus"
    git(tmp_path, "init", "-qb", "main", str(main))
    (main / "scripts").mkdir()
    for name in ("worktree.py", "cargo-build-sweep.py"):
        shutil.copy(SCRIPTS / name, main / "scripts" / name)
    for crate in ("nexus", "nx-base"):
        (main / "nexus-core/crates" / crate).mkdir(parents=True)
        (main / "nexus-core/crates" / crate / "lib.rs").write_text("")
    (main / ".gitignore").write_text("target/\n__pycache__/\n/reports/\n")
    git(main, "submodule", "--quiet", "add", str(part), "part")
    commit(main, "first")
    git(tmp_path, "clone", "-q", "--bare", str(main), str(tmp_path / "origin.git"))
    git(main, "remote", "add", "origin", str(tmp_path / "origin.git"))
    git(main, "fetch", "-q")
    return main


def script(repo: Path, name: str, *args: str) -> str:
    result = subprocess.run([sys.executable, str(repo / "scripts" / name), *args], check=False, capture_output=True,
                            text=True, cwd=repo)
    assert result.returncode == 0, result.stderr
    return result.stdout


def unit(build: Path, path: str, age: int, now: float) -> Path:
    """A compiled unit of 1 MiB built `age` seconds ago."""
    folder = build / "debug" / path
    (folder / "out").mkdir(parents=True)
    (folder / "out/lib.rlib").write_bytes(os.urandom(1 << 20))
    for p in (folder / "out", folder):
        os.utime(p, (now - age, now - age))
    (build / "debug/.cargo-build-lock").touch()
    return folder


def test_add_borrows_component_objects(repo):
    out = script(repo, "worktree.py", "add", "fix/one")
    tree = repo.parent / "wt/fix-one"
    assert out.splitlines()[-1] == str(tree)
    assert (tree / "part/part.txt").is_file()
    alternates = Path(git(tree / "part", "rev-parse", "--absolute-git-dir")) / "objects/info/alternates"
    assert alternates.read_text().strip() == str((repo / ".git/modules/part/objects").resolve())


def test_clean_removes_only_what_loses_nothing(repo):
    names = ("done", "dirty", "ahead", "report", "component", "stashed", "used")
    trees = {name: repo.parent / "wt" / name for name in names}
    for name in names:
        script(repo, "worktree.py", "add", name)
    (trees["dirty"] / "new.txt").write_text("x")
    commit(trees["ahead"], "ahead.txt")
    (trees["report"] / "reports").mkdir()
    (trees["report"] / "reports/shot.png").write_text("x")
    part = trees["component"] / "part"
    head = git(part, "rev-parse", "HEAD")
    git(part, "checkout", "-qb", "local")
    commit(part, "local.txt")
    git(part, "checkout", "-q", "--detach", head)  # the pin is unchanged, so Git calls the worktree clean
    (trees["stashed"] / "part/part.txt").write_text("changed")
    git(trees["stashed"] / "part", "stash")
    (trees["done"] / "target").mkdir()
    (trees["done"] / "target/x").write_text("x")

    assert "used 0h ago" in script(repo, "worktree.py", "list")
    user = subprocess.Popen(["sleep", "60"], cwd=trees["used"])
    try:
        preview = script(repo, "worktree.py", "clean", "--idle", "0s", "--dry-run")
        assert f"finished {trees['done']}" in preview and trees["done"].exists()
        out = script(repo, "worktree.py", "clean", "--idle", "0s")
    finally:
        user.kill()
        user.wait()
    for name, reason in {"dirty": "changed or untracked files", "ahead": "1 commit not on origin/main",
                         "report": "ignored files: reports", "component": "unpushed commits in part",
                         "stashed": "a stash in part"}.items():
        assert f"keep    {trees[name]}: {reason}" in out
        assert trees[name].is_dir()
    if shutil.which("lsof"):
        assert trees["used"].is_dir()
    assert not trees["done"].exists()
    assert "done" not in git(repo, "branch", "--format=%(refname:short)").split()


def test_sweep_trims_core_builds(repo):
    now = Path(repo).stat().st_mtime
    script(repo, "worktree.py", "add", "idle")
    script(repo, "worktree.py", "add", "busy")
    wt = repo.parent / "wt"
    idle, busy, own = (tree / "nexus-core/target/build" for tree in (wt / "idle", wt / "busy", repo))
    unit(idle, "build/nx-base/a", 2 * 86400, now)
    unit(busy, "build/nx-base/a", 3600, now)
    dependency = unit(own, "build/serde/a", 9 * 86400, now)
    stale = unit(own, "build/nx-base/old", 5 * 86400, now)
    recent = unit(own, "build/nx-base/new", 3 * 86400, now)
    binary = idle.parent / "debug/nexus"
    binary.parent.mkdir()
    binary.write_text("binary")

    script(repo, "cargo-build-sweep.py", "--core-max-size", "2.5M")

    assert not idle.exists() and binary.exists()
    assert busy.exists()
    # Core's own oldest unit goes first, before an older third-party crate that every build still needs.
    assert not stale.exists()
    assert recent.exists() and dependency.exists()
