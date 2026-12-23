"""Project file browsing and the editor's save, confined to a workspace root."""
from __future__ import annotations

import asyncio
import contextlib
import ctypes
import errno
import hashlib
import itertools
import mimetypes
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path

from nexus import worktrees

MAX_FILE_BYTES = 1024 * 1024
MAX_PATHS_EXIST = 500


class NotText(ValueError):
    """A file the built-in editor cannot show: binary, not UTF-8, or over the size limit."""

    def __init__(self, message: str, *, mime: str | None = None, size: int | None = None,
                 reason: str = "binary") -> None:
        super().__init__(message)
        self.mime = mime
        self.size = size
        self.reason = reason


class FsError(ValueError):
    """A host-scoped file operation failed with an HTTP status and stable error code."""

    def __init__(self, message: str, *, code: str = "fs_error", status: int = 400) -> None:
        super().__init__(message)
        self.code = code
        self.status = status
MAX_FILE_SEARCH_QUERY = 256
MAX_FILE_SEARCH_LIMIT = 100
MAX_FILE_SEARCH_ENTRIES = 50_000
_GIT_LIST_MAX_BYTES = 16 * 1024 * 1024
_GIT_LIST_TTL = 3.0


async def _git(root: Path, *args: str) -> tuple[bool, str]:
    try:
        process = await asyncio.create_subprocess_exec(
            "git", *args, cwd=root, env=worktrees.ENV,
            stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
        )
        async def collect() -> bytes:
            assert process.stdout is not None
            chunks = []
            size = 0
            while chunk := await process.stdout.read(65536):
                size += len(chunk)
                if size > 32 * 1024 * 1024:
                    process.kill()
                    await process.wait()
                    raise ValueError("Git output exceeds 32 MiB")
                chunks.append(chunk)
            await process.wait()
            return b"".join(chunks)

        try:
            stdout = await asyncio.wait_for(collect(), timeout=10)
        except (TimeoutError, asyncio.CancelledError):
            try:
                process.kill()
            except ProcessLookupError:
                pass
            await process.communicate()
            raise
        return process.returncode == 0, stdout.decode("utf-8", "surrogateescape")
    except (OSError, TimeoutError):
        return False, ""


def _open(root: Path, name: str, *, directory: bool) -> int:
    parts = Path(name).parts
    if Path(name).is_absolute() or any(part in ("..", ".") for part in parts):
        raise ValueError("path must stay within the workspace")
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = -1
    try:
        fd = os.open(root, flags)
        for index, part in enumerate(parts):
            is_dir = index < len(parts) - 1 or directory
            next_fd = os.open(part, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | (os.O_DIRECTORY if is_dir else 0), dir_fd=fd)
            os.close(fd)
            fd = next_fd
        return fd
    except OSError as exc:
        if fd >= 0:
            os.close(fd)
        raise ValueError(str(exc)) from exc


def _directory_entries(fd: int, name: str, statuses: dict[str, str], ignored: str) -> list[dict]:
    """Scan and annotate one directory: stat calls plus a status match per entry, so a thread's work."""
    ignored_paths = set(ignored.split("\0"))
    entries = []
    with os.scandir(fd) as iterator:
        directory_entries = sorted(iterator, key=lambda e: (not e.is_dir(follow_symlinks=False), e.name.casefold()))
    for entry in directory_entries:
        stat = entry.stat(follow_symlinks=False)
        rel = (Path(name) / entry.name).as_posix().removeprefix("./")
        status = statuses.get(rel) or next((code for path, code in statuses.items() if path.startswith(rel + "/")), None)
        entries.append({"name": entry.name, "kind": "symlink" if entry.is_symlink() else "directory" if entry.is_dir(follow_symlinks=False) else "file", "size": stat.st_size, "mtime": stat.st_mtime, "git_status": status, "ignored": rel == ".git" or rel in ignored_paths or rel + "/" in ignored_paths or any(rel.startswith(path.rstrip("/") + "/") for path in ignored_paths if path)})
    return entries


async def list_directory(root: Path, name: str) -> dict:
    fd = _open(root, name, directory=True)
    try:
        is_git, prefix = await _git(root, "rev-parse", "--show-prefix")
        prefix = prefix.removesuffix("\n") if is_git else ""
        _, status = await _git(root, "status", "--porcelain=v1", "-z", "--untracked-files=all")
        _, ignored = await _git(root, "ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory")
        statuses = {}
        records = iter(status.split("\0"))
        for record in records:
            if len(record) < 4:
                continue
            code, path = record[:2].strip(), record[3:].rstrip("/")
            if path.startswith(prefix):
                statuses[path[len(prefix):]] = code
            if "R" in record[:2] or "C" in record[:2]:
                next(records, None)
        entries = await asyncio.to_thread(_directory_entries, fd, name, statuses, ignored)
        return {"path": name, "entries": entries}
    except OSError as exc:
        raise ValueError(str(exc)) from exc
    finally:
        os.close(fd)


def open_with_system(root: Path, name: str) -> str:
    """Hand a workspace file to the operating system's default application; returns its absolute path."""
    fd = _open(root, name, directory=False)
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError("path is not a regular file")
    finally:
        os.close(fd)
    target = str(Path(os.path.realpath(root)) / name)
    try:
        if sys.platform == "win32":
            os.startfile(target)  # type: ignore[attr-defined]
        else:
            command = "open" if sys.platform == "darwin" else "xdg-open"
            subprocess.Popen([command, target], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, start_new_session=True)
    except OSError as exc:
        raise ValueError(f"cannot open with the system: {exc}") from exc
    return target


