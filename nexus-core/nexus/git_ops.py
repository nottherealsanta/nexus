"""Git worktree reads and index mutations for the desktop control plane.

Callers serialize mutations with the daemon's worktree lock. Every operation
revalidates the target against Git's registered worktrees while holding it.
"""
from __future__ import annotations

import asyncio
import hashlib
import os
import re
import shlex
import stat
import time
from collections import deque
from pathlib import Path, PurePosixPath
from typing import Any

from nexus import files, worktrees

FILE_LIMIT = 1024 * 1024
DIFF_LIMIT = 1024 * 1024
OUTPUT_LIMIT = 64 * 1024
GIT_LOG_LIMIT = 100
UNMERGED = frozenset({"DD", "AU", "UD", "UA", "DU", "AA", "UU"})
_URL_CREDENTIALS = re.compile(r"([A-Za-z][A-Za-z0-9+.-]*://)[^/\s@]+@")


class GitError(worktrees.WorktreeError):
    """A Git refusal with a machine-readable code and HTTP status."""

    def __init__(self, message: str, *, code: str | None = None, status_code: int = 400) -> None:
        super().__init__(message)
        self.code = code
        self.status_code = status_code


_GIT_LOG: dict[str, deque[dict[str, Any]]] = {}


def _redact(text: str) -> str:
    return _URL_CREDENTIALS.sub(r"\1", text)


def _command_name(args: tuple[str, ...]) -> str:
    for arg in args:
        if not arg.startswith("-"):
            return arg
    return args[0] if args else "git"


def _log_for(root: Path) -> deque[dict[str, Any]]:
    return _GIT_LOG.setdefault(str(Path(root).resolve()), deque(maxlen=GIT_LOG_LIMIT))


def _record(root: Path, action: str, args: tuple[str, ...], exit_code: int, stdout: str, stderr: str,
            clipped_out: bool, clipped_err: bool, duration_ms: float) -> None:
    output = stdout
    if stderr:
        if output and not output.endswith("\n"):
            output += "\n"
        output += stderr
    output = _redact(output)
    raw = output.encode("utf-8", "replace")
    clipped = clipped_out or clipped_err
    if len(raw) > OUTPUT_LIMIT:
        output = raw[:OUTPUT_LIMIT].decode("utf-8", "replace")
        clipped = True
    _log_for(root).append({
        "time": time.time(),
        "action": action,
        "command": _redact("git " + shlex.join(args)),
        "exit": exit_code,
        "duration_ms": round(duration_ms, 3),
        "output": output,
        "clipped": clipped,
    })


async def _run_action(root: Path, action: str, *args: str, timeout: float = 120.0,
                      input: bytes | None = None) -> str:
    started = time.perf_counter()
    try:
        exit_code, stdout, stderr, clipped_out, clipped_err = await worktrees._run_git(
            *args, cwd=root, timeout=timeout, input=input)
    except worktrees.WorktreeError as exc:
        _record(root, action, args, -1, "", str(exc), False, False,
                (time.perf_counter() - started) * 1000)
        raise
    _record(root, action, args, exit_code, stdout, stderr, clipped_out, clipped_err,
            (time.perf_counter() - started) * 1000)
    if exit_code != 0:
        message = stderr.strip() or stdout.strip() or "no output"
        if clipped_out or clipped_err:
            message = "output exceeded the capture limit"
        raise worktrees.WorktreeError(f"git {_command_name(args)} failed: {message}")
    return stdout


async def registered(project: str | Path, target: str | Path) -> Path:
    """Resolve a registered non-bare checkout belonging to the project's repository."""
    entries = await worktrees._raw_entries(project)
    candidate = Path(target).expanduser().resolve()
    for entry in entries:
        if Path(entry["worktree"]).resolve() == candidate and "bare" not in entry:
            if not candidate.is_dir():
                break
            return candidate
    raise worktrees.WorktreeError("worktree is not a registered checkout of this project")


