"""Customized copies of built-in agents.

Built-ins are never copied into `<home>/agents` on their own. A global file with
a built-in's name exists only when the user chose to customize that agent, and
it then shadows the built-in. This module owns that lifecycle:

- the manifest `<home>/agents/.overrides.json` records, per customized agent, the
  built-in's sha256 at copy time (`builtin_sha256`) and when it was copied (`at`);
- the one-time startup cleanup moves legacy global copies of built-ins (from
  before the manifest) into `<home>/backups/agents-<time>/`;
- customize copies a built-in into `<home>/agents` and records its hash;
- reset moves such a file to a backup and drops its manifest entry;
- catalog state (`builtin`, `customized`, `outdated`, `custom_path`) for the API.

The manifest is a dot-file, so the agent loader's `*.md` glob ignores it.
"""
from __future__ import annotations

import hashlib
import json
import shutil
import time
from pathlib import Path
from typing import Any

from . import agents
from .paths import home

MANIFEST_NAME = ".overrides.json"
MANIFEST_VERSION = 1


def manifest_path() -> Path:
    return home() / "agents" / MANIFEST_NAME


def _empty_manifest() -> dict[str, Any]:
    return {"version": MANIFEST_VERSION, "customized": {}}


def read_manifest() -> dict[str, Any] | None:
    """The manifest, or None when it does not exist. A malformed one reads as empty but still exists."""
    path = manifest_path()
    try:
        raw = path.read_text()
    except FileNotFoundError:
        return None
    except OSError:
        return _empty_manifest()
    try:
        data = json.loads(raw)
    except ValueError:
        return _empty_manifest()
    if not isinstance(data, dict):
        return _empty_manifest()
    customized = data.get("customized")
    if not isinstance(customized, dict):
        customized = {}
    return {"version": MANIFEST_VERSION, "customized": {str(k): v for k, v in customized.items() if isinstance(v, dict)}}


def _write_manifest(data: dict[str, Any]) -> None:
    path = manifest_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")


def builtin_path(name: str) -> Path | None:
    """The built-in agent file for `name`, if there is one."""
    if not agents._NAME.fullmatch(name) or name in agents.RESERVED_NAMES:
        return None
    path = agents.BUILTIN_DIR / f"{name}.md"
    return path if path.is_file() else None


def builtin_names() -> set[str]:
    return {path.name for path in agents.BUILTIN_DIR.glob("*.md")}


def custom_path(name: str) -> Path:
    return home() / "agents" / f"{name}.md"


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _backup_dir(stamp: str | None = None) -> Path:
    root = home() / "backups"
    base = f"agents-{stamp or time.strftime('%Y%m%d-%H%M%S')}"
    path = root / base
    n = 1
    while path.exists():
        path = root / f"{base}-{n}"
        n += 1
    return path


def catalog_fields(name: str) -> dict[str, Any]:
    """`builtin`, `customized`, `outdated` and `custom_path` for one catalog entry.

    They describe the user's global file for this name, independently of a
    project file that may win during loading.
    """
    builtin = builtin_path(name)
    path = custom_path(name)
    customized = builtin is not None and path.is_file()
    outdated = False
    if customized:
        manifest = read_manifest() or _empty_manifest()
        entry = manifest["customized"].get(name) or {}
        recorded = entry.get("builtin_sha256")
        if isinstance(recorded, str) and recorded:
            try:
                outdated = recorded != _sha256(builtin.read_bytes())
            except OSError:
                outdated = False
    return {"builtin": builtin is not None, "customized": customized, "outdated": outdated,
            "custom_path": str(path) if customized else None}


def startup_cleanup() -> None:
    """Remove legacy global copies of built-ins once, before the daemon serves.

    If the manifest exists, the user's overrides are theirs to keep. If it does
    not, every `<home>/agents/<builtin>.md` predates it and is moved to a backup;
    then an empty manifest is written. Failure propagates (the caller logs it and
    continues); the manifest is written only after all moves succeeded.
    """
    if manifest_path().exists():
        return
    target = home() / "agents"
    target.mkdir(parents=True, exist_ok=True)
    builtins = builtin_names()
    shadowing = sorted(path for path in target.glob("*.md") if path.name in builtins)
    if shadowing:
        backup = _backup_dir()
        backup.mkdir(parents=True, exist_ok=True)
        for path in shadowing:
            shutil.move(path, backup / path.name)
    _write_manifest(_empty_manifest())


def customize(name: str) -> Path:
    """Copy the built-in `name` into `<home>/agents` and record its hash."""
    builtin = builtin_path(name)
    if builtin is None:
        raise FileNotFoundError(f"no built-in agent {name!r}")
    target = custom_path(name)
    if target.exists():
        raise FileExistsError(f"{target} already exists")
    data = builtin.read_bytes()
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(data)
    manifest = read_manifest() or _empty_manifest()
    manifest["customized"][name] = {"builtin_sha256": _sha256(data), "at": int(time.time())}
    _write_manifest(manifest)
    return target


def reset(name: str) -> Path:
    """Move the customized global file `name` into a backup and forget it. Returns the moved path."""
    if builtin_path(name) is None:
        raise FileNotFoundError(f"no built-in agent {name!r}")
    target = custom_path(name)
    if not target.is_file():
        raise FileNotFoundError(f"no customized agent {name!r} at {target}")
    backup = _backup_dir()
    backup.mkdir(parents=True, exist_ok=True)
    moved = backup / target.name
    shutil.move(target, moved)
    manifest = read_manifest()
    if manifest is not None and name in manifest["customized"]:
        manifest["customized"].pop(name)
        _write_manifest(manifest)
    return moved


def reinit() -> tuple[list[str], Path | None]:
    """Move global copies of built-ins to a backup (the CLI's `nexus agents reinit`).

    Returns the removed names and the backup folder (None when there was nothing
    to remove). Entries for what was removed are dropped from an existing manifest.
    """
    builtins = builtin_names()
    target = home() / "agents"
    shadowing = sorted(path for path in target.glob("*.md") if path.name in builtins) if target.is_dir() else []
    if not shadowing:
        return [], None
    backup = _backup_dir()
    backup.mkdir(parents=True, exist_ok=True)
    for path in shadowing:
        shutil.move(path, backup / path.name)
    names = [path.stem for path in shadowing]
    manifest = read_manifest()
    if manifest is not None:
        changed = False
        for name in names:
            if manifest["customized"].pop(name, None) is not None:
                changed = True
        if changed:
            _write_manifest(manifest)
    return names, backup
