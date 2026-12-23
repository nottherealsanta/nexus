"""Read-only Git history, commit detail, blame and stash listing routes."""
from __future__ import annotations

import asyncio
import hashlib
import os
import re
import signal
from pathlib import Path
from typing import Any

from nexus import files, git_ops, worktrees

BLAME_LIMIT = 2 * 1024 * 1024
FILES_LIMIT = 5000
_LOG_FIELDS = "%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D"
_COMMIT_FIELDS = "%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1f%b"


def _param(value: Any, default: int, name: str, minimum: int, maximum: int) -> int:
    if value is None or value == "":
        return default
    if isinstance(value, bool):
        raise worktrees.WorktreeError(f"{name} must be an integer")
    try:
        parsed = int(value)
    except (TypeError, ValueError) as exc:
        raise worktrees.WorktreeError(f"{name} must be an integer") from exc
    if parsed < minimum or parsed > maximum:
        raise worktrees.WorktreeError(f"{name} must be between {minimum} and {maximum}")
    return parsed


def _refs(decoration: str) -> list[str]:
    return [item.strip() for item in decoration.split(",") if item.strip()]


def _log_record(fields: list[str]) -> dict[str, Any]:
    sha, parents, author, email, timestamp, subject, decoration = fields
    return {
        "sha": sha,
        "parents": parents.split() if parents else [],
        "author": author,
        "email": email,
        "time": int(timestamp),
        "subject": subject,
        "refs": _refs(decoration),
    }


async def log(project: str | Path, target: str | Path, *, path: str | None = None, ref: str = "HEAD",
              skip: Any = None, limit: Any = None) -> dict[str, Any]:
    """A page of commits, optionally following renames below one literal path."""
    root = await worktrees_git_root(project, target)
    name = git_ops._path(path) if path not in (None, "") else None
    skip_n = _param(skip, 0, "skip", 0, 1_000_000)
    limit_n = _param(limit, 100, "limit", 1, 500)
    try:
        _, sha = await git_ops._resolve_ref(root, ref or "HEAD")
    except worktrees.WorktreeError:
        if (ref or "HEAD") == "HEAD":
            return {"commits": [], "more": False}
        raise
    args = ["--no-optional-locks", "--literal-pathspecs", "log", "-z",
            f"--format={_LOG_FIELDS}", f"--skip={skip_n}", f"--max-count={limit_n + 1}"]
    if name is not None:
        args.append("--follow")
    args.append(sha)
    if name is not None:
        args.extend(["--", name])
    raw = await worktrees._git(*args, cwd=root)
    commits = []
    for record in raw.split("\0"):
        if not record:
            continue
        fields = record.split("\x1f")
        if len(fields) != 7:
            continue
        commits.append(_log_record(fields))
    more = len(commits) > limit_n
    return {"commits": commits[:limit_n], "more": more}


async def worktrees_git_root(project: str | Path, target: str | Path) -> Path:
    return await git_ops.registered(project, target)


async def _commit_sha(root: Path, value: Any) -> str:
    sha = git_ops._hex_sha(value)
    ok, resolved = await worktrees._git_ok("--no-optional-locks", "rev-parse", "--verify",
                                           "--end-of-options", f"{sha}^{{commit}}", cwd=root)
    if not ok or not resolved.strip():
        raise worktrees.WorktreeError(f"unknown commit: {value}")
    return resolved.strip().splitlines()[0]


async def _parents(root: Path, full: str) -> list[str]:
    raw = await worktrees._git("--no-optional-locks", "rev-list", "--parents", "-n", "1", full, cwd=root)
    fields = raw.split()
    return fields[1:] if len(fields) > 1 else []


async def _empty_tree(root: Path) -> str:
    return (await worktrees._git("--no-optional-locks", "hash-object", "-t", "tree", "/dev/null",
                                 cwd=root)).strip()


async def _base(root: Path, full: str) -> str:
    parents = await _parents(root, full)
    return parents[0] if parents else await _empty_tree(root)


async def commit(project: str | Path, target: str | Path, sha: Any) -> dict[str, Any]:
    """Commit metadata and changed files, merges against their first parent."""
    root = await worktrees_git_root(project, target)
    full = await _commit_sha(root, sha)
    raw = await worktrees._git("--no-optional-locks", "show", "-s", "-z", f"--format={_COMMIT_FIELDS}", full,
                               cwd=root)
    fields = raw.rstrip("\0").split("\x1f", 7)
    if len(fields) < 7:
        raise worktrees.WorktreeError(f"unknown commit: {sha}")
    info = _log_record(fields[:7])
    info["body"] = fields[7].strip("\n") if len(fields) > 7 else ""
    base = await _base(root, full)
    status_raw = await worktrees._git("--no-optional-locks", "diff", "--name-status", "-z", "-M",
                                      "--no-ext-diff", "--no-textconv", base, full, cwd=root)
    tokens = status_raw.split("\0")
    statuses: list[dict[str, Any]] = []
    index = 0
    while index < len(tokens):
        status = tokens[index]
        index += 1
        if not status:
            continue
        if status[0] in ("R", "C"):
            if index + 1 >= len(tokens):
                break
            old_path, path = tokens[index], tokens[index + 1]
            index += 2
        else:
            if index >= len(tokens):
                break
            path, old_path = tokens[index], None
            index += 1
        statuses.append({"path": path, "old_path": old_path, "status": status})
    numstat_raw = await worktrees._git("--no-optional-locks", "diff", "--numstat", "-z", "-M",
                                       "--no-ext-diff", "--no-textconv", base, full, cwd=root)
    stats: dict[tuple[str | None, str], tuple[int, int]] = {}
    tokens = numstat_raw.split("\0")
    index = 0
    while index < len(tokens):
        entry = tokens[index]
        index += 1
        if not entry:
            continue
        parts = entry.split("\t", 2)
        if len(parts) != 3:
            continue
        added, removed, path = parts
        old_path = None
        if not path:
            if index + 1 >= len(tokens):
                break
            old_path, path = tokens[index], tokens[index + 1]
            index += 2
        stats[(old_path, path)] = (int(added) if added.isdigit() else 0,
                                   int(removed) if removed.isdigit() else 0)
    files = []
    for row in statuses:
        added, removed = stats.get((row["old_path"], row["path"]), (0, 0))
        files.append({**row, "added": added, "removed": removed})
    clipped = len(files) > FILES_LIMIT
    return {"commit": info, "files": files[:FILES_LIMIT], "clipped": clipped}