async def default_worktree(project: str | Path) -> Path:
    """Resolve a project subdirectory to its registered enclosing checkout."""
    directory = Path(project).resolve()
    entries = await worktrees._raw_entries(directory)
    matches = [Path(item["worktree"]).resolve() for item in entries if "bare" not in item
               and directory.is_relative_to(Path(item["worktree"]).resolve())]
    if not matches:
        raise worktrees.WorktreeError("project is not inside a registered checkout")
    return max(matches, key=lambda path: len(path.parts))


def _path(value: str) -> str:
    if not isinstance(value, str) or not value or "\0" in value or "\\" in value:
        raise worktrees.WorktreeError("path must be a non-empty relative Git path")
    path = PurePosixPath(value)
    if path.is_absolute() or any(part in ("..", ".git") for part in path.parts) or value in (".", ".."):
        raise worktrees.WorktreeError("path must be inside the worktree and outside .git")
    return value


async def _operation(root: Path) -> str | None:
    git_dir = Path((await worktrees._git("--no-optional-locks", "rev-parse", "--absolute-git-dir",
                                         cwd=root)).strip())
    if (git_dir / "rebase-merge").exists() or (git_dir / "rebase-apply").exists():
        return "rebase"
    if (git_dir / "MERGE_HEAD").exists():
        return "merge"
    if (git_dir / "CHERRY_PICK_HEAD").exists():
        return "cherry-pick"
    if (git_dir / "REVERT_HEAD").exists():
        return "revert"
    if (git_dir / "BISECT_LOG").exists():
        return "bisect"
    return None


async def _unmerged(root: Path) -> bool:
    return bool(await worktrees._git("--no-optional-locks", "--literal-pathspecs", "diff",
                                     "--name-only", "--diff-filter=U", "-z", cwd=root))


async def _ensure_normal(root: Path) -> None:
    operation = await _operation(root)
    if operation == "rebase":
        raise worktrees.WorktreeError("rebase in progress; finish or abort it in a terminal before changing the index")
    if operation is not None:
        raise worktrees.WorktreeError("Git operation in progress; finish or abort it before changing the index")
    if await _unmerged(root):
        raise worktrees.WorktreeError("unmerged files must be resolved before changing the index")


