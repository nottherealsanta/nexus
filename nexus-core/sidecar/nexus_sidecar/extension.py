"""Runs one user tool per process, or (with `parse`) reads tool files' metadata without executing them.

`python -I -m nexus_sidecar.extension` reads `{source, path, args, memory_mb}` and writes `{ok, result|error}`.
`python -I -m nexus_sidecar.extension parse` reads `{files: [path]}` and writes `{files: [{tool}|{error}]}`.
"""
from __future__ import annotations

import ast
import asyncio
import hashlib
import inspect
import json
import re
import sys
import traceback
from pathlib import Path
from typing import Any

MAX_SOURCE_BYTES = 256 * 1024
DEFAULT_TIMEOUT = 60.0
MAX_TIMEOUT = 600.0
DEFAULT_MEMORY_MB = 2048
MIN_MEMORY_MB, MAX_MEMORY_MB = 64, 16384
_NAME = re.compile(r"[a-z][a-z0-9_]{0,63}\Z")
_KEYS = ("NAME", "DESCRIPTION", "PARAMETERS", "GUIDANCE", "TIMEOUT", "READ_ONLY", "MEMORY_MB")


def parse(path: Path) -> dict[str, Any]:
    raw = path.read_bytes()
    if len(raw) > MAX_SOURCE_BYTES:
        raise ValueError("file is too large")
    source = raw.decode("utf-8")
    try:
        tree = ast.parse(source, str(path))
    except SyntaxError as exc:
        raise ValueError(f"syntax error on line {exc.lineno}: {exc.msg}") from exc
    meta: dict[str, Any] = {}
    has_run = False
    for node in tree.body:
        if isinstance(node, ast.FunctionDef | ast.AsyncFunctionDef) and node.name == "run":
            has_run = True
        elif isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            key, value = node.targets[0].id, node.value
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.value is not None:
            key, value = node.target.id, node.value
        else:
            continue
        if key in _KEYS:
            try:
                meta[key] = ast.literal_eval(value)
            except (ValueError, SyntaxError) as exc:
                raise ValueError(f"{key} must be a literal (no calls or names)") from exc
    if not has_run:
        raise ValueError("define a top-level `run(args)` function")
    name = meta.get("NAME", path.stem)
    if not isinstance(name, str) or not _NAME.fullmatch(name):
        raise ValueError("NAME must be lowercase letters, digits and '_', starting with a letter")
    description = meta.get("DESCRIPTION")
    if not isinstance(description, str) or not description.strip():
        raise ValueError("DESCRIPTION is required")
    parameters = meta.get("PARAMETERS", {"type": "object", "properties": {}, "additionalProperties": False})
    if not isinstance(parameters, dict) or parameters.get("type") != "object":
        raise ValueError('PARAMETERS must be a JSON schema object with "type": "object"')
    guidance = meta.get("GUIDANCE", "")
    if not isinstance(guidance, str):
        raise ValueError("GUIDANCE must be a string")  # noqa: TRY004
    timeout = meta.get("TIMEOUT", DEFAULT_TIMEOUT)
    if isinstance(timeout, bool) or not isinstance(timeout, int | float) or not 0 < timeout <= MAX_TIMEOUT:
        raise ValueError(f"TIMEOUT must be a number of seconds up to {int(MAX_TIMEOUT)}")
    read_only = meta.get("READ_ONLY", False)
    if not isinstance(read_only, bool):
        raise ValueError("READ_ONLY must be a boolean")  # noqa: TRY004
    memory = meta.get("MEMORY_MB", DEFAULT_MEMORY_MB)
    if isinstance(memory, bool) or not isinstance(memory, int) or not MIN_MEMORY_MB <= memory <= MAX_MEMORY_MB:
        raise ValueError(f"MEMORY_MB must be a whole number from {MIN_MEMORY_MB} to {MAX_MEMORY_MB}")
    description = description.strip() + (f"\n{guidance.strip()}" if guidance.strip() else "")
    return {"name": name, "description": description, "parameters": parameters, "source": source,
            "sha256": hashlib.sha256(raw).hexdigest(), "timeout": float(timeout), "read_only": read_only,
            "memory_mb": memory}


def parse_all(files: list[str]) -> dict[str, Any]:
    found: list[dict[str, Any]] = []
    for file in files:
        try:
            tool = parse(Path(file))
            json.dumps(tool)  # PARAMETERS must be JSON
            found.append({"tool": tool})
        except (OSError, ValueError, TypeError, RecursionError, MemoryError) as exc:
            found.append({"error": (str(exc).splitlines() or [type(exc).__name__])[0]})
    return {"files": found}


def run(payload: dict[str, Any]) -> dict[str, Any]:
    try:
        import resource
        cap = int(payload.get("memory_mb") or 0) << 20
        if cap:  # enforced where the OS honours RLIMIT_AS (Linux); a best effort elsewhere
            resource.setrlimit(resource.RLIMIT_AS, (cap, cap))
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    except Exception:  # noqa: BLE001, S110
        pass
    try:
        ns: dict[str, Any] = {"__name__": "nexus_user_tool", "__file__": payload["path"]}
        exec(compile(payload["source"], payload["path"], "exec"), ns)  # noqa: S102
        result = ns["run"](payload["args"])
        if inspect.isawaitable(result):
            async def wait() -> Any:
                return await result
            result = asyncio.run(wait())
        if not isinstance(result, str):
            result = json.dumps(result, default=str, ensure_ascii=False)
        return {"ok": True, "result": result}
    except BaseException as exc:  # noqa: BLE001
        traceback.print_exc()
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def main() -> None:
    payload = json.load(sys.stdin)
    out, sys.stdout = sys.stdout, sys.stderr
    reply = parse_all(payload["files"]) if sys.argv[1:] == ["parse"] else run(payload)
    out.write(json.dumps(reply))
    out.flush()


if __name__ == "__main__":
    main()
