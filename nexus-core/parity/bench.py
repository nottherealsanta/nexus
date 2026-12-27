"""Time a Core over HTTP on a copy of a database, and compare what several Cores answer on it.

    uv run python parity/bench.py --db DB --core python --core "path/to/nexus serve" [--sessions 40] [--seconds 10]

Each Core gets its own copy of the database (a clone where the file system can) in the same scratch home, one after the
other: no sign-ins, MCP servers, automations or network. With two Cores or more, their answers to the same requests are
compared as JSON; differences are listed by path, never by value, since the database may be a real one.
A synthetic database: `uv run python -m nexus.bench.fixture --help`.
"""

from __future__ import annotations

import argparse
import json
import random
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import httpx
from fake_provider import FakeProvider
from harness import Core

QUERIES = ("error", "parser test", "worktree merge", "sqlite", "voice", "zzzz-nothing")
#: The machine and the moment, not the database.
VOLATILE = re.compile(r"\.(disk_?\w*|free\w*|rss\w*|pid|uptime\w*|started_ago|checked_at|generated\w*|now|elapsed\w*)\b")


def snapshot(source: Path, target: Path) -> None:
    """A consistent copy of a database that may be in use."""
    with sqlite3.connect(f"file:{source}?mode=ro", uri=True) as old, sqlite3.connect(target) as new:
        old.backup(new, pages=20000)


def clone(source: Path, target: Path) -> None:
    if subprocess.run(["cp", "-c", str(source), str(target)], capture_output=True, check=False).returncode:
        shutil.copyfile(source, target)


def percentile(values: list[float], q: float) -> float:
    ordered = sorted(values)
    return round(ordered[min(len(ordered) - 1, int(q * len(ordered)))], 1)


def process(pid: int) -> tuple[float, float]:
    """`(resident MiB, CPU seconds)`"""
    rss, cpu = subprocess.run(["ps", "-o", "rss=,time=", "-p", str(pid)], capture_output=True, text=True, check=True).stdout.split()
    seconds = 0.0
    for part in cpu.split(":"):
        seconds = seconds * 60 + float(part)
    return int(rss) / 1024, seconds


def differences(a: Any, b: Any, path: str = "") -> list[str]:
    if VOLATILE.search(path):
        return []
    if isinstance(a, dict) and isinstance(b, dict):
        out = [f"{path}.{k} only in one" for k in a.keys() ^ b.keys() if not VOLATILE.search(f"{path}.{k}")]
        if not out and list(a) != list(b):
            out.append(f"{path} key order")
        return out + [d for k in a if k in b for d in differences(a[k], b[k], f"{path}.{k}")]
    if isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            return [f"{path} length {len(a)} and {len(b)}"]
        return [d for x, y in zip(a, b, strict=True) for d in differences(x, y, f"{path}[]")]
    if type(a) is not type(b) or a != b:
        return [f"{path} ({type(a).__name__}, {type(b).__name__})"]
    return []


