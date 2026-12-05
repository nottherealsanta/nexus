"""Task tools act on the workspace; Nexus state is the control plane's.

`nexus/tools/` must not import the modules that own sessions, workspaces,
worktrees, models or the daemon. A rule that is only written in AGENTS.md
drifts; this scan makes the boundary executable. Legitimate control-plane
imports would be listed in `ALLOWED` with the reason.
"""

from __future__ import annotations

import ast
from pathlib import Path

TOOLS = Path(__file__).resolve().parents[1] / "nexus" / "tools"

# State-changing modules (session, workspace, worktree, model) and their homes.
FORBIDDEN = {
    "nexus.agents",
    "nexus.automations",
    "nexus.cli",
    "nexus.client",
    "nexus.daemon",
    "nexus.manager",
    "nexus.migrate",
    "nexus.paths",
    "nexus.permissions",
    "nexus.runtime",
    "nexus.server",
    "nexus.snapshot",
    "nexus.store",
    "nexus.storeio",
    "nexus.terminal_api",
    "nexus.terminals",
    "nexus.workspace",
    "nexus.worktrees",
}

# (tool file, imported module) pairs that are deliberately allowed, with a reason.
ALLOWED: dict[tuple[str, str], str] = {}


def _module_of(node: ast.ImportFrom, path: Path) -> list[str]:
    package = ["nexus", "tools"]
    base = package[: max(1, len(package) - (node.level - 1))] if node.level else []
    module = base + (node.module.split(".") if node.module else [])
    names = [module + [alias.name] for alias in node.names] if not node.module else [module]
    return [".".join(parts) for parts in names]


def _imported(path: Path) -> list[str]:
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    found: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            found.extend(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom):
            found.extend(_module_of(node, path))
        elif isinstance(node, ast.Call):
            fn = node.func
            name = fn.attr if isinstance(fn, ast.Attribute) else fn.id if isinstance(fn, ast.Name) else ""
            if name in {"import_module", "__import__"} and node.args:
                arg = node.args[0]
                if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                    found.append(arg.value)
    return found


def _forbidden(module: str) -> str | None:
    for name in FORBIDDEN:
        if module == name or module.startswith(name + "."):
            return name
    return None


def test_task_tools_do_not_import_the_control_plane():
    files = sorted(TOOLS.glob("*.py"))
    assert files, f"no task tools found under {TOOLS}"
    violations = []
    for path in files:
        for module in _imported(path):
            owner = _forbidden(module)
            if owner is None or (path.name, owner) in ALLOWED:
                continue
            violations.append(f"{path.name}: imports {module} ({owner})")
    assert not violations, (
        "task tools must not reach the control plane (session, workspace, worktree, model, daemon):\n  "
        + "\n  ".join(violations)
    )
