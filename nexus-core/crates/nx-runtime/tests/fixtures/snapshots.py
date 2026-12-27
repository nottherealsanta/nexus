"""Snapshots frozen by the real Python Runtime, for `src/snapshot_parity.rs`.

From `nexus-core`: `uv run python crates/nx-runtime/tests/fixtures/snapshots.py`

The Rust Core differs on purpose; keep these in `snapshots.json` when regenerating: grep's `context` property and the
description sentence about it, and "(`grep` with `context` also shows the lines around each match)" in the bash
description.
"""

import json
import os
import shutil
import sys
import tempfile
from datetime import datetime
from pathlib import Path

CORE = Path(__file__).resolve().parents[4]
WORK = Path(tempfile.mkdtemp(prefix="nx-snapshots-")).resolve()
os.environ["NEXUS10_HOME"] = str(WORK / "home")
os.environ["HOME"] = str(WORK / "user")
sys.path.insert(0, str(Path(__file__).resolve().parents[3]))

from nexus.bus import Bus  # noqa: E402
from nexus.runtime import Runtime  # noqa: E402
from nexus.store import Store  # noqa: E402

AGENTS_MD = "# Project\nRun the tests before committing. Ünïcode — kept.\n"
SKILL = "---\nname: release-notes\ndescription: Write the release notes. Use when releasing.\n---\nSteps.\n"
MCP = {"servers": ["docs"], "unavailable": {}, "off": [], "scopes": {"docs": "global"}, "warnings": {},
       "full_definitions": False, "max_listed_tools": 25, "tools": {"docs": 1},
       "listing": '<untrusted-mcp-data server="mcp" kind="tool-list">\ndocs/find: Find a page\n</untrusted-mcp-data>'}


def main() -> None:
    pool: list[str] = []

    def ref(value) -> int:
        text = json.dumps(value, ensure_ascii=False, separators=(",", ":")).replace(str(WORK), "{WORK}")
        text = text.replace(str(CORE), "{CORE}")
        # The prompt names the local date; the fixture must hold on any day.
        text = text.replace(f"Today: {datetime.now().astimezone().date().isoformat()}", "Today: {TODAY}")
        if text not in pool:
            pool.append(text)
        return pool.index(text)

    store = Store(WORK / "home" / "nexus.db")
    runtime = Runtime(store, Bus(store))
    cases = []
    for extras in (False, True):
        folder = WORK / ("full" if extras else "bare")
        (folder / ".git").mkdir(parents=True)
        if extras:
            (folder / "AGENTS.md").write_text(AGENTS_MD)
            (folder / ".agents" / "skills" / "release-notes").mkdir(parents=True)
            (folder / ".agents" / "skills" / "release-notes" / "SKILL.md").write_text(SKILL)
        project = runtime.open_project(str(folder))
        runtime._mcp_at_start = lambda disabled, project, extras=extras: (
            MCP if extras else {"servers": [], "unavailable": {}, "off": [], "listing": ""})
        common = {"title": None, "model": None, "permission": None}
        root = runtime.create_session(project, agent="build", **common)
        for child in (False, True):
            for agent in runtime.agents(project.path).allowed(child=child):
                session = runtime.create_session(project, agent=agent.name, parent=root if child else None, **common)
                snapshot = runtime.snapshot_for(session)
                cases.append({
                    "folder": folder.name, "agent": agent.name, "child": child,
                    "mcp": ref(snapshot["mcp"]),
                    "system_prompt": ref(snapshot["system_prompt"]),
                    "tool_definitions": {n: ref(d) for n, d in snapshot["tool_definitions"].items()},
                    **{key: ref(snapshot[key]) for key in ("tools", "tool_order", "granted_tools", "control",
                                                           "child_agents", "skills", "workspace", "messaging")},
                    "keys": ref(list(snapshot)),
                })
    out = {"agents_md": AGENTS_MD, "skill": SKILL, "cases": cases, "pool": pool,
           "session_json_keys": list(runtime.session_json(root))}
    Path(__file__).with_name("snapshots.json").write_text(json.dumps(out, ensure_ascii=False, indent=0) + "\n")
    shutil.rmtree(WORK)
    print(len(cases), "cases,", len(pool), "values")


main()