class Run:
    def __init__(self, core: Core) -> None:
        self.core = core
        self.client = httpx.Client(base_url=f"http://127.0.0.1:{core.port}", timeout=120, trust_env=False,
                                   headers={"authorization": f"Bearer {core.token}"})
        self.times: dict[str, list[float]] = {}
        self.errors: Counter[str] = Counter()
        self.lock = threading.Lock()

    def get(self, label: str, path: str, **params: Any) -> Any:
        started = time.perf_counter()
        response = self.client.get(path, params=params or None)
        body = response.content
        elapsed = (time.perf_counter() - started) * 1000
        with self.lock:
            self.times.setdefault(label, []).append(elapsed)
            if response.status_code >= 400:
                self.errors[f"{label} {response.status_code}"] += 1
        return [response.status_code, json.loads(body) if "json" in response.headers.get("content-type", "") else len(body)]

    def answers(self, sessions: list[str]) -> dict[str, Any]:
        """The same requests in the same order for every Core."""
        out = {"session": self.get("session list", "/api/session"), "project": self.get("project list", "/api/project"),
               "archived": self.get("archived list", "/api/session", archived="only"),
               "snapshot": self.get("snapshot", "/api/snapshot")}
        for _ in range(9):  # the first of each reads a cold file
            self.get("session list", "/api/session")
            self.get("archived list", "/api/session", archived="only")
            self.get("snapshot", "/api/snapshot")
        for query in QUERIES:
            out[f"search {query}"] = self.get("search", "/api/search", q=query)
        for sid in sessions:
            base = f"/api/session/{sid}"
            out[f"{sid} one"] = self.get("session", base)
            out[f"{sid} open"] = self.get("open", f"{base}/open")
            out[f"{sid} messages"] = self.get("messages", f"{base}/message", limit=200)
            out[f"{sid} turns"] = self.get("turns", f"{base}/turn", limit=200)
            for name in ("snapshot", "tree", "usage", "context", "checks"):
                out[f"{sid} {name}"] = self.get(f"session {name}", f"{base}/{name}")
            out[f"{sid} export"] = self.get("export", f"{base}/export", format="json")
        return out

    def load(self, sessions: list[str], seconds: float, clients: int = 8) -> float:
        """Several clients browsing at once; requests for each second."""
        stop, done = time.monotonic() + seconds, Counter()

        def browse(seed: int) -> None:
            rng = random.Random(seed)
            while time.monotonic() < stop:
                sid = rng.choice(sessions)
                self.get("load: open", f"/api/session/{sid}/open")
                self.get("load: session list", "/api/session")
                self.get("load: search", "/api/search", q=rng.choice(QUERIES))
                done[seed] += 3

        with ThreadPoolExecutor(clients) as pool:
            list(pool.map(browse, range(clients)))
        return done.total() / seconds


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--db", type=Path, required=True)
    parser.add_argument("--core", action="append", required=True)
    parser.add_argument("--sessions", type=int, default=40)
    parser.add_argument("--seconds", type=float, default=10)
    parser.add_argument("--seed", type=int, default=1)
    args = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix="nx-bench-", dir="/tmp")).resolve()
    fake, results, answers = FakeProvider(), [], []
    try:
        master = root / "master.db"
        snapshot(args.db, master)
        with sqlite3.connect(master) as db:
            rows = db.execute("select session_id, count(*) n from message group by session_id order by n desc").fetchall()
        rng = random.Random(args.seed)
        largest = [r[0] for r in rows[:5]]
        sessions = largest + rng.sample([r[0] for r in rows[5:]], min(len(rows) - 5, max(0, args.sessions - 5)))
        for command in args.core:
            home, user, work = root / "home", root / "user", root / "work"
            for folder in (home, user, work):
                shutil.rmtree(folder, ignore_errors=True)
                folder.mkdir(mode=0o700)
            clone(master, home / "nexus.db")
            core = Core(command, user, home, work, fake, {})
            started = time.perf_counter()
            core.start()
            ready = time.perf_counter() - started
            try:
                time.sleep(3)  # startup work settles
                fresh_rss, _ = process(core.process.pid)
                run = Run(core)
                got = run.answers(sessions)
                idle_rss, cpu = process(core.process.pid)
                rate = run.load(sessions, args.seconds) if args.seconds else 0.0
                rss, cpu_after = process(core.process.pid)
            finally:
                core.stop()
            answers.append(got)
            results.append({"core": command, "ready_s": round(ready, 2), "requests_s": round(rate, 1),
                            "rss_mib": [round(fresh_rss), round(idle_rss), round(rss)], "cpu_s_under_load": round(cpu_after - cpu, 1),
                            "errors": dict(run.errors),
                            "ms": {k: [len(v), percentile(v, .5), percentile(v, .95), round(max(v), 1)] for k, v in run.times.items()}})
    finally:
        fake.close()
        shutil.rmtree(root, ignore_errors=True)
    for r in results:
        print(f"\n{r['core']}\n  ready {r['ready_s']} s · {r['requests_s']} requests/s · memory {r['rss_mib'][0]} at start, "
              f"{r['rss_mib'][1]} after the answers, {r['rss_mib'][2]} under load, MiB · cpu under load {r['cpu_s_under_load']} s · errors {r['errors'] or 'none'}")
    labels = list(results[0]["ms"])
    print("\n" + f"{'median / p95 ms':<22}" + "".join(f"{r['core'].split('/')[-1][:22]:>24}" for r in results))
    for label in labels:
        cells = [r["ms"].get(label) for r in results]
        print(f"{label:<22}" + "".join(f"{f'{c[1]} / {c[2]}' if c else '-':>24}" for c in cells))
    for other, got in zip(results[1:], answers[1:], strict=True):
        found: Counter[str] = Counter()
        unequal = 0
        for key, value in answers[0].items():
            diffs = differences(value, got[key], key.split(" ", 1)[-1] if key.startswith("ses_") else key)
            unequal += bool(diffs)
            found.update(set(diffs))
        print(f"\nanswers: {len(answers[0]) - unequal} of {len(answers[0])} equal ({results[0]['core']} and {other['core']})")
        for text, count in found.most_common(40):
            print(f"  {count:>5}  {text}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