async def status(project: str | Path, target: str | Path) -> dict[str, Any]:
    """Return NUL-safe Git status for a registered worktree."""
    root = await registered(project, target)
    raw = await worktrees._git("--no-optional-locks", "status", "--porcelain=v1", "-z", "--branch",
                               "--untracked-files=all", cwd=root)
    records = iter(raw.split("\0"))
    header = next(records, "")
    changes = []
    conflicts = []
    for record in records:
        if len(record) < 4:
            continue
        code, path = record[:2], record[3:]
        old = next(records, None) if "R" in code or "C" in code else None
        changes.append({"path": path, "status": code, "old_path": old,
                        "staged": code[0] not in (" ", "?"), "unstaged": code[1] != " "})
        if code in UNMERGED:
            conflicts.append({"path": path, "code": code})
    stats: dict[str, dict[str, list[int]]] = {"staged": {}, "unstaged": {}}
    for label, args in (("unstaged", ("diff", "--no-ext-diff", "--no-textconv", "--numstat", "-z")),
                        ("staged", ("diff", "--cached", "--no-ext-diff", "--no-textconv", "--numstat", "-z"))):
        entries = iter((await worktrees._git("--no-optional-locks", *args, cwd=root)).split("\0"))
        for entry in entries:
            fields = entry.split("\t", 2)
            if len(fields) != 3:
                continue
            added, removed, path = fields
            if not path:  # A rename's old and new paths follow separately.
                next(entries, None)
                path = next(entries, "")
            total = stats[label].setdefault(path, [0, 0])
            total[0] += int(added) if added.isdigit() else 0
            total[1] += int(removed) if removed.isdigit() else 0
    for change in changes:
        staged = stats["staged"].get(change["path"], (0, 0))
        unstaged = stats["unstaged"].get(change["path"], (0, 0))
        change["staged_added"], change["staged_removed"] = staged
        change["unstaged_added"], change["unstaged_removed"] = unstaged
        change["added"], change["removed"] = staged[0] + unstaged[0], staged[1] + unstaged[1]
    refs = await worktrees._git("--no-optional-locks", "for-each-ref",
                                "--format=%(refname)%00%(upstream:short)%00%(upstream)%00%(HEAD)",
                                "refs/heads", "refs/remotes", cwd=root)
    branches = []
    current_upstream = None
    for line in refs.splitlines():
        parts = line.split("\0")
        if len(parts) != 4 or parts[0].endswith("/HEAD"):
            continue
        ref, upstream, upstream_full, current = parts
        local = ref.startswith("refs/heads/")
        name = ref.removeprefix("refs/heads/" if local else "refs/remotes/")
        row = {"name": name, "local": local, "current": current == "*", "upstream": upstream or None}
        branches.append(row)
        if row["current"] and local:
            current_upstream = upstream_full or None
    current_branch = next((row for row in branches if row["current"]), None)
    remotes = (await worktrees._git("--no-optional-locks", "remote", cwd=root)).splitlines()
    proposal = None
    if current_branch and current_branch["upstream"] is None and len(remotes) == 1:
        proposal = {"remote": remotes[0], "branch": current_branch["name"]}

    ok, branch_text = await worktrees._git_ok("--no-optional-locks", "symbolic-ref", "--quiet", "--short",
                                              "HEAD", cwd=root)
    branch = branch_text if ok and branch_text else None
    ok, sha_text = await worktrees._git_ok("--no-optional-locks", "rev-parse", "--verify", "--quiet",
                                           "--end-of-options", "HEAD^{commit}", cwd=root)
    sha = sha_text.splitlines()[0] if ok and sha_text else None
    head = {"branch": branch, "sha": sha, "detached": branch is None}
    upstream = current_branch["upstream"] if current_branch else None
    ahead = behind = None
    if current_upstream:
        ok, counts = await worktrees._git_ok("--no-optional-locks", "rev-list", "--left-right", "--count",
                                             "--end-of-options", f"HEAD...{current_upstream}", cwd=root)
        if ok:
            fields = counts.split()
            if len(fields) == 2 and all(field.isdigit() for field in fields):
                ahead, behind = int(fields[0]), int(fields[1])
    operation = await _operation(root)
    stash_lines = (await worktrees._git("--no-optional-locks", "stash", "list", "--format=%H", cwd=root)).splitlines()
    return {"worktree": str(root), "branch": header.removeprefix("## "), "changes": changes[:10000],
            "changes_omitted": max(0, len(changes) - 10000), "branches": branches[:10000],
            "branches_omitted": max(0, len(branches) - 10000), "push_upstream": proposal,
            "head": head, "upstream": upstream, "ahead": ahead, "behind": behind,
            "operation": operation, "conflicts": conflicts, "stash_count": len(stash_lines)}


async def index(project: str | Path, target: str | Path, action: str, paths: list[str]) -> dict[str, Any]:
    """Stage or unstage explicit literal paths. The caller holds the worktree lock."""
    root = await registered(project, target)
    if action not in ("stage", "unstage") or not isinstance(paths, list) or not paths or len(paths) > 1000:
        raise worktrees.WorktreeError("stage or unstage requires 1 to 1000 paths")
    names = [_path(path) for path in paths]
    await _ensure_normal(root)
    # Literal pathspecs prevent names containing wildcard or magic syntax expanding.
    if action == "stage":
        await _run_action(root, "stage", "--literal-pathspecs", "add", "--", *names)
    else:
        await _run_action(root, "unstage", "--literal-pathspecs", "reset", "-q", "--", *names)
    return await status(project, root)


async def _push_args(project: str | Path, root: Path, value: str) -> tuple[str, ...]:
    current = await status(project, root)
    proposal = current["push_upstream"]
    if proposal is not None:
        if value != proposal["remote"]:
            raise worktrees.WorktreeError("push requires explicit confirmation of the proposed upstream remote")
        return ("push", "--set-upstream", proposal["remote"], "HEAD")
    if value:
        raise worktrees.WorktreeError("upstream proposal is no longer available")
    if not any(row["current"] and row["upstream"] for row in current["branches"]):
        raise worktrees.WorktreeError("no unambiguous upstream is configured or can be proposed")
    return ("push",)


