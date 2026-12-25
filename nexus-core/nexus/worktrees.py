"""Git worktrees through subprocesses, with argument arrays (never a shell).

The daemon calls these functions while holding one worktree lock, so a create
and a delete cannot interleave. Every path is resolved and checked against Git's
own `worktree list --porcelain` metadata: a requested path is never trusted to
be a worktree, and removal never deletes anything Git does not list.

`git worktree remove` is called without `--force`, so Git itself also refuses a
dirty or locked worktree. Nexus adds earlier checks to report the reason
clearly and to protect paths used by sessions, but the final say is Git's.
Branches are never deleted.
"""

from __future__ import annotations

import asyncio
import os
import signal
import time
from collections.abc import Callable
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

GIT_TIMEOUT = 120.0
STATUS_SOURCE = "worktree_status"  # `git.changed` published when a background refresh found a new value
ENV = {**os.environ, "GIT_TERMINAL_PROMPT": "0", "LC_ALL": "C", "GIT_OPTIONAL_LOCKS": "0"}
for _inherited in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_NAMESPACE"):
    ENV.pop(_inherited, None)  # a daemon's environment must not redirect every command to another repository


class WorktreeError(ValueError):
    """A Git or path validation failure, reported as a tool error or HTTP 400."""


async def _git(*args: str, cwd: str | Path, timeout: float = GIT_TIMEOUT) -> str:
    try:
        proc = await asyncio.create_subprocess_exec(
            "git", *args, cwd=str(cwd), env=ENV,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, start_new_session=True,
        )
    except OSError as exc:
        raise WorktreeError(f"git is not available: {exc}") from exc
    async def read_limited(stream: asyncio.StreamReader, limit: int, label: str) -> bytes:
        chunks: list[bytes] = []
        size = 0
        while chunk := await stream.read(65536):
            size += len(chunk)
            if size > limit:
                raise WorktreeError(f"git {args[0]} {label} exceeded {limit} bytes")
            chunks.append(chunk)
        return b"".join(chunks)

    assert proc.stdout is not None and proc.stderr is not None
    readers = [asyncio.create_task(read_limited(proc.stdout, 16 * 1024 * 1024, "stdout")),
               asyncio.create_task(read_limited(proc.stderr, 64 * 1024, "stderr"))]
    try:
        async with asyncio.timeout(timeout):
            out, err = await asyncio.gather(*readers)
            await proc.wait()
    except (TimeoutError, asyncio.CancelledError, WorktreeError) as exc:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        for reader in readers:
            reader.cancel()
        await asyncio.gather(*readers, return_exceptions=True)
        await proc.communicate()
        if isinstance(exc, TimeoutError):
            raise WorktreeError(f"git {args[0]} timed out after {timeout:g} s") from exc
        raise
    if proc.returncode != 0:
        message = err.decode("utf-8", "replace").strip() or out.decode("utf-8", "replace").strip() or "no output"
        raise WorktreeError(f"git {args[0]} failed: {message}")
    return out.decode("utf-8", "replace")


async def _git_ok(*args: str, cwd: str | Path) -> tuple[bool, str]:
    try:
        proc = await asyncio.create_subprocess_exec(
            "git", *args, cwd=str(cwd), env=ENV,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, start_new_session=True,
        )
    except OSError as exc:
        raise WorktreeError(f"git is not available: {exc}") from exc
    try:
        out, _ = await asyncio.wait_for(proc.communicate(), timeout=GIT_TIMEOUT)
    except (TimeoutError, asyncio.CancelledError) as exc:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        await proc.communicate()
        if isinstance(exc, TimeoutError):
            raise WorktreeError(f"git {args[0]} timed out after {GIT_TIMEOUT:g} s") from exc
        raise
    return proc.returncode == 0, out.decode("utf-8", "replace").strip()