def reveal_in_file_manager(root: Path, name: str) -> str:
    """Show a workspace file or folder in the system file manager (empty `name` is the root); returns its absolute path."""
    fd = _open(root, name, directory=False) if name else _open(root, "", directory=True)
    try:
        is_dir = stat.S_ISDIR(os.fstat(fd).st_mode)
        if not is_dir and not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError("path is not a file or folder")
    finally:
        os.close(fd)
    target = str(Path(os.path.realpath(root)) / name) if name else str(Path(os.path.realpath(root)))
    if sys.platform == "win32":
        command = ["explorer", target] if not name else ["explorer", f"/select,{target}"]
    elif sys.platform == "darwin":
        command = ["open", target] if not name else ["open", "-R", target]
    else:
        command = ["xdg-open", target if is_dir else str(Path(target).parent)]
    try:
        subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, start_new_session=sys.platform != "win32")
    except OSError as exc:
        raise ValueError(f"cannot open the file manager: {exc}") from exc
    return target


def open_raw(root: Path, name: str) -> tuple[int, int, float]:
    """Open a workspace file for raw streaming without following symlinks; returns fd, size and mtime."""
    fd = _open(root, name, directory=False)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("path is not a regular file")
        return fd, info.st_size, info.st_mtime
    except BaseException:
        os.close(fd)
        raise


def path_exists(root: Path, name: str) -> str:
    """Report whether a confined workspace path is a file, a directory or missing, without following symlinks."""
    try:
        fd = _open(root, name, directory=False)
    except ValueError:
        return "missing"
    try:
        mode = os.fstat(fd).st_mode
    finally:
        os.close(fd)
    if stat.S_ISREG(mode):
        return "file"
    if stat.S_ISDIR(mode):
        return "dir"
    return "missing"


def paths_exist(root: Path, names: list[str]) -> dict[str, str]:
    return {name: path_exists(root, name) for name in names}


def read_file(root: Path, name: str) -> dict:
    fd = _open(root, name, directory=False)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("path is not a regular file")
        mime = mimetypes.guess_type(name)[0]
        with os.fdopen(fd, "rb", closefd=False) as handle:
            data = handle.read(MAX_FILE_BYTES + 1)
        if len(data) > MAX_FILE_BYTES:
            raise NotText(f"file exceeds {MAX_FILE_BYTES} bytes", mime=mime, size=info.st_size, reason="too_large")
        if b"\0" in data:
            raise NotText("file is binary", mime=mime, size=info.st_size)
        try:
            content = data.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise NotText("file is not UTF-8 text", mime=mime, size=info.st_size) from exc
        return {"path": name, "content": content, "revision": "sha256:" + hashlib.sha256(data).hexdigest(), "language": mime}
    except OSError as exc:
        raise ValueError(str(exc)) from exc
    finally:
        os.close(fd)


class StaleFile(Exception):
    """The file is not at the revision the writer read; nothing was written."""

    def __init__(self, message: str, revision: str | None) -> None:
        super().__init__(message)
        self.revision = revision


def write_file(root: Path, name: str, content: str, expected_revision: str) -> dict:
    """Replace a text file only if it is still at `expected_revision` (`"new"` means it must not exist yet).

    Opens every path part without following symlinks, like reads do, writes a temporary file beside the target
    and renames it over, so a reader never sees half a file. Keeps the file's mode. The new revision is returned.
    """
    parts = Path(name).parts
    if not parts:
        raise ValueError("path must name a file")
    data = content.encode("utf-8")
    if len(data) > MAX_FILE_BYTES:
        raise NotText(f"file exceeds {MAX_FILE_BYTES} bytes")
    if b"\0" in data:
        raise ValueError("content must be text")
    if Path(name).is_absolute() or any(part in ("..", ".") for part in parts):
        raise ValueError("path must stay within the workspace")
    parent = _open(root, str(Path(*parts[:-1])) if len(parts) > 1 else "", directory=True)
    leaf = parts[-1]
    tmp = f".{leaf}.nexus-{os.getpid()}.tmp"
    try:
        try:
            fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        except FileNotFoundError:
            current, mode = None, 0o644
        except OSError as exc:
            raise ValueError(str(exc)) from exc
        else:
            try:
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode):
                    raise ValueError("path is not a regular file")
                with os.fdopen(fd, "rb", closefd=False) as handle:
                    old = handle.read(MAX_FILE_BYTES + 1)
                if len(old) > MAX_FILE_BYTES or b"\0" in old:
                    raise ValueError("file is too large or binary to edit here")
                current, mode = "sha256:" + hashlib.sha256(old).hexdigest(), stat.S_IMODE(info.st_mode)
            finally:
                os.close(fd)
        if current != (None if expected_revision == "new" else expected_revision):
            raise StaleFile("the file changed since it was read" if current else "the file does not exist", current)
        out = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=parent)
        try:
            with os.fdopen(out, "wb", closefd=False) as handle:
                handle.write(data)
        finally:
            os.close(out)
        os.replace(tmp, leaf, src_dir_fd=parent, dst_dir_fd=parent)
    except OSError as exc:
        raise ValueError(str(exc)) from exc
    finally:
        try:
            os.unlink(tmp, dir_fd=parent)
        except OSError:
            pass
        os.close(parent)
    return {"path": name, "revision": "sha256:" + hashlib.sha256(data).hexdigest(), "bytes": len(data)}




def count_entries(root: Path, name: str) -> int:
    """Count descendants without following symlinks, within a bounded budget."""
    root_fd = _open(root, name, directory=True)
    pending = [root_fd]
    total = 0
    deadline = time.monotonic() + 3
    try:
        while pending:
            directory = pending.pop()
            try:
                with os.scandir(directory) as entries:
                    for entry in entries:
                        total += 1
                        if total > 50_000 or time.monotonic() > deadline:
                            raise ValueError("folder is too large to count safely")
                        if entry.is_dir(follow_symlinks=False):
                            child = os.open(entry.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
                            pending.append(child)
            finally:
                os.close(directory)
        return total
    except OSError as exc:
        raise ValueError(str(exc)) from exc
    finally:
        for fd in pending:
            os.close(fd)


def _rename_exclusive(src: int, leaf: str, dst: int, target: str) -> None:
    """Rename without replacing a destination, atomically against other writers."""
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == "darwin":
        rename = getattr(libc, "renameatx_np", None)
        flag = 0x00000004  # RENAME_EXCL
    elif sys.platform.startswith("linux"):
        rename = getattr(libc, "renameat2", None)
        flag = 1  # RENAME_NOREPLACE
    else:
        rename = None
        flag = 0
    if rename is None:
        raise ValueError("exclusive rename is not supported on this platform")
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(src, os.fsencode(leaf), dst, os.fsencode(target), flag) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code) if code != errno.EEXIST else "destination already exists")