def _branch_name(value: Any) -> str:
    if not isinstance(value, str) or not value or value.startswith("-") or "\n" in value or "@{" in value:
        raise worktrees.WorktreeError("a branch name is required")
    return value


def _ref(value: Any) -> str:
    """A ref that is HEAD, :index, a branch, tag or commit: never an option or rev-path magic."""
    if not isinstance(value, str) or not value or len(value) > 256:
        raise worktrees.WorktreeError("ref must be HEAD, :index, a branch, tag or commit")
    if value == ":index":
        return value
    if value.startswith(("-", ":")) or any(ch.isspace() or ord(ch) < 32 for ch in value):
        raise worktrees.WorktreeError("ref must be HEAD, :index, a branch, tag or commit")
    return value


async def _resolve_ref(root: Path, value: Any, *, allow_index: bool = False) -> tuple[str, str]:
    ref = _ref(value)
    if ref == ":index":
        if not allow_index:
            raise worktrees.WorktreeError("ref must be HEAD, a branch, tag or commit")
        ok, head = await worktrees._git_ok("--no-optional-locks", "rev-parse", "--verify", "--end-of-options",
                                           "HEAD^{commit}", cwd=root)
        return ":index", (head.strip().splitlines()[0] if ok and head.strip() else "")
    ok, resolved = await worktrees._git_ok("--no-optional-locks", "rev-parse", "--verify",
                                           "--end-of-options", f"{ref}^{{commit}}", cwd=root)
    if not ok or not resolved.strip():
        raise worktrees.WorktreeError(f"unknown ref: {ref}")
    return ref, resolved.strip().splitlines()[0]


def _hex_sha(value: Any) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{7,64}", value):
        raise worktrees.WorktreeError("sha must be a hexadecimal commit id")
    return value.lower()


async def _stash_entries(root: Path) -> list[dict[str, Any]]:
    raw = await worktrees._git("--no-optional-locks", "stash", "list",
                               "--format=%H%x1f%ct%x1f%s%x1f%gd", cwd=root)
    entries = []
    for line in raw.splitlines():
        if not line:
            continue
        parts = line.split("\x1f")
        if len(parts) != 4:
            continue
        sha, timestamp, subject, selector = parts
        match = re.fullmatch(r"stash@\{(\d+)\}", selector)
        if not match:
            continue
        branch = None
        message = subject
        for prefix in ("WIP on ", "On "):
            if subject.startswith(prefix):
                rest = subject[len(prefix):]
                name, sep, tail = rest.partition(": ")
                if sep:
                    branch = name
                    message = tail
                break
        entries.append({"index": int(match.group(1)), "sha": sha, "message": message,
                        "time": int(timestamp), "branch": branch})
    return entries


async def resolve(project: str | Path, target: str | Path, path: Any, keep: Any) -> dict[str, Any]:
    """Stage the chosen resolution for one conflicted literal path."""
    root = await registered(project, target)
    name = _path(path)
    if keep not in ("working", "ours", "theirs", "delete"):
        raise worktrees.WorktreeError("keep must be working, ours, theirs or delete")
    stages_raw = await worktrees._git("--no-optional-locks", "--literal-pathspecs", "ls-files", "-u", "-z",
                                      "--", name, cwd=root)
    stages: set[int] = set()
    for entry in stages_raw.split("\0"):
        if not entry:
            continue
        meta, _, entry_path = entry.partition("\t")
        fields = meta.split()
        if entry_path == name and len(fields) == 3 and fields[2].isdigit():
            stages.add(int(fields[2]))
    if not stages:
        raise worktrees.WorktreeError("path is not conflicted")
    if keep == "working":
        try:
            fd = files._open(root, name, directory=False)
        except ValueError:
            fd = None
        if fd is not None:
            try:
                with os.fdopen(fd, "rb", closefd=False) as handle:
                    data = handle.read()
            finally:
                os.close(fd)
            if re.search(rb"^(?:<{7}|={7}|>{7})(?: |\r?$)", data, re.MULTILINE):
                raise GitError("conflict markers remain", code="markers_left", status_code=409)
        output = await _run_action(root, "resolve", "--literal-pathspecs", "add", "-A", "--", name)
    elif keep == "delete":
        output = await _run_action(root, "resolve", "--literal-pathspecs", "rm", "-f", "-q", "--", name)
    else:
        stage = 2 if keep == "ours" else 3
        if stage in stages:
            flag = "--ours" if keep == "ours" else "--theirs"
            output = await _run_action(root, "resolve", "--literal-pathspecs", "checkout", flag, "--", name)
            output += await _run_action(root, "resolve", "--literal-pathspecs", "add", "--", name)
        else:
            output = await _run_action(root, "resolve", "--literal-pathspecs", "rm", "-f", "-q", "--", name)
    return {"output": output, "status": await status(project, root)}