async def _run_git(*args: str, cwd: str | Path, timeout: float = GIT_TIMEOUT,
                   input: bytes | None = None) -> tuple[int, str, str, bool, bool]:
    """Run git with bounded streams without raising on a nonzero exit.

    Returns `(exit, stdout, stderr, stdout_clipped, stderr_clipped)`. Spawn errors
    and timeouts still raise `WorktreeError`.
    """
    try:
        proc = await asyncio.create_subprocess_exec(
            "git", *args, cwd=str(cwd), env=ENV,
            stdin=asyncio.subprocess.PIPE if input is not None else asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, start_new_session=True,
        )
    except OSError as exc:
        raise WorktreeError(f"git is not available: {exc}") from exc
    assert proc.stdout is not None and proc.stderr is not None
    chunks: dict[str, list[bytes]] = {"stdout": [], "stderr": []}
    sizes = {"stdout": 0, "stderr": 0}
    clipped = {"stdout": False, "stderr": False}

    class _Clip(Exception):
        pass

    async def read_stream(stream: asyncio.StreamReader, label: str, limit: int) -> None:
        while chunk := await stream.read(65536):
            if sizes[label] + len(chunk) > limit:
                take = max(0, limit - sizes[label])
                if take:
                    chunks[label].append(chunk[:take])
                sizes[label] += len(chunk)
                clipped[label] = True
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    pass
                raise _Clip()
            chunks[label].append(chunk)
            sizes[label] += len(chunk)

    async def write_input() -> None:
        assert proc.stdin is not None and input is not None
        try:
            proc.stdin.write(input)
            await proc.stdin.drain()
        except (BrokenPipeError, ConnectionResetError):
            pass
        finally:
            if not proc.stdin.is_closing():
                proc.stdin.close()

    readers = [asyncio.create_task(read_stream(proc.stdout, "stdout", 16 * 1024 * 1024)),
               asyncio.create_task(read_stream(proc.stderr, "stderr", 64 * 1024))]
    writer = asyncio.create_task(write_input()) if input is not None else None
    try:
        async with asyncio.timeout(timeout):
            await asyncio.gather(*readers, return_exceptions=True)
            if any(clipped.values()):
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    pass
            await proc.wait()
            if writer is not None:
                await writer
    except (TimeoutError, asyncio.CancelledError) as exc:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        for task in [*readers, *([writer] if writer is not None else [])]:
            task.cancel()
        await asyncio.gather(*readers, *([writer] if writer is not None else []), return_exceptions=True)
        await proc.wait()
        if isinstance(exc, TimeoutError):
            raise WorktreeError(f"git {args[0]} timed out after {timeout:g} s") from exc
        raise
    return (proc.returncode if proc.returncode is not None else -1,
            b"".join(chunks["stdout"]).decode("utf-8", "replace"),
            b"".join(chunks["stderr"]).decode("utf-8", "replace"),
            clipped["stdout"], clipped["stderr"])


@dataclass(frozen=True, slots=True)
class Worktree:
    path: Path
    head: str | None = None
    branch: str | None = None
    bare: bool = False
    detached: bool = False
    locked: str | None = None
    prunable: str | None = None
    main: bool = False
    dirty: bool | None = None
    changes: int = 0

    def json(self) -> dict[str, Any]:
        return {
            "path": str(self.path),
            "head": self.head,
            "branch": self.branch,
            "bare": self.bare,
            "detached": self.detached,
            "locked": self.locked,
            "prunable": self.prunable,
            "main": self.main,
            "exists": self.path.exists(),
            "dirty": self.dirty,
            "changes": self.changes,
        }


def _parse_porcelain(text: str) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    current: dict[str, Any] = {}
    for line in text.split("\0") + [""]:
        if not line:
            if current:
                entries.append(current)
                current = {}
            continue
        key, _, value = line.partition(" ")
        current[key] = value
    return entries


async def _raw_entries(directory: str | Path) -> list[dict[str, Any]]:
    try:
        out = await _git("worktree", "list", "--porcelain", "-z", cwd=directory)
    except WorktreeError as exc:
        raise WorktreeError(f"{Path(directory)} is not inside a Git repository ({exc})") from exc
    entries = _parse_porcelain(out)
    if not entries:
        raise WorktreeError(f"{Path(directory)} is not inside a Git repository")
    return entries


async def _status(path: Path) -> tuple[bool | None, int]:
    if not path.is_dir():
        return None, 0
    try:
        out = await _git("-C", str(path), "status", "--porcelain", "--untracked-files=normal", cwd=path)
    except WorktreeError:
        return None, 0
    changes = [line for line in out.splitlines() if line.strip()]
    return bool(changes), len(changes)


def main_root(entries: list[dict[str, Any]]) -> Path:
    """The main checkout: Git lists it first, whatever worktree the query ran in."""
    path = entries[0].get("worktree")
    if not path:
        raise WorktreeError("Git did not report a main worktree")
    return Path(path)


def resolve_target(repo_main: Path, path: str) -> Path:
    """Absolute target path; relative paths resolve against the main checkout."""
    if not isinstance(path, str) or not path.strip():
        raise WorktreeError("path must be a non-empty string")
    candidate = Path(path).expanduser()
    if not candidate.is_absolute():
        candidate = repo_main / candidate
    return candidate.resolve()


