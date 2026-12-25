"""Free space for Core's home and temporary volumes, with warnings and disk-full errors.

A monitor checks both volumes about once a minute off the event loop and publishes one global
`disk.space` event when the state crosses a threshold (warning below 10 GB, critical below
2 GB) and one when it recovers. Recovery needs a little headroom above the warning threshold
so free space hovering near the line does not repeat the event. Below critical, new turns and
automations are refused; a turn whose storage write fails for lack of space ends as `disk_full`.

The thresholds can be overridden in the daemon's environment for tests and small volumes:
`NEXUS_DISK_WARNING_GB` and `NEXUS_DISK_CRITICAL_GB` (GiB, floats).

The scan of Nexus-made build folders under `~/.cargo/build` is slow, so it runs only when
asked for (`GET /api/info?disk_folders=1`, `nexus doctor` when space is low, or the event
that reports a new warning or critical state).
"""
from __future__ import annotations

import asyncio
import errno
import logging
import os
import shutil
import sqlite3
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from .paths import HomeNotMigrated, home

WARNING_BYTES = 10 * 1024**3
CRITICAL_BYTES = 2 * 1024**3
CHECK_SECONDS = 60.0
RECOVER_MARGIN = 1.05
BUILD_SCAN_LIMIT = 5
WARNING_MESSAGE = (
    "Disk space is low: {free} free at {path}. Nexus stores sessions there; free space before it runs out "
    "(Nexus does not start new turns below {critical})."
)
CRITICAL_MESSAGE = (
    "The disk is nearly full: {free} free at {path}. Free some space; Nexus cannot start new turns or "
    "automations until at least {critical} is free."
)
RECOVERED_MESSAGE = "Disk space recovered: {free} free at {path}; Nexus can start turns again."
TURN_DISK_FULL_MESSAGE = (
    "The disk is full, so Nexus could not save this turn's progress. Free some space, then press Continue: "
    "the conversation up to the last saved message is kept and will be sent again."
)


def _env_bytes(name: str, default: int) -> int:
    raw = os.environ.get(name)
    if not raw:
        return default
    try:
        value = float(raw)
    except ValueError:
        return default
    return int(value * 1024**3) if value > 0 else default


def warning_bytes() -> int:
    return _env_bytes("NEXUS_DISK_WARNING_GB", WARNING_BYTES)


def critical_bytes() -> int:
    return _env_bytes("NEXUS_DISK_CRITICAL_GB", CRITICAL_BYTES)


def format_bytes(value: int | None) -> str:
    if value is None:
        return "unknown"
    if value >= 1024**4:
        return f"{value / 1024**4:.1f} TB"
    if value >= 1024**3:
        return f"{value / 1024**3:.1f} GB"
    if value >= 1024**2:
        return f"{value / 1024**2:.0f} MB"
    if value >= 1024:
        return f"{value / 1024:.0f} KB"
    return f"{value} B"


def _existing(path: Path) -> Path:
    for candidate in (path, *path.parents):
        if candidate.exists():
            return candidate
    return Path("/")


def _volume(name: str, path: Path) -> dict[str, Any]:
    checked = _existing(path)
    try:
        usage = shutil.disk_usage(checked)
        free, total = int(usage.free), int(usage.total)
    except OSError:
        free = total = None
    return {"name": name, "path": str(path), "free_bytes": free, "total_bytes": total}


def volume_paths() -> list[tuple[str, Path]]:
    try:
        nexus_home = Path(home())
    except (HomeNotMigrated, OSError):
        nexus_home = Path.home() / ".nexus"
    paths: list[tuple[str, Path]] = [("home", nexus_home)]
    temp = Path(tempfile.gettempdir())
    if temp.resolve() != paths[0][1].resolve():
        paths.append(("temp", temp))
    return paths


def measure(paths: list[tuple[str, Path]] | None = None) -> dict[str, Any]:
    """Current free space of home's and the temporary folder's volumes (blocking; use a thread)."""
    volumes = [_volume(name, path) for name, path in (paths or volume_paths())]
    known = [volume for volume in volumes if volume["free_bytes"] is not None]
    smallest = min(known, key=lambda volume: volume["free_bytes"]) if known else None
    free = smallest["free_bytes"] if smallest else None
    return {
        "volumes": volumes,
        "free_bytes": free,
        "path": smallest["path"] if smallest else None,
        "warning_bytes": warning_bytes(),
        "critical_bytes": critical_bytes(),
        "checked_at": time.time(),
    }


def classify(free: int | None, previous: str | None = None) -> str:
    """State for a free-space reading, keeping a warning until space rises above the hysteresis margin."""
    if free is None:
        return "ok"
    critical = critical_bytes()
    warning = warning_bytes()
    if free < critical:
        return "critical"
    if free < warning:
        return "warning"
    if previous == "warning" and free < int(warning * RECOVER_MARGIN):
        return "warning"
    return "ok"


def _message(state: str, free: int | None, path: str | None) -> str:
    values = {"free": format_bytes(free), "path": path or "the disk", "critical": format_bytes(critical_bytes())}
    if state == "critical":
        return CRITICAL_MESSAGE.format(**values)
    if state == "warning":
        return WARNING_MESSAGE.format(**values)
    return RECOVERED_MESSAGE.format(**values)