MAX_DUPLICATE_ENTRIES = 2000
MAX_DUPLICATE_BYTES = 500 * 1024 * 1024


def _system_trash(path: str) -> None:
    from send2trash import send2trash

    send2trash(path)


def _trash_checked(path: str) -> None:
    try:
        _system_trash(path)
    except Exception as exc:
        raise FsError(f"trash is unavailable: {exc}", code="trash_unavailable", status=503) from exc
    if os.path.lexists(path):
        raise FsError("trash is unavailable", code="trash_unavailable", status=503)


def _copy_name(leaf: str, index: int) -> str:
    base, ext = os.path.splitext(leaf)
    return f"{base} copy{ext}" if index == 1 else f"{base} copy {index}{ext}"


def _scan_tree(parent_fd: int, leaf: str) -> None:
    """Check a folder's descendant entry count and file bytes without following symlinks."""
    root = os.open(leaf, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent_fd)
    pending = [root]
    entries = 0
    size = 0
    try:
        while pending:
            directory = pending.pop()
            try:
                with os.scandir(directory) as iterator:
                    for entry in iterator:
                        entries += 1
                        if entries > MAX_DUPLICATE_ENTRIES:
                            raise FsError("folder is too large to duplicate", code="too_large")
                        info = entry.stat(follow_symlinks=False)
                        if stat.S_ISREG(info.st_mode):
                            size += info.st_size
                            if size > MAX_DUPLICATE_BYTES:
                                raise FsError("folder is too large to duplicate", code="too_large")
                        elif stat.S_ISDIR(info.st_mode):
                            child = os.open(entry.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK,
                                            dir_fd=directory)
                            pending.append(child)
                        elif not stat.S_ISLNK(info.st_mode):
                            raise ValueError("path is not a regular file, directory or symlink")
            finally:
                os.close(directory)
    finally:
        for fd in pending:
            os.close(fd)


def _copy_file(src_fd: int, src_name: str, dst_fd: int, dst_name: str, mode: int) -> None:
    source = os.open(src_name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=src_fd)
    try:
        info = os.fstat(source)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("path is not a regular file")
        out = os.open(dst_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, stat.S_IMODE(mode), dir_fd=dst_fd)
        try:
            while chunk := os.read(source, 65536):
                view = memoryview(chunk)
                while view:
                    view = view[os.write(out, view):]
            os.fchmod(out, stat.S_IMODE(mode))
        finally:
            os.close(out)
    finally:
        os.close(source)


def _copy_tree(src_fd: int, dst_fd: int) -> None:
    with os.scandir(src_fd) as iterator:
        names = [entry.name for entry in iterator]
    for name in names:
        info = os.stat(name, dir_fd=src_fd, follow_symlinks=False)
        if stat.S_ISLNK(info.st_mode):
            os.symlink(os.readlink(name, dir_fd=src_fd), name, dir_fd=dst_fd)
        elif stat.S_ISDIR(info.st_mode):
            mode = stat.S_IMODE(info.st_mode)
            os.mkdir(name, mode, dir_fd=dst_fd)
            child_src = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=src_fd)
            try:
                child_dst = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dst_fd)
                try:
                    os.fchmod(child_dst, mode)
                    _copy_tree(child_src, child_dst)
                finally:
                    os.close(child_dst)
            finally:
                os.close(child_src)
        elif stat.S_ISREG(info.st_mode):
            _copy_file(src_fd, name, dst_fd, name, info.st_mode)
        else:
            raise ValueError("path is not a regular file, directory or symlink")


def _duplicate_entry(src_fd: int, leaf: str, dst_fd: int) -> str:
    """Copy one file or folder beside the original under the first free `name copy` name."""
    info = os.stat(leaf, dir_fd=src_fd, follow_symlinks=False)
    is_dir = stat.S_ISDIR(info.st_mode)
    if stat.S_ISLNK(info.st_mode):
        raise ValueError("symlinks cannot be mutated")
    if not is_dir and not stat.S_ISREG(info.st_mode):
        raise ValueError("path is not a regular file or directory")
    if is_dir:
        _scan_tree(src_fd, leaf)
    index = 1
    while True:
        candidate = _copy_name(leaf, index)
        if is_dir:
            try:
                os.mkdir(candidate, stat.S_IMODE(info.st_mode), dir_fd=dst_fd)
            except FileExistsError:
                index += 1
                continue
            try:
                child_src = os.open(leaf, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=src_fd)
                try:
                    child_dst = os.open(candidate, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK,
                                        dir_fd=dst_fd)
                    try:
                        os.fchmod(child_dst, stat.S_IMODE(info.st_mode))
                        _copy_tree(child_src, child_dst)
                    finally:
                        os.close(child_dst)
                finally:
                    os.close(child_src)
            except BaseException:
                shutil.rmtree(candidate, dir_fd=dst_fd)
                raise
            return candidate
        try:
            _copy_file(src_fd, leaf, dst_fd, candidate, info.st_mode)
        except FileExistsError:
            index += 1
            continue
        except BaseException:
            try:
                os.unlink(candidate, dir_fd=dst_fd)
            except OSError:
                pass
            raise
        return candidate