async def _entries(directory: str | Path) -> tuple[Path, list[Worktree]]:
    """Git's worktree list without status: paths, branches, heads and main."""
    entries = await _raw_entries(directory)
    main = main_root(entries)
    worktrees: list[Worktree] = []
    for index, item in enumerate(entries):
        path = Path(item["worktree"])
        branch = (item.get("branch") or "").removeprefix("refs/heads/") or None
        worktrees.append(Worktree(
            path=path,
            head=item.get("HEAD"),
            branch=branch,
            bare="bare" in item,
            detached="detached" in item,
            locked=(item.get("locked") or "locked") if "locked" in item else None,
            prunable=(item.get("prunable") or "prunable") if "prunable" in item else None,
            main=index == 0,
        ))
    return main, worktrees


# Status cache: a listing serves each worktree's last known status at once (up to STATUS_MAX_AGE_S old) and
# refreshes it in the background. A worktree never read, invalidated (a watch event or one of Nexus's own Git
# actions) or older than that is waited for at most STATUS_WAIT_S, then served as last known (or null). When a
# refresh then finds a value a caller was not given, the caller's `notify` runs once. Nothing refreshes without
# a listing. Deletion, integration, worktree offers and listings an agent reads (`fresh`) never read this cache.
STATUS_MAX_AGE_S = 60.0
STATUS_REFRESH_S = 2.0
STATUS_WAIT_S = 0.3
STATUS_CONCURRENCY = 4

Status = tuple[bool | None, int]
Notify = tuple[str, Callable[[], None]]  # (scope, callback): one callback per scope and batch of refreshes

_status_cache: dict[str, tuple[float, bool | None, int]] = {}  # read time (-inf once invalidated) and status
_status_inflight: dict[str, asyncio.Task[Status]] = {}
_status_gen: dict[str, int] = {}
_status_served: dict[str, tuple[Status, dict[str, Callable[[], None]]]] = {}  # given out before a refresh ended
_status_changed: dict[str, Callable[[], None]] = {}
_status_loop: asyncio.AbstractEventLoop | None = None
_status_semaphore: asyncio.Semaphore | None = None


def _key(path: Path) -> str:
    return str(path.resolve())


def _reset_for_loop() -> asyncio.Semaphore:
    global _status_loop, _status_semaphore
    loop = asyncio.get_running_loop()
    if _status_loop is not loop:
        _status_loop, _status_semaphore = loop, asyncio.Semaphore(STATUS_CONCURRENCY)
        _status_inflight.clear()
        _status_served.clear()
        _status_changed.clear()
    assert _status_semaphore is not None
    return _status_semaphore


def _status_task(path: Path) -> asyncio.Task[tuple[bool | None, int]]:
    semaphore = _reset_for_loop()
    key = _key(path)
    task = _status_inflight.get(key)
    if task is not None and not task.done():
        return task
    generation = _status_gen.get(key, 0)

    async def run() -> tuple[bool | None, int]:
        async with semaphore:
            result = await _status(path)
        if _status_gen.get(key, 0) == generation:
            _status_cache[key] = (time.monotonic(), result[0], result[1])
            served = _status_served.pop(key, None)
            if served is not None and served[0] != result:
                _status_changed.update(served[1])
        return result

    task = asyncio.create_task(run())
    _status_inflight[key] = task

    def finished(done: asyncio.Task[tuple[bool | None, int]]) -> None:
        if _status_inflight.get(key) is done:
            _status_inflight.pop(key, None)
        if not done.cancelled():
            done.exception()  # consumed here: a background refresh's failure must not warn
        if not _status_inflight:  # one notification for the whole batch
            callbacks = list(_status_changed.values())
            _status_changed.clear()
            for callback in callbacks:
                callback()

    task.add_done_callback(finished)
    return task


def invalidate(*roots: str | Path | None) -> None:
    """Drop cached status at or under each root (all worktrees when no root is given)."""
    prefixes = [str(Path(root).resolve()) for root in roots if root] if roots else []
    def match(key: str) -> bool:
        return not prefixes or any(key == prefix or key.startswith(prefix.rstrip(os.sep) + os.sep)
                                   for prefix in prefixes)

    for key in [key for key in _status_cache if match(key)]:
        _status_cache[key] = (float("-inf"), *_status_cache[key][1:])  # kept: the last known value
        _status_gen[key] = _status_gen.get(key, 0) + 1
    for key in [key for key in _status_inflight if match(key)]:
        _status_inflight.pop(key, None)
        _status_gen[key] = _status_gen.get(key, 0) + 1


