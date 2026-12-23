"""Find executables Core runs, and probe their versions.

Core keeps the `PATH` it was started with, which can miss tools the user installed
later (Homebrew, cargo, pipx). Lookup therefore checks `PATH` first and then the
usual install folders. Nothing changes Core's own `PATH`; callers run the absolute
path returned by `find`.
"""
from __future__ import annotations

import os
import re
import subprocess
import threading
from pathlib import Path

VERSION_TIMEOUT = 2.0

SYSTEM_FALLBACK_DIRS = ("/opt/homebrew/bin", "/usr/local/bin")

_version_lock = threading.Lock()
# path -> (mtime_ns, version or None)
_version_cache: dict[str, tuple[int, str | None]] = {}

_INSTALL_COMMANDS = (
    ("brew", "brew install {package}"),
    ("apt", "sudo apt install {package}"),
    ("dnf", "sudo dnf install {package}"),
    ("pacman", "sudo pacman -S {package}"),
)


def _search_dirs() -> list[str]:
    dirs: list[str] = []
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        if entry:
            dirs.append(entry)
    prefix = os.environ.get("HOMEBREW_PREFIX")
    if prefix:
        dirs.append(os.path.join(prefix, "bin"))
    home = Path.home()
    dirs.extend([
        *SYSTEM_FALLBACK_DIRS,
        str(home / ".local" / "bin"),
        str(home / ".cargo" / "bin"),
    ])
    seen: set[str] = set()
    unique: list[str] = []
    for directory in dirs:
        expanded = os.path.expanduser(directory)
        if expanded not in seen:
            seen.add(expanded)
            unique.append(expanded)
    return unique


def find(name: str) -> str | None:
    """The absolute path of executable `name`, or None."""
    if not name:
        return None
    for directory in _search_dirs():
        candidate = os.path.join(directory, name)
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return os.path.abspath(candidate)
    return None


def version(path: str) -> str | None:
    """The executable's `--version` string, cached by path and modification time."""
    try:
        mtime = os.stat(path).st_mtime_ns
    except OSError:
        return None
    with _version_lock:
        cached = _version_cache.get(path)
        if cached is not None and cached[0] == mtime:
            return cached[1]
    value = _probe_version(path)
    with _version_lock:
        _version_cache[path] = (mtime, value)
    return value


def _probe_version(path: str) -> str | None:
    try:
        completed = subprocess.run(
            [path, "--version"], capture_output=True, text=True, timeout=VERSION_TIMEOUT, check=False
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    return _parse_version(completed.stdout)


def _parse_version(output: str) -> str | None:
    for line in output.splitlines():
        for token in line.strip().split():
            match = re.match(r"^v?(\d+(?:\.\d+)+)", token.rstrip(",;"))
            if match:
                return match.group(1)
    return None


def install_command(package: str) -> str:
    """The install command for the first package manager this machine has, else cargo."""
    for manager, command in _INSTALL_COMMANDS:
        if find(manager):
            return command.format(package=package)
    return f"cargo install {package}"


def ripgrep_status() -> dict:
    path = find("rg")
    return {
        "found": path is not None,
        "path": path,
        "version": version(path) if path else None,
        "install_command": install_command("ripgrep"),
    }
