"""Host-scoped file routes for the trusted local client, plus recent files."""
from __future__ import annotations

import asyncio
import mimetypes
import os
from collections.abc import AsyncIterator, Awaitable, Callable
from email.utils import formatdate
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlsplit

from starlette.requests import Request
from starlette.responses import JSONResponse, Response, StreamingResponse
from starlette.routing import Route

from . import files, paths, recent_files
from .runtime import Conflict, Runtime
from .terminal_api import _default_port, _loopback, _loopback_authority, _loopback_origin, _proxied

LOCAL_ONLY = "local_only"
_LOCAL_ERROR = "this file route only works from the machine Core runs on"


def _local(request: Request, url: str) -> bool:
    """Trusted local client: loopback peer, no proxy headers, and a loopback same-origin Origin when sent."""
    peer = request.client
    if peer is None or not _loopback(peer.host) or _proxied(request.headers):
        return False
    origin = request.headers.get("origin")
    if origin is None:
        return True
    parsed = urlsplit(url)
    scheme = parsed.scheme or "http"
    try:
        port = parsed.port if parsed.port is not None else _default_port(scheme)
    except ValueError:
        port = _default_port(scheme)
    hostname = _loopback_authority(request.headers.get("host"), scheme, port)
    return hostname is not None and _loopback_origin(origin, scheme, port, hostname)


def _forbidden() -> JSONResponse:
    return JSONResponse({"error": _LOCAL_ERROR, "code": LOCAL_ONLY}, status_code=403)


def _fs_error(exc: files.FsError) -> JSONResponse:
    return JSONResponse({"error": str(exc), "code": exc.code}, status_code=exc.status)


def _not_text(exc: files.NotText) -> JSONResponse:
    return JSONResponse({"error": str(exc), "code": "not_text", "mime": exc.mime,
                         "size": exc.size, "reason": exc.reason}, status_code=415)


def _main_checkout(checkout: Path) -> Path:
    """The main working tree of the repository a checkout belongs to, reading `.git` without Git."""
    dotgit = checkout / ".git"
    if not dotgit.is_file():
        return checkout
    try:
        line = dotgit.read_text(encoding="utf-8", errors="replace").splitlines()[0].strip()
    except (OSError, IndexError):
        return checkout
    if not line.startswith("gitdir:"):
        return checkout
    gitdir = Path(line.removeprefix("gitdir:").strip())
    if not gitdir.is_absolute():
        gitdir = checkout / gitdir
    try:
        common = Path((gitdir / "commondir").read_text(encoding="utf-8").strip())
    except OSError:
        return checkout
    if not common.is_absolute():
        common = gitdir / common
    common = common.resolve()
    return common.parent if common.name == ".git" else common


def _checkouts_above(path: Path) -> list[tuple[Path, Path]]:
    """Every Git checkout ancestor of `path`, nearest first, as `(checkout root, main checkout)`."""
    found: list[tuple[Path, Path]] = []
    current = path if path.is_dir() else path.parent
    while True:
        if (current / ".git").exists():
            found.append((current, _main_checkout(current)))
        parent = current.parent
        if parent == current:
            return found
        current = parent


def _resolve_project(roots: list[tuple[str, Path]], target: Path) -> dict[str, Any] | None:
    """Deepest registered project root or checkout worktree containing `target`, without subprocesses."""
    chains = _checkouts_above(target)
    candidates: list[tuple[int, Path, str]] = []
    for project_id, root in roots:
        if target.is_relative_to(root):
            candidates.append((len(root.parts), root, project_id))
        project_chain = _checkouts_above(root)
        if not project_chain:
            continue
        project_main = project_chain[0][1]
        for checkout, main in chains:
            if main == project_main:
                candidates.append((len(checkout.parts), checkout, project_id))
    if not candidates:
        return None
    _, root, project_id = max(candidates, key=lambda item: item[0])
    return {"project_id": project_id, "directory": str(root),
            "path": target.relative_to(root).as_posix()}


async def _project_for(runtime: Runtime, resolved: str) -> dict[str, Any] | None:
    """The deepest known project root or worktree containing `resolved`, or None."""
    target = Path(resolved)
    projects = await runtime.read(lambda: runtime.store.projects())
    roots = await asyncio.to_thread(lambda: [(project.id, Path(project.path).resolve()) for project in projects])
    return await asyncio.to_thread(_resolve_project, roots, target)