def invalidate_event(kind: str, data: Any) -> None:
    """Invalidate from a bus event: file/git watches and Nexus's own worktree changes."""
    if isinstance(data, dict) and data.get("source") == STATUS_SOURCE:
        return  # our own announcement of a refreshed value; invalidating on it would loop
    if kind in ("worktree.created", "worktree.deleted", "worktree.integrated"):
        invalidate()
    elif kind in ("git.changed", "files.changed"):
        roots = [data[key] for key in ("workspace", "worktree")
                 if isinstance(data, dict) and isinstance(data.get(key), str)]
        invalidate(*roots) if roots else invalidate()


async def _cached_statuses(paths: list[Path], notify: Notify | None) -> dict[str, Status]:
    now = time.monotonic()
    out: dict[str, Status] = {}
    waiting: dict[str, asyncio.Task[Status]] = {}

    def serve_last(key: str) -> None:
        entry = _status_cache.get(key)
        out[key] = (entry[1], entry[2]) if entry is not None else (None, 0)
        if notify is not None:
            _status_served.setdefault(key, (out[key], {}))[1][notify[0]] = notify[1]

    for path in paths:
        key = _key(path)
        if not path.is_dir():
            out[key] = (None, 0)
            continue
        entry = _status_cache.get(key)
        age = None if entry is None else now - entry[0]
        if age is not None and age < STATUS_MAX_AGE_S:
            if age >= STATUS_REFRESH_S:
                _status_task(path)
                serve_last(key)
            else:
                out[key] = (entry[1], entry[2])
        else:
            waiting[key] = _status_task(path)
    if waiting:
        await asyncio.wait(set(waiting.values()), timeout=STATUS_WAIT_S)
        for key, task in waiting.items():
            if not task.done():
                serve_last(key)
            else:
                out[key] = (None, 0) if task.cancelled() or task.exception() is not None else task.result()
    return out


async def _fresh_statuses(paths: list[Path]) -> dict[str, Status]:
    """Every status read now, sharing no earlier read; only the concurrency limit is shared."""
    semaphore = _reset_for_loop()

    async def read(path: Path) -> Status:
        async with semaphore:
            return await _status(path)

    results = await asyncio.gather(*(read(path) for path in paths))
    return {_key(path): result for path, result in zip(paths, results, strict=True)}


async def _worktrees(directory: str | Path, notify: Notify | None = None, *,
                     fresh: bool = False) -> tuple[Path, list[Worktree]]:
    main, worktrees = await _entries(directory)
    paths = [item.path for item in worktrees if not item.bare]
    statuses = await (_fresh_statuses(paths) if fresh else _cached_statuses(paths, notify))
    for index, item in enumerate(worktrees):
        if not item.bare:
            dirty, changes = statuses.get(_key(item.path), (None, 0))
            worktrees[index] = replace(item, dirty=dirty, changes=changes)
    return main, worktrees


async def listing(directory: str | Path, notify: Notify | None = None, *, fresh: bool = False) -> dict[str, Any]:
    """Every registered worktree with branch, head and working-tree state."""
    main, worktrees = await _worktrees(directory, notify, fresh=fresh)
    return {
        "repository": str(main),
        "main": str(main),
        "worktrees": [item.json() for item in worktrees],
    }


async def git_state(directory: str | Path) -> dict[str, Any] | None:
    """Repository, worktree and branch for an announcement; None outside Git."""
    try:
        entries = await _raw_entries(directory)
        main = main_root(entries)
        top = Path((await _git("rev-parse", "--show-toplevel", cwd=directory)).removesuffix("\n"))
    except (WorktreeError, OSError):
        return None
    try:
        branch = (await _git("rev-parse", "--abbrev-ref", "HEAD", cwd=directory)).strip()
    except WorktreeError:
        branch = ""  # a repository with no commit yet still has a path
    return {
        "repository": str(main),
        "main": str(main),
        "worktree": str(top),
        "branch": None if branch in ("", "HEAD") else branch,
    }


async def start_offer(directory: str | Path) -> dict[str, Any]:
    """What the new-session worktree switch needs: whether it applies, the base commit and uncommitted changes.

    `available` is false outside Git and in a repository with no commit, where there is nothing to cut a worktree from.
    """
    state = await git_state(directory)
    if state is None:
        return {"available": False}
    try:
        head = (await _git("rev-parse", "--short", "HEAD", cwd=directory)).strip()
    except WorktreeError:
        return {"available": False}
    dirty, changes = await _status(Path(state["worktree"]))
    return {"available": True, "repository": state["repository"], "checkout": state["worktree"],
            "branch": state["branch"], "head": head, "dirty": bool(dirty), "changes": changes}