async def commit_diff(project: str | Path, target: str | Path, sha: Any, path: Any) -> dict[str, Any]:
    """One file's patch in a commit (first parent for merges, empty tree for roots)."""
    root = await worktrees_git_root(project, target)
    full = await _commit_sha(root, sha)
    name = git_ops._path(path)
    base = await _base(root, full)
    args = ("--literal-pathspecs", "--no-optional-locks", "diff", "--no-ext-diff", "--no-textconv",
            "-p", "-M", base, full, "--", name)
    text, clipped, _ = await git_ops._diff_command(root, args, git_ops.DIFF_LIMIT)
    return {"path": name, "diff": text, "clipped": clipped}


async def _blame_text(root: Path, name: str) -> tuple[str, bool]:
    try:
        proc = await asyncio.create_subprocess_exec(
            "git", "--no-optional-locks", "--literal-pathspecs", "blame", "--line-porcelain", "--no-textconv",
            "--", name, cwd=root, env=worktrees.ENV, stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, start_new_session=True)
    except OSError as exc:
        raise worktrees.WorktreeError(f"git is not available: {exc}") from exc
    assert proc.stdout is not None and proc.stderr is not None
    chunks: list[bytes] = []
    size = 0
    clipped = False
    stderr: list[bytes] = []

    async def read_stdout() -> None:
        nonlocal size, clipped
        while chunk := await proc.stdout.read(65536):
            if size < BLAME_LIMIT:
                chunks.append(chunk[:BLAME_LIMIT - size])
            size += len(chunk)
            if size > BLAME_LIMIT:
                clipped = True
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    pass
                return

    async def read_stderr() -> None:
        while chunk := await proc.stderr.read(65536):
            if sum(len(item) for item in stderr) < 65536:
                stderr.append(chunk)

    try:
        async with asyncio.timeout(120.0):
            await asyncio.gather(read_stdout(), read_stderr())
            await proc.wait()
    except TimeoutError as exc:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        await proc.wait()
        raise worktrees.WorktreeError("git blame timed out after 120 s") from exc
    if proc.returncode not in (0, -signal.SIGKILL):
        message = b"".join(stderr).decode("utf-8", "replace").strip() or "no output"
        raise worktrees.WorktreeError(f"git blame failed: {message}")
    return b"".join(chunks).decode("utf-8", "replace"), clipped


def _revision(root: Path, name: str) -> str:
    try:
        fd = files._open(root, name, directory=False)
    except ValueError as exc:
        raise worktrees.WorktreeError(str(exc)) from exc
    digest = hashlib.sha256()
    try:
        with os.fdopen(fd, "rb", closefd=False) as handle:
            while chunk := handle.read(1024 * 1024):
                digest.update(chunk)
    except OSError as exc:
        raise worktrees.WorktreeError(str(exc)) from exc
    finally:
        os.close(fd)
    return "sha256:" + digest.hexdigest()


async def blame(project: str | Path, target: str | Path, path: Any) -> dict[str, Any]:
    """Working-tree blame ranges plus commit metadata, tied to the file digest."""
    root = await worktrees_git_root(project, target)
    name = git_ops._path(path)
    revision = await asyncio.to_thread(_revision, root, name)
    text, clipped = await _blame_text(root, name)
    header = re.compile(r"^\^?([0-9a-f]{40,64}) (\d+) (\d+)(?: \d+)?$")
    lines = text.split("\n")
    records: list[tuple[int, str | None]] = []
    commits: dict[str, dict[str, Any]] = {}
    index = 0
    while index < len(lines):
        match = header.match(lines[index] if index < len(lines) else "")
        if not match:
            index += 1
            continue
        sha = match.group(1)
        final_line = int(match.group(3))
        index += 1
        meta: dict[str, str] = {}
        content = False
        while index < len(lines) and not lines[index].startswith("\t"):
            line = lines[index]
            index += 1
            if not line:
                continue
            key, _, value = line.partition(" ")
            if key in ("author", "author-time", "summary"):
                meta[key] = value
        if index < len(lines) and lines[index].startswith("\t"):
            content = True
            index += 1
        if not content:
            break
        zero = set(sha) == {"0"}
        key = None if zero else sha
        records.append((final_line, key))
        if key is not None and key not in commits:
            commits[key] = {
                "author": meta.get("author", ""),
                "time": int(meta["author-time"]) if meta.get("author-time", "").isdigit() else 0,
                "subject": meta.get("summary", ""),
            }
    ranges: list[dict[str, Any]] = []
    for final_line, sha in records:
        if ranges and ranges[-1]["sha"] == sha and ranges[-1]["start"] + ranges[-1]["count"] == final_line:
            ranges[-1]["count"] += 1
        else:
            ranges.append({"start": final_line, "count": 1, "sha": sha})
    return {"path": name, "revision": revision, "ranges": ranges, "commits": commits, "clipped": clipped}


async def stash(project: str | Path, target: str | Path) -> dict[str, Any]:
    root = await worktrees_git_root(project, target)
    return {"entries": await git_ops._stash_entries(root)}