async def _checkout_remote(root: Path, branch: Any) -> tuple[str, ...]:
    if not isinstance(branch, str) or not branch or branch.startswith("-") or any(
            ch.isspace() or ord(ch) < 32 for ch in branch) or "@{" in branch or "\0" in branch:
        raise worktrees.WorktreeError("a remote branch name is required")
    ok, _ = await worktrees._git_ok("--no-optional-locks", "show-ref", "--verify", "--quiet",
                                    f"refs/remotes/{branch}", cwd=root)
    remote_ref = None
    if ok:
        remote_ref = branch
    elif "/" not in branch:
        listing = await worktrees._git("--no-optional-locks", "for-each-ref", "--format=%(refname:short)",
                                       "refs/remotes", cwd=root)
        matches = [name for name in listing.splitlines() if name.endswith("/" + branch)]
        if len(matches) == 1:
            remote_ref = matches[0]
        elif len(matches) > 1:
            raise worktrees.WorktreeError("remote branch name is ambiguous")
    if remote_ref is None:
        raise worktrees.WorktreeError(f"unknown remote branch: {branch}")
    local = remote_ref.split("/", 1)[1] if "/" in remote_ref else remote_ref
    if not local:
        raise worktrees.WorktreeError("a remote branch name is required")
    ok, _ = await worktrees._git_ok("--no-optional-locks", "check-ref-format", "--branch", local, cwd=root)
    if not ok:
        raise worktrees.WorktreeError("invalid local branch name")
    exists, _ = await worktrees._git_ok("--no-optional-locks", "show-ref", "--verify", "--quiet",
                                        f"refs/heads/{local}", cwd=root)
    if exists:
        raise worktrees.WorktreeError(f"local branch already exists: {local}")
    return ("switch", "--track", "-c", local, f"refs/remotes/{remote_ref}")