def mutate_path(root: Path, action: str, name: str, destination: str | None = None) -> dict:
    """Mutate an entry beneath a workspace without following symlinks."""
    def parent(path: str) -> tuple[int, str]:
        parts = Path(path).parts
        if not parts or Path(path).is_absolute() or any(p in (".", "..") for p in parts):
            raise ValueError("path must name an entry within the workspace")
        return _open(root, str(Path(*parts[:-1])) if len(parts) > 1 else "", directory=True), parts[-1]

    if action not in {"create_file", "create_dir", "rename", "delete", "duplicate", "trash"}:
        raise ValueError("unknown file action")
    src, leaf = parent(name)
    dst = -1
    new_name: str | None = None
    try:
        if action == "create_file":
            fd = os.open(leaf, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644, dir_fd=src)
            os.close(fd)
        elif action == "create_dir":
            os.mkdir(leaf, dir_fd=src)
        else:
            info = os.stat(leaf, dir_fd=src, follow_symlinks=False)
            if stat.S_ISLNK(info.st_mode):
                raise ValueError("symlinks cannot be mutated")
            if action == "delete":
                if stat.S_ISDIR(info.st_mode):
                    shutil.rmtree(leaf, dir_fd=src)
                elif stat.S_ISREG(info.st_mode):
                    os.unlink(leaf, dir_fd=src)
                else:
                    raise ValueError("path is not a regular file or directory")
            elif action == "trash":
                if not (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)):
                    raise ValueError("path is not a regular file or directory")
                target = str(Path(os.path.realpath(root)).joinpath(*Path(name).parts))
                os.close(src)
                src = -1
                _trash_checked(target)
            elif action == "duplicate":
                if not (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)):
                    raise ValueError("path is not a regular file or directory")
                new_name = _duplicate_entry(src, leaf, src)
            else:
                if not isinstance(destination, str):
                    raise ValueError("rename requires a destination")
                dst, target = parent(destination)
                _rename_exclusive(src, leaf, dst, target)
    except FsError:
        raise
    except OSError as exc:
        raise ValueError(str(exc)) from exc
    finally:
        if src >= 0:
            os.close(src)
        if dst >= 0:
            os.close(dst)
    invalidate_index(root)
    result: dict = {"action": action, "path": name}
    if action == "rename":
        result["to"] = destination
    elif action == "duplicate" and new_name is not None:
        parts = Path(name).parts
        result["to"] = "/".join(parts[:-1] + (new_name,))
    return result


async def git_status(root: Path) -> dict:
    """Return the workspace's Git branch and changed paths."""
    ok, branch = await _git(root, "rev-parse", "--abbrev-ref", "HEAD")
    if not ok:
        ok, branch = await _git(root, "symbolic-ref", "--short", "HEAD")
        if not ok:
            raise ValueError("workspace is not a Git repository")
    _, prefix = await _git(root, "rev-parse", "--show-prefix")
    prefix = prefix.removesuffix("\n")
    _, upstream = await _git(root, "rev-list", "--left-right", "--count", "HEAD...@{upstream}")
    counts = upstream.split()
    ahead, behind = (int(counts[0]), int(counts[1])) if len(counts) == 2 else (0, 0)
    _, raw = await _git(root, "status", "--porcelain=v1", "-z", "--untracked-files=all")
    records = iter(raw.split("\0"))
    changes = []
    for record in records:
        if len(record) < 4:
            continue
        code, path = record[:2], record[3:]
        old_path = next(records, None) if "R" in code or "C" in code else None
        if not path.startswith(prefix):
            continue
        changes.append({"path": path[len(prefix):], "staged": code[0] not in (" ", "?"),
                        "unstaged": code[1] != " ", "status": code, "old_path": old_path})
    stats: dict[str, tuple[int, int]] = {}
    for args in (("diff", "--no-ext-diff", "--no-textconv", "--numstat", "-z"), ("diff", "--no-ext-diff", "--no-textconv", "--cached", "--numstat", "-z")):
        _, output = await _git(root, *args)
        entries = iter(output.split("\0"))
        for entry in entries:
            fields = entry.split("\t", 2)
            if len(fields) != 3:
                continue
            added, removed, path = fields
            if not path:  # A rename's old and new paths follow separately.
                next(entries, None)
                path = next(entries, "")
            if not path.startswith(prefix):
                continue
            path = path[len(prefix):]
            old_added, old_removed = stats.get(path, (0, 0))
            stats[path] = (old_added + int(added) if added.isdigit() else old_added,
                           old_removed + int(removed) if removed.isdigit() else old_removed)
    for change in changes:
        change["added"], change["removed"] = stats.get(change["path"], (0, 0))
    return {"branch": branch.removesuffix("\n"), "ahead": ahead, "behind": behind, "changes": changes}


