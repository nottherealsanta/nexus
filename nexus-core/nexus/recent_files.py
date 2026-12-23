"""Per-host recent files: last 50 opened paths, workspace-relative or absolute, kept in `$NEXUS10_HOME`."""
from __future__ import annotations

import json
import logging
import os
import secrets
import threading
from pathlib import Path
from typing import Any

from nexus import paths

MAX_RECENT_FILES = 50
_FILE_NAME = "recent-files.json"
_LOCK = threading.Lock()
log = logging.getLogger("nexus.recent_files")


def _path() -> Path:
    return paths.home() / _FILE_NAME


def _write_json(path: Path, data: Any) -> None:
    """Write `data` atomically, mode 0600, creating the directory 0700."""
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    temp = path.parent / f".{path.name}-{secrets.token_hex(6)}.tmp"
    fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(data, handle, separators=(",", ":"))
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp, path)
    finally:
        temp.unlink(missing_ok=True)


def _valid(entry: Any) -> bool:
    if not isinstance(entry, dict):
        return False
    path = entry.get("path")
    if not isinstance(path, str) or not path:
        return False
    if "project_id" in entry:
        if not isinstance(entry["project_id"], str) or not entry["project_id"]:
            return False
        if "directory" in entry and not isinstance(entry["directory"], str):
            return False
        return not os.path.isabs(path)
    return os.path.isabs(path)


def _read(path: Path) -> list[dict[str, Any]]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return []
    except (OSError, ValueError):
        log.warning("recent-files: ignoring unreadable %s", path)
        return []
    if not isinstance(data, list):
        return []
    return [entry for entry in data if _valid(entry)][:MAX_RECENT_FILES]


def _key(entry: dict[str, Any]) -> tuple[str, ...]:
    if "project_id" in entry:
        return ("project", entry["project_id"], entry.get("directory", ""), entry["path"])
    return ("absolute", entry["path"])


def list_entries(*, include_absolute: bool = True) -> list[dict[str, Any]]:
    """The stored recent files, most recent first; untrusted clients get no absolute entries."""
    with _LOCK:
        entries = _read(_path())
    if not include_absolute:
        entries = [entry for entry in entries if "project_id" in entry]
    return entries


def add(entry: dict[str, Any]) -> list[dict[str, Any]]:
    """Move `entry` to the front, deduplicated, capped at 50, and write atomically. Returns the full list."""
    if not _valid(entry):
        raise ValueError("invalid recent-file entry")
    with _LOCK:
        entries = _read(_path())
        key = _key(entry)
        entries = [existing for existing in entries if _key(existing) != key]
        entries.insert(0, entry)
        entries = entries[:MAX_RECENT_FILES]
        _write_json(_path(), entries)
    return entries