async def _publish_mutation(runtime: Runtime, action: str, done: dict[str, Any]) -> None:
    source = await _project_for(runtime, done["path"])
    destination = await _project_for(runtime, done["to"]) if done.get("to") else None
    if source is not None:
        files.invalidate_index(source["directory"])
        event: dict[str, Any] = {"project_id": source["project_id"], "workspace": source["directory"],
                                 "action": action, "path": source["path"], "source": "user"}
        if (destination is not None and destination["project_id"] == source["project_id"]
                and destination["directory"] == source["directory"] and action in ("rename", "duplicate")):
            event["to"] = destination["path"]
        runtime.bus.publish("files.changed", event)
    if destination is not None and (source is None or destination["project_id"] != source["project_id"]
                                    or destination["directory"] != source["directory"]):
        files.invalidate_index(destination["directory"])
        runtime.bus.publish("files.changed", {
            "project_id": destination["project_id"], "workspace": destination["directory"],
            "action": action, "path": destination["path"], "source": "user",
        })


def _raw_response(request: Request, fd: int, size: int, mtime: float, resolved: str) -> Response:
    media_type = mimetypes.guess_type(resolved)[0] or "application/octet-stream"
    filename = Path(resolved).name
    header_name = filename.replace("\\", "\\\\").replace('"', '\\"')
    try:
        disposition = f'inline; filename="{header_name}"'
        disposition.encode("latin-1")
    except UnicodeEncodeError:
        disposition = f"inline; filename*=utf-8''{quote(filename)}"
    headers = {
        "content-disposition": disposition,
        "x-content-type-options": "nosniff",
        "content-security-policy": "sandbox",
        "cache-control": "no-cache",
        "accept-ranges": "bytes",
        "etag": f'"{size:x}-{int(mtime * 1_000_000):x}"',
        "last-modified": formatdate(mtime, usegmt=True),
    }
    start, end = 0, size - 1
    status = 200
    range_header = request.headers.get("range", "")
    if range_header:
        spec = range_header.removeprefix("bytes=").strip()
        start_text, sep, end_text = spec.partition("-")
        try:
            if "," in spec or not sep or not spec:
                raise ValueError
            if not start_text:
                start = max(0, size - int(end_text))
                end = size - 1
            else:
                start = int(start_text)
                end = int(end_text) if end_text else size - 1
        except ValueError:
            start = end = -1
        if start < 0 or end < start or start >= size:
            os.close(fd)
            return Response(status_code=416, headers={"content-range": f"bytes */{size}",
                                                      "accept-ranges": "bytes"})
        end = min(end, size - 1)
        status = 206
        headers["content-range"] = f"bytes {start}-{end}/{size}"
    length = max(0, end - start + 1) if size else 0
    headers["content-length"] = str(length)
    os.lseek(fd, start, os.SEEK_SET)

    async def body() -> AsyncIterator[bytes]:
        remaining = length
        try:
            while remaining > 0:
                chunk = await asyncio.to_thread(os.read, fd, min(65536, remaining))
                if not chunk:
                    break
                remaining -= len(chunk)
                yield chunk
        finally:
            os.close(fd)

    return StreamingResponse(body(), status_code=status, headers=headers, media_type=media_type)