async def git_diff(root: Path, path: str) -> dict:
    if not path or Path(path).is_absolute() or ".." in Path(path).parts:
        raise ValueError("path must be relative to the workspace")
    ok, unstaged = await _git(root, "--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "--", path)
    if not ok:
        raise ValueError("workspace is not a Git repository")
    _, staged = await _git(root, "--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "--cached", "--", path)
    def clip(text: str) -> tuple[str, bool]:
        encoded = text.encode("utf-8", "surrogateescape")
        if len(encoded) <= MAX_FILE_BYTES:
            return text, False
        return encoded[:MAX_FILE_BYTES].decode("utf-8", "replace"), True

    staged, staged_clipped = clip(staged)
    unstaged, unstaged_clipped = clip(unstaged)
    return {"path": path, "staged": staged, "unstaged": unstaged,
            "staged_clipped": staged_clipped, "unstaged_clipped": unstaged_clipped}


def _requested_path(path: str) -> tuple[str, str]:
    """Check a host-scoped path: absolute after expanding a leading `~` or `~/`. Returns requested, resolved."""
    if not isinstance(path, str) or not path:
        raise FsError("path is required", code="invalid_path")
    if "\x00" in path:
        raise FsError("path contains a NUL byte", code="invalid_path")
    requested = path
    if path == "~" or path.startswith("~/"):
        path = os.path.expanduser(path)
    if not os.path.isabs(path):
        raise FsError("path must be absolute", code="path_not_absolute")
    return requested, os.path.realpath(path)


def _kind(mode: int) -> str:
    if stat.S_ISREG(mode):
        return "file"
    if stat.S_ISDIR(mode):
        return "directory"
    if stat.S_ISFIFO(mode):
        return "fifo"
    if stat.S_ISSOCK(mode):
        return "socket"
    if stat.S_ISCHR(mode) or stat.S_ISBLK(mode):
        return "device"
    return "other"


def _open_any(resolved: str, *, directory: bool = False) -> int:
    flags = os.O_RDONLY | os.O_NONBLOCK | (os.O_DIRECTORY if directory else 0)
    try:
        return os.open(resolved, flags)
    except FileNotFoundError as exc:
        raise FsError("path does not exist", code="not_found", status=404) from exc
    except NotADirectoryError as exc:
        raise FsError("path is not a directory", code="not_directory") from exc
    except PermissionError as exc:
        raise FsError("permission denied", code="permission_denied", status=403) from exc
    except OSError as exc:
        if exc.errno in (errno.ENXIO, errno.ENODEV, errno.EOPNOTSUPP):
            raise FsError("path is not a regular file", code="not_regular_file") from exc
        raise FsError(str(exc), code="unreadable") from exc


def _read_fd(fd: int, limit: int) -> bytes:
    chunks = []
    remaining = limit
    while remaining > 0:
        chunk = os.read(fd, min(65536, remaining))
        if not chunk:
            break
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


def _is_utf8_text(data: bytes) -> bool:
    if b"\0" in data:
        return False
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return True


def stat_any(path: str) -> dict:
    """Stat any absolute path after following symlinks; opens first so FIFOs never block."""
    requested, resolved = _requested_path(path)
    fd = _open_any(resolved)
    try:
        info = os.fstat(fd)
        mode = info.st_mode
        kind = _kind(mode)
        mime = mimetypes.guess_type(resolved)[0]
        too_large = False
        editable = False
        if kind == "file":
            too_large = info.st_size > MAX_FILE_BYTES
            if not too_large:
                data = _read_fd(fd, MAX_FILE_BYTES + 1)
                too_large = len(data) > MAX_FILE_BYTES
                editable = not too_large and _is_utf8_text(data)
        return {"path": resolved, "requested": requested, "kind": kind, "size": info.st_size,
                "mtime": info.st_mtime, "mime": mime, "editable": editable, "too_large": too_large}
    finally:
        os.close(fd)


def list_any(path: str) -> dict:
    """List one directory level at any absolute path, with the same entry fields as a project listing."""
    requested, resolved = _requested_path(path)
    fd = _open_any(resolved, directory=True)
    try:
        entries = []
        with os.scandir(fd) as iterator:
            items = sorted(iterator, key=lambda entry: (not entry.is_dir(follow_symlinks=False), entry.name.casefold()))
        for entry in items:
            info = entry.stat(follow_symlinks=False)
            if entry.is_symlink():
                kind = "symlink"
            elif entry.is_dir(follow_symlinks=False):
                kind = "directory"
            elif entry.is_file(follow_symlinks=False):
                kind = "file"
            else:
                kind = "other"
            entries.append({"name": entry.name, "kind": kind, "size": info.st_size, "mtime": info.st_mtime,
                            "git_status": None, "ignored": entry.name == ".git"})
        return {"path": resolved, "requested": requested, "entries": entries}
    except OSError as exc:
        raise FsError(str(exc), code="unreadable") from exc
    finally:
        os.close(fd)


def read_any(path: str) -> dict:
    """Read UTF-8 text at any absolute path; binary or oversized files raise NotText with the same facts."""
    requested, resolved = _requested_path(path)
    fd = _open_any(resolved)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise FsError("path is not a regular file", code="not_regular_file")
        mime = mimetypes.guess_type(resolved)[0]
        data = _read_fd(fd, MAX_FILE_BYTES + 1)
        if len(data) > MAX_FILE_BYTES:
            raise NotText(f"file exceeds {MAX_FILE_BYTES} bytes", mime=mime, size=info.st_size, reason="too_large")
        if b"\0" in data:
            raise NotText("file is binary", mime=mime, size=info.st_size)
        try:
            content = data.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise NotText("file is not UTF-8 text", mime=mime, size=info.st_size) from exc
        return {"path": resolved, "requested": requested, "content": content,
                "revision": "sha256:" + hashlib.sha256(data).hexdigest(), "language": mime}
    finally:
        os.close(fd)


def write_any(path: str, content: str, expected_revision: str) -> dict:
    """Replace the resolved target of any absolute path atomically, keeping a symlink a symlink."""
    requested, resolved = _requested_path(path)
    if not isinstance(content, str) or not isinstance(expected_revision, str) or not expected_revision:
        raise FsError("content and revision are required", code="invalid_request")
    data = content.encode("utf-8")
    if len(data) > MAX_FILE_BYTES:
        raise FsError(f"file exceeds {MAX_FILE_BYTES} bytes", code="too_large")
    if b"\0" in data:
        raise FsError("content must be text", code="invalid_content")
    target = Path(resolved)
    leaf = target.name
    if not leaf:
        raise FsError("path must name a file", code="invalid_path")
    try:
        parent = os.open(str(target.parent), os.O_RDONLY | os.O_DIRECTORY | os.O_NONBLOCK)
    except FileNotFoundError as exc:
        raise FsError("parent directory does not exist", code="not_found", status=404) from exc
    except OSError as exc:
        raise FsError(str(exc), code="unwritable") from exc
    tmp = f".{leaf}.nexus-{os.getpid()}.tmp"
    try:
        try:
            fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        except FileNotFoundError:
            current, mode = None, 0o644
        except OSError as exc:
            raise FsError(str(exc), code="not_regular_file") from exc
        else:
            try:
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode):
                    raise FsError("path is not a regular file", code="not_regular_file")
                old = _read_fd(fd, MAX_FILE_BYTES + 1)
                if len(old) > MAX_FILE_BYTES or b"\0" in old:
                    raise FsError("file is too large or binary to edit here", code="not_text")
                current, mode = "sha256:" + hashlib.sha256(old).hexdigest(), stat.S_IMODE(info.st_mode)
            finally:
                os.close(fd)
        if current != (None if expected_revision == "new" else expected_revision):
            raise StaleFile("the file changed since it was read" if current else "the file does not exist", current)
        try:
            out = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=parent)
        except OSError as exc:
            raise FsError(str(exc), code="unwritable") from exc
        try:
            with os.fdopen(out, "wb", closefd=False) as handle:
                handle.write(data)
        finally:
            os.close(out)
        os.replace(tmp, leaf, src_dir_fd=parent, dst_dir_fd=parent)
    except OSError as exc:
        raise FsError(str(exc), code="unwritable") from exc
    finally:
        try:
            os.unlink(tmp, dir_fd=parent)
        except OSError:
            pass
        os.close(parent)
    return {"path": resolved, "requested": requested,
            "revision": "sha256:" + hashlib.sha256(data).hexdigest(), "bytes": len(data)}


