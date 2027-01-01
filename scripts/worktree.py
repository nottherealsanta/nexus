#!/usr/bin/env python3
"""Small Git worktrees of this repository, and removing the ones that are finished.

  nexus worktree add <branch> [--base REV] [--path DIR]   create one (default: ../wt/<branch>) and set it up
  nexus worktree setup [DIR]                              set up one made another way (`git worktree add`, the worktree tool)
  nexus worktree list                                     every linked worktree, and why it is kept or can go
  nexus worktree clean [--idle 24h] [--dry-run]           remove the finished ones, with their merged branch

Setup borrows the components' Git objects from the main checkout (about 2 MB instead of 465 MB) and, on a filesystem
with copy-on-write clones, starts Core's build folder with the third-party crates the main checkout already compiled.
Worktrees also build Core without incremental caches or line tables: see nexus-core/.cargo/config.toml.

`clean` only removes a worktree that loses nothing: no changed, untracked or unusual ignored files, HEAD on
origin/main, no component commit or stash that exists only there, no process working in it, and no Git or Cargo activity
for --idle. `list` and `clean` also cover the components' own worktrees.
"""
from __future__ import annotations

import argparse
import fcntl
import importlib.util
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("cargo_build_sweep", SCRIPTS / "cargo-build-sweep.py")
sweep = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(sweep)

# Ignored files that tools write again. Anything else ignored (reports/, .env) keeps a worktree.
DISPOSABLE = {"target", ".venv", "node_modules", "__pycache__", ".pytest_cache", ".ruff_cache", ".DS_Store", "reached.json"}


def run(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "--no-optional-locks", "-C", str(cwd), *args], capture_output=True, text=True)


def git(cwd: Path, *args: str) -> str:
    result = run(cwd, *args)
    if result.returncode:
        raise RuntimeError(f"git {' '.join(args)} in {cwd}: {result.stderr.strip()}")
    return result.stdout.rstrip("\n")


def git_dir(cwd: Path, which: str = "--absolute-git-dir") -> Path:
    return (cwd / git(cwd, "rev-parse", which)).resolve()


def submodules(tree: Path) -> list[tuple[str, str]]:
    """(name, path) of each submodule in `tree`'s .gitmodules."""
    if not (tree / ".gitmodules").is_file():
        return []
    out = git(tree, "config", "-f", ".gitmodules", "--get-regexp", r"^submodule\..*\.path$")
    return [(key[len("submodule."):-len(".path")], path) for key, path in
            (line.split(" ", 1) for line in out.splitlines())]


# --- setup ---

def init_submodules(tree: Path, source: Path) -> None:
    """Initialise `tree`'s empty submodules, borrowing objects from `source`, the same checkout in the main worktree."""
    for _, path in submodules(tree):
        if not (tree / path / ".git").exists():
            borrow = []
            if (source / path / ".git").exists():
                borrow = ["--reference", str(git_dir(source / path, "--git-common-dir"))]
            git(tree, "submodule", "--quiet", "update", "--init", *borrow, "--", path)
        init_submodules(tree / path, source / path)


def seed_build(tree: Path, main: Path) -> None:
    """Clone the third-party crates the main checkout compiled for Core. Copy-on-write, so they take no space."""
    source, target = main / "nexus-core/target/build/debug", tree / "nexus-core/target/build/debug"
    if target.exists() or not (source / "build").is_dir():
        return
    clone = ["cp", "-cpR"] if sys.platform == "darwin" else ["cp", "--reflink=always", "-pR"]
    own = sweep.core_crates(main)
    crates = [str(p) for p in sorted((source / "build").iterdir()) if p.is_dir() and p.name not in own]
    with open(source / ".cargo-build-lock", "a+") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except OSError:
            print("  not starting from the main checkout's compiled crates: it is building now")
            return
        partial = target.with_name("debug.partial")
        shutil.rmtree(partial, ignore_errors=True)
        (partial / "build").mkdir(parents=True)
        if crates and subprocess.run([*clone, *crates, str(partial / "build")], capture_output=True).returncode == 0:
            partial.rename(target)
            print(f"  Core starts with {len(crates)} compiled third-party crates")
        else:  # no copy-on-write here: a real copy would only cost space
            shutil.rmtree(partial, ignore_errors=True)


def sync_python(tree: Path) -> None:
    """Install the Python environments Core's tests start: the sidecar's and the Python Core's. uv clones the packages
    from its cache."""
    for project in (tree / "nexus-core/sidecar", tree / "nexus-core"):
        if (project / "uv.lock").is_file() and not (project / ".venv").exists() and shutil.which("uv"):
            result = subprocess.run(["uv", "sync", "--quiet", "--locked", "--project", str(project)],
                                    capture_output=True, text=True)
            if result.returncode:
                print(f"  {project / '.venv'} is not installed: {result.stderr.strip()}")


def setup(tree: Path) -> None:
    tree = Path(git(tree, "rev-parse", "--show-toplevel"))
    main = sweep.worktrees(tree)[0]
    if tree.resolve() == main.resolve():
        sys.exit(f"{tree} is the main checkout; setup is for linked worktrees")
    print(f"› setting up {tree}")
    init_submodules(tree, main)
    seed_build(tree, main)
    sync_python(tree)


