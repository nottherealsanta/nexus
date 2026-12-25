"""Simulate a full disk safely (a size-limited file/volume and a size-limited SQLite database).

Never fills the real disk: every file lives in a temporary directory, subprocesses lower
RLIMIT_FSIZE first, and the database simulation caps SQLite's page count. On Linux as root a
small tmpfs could be mounted instead; macOS hdiutil needs privileges this script does not use.

    uv run --no-sync python scripts/simulate_disk_full.py
"""
from __future__ import annotations

import asyncio
import json
import logging
import os
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

CHILD_FILE_LIMIT = """
import resource, signal, sqlite3, sys
signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
limit = int(sys.argv[1])
resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
path = sys.argv[2]
db = sqlite3.connect(path)
db.execute("pragma journal_mode = wal")
db.execute("create table event_body (sha text primary key, body blob)")
error = None
for i in range(1000):
    try:
        with db:
            db.execute("insert into event_body values (?, ?)", (str(i), b"x" * 128 * 1024))
    except Exception as exc:
        error = f"{type(exc).__name__}: {exc}"
        break
print(error or "no error")
"""

CHILD_TEMP_SORT = """
import os, resource, signal, sqlite3, sys
signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
limit = int(sys.argv[1])
resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
os.environ["TMPDIR"] = sys.argv[2]
mode = sys.argv[3]
db = sqlite3.connect(":memory:")
db.execute(f"pragma temp_store = {mode}")
db.execute("pragma cache_size = 1")
db.execute("create table big (x blob)")
for _ in range(200):
    db.execute("insert into big values (?)", (os.urandom(10000),))
try:
    db.execute("select count(*) from (select x from big order by x)").fetchone()
    print("ok")
except Exception as exc:
    print(f"{type(exc).__name__}: {exc}")
"""


def run_child(source: str, *args: str) -> str:
    result = subprocess.run([sys.executable, "-c", source, *args], capture_output=True, text=True, check=True)
    return result.stdout.strip()


async def turn_simulation() -> None:
    import httpx

    from nexus.llmhub.types import Done, PartDone, Text
    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    class Scripted:
        name = "scripted"

        def __init__(self) -> None:
            self.replies: list[list[object]] = []
            self.gate: asyncio.Event | None = None

        def body(self, req):
            return {"model": req.model}

        async def stream(self, req):
            if self.gate is not None:
                await self.gate.wait()
            for part in self.replies.pop(0):
                yield PartDone(part)
            yield Done("end_turn")

    import nexus.runtime as runtime_module

    provider = Scripted()
    runtime_module.provider_for = lambda ref: (provider, ref.partition("/")[2])
    store = Store(Path(os.environ["NEXUS10_HOME"]) / "nexus.db")
    store.set_preference("model.last", "scripted/m")
    rt = make_runtime(store)
    rt.background_requests = False
    app = build_app(rt, token="sim", url="http://sim")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://sim",
                               headers={"authorization": "Bearer sim"})
    workspace = Path(tempfile.mkdtemp(prefix="nexus-disk-ws-"))
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    db = store.db
    db.execute("pragma journal_mode = delete")  # so the cap fails the main file rather than only a WAL frame
    gate = asyncio.Event()
    provider.gate = gate
    provider.replies = [[Text("a" * 400_000)]]
    response = await client.post(f"/api/session/{session}/prompt", json={"text": "keep me"})
    print(f"prompt accepted: HTTP {response.status_code}")
    pages = db.execute("pragma page_count").fetchone()[0]
    db.execute(f"pragma max_page_count = {pages + 1}")  # the volume is now too small for the turn's writes
    gate.set()
    for _ in range(1000):
        if session not in rt.turns:
            break
        await asyncio.sleep(0.01)
    errors = [event["data"] for event in store.events(session) if event["type"] == "session.error"]
    turn = store.turns_for_session(session)[-1]
    print(json.dumps({"session.error": errors[-1] if errors else None, "turn_status": turn["status"],
                      "turn_error_kind": (turn.get("error") or {}).get("kind")}, indent=1))
    db.execute("pragma max_page_count = 1000000")  # space is free again
    provider.gate = None
    provider.replies = [[Text("continued")]]
    continued = await client.post(f"/api/session/{session}/continue")
    print(f"continue: HTTP {continued.status_code}")
    for _ in range(1000):
        if session not in rt.turns:
            break
        await asyncio.sleep(0.01)
    print("messages:", [message.message.parts[0].text[:20] for message in store.messages(session)])
    await rt.shutdown()


def main() -> None:
    from nexus import diskspace

    with tempfile.TemporaryDirectory(prefix="nexus-disk-sim-") as scratch:
        root = Path(scratch)
        logging.basicConfig(level=logging.WARNING, format="log: %(message)s")
        file_error = run_child(CHILD_FILE_LIMIT, str(4 * 1024 * 1024), str(root / "limited.db"))
        print(f"size-limited file write: {file_error}; classified disk_full="
              f"{diskspace.is_disk_full_error(sqlite3.OperationalError(file_error))}")
        temp_dir = root / "tmp"
        temp_dir.mkdir()
        file_sort = run_child(CHILD_TEMP_SORT, str(1024 * 1024), str(temp_dir), "file")
        memory_sort = run_child(CHILD_TEMP_SORT, str(1024 * 1024), str(temp_dir), "memory")
        print(f"temp_store=file large sort under a 1 MB file limit: {file_sort}")
        print(f"temp_store=memory large sort under the same limit: {memory_sort}")
        home = root / "home"
        nexus_home = home / "nexus10"
        nexus_home.mkdir(parents=True, mode=0o700)
        os.environ["HOME"] = str(home)
        os.environ["NEXUS10_HOME"] = str(nexus_home)
        asyncio.run(turn_simulation())
        diskspace.reset_for_tests()


if __name__ == "__main__":
    main()
