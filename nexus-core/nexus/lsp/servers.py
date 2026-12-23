"""The language-server table (step 16.2).

Only the user's own Nexus config (`$NEXUS10_HOME/config.toml`) may name a
server command. Project files are never read. Built-in entries are Python
(`ty server`) and Rust (`rust-analyzer`); users can override them or add their
own languages under `[lsp.servers.<language>]`.
"""
from __future__ import annotations

import asyncio
import os
import subprocess
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import tomlkit
from tomlkit.exceptions import ParseError

from .. import executables

READY_MODES = ("immediate", "server_status", "progress")
RUST_ANALYZER_OPTIONS: dict[str, Any] = {
    "cargo": {"buildScripts": {"enable": False}, "extraArgs": ["--locked"]},
    "procMacro": {"enable": False},
    "checkOnSave": False,
}

TY_INSTALL = "curl -LsSf https://astral.sh/ty/install.sh | sh"
RUST_ANALYZER_INSTALL = "rustup component add rust-analyzer"


@dataclass(frozen=True)
class ServerSpec:
    language: str
    command: tuple[str, ...]
    extensions: tuple[str, ...]
    root_markers: tuple[str, ...]
    initialization_options: Any = field(default_factory=dict)
    settings: dict[str, Any] = field(default_factory=dict)
    env: dict[str, str] = field(default_factory=dict)
    ready: str = "immediate"
    enabled: bool = True
    install_command: str = ""
    idle_minutes: float | None = None
    builtin: bool = False


def _builtin_specs() -> dict[str, ServerSpec]:
    return {
        "python": ServerSpec(
            language="python",
            command=("ty", "server"),
            extensions=(".py", ".pyi"),
            root_markers=("ty.toml", "pyproject.toml"),
            ready="immediate",
            install_command=TY_INSTALL,
            idle_minutes=10,
            builtin=True,
        ),
        "rust": ServerSpec(
            language="rust",
            command=("rust-analyzer",),
            extensions=(".rs",),
            root_markers=("Cargo.toml",),
            initialization_options=RUST_ANALYZER_OPTIONS,
            ready="server_status",
            install_command=RUST_ANALYZER_INSTALL,
            idle_minutes=5,
            builtin=True,
        ),
    }


@dataclass(frozen=True)
class LanguageTable:
    enabled: bool
    idle_minutes: int
    max_servers: int
    max_memory_mb: int
    specs: dict[str, ServerSpec]
    errors: tuple[str, ...] = ()


def _string_list(value: Any, *, nonempty: bool = False) -> tuple[str, ...] | None:
    if not isinstance(value, list) or not all(isinstance(item, str) and item for item in value):
        return None
    if nonempty and not value:
        return None
    return tuple(value)


def _string_map(value: Any) -> dict[str, str] | None:
    if not isinstance(value, Mapping) or not all(isinstance(k, str) and isinstance(v, str) for k, v in value.items()):
        return None
    return {str(k): str(v) for k, v in value.items()}


def _mapping(value: Any) -> dict[str, Any] | None:
    if not isinstance(value, Mapping):
        return None
    out: dict[str, Any] = {}
    for key, item in value.items():
        if not isinstance(key, str):
            return None
        out[key] = _plain(item)
    return out