def open_any_raw(path: str) -> tuple[int, int, float, str, str]:
    """Open a regular file at any absolute path for raw streaming; returns fd, size, mtime, resolved, requested."""
    requested, resolved = _requested_path(path)
    fd = _open_any(resolved)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise FsError("path is not a regular file", code="not_regular_file")
        return fd, info.st_size, info.st_mtime, resolved, requested
    except BaseException:
        os.close(fd)
        raise


def system_open_any(path: str, action: str) -> tuple[str, str]:
    """Open a path with the system app or reveal it in the file manager; returns resolved and requested."""
    requested, resolved = _requested_path(path)
    fd = _open_any(resolved)
    try:
        info = os.fstat(fd)
        is_file, is_dir = stat.S_ISREG(info.st_mode), stat.S_ISDIR(info.st_mode)
        if action == "open" and not is_file:
            raise FsError("path is not a regular file", code="not_regular_file")
        if action == "reveal" and not (is_file or is_dir):
            raise FsError("path is not a file or folder", code="not_regular_file")
    finally:
        os.close(fd)
    try:
        if action == "open":
            if sys.platform == "win32":
                os.startfile(resolved)  # type: ignore[attr-defined]
            else:
                command = "open" if sys.platform == "darwin" else "xdg-open"
                subprocess.Popen([command, resolved], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL, start_new_session=True)
        elif sys.platform == "win32":
            command = ["explorer", resolved] if is_dir else ["explorer", f"/select,{resolved}"]
            subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, start_new_session=False)
        elif sys.platform == "darwin":
            command = ["open", resolved] if is_dir else ["open", "-R", resolved]
            subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, start_new_session=True)
        else:
            command = ["xdg-open", resolved if is_dir else str(Path(resolved).parent)]
            subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, start_new_session=True)
    except OSError as exc:
        raise FsError(f"cannot open with the system: {exc}", code="open_failed") from exc
    return resolved, requested


def _absolute_requested(path: str, field: str = "path") -> str:
    if not isinstance(path, str) or not path:
        raise FsError(f"{field} is required", code="invalid_path")
    if "\x00" in path:
        raise FsError(f"{field} contains a NUL byte", code="invalid_path")
    expanded = os.path.expanduser(path) if path == "~" or path.startswith("~/") else path
    if not os.path.isabs(expanded):
        raise FsError(f"{field} must be absolute", code="path_not_absolute")
    return expanded


def _entry_path(path: str, field: str = "path") -> tuple[Path, bool]:
    """An entry path with its parent resolved but a final symlink left in place."""
    expanded = _absolute_requested(path, field)
    stripped = expanded.rstrip(os.sep) or os.sep
    parent_raw, leaf = os.path.split(stripped)
    if leaf in ("", ".", ".."):
        target = Path(os.path.realpath(expanded))
        return target, target.parent == target
    return Path(os.path.realpath(parent_raw or os.sep)) / leaf, False


def _is_protected(target: Path, roots: list[Path]) -> bool:
    try:
        if target.is_symlink():
            return False
    except OSError:
        pass
    if target.parent == target or os.path.ismount(target):
        return True
    try:
        info = os.stat(target, follow_symlinks=False)
    except OSError:
        return False  # nothing there, so nothing to protect
    # Compare the folders themselves, not their names: macOS ignores letter case and Unicode form, so
    # `/USERS/ME` is the home folder although the paths differ.
    identity = (info.st_dev, info.st_ino)
    for base in (Path(os.path.expanduser("~")), *roots):
        base = Path(os.path.realpath(base))
        for folder in (base, *base.parents):
            with contextlib.suppress(OSError):
                held = os.stat(folder)
                if (held.st_dev, held.st_ino) == identity:
                    return True
    return False


def _host_os_error(exc: OSError) -> FsError:
    if isinstance(exc, FileNotFoundError):
        return FsError("path does not exist", code="not_found", status=404)
    if isinstance(exc, FileExistsError):
        return FsError("destination already exists", code="already_exists")
    if isinstance(exc, PermissionError):
        return FsError("permission denied", code="permission_denied", status=403)
    if exc.errno == errno.EXDEV:
        return FsError("cannot move across filesystems", code="cross_device")
    return FsError(str(exc), code="fs_error")


def _open_parent(target: Path) -> int:
    try:
        return os.open(str(target.parent), os.O_RDONLY | os.O_DIRECTORY | os.O_NONBLOCK)
    except FileNotFoundError as exc:
        raise FsError("parent directory does not exist", code="not_found", status=404) from exc
    except PermissionError as exc:
        raise FsError("permission denied", code="permission_denied", status=403) from exc
    except OSError as exc:
        raise FsError(str(exc), code="unreadable") from exc


