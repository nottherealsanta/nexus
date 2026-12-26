"""Every route of the Python server and the scenarios that reached it (from the last full `run.py` run)."""
from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def routes() -> list:
    root = Path(tempfile.mkdtemp(prefix="nxp-routes-", dir="/tmp")).resolve()
    os.environ["NEXUS10_HOME"] = str(root / "home")
    try:
        sys.path.insert(0, str(HERE.parent))
        from nexus.server import build_app, make_runtime

        app = build_app(make_runtime(), token="t", url="http://127.0.0.1:1")
        return list(app.router.routes)
    finally:
        shutil.rmtree(root, ignore_errors=True)


def main() -> None:
    from starlette.routing import Match

    table = routes()
    reached = json.loads((HERE / "reached.json").read_text())
    found: dict[tuple[str, str], set[str]] = {}
    for route in table:
        for method in sorted(set(getattr(route, "methods", None) or ["WS"]) - {"HEAD"}):
            found.setdefault((method, route.path), set())
    for scenario, hits in reached.items():
        for hit in hits:
            method, path = hit.split(" ", 1)
            scope = {"type": "websocket" if method == "WS" else "http", "method": method, "path": path,
                     "root_path": "", "headers": []}
            for route in table:
                if route.matches(scope)[0] == Match.FULL:
                    found[(method, route.path)].add(scenario)
                    break
    for (method, path), names in found.items():
        print(f"{method:6} {path:55} {' '.join(sorted(names)) or '-'}")
    missing = [f"{m} {p}" for (m, p), names in found.items() if not names]
    print(f"\n{len(found) - len(missing)}/{len(found)} routes reached; uncovered ({len(missing)}):")
    print("\n".join(missing))


if __name__ == "__main__":
    main()