def scan_build_folders(limit: int = BUILD_SCAN_LIMIT) -> list[dict[str, Any]]:
    """Size of the largest Nexus-made build folders under the Cargo home's `build` (slow: walks every file)."""
    from . import cargo_env

    sized: list[dict[str, Any]] = []
    for folder in cargo_env.folders():
        total = 0
        stack = [folder]
        while stack:
            current = stack.pop()
            try:
                with os.scandir(current) as entries:
                    for entry in entries:
                        try:
                            if entry.is_dir(follow_symlinks=False):
                                stack.append(Path(entry.path))
                            elif entry.is_file(follow_symlinks=False):
                                total += entry.stat(follow_symlinks=False).st_size
                        except OSError:
                            continue
            except OSError:
                continue
        sized.append({"path": str(folder), "bytes": total})
    sized.sort(key=lambda item: item["bytes"], reverse=True)
    return sized[:limit]


class Monitor:
    def __init__(self) -> None:
        self.previous: str | None = None
        self.latest: dict[str, Any] | None = None

    def update(self, measured: dict[str, Any]) -> dict[str, Any]:
        state = classify(measured.get("free_bytes"), self.previous)
        snapshot = {**measured, "state": state, "previous_state": self.previous,
                    "message": _message(state, measured.get("free_bytes"), measured.get("path"))}
        self.previous = state
        self.latest = snapshot
        return snapshot


_monitor = Monitor()


def cached() -> dict[str, Any] | None:
    return dict(_monitor.latest) if _monitor.latest is not None else None


def set_for_tests(measured: dict[str, Any]) -> dict[str, Any]:
    """Feed an injected reading through the same state machine (tests and simulations)."""
    return _monitor.update(measured)


def reset_for_tests() -> None:
    _monitor.previous = None
    _monitor.latest = None


def critical() -> bool:
    return _monitor.latest is not None and _monitor.latest.get("state") == "critical"


def refusal_message() -> str:
    snap = _monitor.latest or {}
    free = snap.get("free_bytes")
    path = snap.get("path")
    if free is None:
        return "Nexus cannot start a new turn or automation: the disk is nearly full. Free some space and try again."
    return (f"Nexus cannot start a new turn or automation: the disk is nearly full ({format_bytes(free)} free at "
            f"{path}). Free some space and try again once at least {format_bytes(critical_bytes())} is free.")


def turn_message() -> str:
    return TURN_DISK_FULL_MESSAGE


def is_disk_full_error(exc: BaseException) -> bool:
    """Whether a storage failure means the disk (or a temporary file) is full."""
    if isinstance(exc, sqlite3.OperationalError):
        code = getattr(exc, "sqlite_errorcode", None)
        text = str(exc).lower()
        return (code is not None and (code & 0xFF) in (13, 10) or "disk is full" in text
                or "database or disk is full" in text or "unable to open database file" in text
                or "disk i/o error" in text)
    return isinstance(exc, OSError) and exc.errno == errno.ENOSPC


def event_data(snapshot: dict[str, Any], build_folders: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    data = {key: snapshot.get(key) for key in (
        "state", "previous_state", "free_bytes", "path", "warning_bytes", "critical_bytes", "volumes", "message",
        "checked_at")}
    if build_folders is not None:
        data["build_folders"] = build_folders
    return data


async def refresh(publish: Callable[..., Any] | None = None, *,
                  paths: list[tuple[str, Path]] | None = None) -> dict[str, Any]:
    """Measure once, update the state, and publish one global event when the state changed."""
    measured = await asyncio.to_thread(measure, paths)
    snapshot = _monitor.update(measured)
    changed = snapshot["state"] != (snapshot["previous_state"] or "ok")
    if changed and publish is not None:
        folders = None
        if snapshot["state"] in ("warning", "critical"):
            folders = await asyncio.to_thread(scan_build_folders)
        publish("disk.space", event_data(snapshot, folders))
    if changed:
        log = logging.getLogger(__name__)
        level = logging.ERROR if snapshot["state"] == "critical" else logging.WARNING
        log.log(level, "%s", snapshot["message"])
    return snapshot


async def monitor(publish: Callable[..., Any], *, interval: float | None = None,
                  paths: list[tuple[str, Path]] | None = None) -> None:
    while True:
        try:
            await refresh(publish, paths=paths)
        except asyncio.CancelledError:
            raise
        except Exception:
            logging.getLogger(__name__).exception("disk space check failed")
        await asyncio.sleep(interval or CHECK_SECONDS)


async def status(*, include_folders: bool = False) -> dict[str, Any]:
    """The latest snapshot (measured now if the monitor has not run yet), optionally naming build folders."""
    snap = cached()
    if snap is None:
        measured = await asyncio.to_thread(measure)
        snap = {**measured, "state": classify(measured.get("free_bytes")),
                "previous_state": None,
                "message": _message(classify(measured.get("free_bytes")), measured.get("free_bytes"),
                                    measured.get("path"))}
    if include_folders:
        snap["build_folders"] = await asyncio.to_thread(scan_build_folders)
    return snap