def _plain(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {str(k): _plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(v) for v in value]
    return value


def _merge_spec(language: str, base: ServerSpec | None, raw: Any) -> ServerSpec | None:
    if not isinstance(raw, Mapping):
        return None
    command = _string_list(raw.get("command"), nonempty=True) if "command" in raw else (base.command if base else None)
    if command is None:
        return None
    extensions = _string_list(raw["extensions"]) if "extensions" in raw else (base.extensions if base else None)
    if extensions is None or not all(item.startswith(".") for item in extensions):
        return None
    markers = _string_list(raw["root_markers"]) if "root_markers" in raw else (base.root_markers if base else None)
    if markers is None:
        return None
    options = _mapping(raw["initialization_options"]) if "initialization_options" in raw else (
        base.initialization_options if base else {})
    if options is None:
        return None
    settings = _mapping(raw["settings"]) if "settings" in raw else (dict(base.settings) if base else {})
    if settings is None:
        return None
    env = _string_map(raw["env"]) if "env" in raw else (dict(base.env) if base else {})
    if env is None:
        return None
    ready = raw.get("ready", base.ready if base else "immediate")
    if ready not in READY_MODES:
        return None
    enabled = raw.get("enabled", base.enabled if base else True)
    if not isinstance(enabled, bool):
        return None
    install = raw.get("install_command", base.install_command if base else "")
    if not isinstance(install, str):
        return None
    idle = raw.get("idle_minutes", base.idle_minutes if base else None)
    if idle is not None and (isinstance(idle, bool) or not isinstance(idle, (int, float)) or idle <= 0):
        return None
    return ServerSpec(
        language=language,
        command=command,
        extensions=tuple(ext.lower() for ext in extensions),
        root_markers=markers,
        initialization_options=options,
        settings=settings,
        env=env,
        ready=ready,
        enabled=enabled,
        install_command=install,
        idle_minutes=float(idle) if idle is not None else None,
        builtin=base is not None and base.builtin,
    )


def load_table(config: Any) -> LanguageTable:
    """Build the table from the user's ConfigFile; invalid entries are skipped and named in errors."""
    values = config.read()["values"]["lsp"]
    enabled = bool(values.get("enabled", False))
    idle_minutes = int(values.get("idle_minutes", 10))
    max_servers = int(values.get("max_servers", 6))
    max_memory_mb = int(values.get("max_memory_mb", 0))
    if max_memory_mb <= 0:
        try:
            max_memory_mb = max(1, int(os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE") // (4 * 1024 * 1024)))
        except (AttributeError, OSError, ValueError):
            max_memory_mb = 2048
    specs: dict[str, ServerSpec] = {}
    user = config.lsp_servers() if hasattr(config, "lsp_servers") else {}
    errors: list[str] = []
    for language, base in _builtin_specs().items():
        raw = user.get(language) if isinstance(user, dict) else None
        merged = _merge_spec(language, base, raw) if isinstance(raw, Mapping) else base
        if merged is None:
            errors.append(f"lsp.servers.{language}: invalid entry")
            merged = base
        specs[language] = merged
    if isinstance(user, dict):
        for language, raw in user.items():
            if language in specs:
                continue
            if not isinstance(language, str) or not language or language in (".", "..") or "/" in language:
                errors.append("lsp.servers: invalid language name")
                continue
            merged = _merge_spec(language, None, raw)
            if merged is None:
                errors.append(f"lsp.servers.{language}: invalid entry")
                continue
            specs[language] = merged
    # The global idle_minutes setting overrides the defaults when the user changed it (Rust defaults to 5).
    result: dict[str, ServerSpec] = {}
    for language, spec in specs.items():
        if idle_minutes != 10 or spec.idle_minutes is None:
            spec = ServerSpec(**{**spec.__dict__, "idle_minutes": float(idle_minutes)})
        result[language] = spec
    return LanguageTable(enabled=enabled, idle_minutes=idle_minutes, max_servers=max_servers,
                         max_memory_mb=max_memory_mb, specs=result, errors=tuple(errors))


def language_for_path(table: LanguageTable, path: str | Path, language: str | None = None) -> ServerSpec | None:
    if language is not None:
        return table.specs.get(language)
    suffix = Path(path).suffix.lower()
    for spec in table.specs.values():
        if suffix in spec.extensions:
            return spec
    return None


def _has_marker(directory: Path, markers: tuple[str, ...]) -> bool:
    return any((directory / marker).exists() for marker in markers)


def find_root(spec: ServerSpec, path: str | Path) -> Path:
    """Nearest directory above the file with a root marker; Rust uses the owning Cargo workspace."""
    file_path = Path(path).resolve()
    start = file_path if file_path.is_dir() else file_path.parent
    if spec.language == "rust":
        cargo = _cargo_workspace_root(start)
        if cargo is not None:
            return cargo
    for directory in (start, *start.parents):
        if _has_marker(directory, spec.root_markers):
            return directory
    return start


def _cargo_workspace_root(start: Path) -> Path | None:
    nearest: Path | None = None
    for directory in (start, *start.parents):
        manifest = directory / "Cargo.toml"
        if not manifest.is_file():
            continue
        if nearest is None:
            nearest = directory
        if _has_workspace_table(manifest):
            return directory
    return nearest


def _has_workspace_table(manifest: Path) -> bool:
    try:
        data = tomlkit.parse(manifest.read_text(encoding="utf-8"))
    except (OSError, ParseError):
        return False
    return isinstance(data.get("workspace"), dict)


def main_checkout_venv(root: Path) -> Path | None:
    """For a Git worktree without its own .venv, the main checkout's .venv if present."""
    if (root / ".venv").is_dir():
        return root / ".venv"
    git_file = root / ".git"
    if not git_file.is_file():
        return None
    try:
        content = git_file.read_text(encoding="utf-8").strip()
    except OSError:
        return None
    if not content.startswith("gitdir:"):
        return None
    gitdir = Path(content[len("gitdir:"):].strip())
    if not gitdir.is_absolute():
        gitdir = (root / gitdir).resolve()
    commondir = gitdir / "commondir"
    if commondir.is_file():
        main_git = (gitdir / commondir.read_text(encoding="utf-8").strip()).resolve()
    else:
        main_git = gitdir.parent.parent
    main_root = main_git.parent
    candidate = main_root / ".venv"
    return candidate if candidate.is_dir() else None


def _is_rustup_proxy(path: str, rustup: str | None) -> bool:
    if rustup:
        try:
            if os.path.samefile(path, rustup):
                return True
        except OSError:
            pass
    try:
        resolved = Path(path).resolve()
        cargo_bin = (Path.home() / ".cargo" / "bin").resolve()
        return resolved.parent == cargo_bin and resolved.name == "rust-analyzer"
    except OSError:
        return False


def _rustup_which(rustup: str) -> str | None:
    try:
        completed = subprocess.run(
            [rustup, "which", "rust-analyzer"], capture_output=True, text=True, timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    candidate = completed.stdout.strip().splitlines()[-1].strip() if completed.stdout.strip() else ""
    if candidate and os.path.isfile(candidate) and os.access(candidate, os.X_OK):
        return candidate
    return None


def _resolve_now(command: tuple[str, ...], root: Path | None, language: str) -> tuple[str | None, str | None]:
    """Blocking lookup: absolute executable path, or a reason it is unavailable."""
    name = command[0]
    if os.path.isabs(name):
        path = name if os.path.isfile(name) and os.access(name, os.X_OK) else None
    else:
        path = executables.find(name)
    if language == "rust" and os.path.basename(name) == "rust-analyzer":
        rustup = executables.find("rustup")
        which = _rustup_which(rustup) if rustup else None
        if which:
            path = which
        elif path is None or _is_rustup_proxy(path, rustup):
            path = None
        if path is None:
            return None, "rust-analyzer is not installed (rustup which rust-analyzer failed)"
    elif path is None:
        return None, f"{name} was not found on PATH or in the usual install folders"
    if root is not None:
        try:
            resolved = Path(path).resolve()
            root_resolved = root.resolve()
        except OSError:
            resolved, root_resolved = Path(path), root
        if resolved == root_resolved or root_resolved in resolved.parents:
            return None, f"refused: {path} is inside the project root {root_resolved}"
    version = executables.version(path)
    if version is None:
        return None, f"{path} did not answer --version"
    return path, None


async def resolve_executable(spec: ServerSpec, root: Path | None = None) -> tuple[str | None, str | None]:
    """Find and version-check the executable off the event loop; returns (path, reason)."""
    return await asyncio.to_thread(_resolve_now, spec.command, root, spec.language)


def install_command_for(language: str, path: str | None = None) -> str:
    if language == "python":
        return TY_INSTALL
    if language == "rust":
        return RUST_ANALYZER_INSTALL
    if path:
        return executables.install_command(Path(path).name)
    return ""