def mutate_any(action: str, path: str, destination: str | None = None, *,
               protected: list[Path] | tuple[Path, ...] = ()) -> dict:
    """Mutate an absolute host path; rename and trash act on a final symlink itself."""
    if action not in {"create_file", "create_dir", "rename", "duplicate", "trash"}:
        raise FsError("unknown file action", code="unknown_action")
    try:
        if action in ("create_file", "create_dir"):
            target, is_root = _entry_path(path)
            if is_root or not target.name:
                raise FsError("path must name an entry", code="invalid_path")
            parent = _open_parent(target)
            try:
                if action == "create_file":
                    fd = os.open(target.name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644, dir_fd=parent)
                    os.close(fd)
                else:
                    os.mkdir(target.name, dir_fd=parent)
            finally:
                os.close(parent)
            return {"action": action, "path": str(target), "to": None}
        if action == "duplicate":
            _, resolved = _requested_path(path)
            target = Path(resolved)
            if target.parent == target:
                raise FsError("cannot duplicate a filesystem root", code="fs_error")
            parent = _open_parent(target)
            try:
                new_name = _duplicate_entry(parent, target.name, parent)
            finally:
                os.close(parent)
            return {"action": action, "path": str(target), "to": str(target.parent / new_name)}
        target, is_root = _entry_path(path)
        if is_root or _is_protected(target, list(protected)):
            raise FsError("path is protected", code="protected_path", status=403)
        if action == "trash":
            parent = _open_parent(target)
            try:
                os.stat(target.name, dir_fd=parent, follow_symlinks=False)
            finally:
                os.close(parent)
            _trash_checked(str(target))
            return {"action": action, "path": str(target), "to": None}
        if not isinstance(destination, str):
            raise FsError("rename requires a destination", code="invalid_path")
        dest, dest_is_root = _entry_path(destination, "to")
        if dest_is_root or not dest.name or _is_protected(dest, list(protected)):
            raise FsError("destination is protected", code="protected_path", status=403)
        src_parent = _open_parent(target)
        dst_parent = -1
        try:
            os.stat(target.name, dir_fd=src_parent, follow_symlinks=False)
            dst_parent = _open_parent(dest)
            _rename_exclusive(src_parent, target.name, dst_parent, dest.name)
        finally:
            os.close(src_parent)
            if dst_parent >= 0:
                os.close(dst_parent)
        return {"action": action, "path": str(target), "to": str(dest)}
    except FsError:
        raise
    except OSError as exc:
        raise _host_os_error(exc) from exc
    except ValueError as exc:
        raise FsError(str(exc), code="fs_error") from exc


class _Index:
    """The visible entries under one root, in the order `search_files` ranks them.

    Rows are ``(path, casefolded path, casefolded basename, depth, is_dir)``, pre-sorted by the rank's
    tie-break (depth, directories first, path), so a query is a few filtered passes plus a scored fuzzy pass.
    """

    __slots__ = ("built", "dirty", "everything", "only_files")

    def __init__(self, entries: list[tuple[str, bool]], built: float) -> None:
        rows = sorted(
            (relative.count("/"), 0 if is_dir else 1, relative + "/" if is_dir else relative, relative, is_dir)
            for relative, is_dir in entries
        )
        self.everything = [
            (path, path.casefold(), path.rstrip("/").rsplit("/", 1)[-1].casefold() or path.casefold(), depth, is_dir)
            for depth, _, path, _, is_dir in rows
        ]
        self.only_files = [row for row in self.everything if not row[4]]
        self.built = built
        self.dirty = False


_indexes: dict[str, _Index] = {}
_building: dict[str, asyncio.Task[_Index]] = {}
_MAX_INDEXES = 8


def invalidate_index(root: Path | str | None = None) -> None:
    """Mark the cached search index for ``root`` (or every root) stale; the next search rebuilds it first."""
    if root is None:
        for index in _indexes.values():
            index.dirty = True
        return
    try:
        key = str(Path(root).resolve())
    except OSError:
        key = str(root)
    if index := _indexes.get(key):
        index.dirty = True


def _walk_visible(workspace: Path, visible: tuple[frozenset[str], frozenset[str]] | None) -> list[tuple[str, bool]]:
    """The bounded walk behind the index: `(relative path, is_dir)` for every visible entry, in walk order.

    Symlinks are never listed or entered, so every entry reached from the resolved ``workspace`` stays inside it
    and needs no per-entry ``resolve()``.
    """
    found: list[tuple[str, bool]] = []
    visited = 0
    stack: list[tuple[str, str]] = [(str(workspace), "")]
    while stack and visited < MAX_FILE_SEARCH_ENTRIES:
        current, prefix = stack.pop()
        try:
            with os.scandir(current) as iterator:
                entries = sorted(
                    itertools.islice(iterator, MAX_FILE_SEARCH_ENTRIES - visited),
                    key=lambda entry: entry.name,
                )
        except (OSError, RuntimeError, ValueError):
            continue
        directories: list[tuple[str, str]] = []
        for entry in entries:
            visited += 1
            if visited > MAX_FILE_SEARCH_ENTRIES:
                break
            name = entry.name
            if name.startswith("."):
                continue
            try:
                if entry.is_symlink():
                    continue
                relative = prefix + name
                if any(ord(char) < 32 or ord(char) == 127 for char in relative):
                    continue
                relative.encode("utf-8", errors="strict")
                is_directory = entry.is_dir(follow_symlinks=False)
                is_file = not is_directory and entry.is_file(follow_symlinks=False)
            except (OSError, RuntimeError, ValueError):
                continue
            if visible is not None and relative not in (visible[1] if is_directory else visible[0]):
                continue
            if is_directory:
                directories.append((entry.path, relative + "/"))
                found.append((relative, True))
            elif is_file:
                found.append((relative, False))
        stack.extend(reversed(directories))
    return found


async def _build_index(workspace: Path) -> _Index:
    visible = await _git_visible(workspace)
    entries = await asyncio.to_thread(_walk_visible, workspace, visible)
    return await asyncio.to_thread(_Index, entries, time.monotonic())


async def _index_for(workspace: Path) -> _Index:
    """The root's index: awaited when missing or invalidated; past the TTL the old one is served while a refresh runs."""
    key = str(workspace)
    index = _indexes.get(key)
    task = _building.get(key)
    if index is not None and not index.dirty:
        if time.monotonic() - index.built >= _GIT_LIST_TTL and task is None:
            _start_build(key, workspace)
        return index
    if task is None:
        task = _start_build(key, workspace)
    return await asyncio.shield(task)