async def action(project: str | Path, target: str | Path, operation: str, *, value: str = "",
                 fields: dict[str, Any] | None = None) -> dict[str, Any]:
    """Perform a fixed Git action after caller-held locking and live-session confirmation.

    This primitive is deliberately not routed: callers must provide durable mutation
    handling and reject stale live-session confirmations before invoking it.
    """
    root = await registered(project, target)
    fields = fields if isinstance(fields, dict) else {}
    if not isinstance(value, str) or "\0" in value:
        raise worktrees.WorktreeError("invalid Git action value")
    if operation == "resolve":
        return await resolve(project, root, fields.get("path"), fields.get("keep"))
    if operation == "commit":
        amend = fields.get("amend", False)
        signoff = fields.get("signoff", False)
        if not isinstance(amend, bool) or not isinstance(signoff, bool):
            raise worktrees.WorktreeError("amend and signoff must be booleans")
        progress = await _operation(root)
        if progress in ("rebase", "cherry-pick", "revert", "bisect"):
            raise worktrees.WorktreeError(
                f"{progress} in progress; finish or abort it in a terminal before committing")
        if await _unmerged(root):
            raise worktrees.WorktreeError("unmerged files must be resolved before committing")
        if amend and not value.strip():
            args = ("commit", "--amend", "--no-edit")
        else:
            if not value.strip() or len(value.encode()) > 65536:
                raise worktrees.WorktreeError("commit message must contain 1 to 65536 bytes")
            args = ("commit", "-m", value)
        if amend and value.strip():
            args = ("commit", "--amend", "-m", value)
        if signoff:
            args = (*args, "--signoff")
        output = await _run_action(root, "commit", *args)
        return {"output": output, "status": await status(project, root)}

    await _ensure_normal(root)
    if operation == "fetch":
        output = await _run_action(root, "fetch", "fetch", timeout=300.0)
    elif operation == "pull":
        output = await _run_action(root, "pull", "pull", "--ff-only", timeout=300.0)
    elif operation == "push":
        args = await _push_args(project, root, value)
        output = await _run_action(root, "push", *args, timeout=300.0)
    elif operation == "sync":
        try:
            pulled = await _run_action(root, "sync", "pull", "--ff-only", timeout=300.0)
        except worktrees.WorktreeError as exc:
            raise worktrees.WorktreeError(f"sync pull failed: {exc}") from exc
        try:
            args = await _push_args(project, root, value)
            pushed = await _run_action(root, "sync", *args, timeout=300.0)
        except worktrees.WorktreeError as exc:
            raise worktrees.WorktreeError(f"sync push failed: {exc}") from exc
        return {"output": pulled + pushed, "status": await status(project, root)}
    elif operation in ("switch", "branch_create", "branch_delete", "branch_delete_force", "create"):
        name = _branch_name(value)
        ok, _ = await worktrees._git_ok("--no-optional-locks", "check-ref-format", "--branch", name, cwd=root)
        if not ok:
            raise worktrees.WorktreeError("a branch name is required")
        if operation == "switch":
            args = ("switch", name)
        elif operation in ("branch_create", "create"):
            base = fields.get("from")
            if base is not None and base != "":
                _, base_sha = await _resolve_ref(root, base)
                args = ("branch", name, base_sha)
            else:
                args = ("branch", name)
        else:
            args = ("branch", "-D" if operation == "branch_delete_force" else "-d", name)
        output = await _run_action(root, operation, *args)
    elif operation == "stage_all":
        output = await _run_action(root, "stage_all", "add", "-A")
    elif operation == "unstage_all":
        output = await _run_action(root, "unstage_all", "reset", "-q")
    elif operation == "stash_push":
        message = fields.get("message")
        include_untracked = fields.get("include_untracked", False)
        if not isinstance(include_untracked, bool):
            raise worktrees.WorktreeError("include_untracked must be a boolean")
        if message is not None and (not isinstance(message, str) or "\0" in message
                                    or len(message.encode()) > 65536):
            raise worktrees.WorktreeError("stash message must be at most 65536 bytes")
        args = ["stash", "push"]
        if include_untracked:
            args.append("-u")
        if message:
            args += ["-m", message]
        output = await _run_action(root, "stash_push", *args)
    elif operation in ("stash_apply", "stash_pop", "stash_drop"):
        sha = _hex_sha(fields.get("sha"))
        entries = await _stash_entries(root)
        entry = next((item for item in entries if item["sha"] == sha), None)
        if entry is None:
            raise GitError("stash entry is gone", code="stale_stash", status_code=409)
        if operation == "stash_apply":
            args = ("stash", "apply", sha)
        else:
            selector = f"stash@{{{entry['index']}}}"
            args = ("stash", "pop" if operation == "stash_pop" else "drop", selector)
        output = await _run_action(root, operation, *args)
    elif operation == "checkout_remote":
        branch = fields.get("branch", value)
        args = await _checkout_remote(root, branch)
        output = await _run_action(root, "checkout_remote", *args)
    else:
        raise worktrees.WorktreeError("unknown Git action")
    return {"output": output, "status": await status(project, root)}