async def _check_branch(repo_main: Path, branch: str) -> None:
    if branch.startswith("-"):
        raise WorktreeError(f"invalid branch name {branch!r}")
    ok, _ = await _git_ok("check-ref-format", "--branch", branch, cwd=repo_main)
    if not ok:
        raise WorktreeError(f"invalid branch name {branch!r}")


async def _branch_exists(repo_main: Path, branch: str) -> bool:
    ok, _ = await _git_ok("rev-parse", "--verify", "--quiet", f"refs/heads/{branch}", cwd=repo_main)
    return ok


async def _check_base(repo_main: Path, base: str) -> None:
    if base.startswith("-"):
        raise WorktreeError(f"invalid base {base!r}")
    ok, _ = await _git_ok("rev-parse", "--verify", "--quiet", f"{base}^{{commit}}", cwd=repo_main)
    if not ok:
        raise WorktreeError(f"base {base!r} is not a commit or branch in {repo_main}")


async def create(directory: str | Path, path: str, branch: str | None = None,
                 base: str | None = None) -> dict[str, Any]:
    """Create or reuse a worktree; the session directory is not involved."""
    main, worktrees = await _entries(directory)
    target = resolve_target(main, path)
    if branch is not None and (not isinstance(branch, str) or not branch.strip()):
        raise WorktreeError("branch must be a non-empty string when given")
    if base is not None and (not isinstance(base, str) or not base.strip()):
        raise WorktreeError("base must be a non-empty string when given")
    if base and not branch:
        raise WorktreeError("base requires branch: it selects where a new branch starts")

    existing = next((item for item in worktrees if item.path.resolve() == target), None)
    if existing is not None:
        if branch and existing.branch != branch:
            raise WorktreeError(
                f"{target} is already a worktree on branch {existing.branch or '(detached)'}, not {branch!r}")
        if existing.prunable:
            raise WorktreeError(f"{target} is registered but missing or prunable; repair or prune it first")
        return {
            "path": str(existing.path),
            "branch": existing.branch,
            "head": existing.head,
            "repository": str(main),
            "main": str(main),
            "session_directory": None,
            "created": False,
            "reused": True,
        }

    if target.exists() or target.is_symlink():
        raise WorktreeError(
            f"{target} already exists and is not a registered worktree of {main}; refusing to use or replace it")
    if not target.parent.is_dir():
        raise WorktreeError(f"the parent directory of {target} does not exist; create it first")

    if branch:
        await _check_branch(main, branch)
        if base:
            await _check_base(main, base)
        if await _branch_exists(main, branch):
            if base:
                raise WorktreeError(f"branch {branch!r} already exists; base applies only to a new branch")
            args = ("worktree", "add", str(target), branch)
        else:
            args = ("worktree", "add", "-b", branch, str(target), *((base,) if base else ()))
    else:
        args = ("worktree", "add", str(target))
    await _git(*args, cwd=main)
    invalidate()

    _, after = await _worktrees(main)
    created = next((item for item in after if item.path.resolve() == target), None)
    if created is None:
        raise WorktreeError(f"git reported success but {target} is not a registered worktree of {main}")
    return {
        "path": str(created.path),
        "branch": created.branch,
        "head": created.head,
        "repository": str(main),
        "main": str(main),
        "session_directory": None,
        "created": True,
        "reused": False,
    }


async def remove(directory: str | Path, path: str) -> dict[str, Any]:
    """Remove a registered, clean, non-main worktree. Never deletes a branch."""
    main, worktrees = await _entries(directory)
    target = resolve_target(main, path)
    existing = next((item for item in worktrees if item.path.resolve() == target), None)
    if existing is None:
        raise WorktreeError(f"{target} is not a registered worktree of {main}")
    if existing.main:
        raise WorktreeError(f"refusing to delete the main checkout {target}")
    if existing.bare:
        raise WorktreeError(f"refusing to delete bare worktree {target}")
    if existing.locked:
        raise WorktreeError(f"refusing to delete locked worktree {target} ({existing.locked})")
    if existing.prunable:
        raise WorktreeError(f"{target} is already missing or prunable; run `git worktree prune` instead")
    dirty, changes = await _status(existing.path)
    if dirty is None:
        raise WorktreeError(f"refusing to delete worktree {target}: working-tree status is unavailable")
    if dirty:
        raise WorktreeError(
            f"refusing to delete dirty worktree {target} ({changes} uncommitted change(s)); commit, stash or "
            "remove them first")
    await _git("worktree", "remove", str(target), cwd=main)
    invalidate(target)
    return {
        "path": str(existing.path),
        "branch": existing.branch,
        "head": existing.head,
        "repository": str(main),
        "main": str(main),
        "session_directory": None,
    }