def routes(runtime: Runtime, wrap: Callable[[Callable[..., Awaitable[Response]]], Any], *,
           body: Callable[[Request], Awaitable[dict[str, Any]]], url: str) -> list[Route]:
    async def fs_stat(request: Request) -> Response:
        if not _local(request, url):
            return _forbidden()
        path = request.query_params.get("path", "")
        try:
            data = await asyncio.to_thread(files.stat_any, path)
        except files.FsError as exc:
            return _fs_error(exc)
        data["project"] = await _project_for(runtime, data["path"])
        return JSONResponse(data)

    async def fs_list(request: Request) -> Response:
        if not _local(request, url):
            return _forbidden()
        path = request.query_params.get("path", "")
        try:
            data = await asyncio.to_thread(files.list_any, path)
        except files.FsError as exc:
            return _fs_error(exc)
        return JSONResponse(data)

    async def fs_file(request: Request) -> Response:
        if not _local(request, url):
            return _forbidden()
        if request.method == "PUT":
            data = await body(request)
            path, content, revision = data.get("path"), data.get("content"), data.get("revision")
            if not isinstance(path, str) or not isinstance(content, str) or not isinstance(revision, str) or not revision:
                raise ValueError("path, content and revision (a read's revision, or \"new\") are required")
            try:
                async with runtime.file_lock:
                    done = await asyncio.to_thread(files.write_any, path, content, revision)
            except files.StaleFile as exc:
                try:
                    resolved = files._requested_path(path)[1]
                except files.FsError:
                    resolved = path
                raise Conflict(str(exc), code="stale_file",
                               payload={"path": resolved, "current_revision": exc.revision}) from exc
            except files.FsError as exc:
                return _fs_error(exc)
            project = await _project_for(runtime, done["path"])
            if project is not None:
                files.invalidate_index(project["directory"])
                runtime.bus.publish("files.changed", {
                    "project_id": project["project_id"], "path": project["path"],
                    "revision": done["revision"], "source": "editor", "workspace": project["directory"],
                })
            return JSONResponse(done)
        path = request.query_params.get("path", "")
        try:
            data = await asyncio.to_thread(files.read_any, path)
        except files.NotText as exc:
            return _not_text(exc)
        except files.FsError as exc:
            return _fs_error(exc)
        return JSONResponse(data)

    async def fs_raw(request: Request) -> Response:
        if not _local(request, url):
            return _forbidden()
        path = request.query_params.get("path", "")
        try:
            fd, size, mtime, resolved, _ = await asyncio.to_thread(files.open_any_raw, path)
        except files.FsError as exc:
            return _fs_error(exc)
        return _raw_response(request, fd, size, mtime, resolved)

    async def fs_open(request: Request) -> Response:
        if not _local(request, url):
            return _forbidden()
        data = await body(request)
        path, action = data.get("path"), data.get("action")
        if not isinstance(path, str) or action not in ("open", "reveal"):
            raise ValueError("path and action (\"open\" or \"reveal\") are required")
        try:
            resolved, requested = await asyncio.to_thread(files.system_open_any, path, action)
        except files.FsError as exc:
            return _fs_error(exc)
        key = "revealed" if action == "reveal" else "opened"
        return JSONResponse({key: resolved, "path": resolved, "requested": requested})

    async def fs_mutate(request: Request) -> Response:
        if not _local(request, url):
            return _forbidden()
        data = await body(request)
        action, path, destination = data.get("action"), data.get("path"), data.get("to")
        if not isinstance(action, str) or not isinstance(path, str):
            raise TypeError("action and path must be strings")
        if destination is not None and not isinstance(destination, str):
            raise TypeError("to must be a string")
        projects = await runtime.read(lambda: runtime.store.projects())
        roots = await asyncio.to_thread(lambda: [Path(project.path).resolve() for project in projects] + [paths.home()])
        try:
            async with runtime.file_lock:
                done = await asyncio.to_thread(files.mutate_any, action, path, destination, protected=roots)
        except files.FsError as exc:
            return _fs_error(exc)
        await _publish_mutation(runtime, action, done)
        return JSONResponse(done)

    async def recent_get(request: Request) -> Response:
        entries = await asyncio.to_thread(recent_files.list_entries, include_absolute=_local(request, url))
        return JSONResponse({"files": entries})

    async def recent_post(request: Request) -> Response:
        data = await body(request)
        trusted = _local(request, url)
        if "project_id" in data:
            project_id, directory, path = data.get("project_id"), data.get("directory"), data.get("path")
            if not isinstance(project_id, str) or not isinstance(path, str) or not path:
                raise ValueError("project_id and path are required")
            if directory is not None and not isinstance(directory, str):
                raise TypeError("directory must be a string")
            project = runtime.project(project_id)
            if directory is not None:
                expanded = os.path.expanduser(directory) if directory == "~" or directory.startswith("~/") else directory
                if not directory or not os.path.isabs(expanded):
                    raise ValueError("directory must be absolute")
                base = Path(os.path.realpath(expanded))
            else:
                base = Path(project.path).resolve()
            raw_path = os.path.expanduser(path) if path == "~" or path.startswith("~/") else path
            if os.path.isabs(raw_path):
                if not trusted:
                    return _forbidden()
                try:
                    relative = Path(os.path.realpath(raw_path)).relative_to(base)
                except ValueError as exc:
                    raise ValueError("path must be inside the directory") from exc
                rel = relative.as_posix()
            else:
                if any(part == ".." for part in Path(path).parts):
                    raise ValueError("path must stay within the directory")
                target = (base / path).resolve()
                try:
                    rel = target.relative_to(base).as_posix()
                except ValueError as exc:
                    raise ValueError("path must stay within the directory") from exc
            if not rel or rel == ".":
                raise ValueError("path must name a file")
            entry: dict[str, Any] = {"project_id": project.id, "path": rel}
            if directory is not None:
                entry["directory"] = str(base)
        elif isinstance(data.get("path"), str) and data["path"]:
            if not trusted:
                return _forbidden()
            try:
                _, resolved = files._requested_path(data["path"])
            except files.FsError as exc:
                return _fs_error(exc)
            entry = {"path": resolved}
        else:
            raise ValueError("project_id with path, or an absolute path, is required")
        entries = await asyncio.to_thread(recent_files.add, entry)
        return JSONResponse({"files": entries})

    return [
        Route("/api/fs/stat", wrap(fs_stat)),
        Route("/api/fs/list", wrap(fs_list)),
        Route("/api/fs/file", wrap(fs_file), methods=["GET", "PUT"]),
        Route("/api/fs/raw", wrap(fs_raw)),
        Route("/api/fs/open", wrap(fs_open), methods=["POST"]),
        Route("/api/fs/mutate", wrap(fs_mutate), methods=["POST"]),
        Route("/api/recent-files", wrap(recent_get), methods=["GET"]),
        Route("/api/recent-files", wrap(recent_post), methods=["POST"]),
    ]