async def discard(project: str | Path, target: str | Path, paths: list[str]) -> dict[str, Any]:
    """Discard explicit working-tree changes; the caller holds the lock and confirms."""
    root = await registered(project, target)
    if not isinstance(paths, list) or not paths or len(paths) > 1000:
        raise worktrees.WorktreeError("discard requires 1 to 1000 paths")
    names = [_path(path) for path in paths]
    await _ensure_normal(root)
    changed = {item["path"]: item for item in (await status(project, root))["changes"]}
    if any(name not in changed or not changed[name]["unstaged"] for name in names):
        raise worktrees.WorktreeError("discard requires current unstaged or untracked paths")
    tracked = [name for name in names if changed[name]["status"] != "??"]
    untracked = [name for name in names if changed[name]["status"] == "??"]
    opened: list[tuple[int, str]] = []
    try:
        # Validate every untracked path before changing tracked files, and keep
        # parent descriptors open so a parent symlink cannot redirect deletion.
        for name in untracked:
            path = PurePosixPath(name)
            parent = files._open(root, str(path.parent) if str(path.parent) != "." else "", directory=True)
            opened.append((parent, path.name))
            info = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
            if not stat.S_ISREG(info.st_mode):
                raise worktrees.WorktreeError("only regular untracked files can be discarded")
        if tracked:
            await _run_action(root, "discard", "--literal-pathspecs", "restore", "--worktree", "--", *tracked)
        for parent, leaf in opened:
            info = os.stat(leaf, dir_fd=parent, follow_symlinks=False)
            if not stat.S_ISREG(info.st_mode):
                raise worktrees.WorktreeError("only regular untracked files can be discarded")
            os.unlink(leaf, dir_fd=parent)
    except OSError as exc:
        raise worktrees.WorktreeError(str(exc)) from exc
    finally:
        for parent, _ in opened:
            os.close(parent)
    return await status(project, root)


async def _diff_command(root: Path, args: tuple[str, ...], limit: int | None) -> tuple[str, bool, str]:
    """Stream one git diff: hash every byte, keep at most `limit` bytes of text."""
    try:
        proc = await asyncio.create_subprocess_exec(
            "git", *args, cwd=root, env=worktrees.ENV, stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, start_new_session=True)
    except OSError as exc:
        raise worktrees.WorktreeError(f"git is not available: {exc}") from exc
    assert proc.stdout is not None and proc.stderr is not None
    hasher = hashlib.sha256()
    chunks: list[bytes] = []
    size = 0
    clipped = False
    stderr_chunks: list[bytes] = []

    async def drain_stderr() -> None:
        while chunk := await proc.stderr.read(65536):
            if sum(len(item) for item in stderr_chunks) < 65536:
                stderr_chunks.append(chunk)

    async def read_stdout() -> None:
        nonlocal size, clipped
        while chunk := await proc.stdout.read(65536):
            hasher.update(chunk)
            if limit is None:
                chunks.append(chunk)
            elif size < limit:
                chunks.append(chunk[:limit - size])
            size += len(chunk)
            if limit is not None and size > limit:
                clipped = True

    try:
        async with asyncio.timeout(120.0):
            await asyncio.gather(read_stdout(), drain_stderr())
            await proc.wait()
    except TimeoutError as exc:
        proc.kill()
        await proc.wait()
        raise worktrees.WorktreeError("git diff timed out after 120 s") from exc
    if proc.returncode not in (0, 1 if "--no-index" in args else 0):
        message = b"".join(stderr_chunks).decode("utf-8", "replace").strip() or "no output"
        raise worktrees.WorktreeError(f"git diff failed: {message}")
    # The whole diff (no limit) becomes a patch, so its bytes must survive decoding: a Latin-1 file would
    # otherwise be written back with replacement characters. Line numbers are the same either way.
    errors = "surrogateescape" if limit is None else "replace"
    return b"".join(chunks).decode("utf-8", errors), clipped, "sha256:" + hasher.hexdigest()


async def _diff_args(root: Path, name: str, cached: bool, *extra: str) -> tuple[str, ...]:
    return ("--literal-pathspecs", "--no-optional-locks", "diff", "--no-ext-diff", "--no-textconv",
            *extra, *(["--cached"] if cached else []), "--", name)


async def _untracked_args() -> tuple[str, ...]:
    return ("--literal-pathspecs", "--no-optional-locks", "diff", "--no-index", "--no-ext-diff", "--no-textconv")