def _start_build(key: str, workspace: Path) -> asyncio.Task[_Index]:
    task = asyncio.get_running_loop().create_task(_build_index(workspace))

    def done(finished: asyncio.Task[_Index]) -> None:
        _building.pop(key, None)
        if finished.cancelled() or finished.exception() is not None:
            return
        if len(_indexes) >= _MAX_INDEXES and key not in _indexes:
            _indexes.pop(min(_indexes, key=lambda name: _indexes[name].built))
        _indexes[key] = finished.result()

    _building[key] = task
    task.add_done_callback(done)
    return task


_WORD_SEPARATORS = frozenset("/._- ")


def _fuzzy_score(full: str, needle: str) -> int | None:
    """Score a subsequence match: word-boundary starts and contiguous runs earn bonuses; None if no match."""
    position, previous, score = 0, -2, 0
    for char in needle:
        index = full.find(char, position)
        if index < 0:
            return None
        if index == 0 or full[index - 1] in _WORD_SEPARATORS:
            score += 4
        if index == previous + 1:
            score += 3
        position = index + 1
        previous = index
    return score


def _score(path: str, needle: str) -> tuple[int, int] | None:
    """The (tier, score) a path earns for a casefolded query: exact, prefix, name, path, then fuzzy."""
    full = path.casefold()
    bare = full.rstrip("/")
    name = bare.rsplit("/", 1)[-1]
    if not needle or name == needle:
        return 0, 0
    if name.startswith(needle):
        return 1, 0
    if needle in name:
        return 2, 0
    if needle in full:
        return 3, 0
    score = _fuzzy_score(full, needle)
    return None if score is None else (4, score)


def _rank(path: str, needle: str) -> tuple[int, int, int, int, str]:
    """Sort key for a path against a casefolded query; non-matches sort after every match."""
    matched = _score(path, needle)
    tier, score = matched if matched is not None else (5, 0)
    bare = path.rstrip("/")
    return tier, -score, bare.count("/"), 0 if path.endswith("/") else 1, path


def _query_index(index: _Index, query: str, limit: int, include_directories: bool) -> list[str]:
    rows = index.everything if include_directories else index.only_files
    needle = query.casefold()
    if not needle:
        return [row[0] for row in itertools.islice(rows, limit)]
    out: list[str] = []
    passes = (
        lambda row: row[2] == needle,
        lambda row: row[2].startswith(needle) and row[2] != needle,
        lambda row: needle in row[2] and not row[2].startswith(needle),
        lambda row: needle in row[1] and needle not in row[2],
    )
    for matches in passes:
        remaining = limit - len(out)
        if remaining <= 0:
            return out
        out += [row[0] for row in itertools.islice((row for row in rows if matches(row)), remaining)]
    remaining = limit - len(out)
    if remaining > 0:
        # Short queries score directly; long ones prefilter with anchored possessive segments that scan each
        # path once left to right, so repeated query characters never backtrack.
        pattern = (
            re.compile("".join(f"[^{re.escape(char)}]*+{re.escape(char)}" for char in needle))
            if len(needle) > 8 else None
        )
        found = []
        append = found.append
        for path, full, _, depth, is_dir in rows:
            if needle in full or (pattern is not None and not pattern.match(full)):
                continue
            score = _fuzzy_score(full, needle)
            if score is not None:
                append((-score, depth, 0 if is_dir else 1, path))
        found.sort()
        out += [path for _, _, _, path in found[:remaining]]
    return out


async def search_files(
    root: Path,
    query: str,
    limit: int = 30,
    *,
    include_directories: bool = False,
) -> list[str]:
    """Bounded, visible POSIX paths under ``root`` ranked against ``query``.

    Matching and ranking are: exact basename, basename prefix, basename substring, path substring, then a
    fuzzy subsequence with word-boundary and contiguity bonuses; ties order by depth, directories first, then
    path. The walk never opens files. It skips hidden entries, all symlinks and anything that resolves outside
    ``root``; in a Git work tree it also keeps only paths Git would not ignore. With ``include_directories``
    matching visible directories are returned too, with a trailing ``/``. The walk result is kept per root as
    an in-memory index (see ``_Index``), refreshed after ``_GIT_LIST_TTL`` seconds or when ``invalidate_index``
    is called; queries run off the event loop.
    """
    if not isinstance(query, str) or len(query) > MAX_FILE_SEARCH_QUERY:
        raise ValueError("file search query must be a string of at most 256 characters")
    if (
        "\x00" in query
        or query.startswith(("/", "\\"))
        or "\\" in query
        or any(part == ".." for part in query.split("/"))
    ):
        raise ValueError("file search query must be workspace-relative")
    if isinstance(limit, bool) or not isinstance(limit, int) or limit < 0:
        raise ValueError("file search limit must be a non-negative integer")
    limit = min(limit, MAX_FILE_SEARCH_LIMIT)
    if limit == 0:
        return []

    index = await _index_for(root.resolve())
    return await asyncio.to_thread(_query_index, index, query, limit, include_directories)


async def _git_visible(root: Path) -> tuple[frozenset[str], frozenset[str]] | None:
    """Files Git would not ignore, plus their parent directories, relative to ``root``.

    ``None`` means "not a Git work tree, or Git failed": the search falls back to the
    plain walk. Called once per index build, not per query.
    """
    try:
        ok, output = await _git(
            root, "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "."
        )
    except ValueError:  # output over the _git limit
        return None
    if not ok or len(output.encode("utf-8", "surrogateescape")) > _GIT_LIST_MAX_BYTES:
        return None
    names = frozenset(name for name in output.split("\0") if name)
    return await asyncio.to_thread(_with_parents, names)


def _with_parents(names: frozenset[str]) -> tuple[frozenset[str], frozenset[str]]:
    directories: set[str] = set()
    for name in names:
        parent = name.rpartition("/")[0]
        while parent and parent not in directories:
            directories.add(parent)
            parent = parent.rpartition("/")[0]
    return names, frozenset(directories)