def add(root: Path, branch: str, base: str | None, path: Path | None) -> None:
    main = sweep.worktrees(root)[0]
    path = (path or main.parent / "wt" / branch.replace("/", "-")).absolute()
    path.parent.mkdir(parents=True, exist_ok=True)
    if run(main, "rev-parse", "--verify", "--quiet", f"refs/heads/{branch}").returncode == 0:
        if base:
            sys.exit(f"branch {branch} already exists; --base is only for a new one")
        git(main, "worktree", "add", str(path), branch)
    else:
        git(main, "worktree", "add", "-b", branch, str(path), base or "HEAD")
    setup(path)
    print(path)


# --- list and clean ---

def last_activity(tree: Path) -> float:
    gd = git_dir(tree)
    newest = max(p.stat().st_mtime for p in (gd / "HEAD", gd / "index", gd / "logs/HEAD", tree) if p.exists())
    return max(newest, sweep.newest_build(tree / "nexus-core/target/build"))


def only_here(tree: Path) -> str | None:
    """Work in the initialised submodules of `tree` that removing it would lose."""
    for _, path in submodules(tree):
        sub = tree / path
        if not (sub / ".git").exists():
            continue
        if git(sub, "status", "--porcelain", "--ignore-submodules=none"):
            return f"changed files in {path}"
        if git(sub, "log", "--format=%h", "-1", "HEAD", "--branches", "--not", "--remotes"):
            return f"unpushed commits in {path}"
        if git(sub, "stash", "list"):
            return f"a stash in {path}"
        if nested := only_here(sub):
            return f"{nested} ({path})"
    return None


def working_dirs() -> list[str]:
    try:
        out = subprocess.run(["lsof", "-w", "-d", "cwd", "-Fn"], capture_output=True, text=True).stdout
    except OSError:
        return []
    return [line[1:] for line in out.splitlines() if line.startswith("n/")]


def kept_because(tree: Path, idle: int, cwds: list[str]) -> str | None:
    """Why `tree` must stay, or None when removing it loses nothing."""
    if not tree.is_dir():
        return "missing; run git worktree prune"
    if (git_dir(tree) / "locked").exists():
        return "locked"
    status = git(tree, "status", "--porcelain", "--ignored", "--ignore-submodules=none").splitlines()
    if any(not line.startswith("!! ") for line in status):
        return "changed or untracked files"
    for line in status:
        name = line[3:].strip('"').rstrip("/")
        if not DISPOSABLE.intersection(name.split("/")) and not name.endswith(".egg-info"):
            return f"ignored files: {name}"
    ahead = run(tree, "rev-list", "--count", "origin/main..HEAD")
    if ahead.returncode:
        return "no origin/main to compare with"
    if (n := int(ahead.stdout)):
        return f"{n} commit{'s' if n > 1 else ''} not on origin/main"
    if lost := only_here(tree):
        return lost
    real = str(tree.resolve())
    if any(d == real or d.startswith(real + "/") for d in cwds):
        return "a process is working in it"
    age = time.time() - last_activity(tree)
    return f"used {age / 3600:.0f}h ago" if age < idle else None


def every_worktree(root: Path):
    main = sweep.worktrees(root)[0]
    for repo in [main, *(main / path for _, path in submodules(main))]:
        if (repo / ".git").exists():
            # A submodule's first entry is its Git directory, so the main worktree is skipped by position.
            yield from ((repo, tree) for tree in sweep.worktrees(repo)[1:])


def clean(root: Path, idle: int, remove: bool) -> None:
    cwds, fetched = working_dirs(), set()
    for repo, tree in every_worktree(root):
        if repo not in fetched:
            fetched.add(repo)
            if run(repo, "fetch", "--quiet", "origin").returncode:
                print(f"  could not fetch {repo.name}; comparing with the last known origin/main")
        try:
            reason = kept_because(tree, idle, cwds)
        except (RuntimeError, OSError) as error:
            reason = str(error)
        if reason:
            print(f"keep    {tree}: {reason}")
            continue
        branch = run(tree, "symbolic-ref", "--quiet", "--short", "HEAD").stdout.strip()
        label = f"{tree} [{branch or 'detached'} {git(tree, 'rev-parse', '--short', 'HEAD')}]"
        if not remove:
            print(f"finished {label}")
            continue
        git(repo, "worktree", "remove", "--force", str(tree))  # --force: Git refuses any worktree with submodules
        if branch and branch != "main":
            git(repo, "branch", "-D", branch)  # its commits are on origin/main
        print(f"removed {label}")


def main() -> None:
    ap = argparse.ArgumentParser(prog="nexus worktree", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="command", required=True)
    p = sub.add_parser("add")
    p.add_argument("branch")
    p.add_argument("--base", help="where a new branch starts (default HEAD)")
    p.add_argument("--path", type=Path)
    p = sub.add_parser("setup")
    p.add_argument("dir", nargs="?", type=Path, default=Path.cwd())
    for name in ("list", "clean"):
        p = sub.add_parser(name)
        p.add_argument("--idle", default="24h", help="keep worktrees used more recently (default 24h)")
        if name == "clean":
            p.add_argument("--dry-run", "-n", action="store_true")
    args = ap.parse_args()
    root = SCRIPTS.parent
    try:
        if args.command == "add":
            add(root, args.branch, args.base, args.path)
        elif args.command == "setup":
            setup(args.dir)
        else:
            idle = sweep.parse(args.idle, sweep.TIMES, "--idle")
            clean(root, idle, remove=args.command == "clean" and not args.dry_run)
    except RuntimeError as error:
        sys.exit(str(error))


if __name__ == "__main__":
    main()