async def read_diff_section(root: Path, name: str, cached: bool, *, limit: int | None = DIFF_LIMIT,
                            untracked_ok: bool = True) -> tuple[str, bool, str]:
    """Read one diff section for a literal path, with its full-text hash."""
    args = await _diff_args(root, name, cached)
    text, clipped, digest = await _diff_command(root, args, limit)
    if untracked_ok and not cached and not text:
        ok, _ = await worktrees._git_ok("--no-optional-locks", "--literal-pathspecs", "ls-files",
                                        "--error-unmatch", "--", name, cwd=root)
        if not ok:
            text, clipped, digest = await _diff_command(
                root, (*await _untracked_args(), "--", "/dev/null", name), limit)
    return text, clipped, digest


async def diff(project: str | Path, target: str | Path, path: str) -> dict[str, Any]:
    """Bounded staged and unstaged diffs for one literal worktree path."""
    root = await registered(project, target)
    name = _path(path)
    unstaged, unstaged_clipped, unstaged_id = await read_diff_section(root, name, False)
    staged, staged_clipped, staged_id = await read_diff_section(root, name, True)
    return {"path": name, "staged": staged, "unstaged": unstaged,
            "staged_clipped": staged_clipped, "unstaged_clipped": unstaged_clipped,
            "staged_id": staged_id, "unstaged_id": unstaged_id}


async def _cat_blob(root: Path, spec: str, limit: int) -> bytes | None:
    try:
        proc = await asyncio.create_subprocess_exec(
            "git", "cat-file", "blob", spec, cwd=root, env=worktrees.ENV,
            stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL, start_new_session=True)
    except OSError as exc:
        raise worktrees.WorktreeError(f"git is not available: {exc}") from exc
    assert proc.stdout is not None
    chunks: list[bytes] = []
    size = 0
    try:
        while chunk := await proc.stdout.read(65536):
            size += len(chunk)
            if size > limit:
                proc.kill()
                await proc.wait()
                return None
            chunks.append(chunk)
        await proc.wait()
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()
    return b"".join(chunks) if proc.returncode == 0 else None


async def file(project: str | Path, target: str | Path, path: str, ref: str = "HEAD") -> dict[str, Any]:
    """One file's text at HEAD, :index, or a branch, tag or commit: bounded and read-only."""
    root = await registered(project, target)
    name = _path(path)
    ref = _ref(ref)
    if ref == ":index":
        ok, head = await worktrees._git_ok("--no-optional-locks", "rev-parse", "--verify", "--end-of-options",
                                           "HEAD^{commit}", cwd=root)
        commit = head.strip() or None if ok else None
        spec = f":0:{name}"
    else:
        ok, resolved = await worktrees._git_ok("--no-optional-locks", "rev-parse", "--verify",
                                               "--end-of-options", f"{ref}^{{commit}}", cwd=root)
        if not ok or not resolved.strip():
            raise worktrees.WorktreeError(f"unknown ref: {ref}")
        commit = resolved.strip().splitlines()[0]
        spec = f"{commit}:{name}"
    ok, size_text = await worktrees._git_ok("--no-optional-locks", "cat-file", "-s", spec, cwd=root)
    if not ok:
        return {"path": name, "ref": ref, "commit": commit, "exists": False, "text": None, "size": None, "reason": "not_found"}
    size = int(size_text.strip())
    base = {"path": name, "ref": ref, "commit": commit, "exists": True, "size": size}
    if size > FILE_LIMIT:
        return {**base, "text": None, "reason": "too_large"}
    data = await _cat_blob(root, spec, FILE_LIMIT)
    if data is None:
        return {**base, "text": None, "reason": "unreadable"}
    if b"\0" in data:
        return {**base, "text": None, "reason": "binary"}
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return {**base, "text": None, "reason": "binary"}
    return {**base, "text": text, "reason": None}


async def output(project: str | Path, target: str | Path) -> dict[str, Any]:
    """The last 100 Git commands run by user action for this worktree."""
    root = await registered(project, target)
    return {"entries": list(_log_for(root))}
