"""Upkeep on an aged synthetic database: what each Core deletes, compacts, archives and keeps.

    uv run python parity/upkeep.py build OUT
    uv run python parity/upkeep.py compare DB --rust target/release/nexus
    uv run python parity/upkeep.py kill DB --rust target/release/nexus
    uv run python parity/upkeep.py soak DB --rust target/release/nexus --minutes 60

The jobs run through their real entry points (the daemon's own retention and auto-archive tasks, `nexus db
compact`), tuned only by the existing environment settings. Synthetic data, scratch homes and a fake provider only.
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import dataclasses
import hashlib
import itertools
import json
import os
import random
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import time
import zlib
from pathlib import Path
from typing import Any

from fake_provider import FakeProvider, Reply
from harness import RESPONSES, Core, make_home

DAY = 86400.0
ERROR = '{"message": "boom"}'
#: Ages on both sides of every limit (auto-archive 1 h, compaction 1 d, mutations 7 d, events 10/14 d, turns
#: 20/30 d). The margins keep a run's own duration from moving a session across a limit.
#: Use a database within half an hour of building it: the youngest ages cross a limit after that.
AGES = [120, 1200, 7200, DAY - 3600, DAY + 3600, 7 * DAY - 3600, 7 * DAY + 3600, 10 * DAY - 3600, 10 * DAY + 3600,
        14 * DAY - 3600, 14 * DAY + 3600, 20 * DAY + 3600, 30 * DAY - 3600, 30 * DAY + 3600, 90 * DAY]
TIMES = ("created", "updated", "time", "started", "finished", "since", "first_output_at", "wire_started", "asked_at",
         "replied_at", "expires", "accepted", "resolved", "seen_at")
PROFILES: dict[str, dict[str, str]] = {
    "default": {},
    "pressure": {"NEXUS10_WIRE_PAYLOAD_BYTES": str(1 << 20), "NEXUS10_EVENT_RETENTION_BYTES": str(1 << 19),
                 "NEXUS10_EVENT_RETENTION_DAYS": "10", "NEXUS10_KEEP_TURNS": "3", "NEXUS10_TURN_RETENTION_DAYS": "20",
                 "NEXUS10_RETENTION_BATCH_SIZE": "300", "NEXUS10_RECLAIM_THRESHOLD_BYTES": "65536",
                 "NEXUS10_WIRE_DEBUG_RETENTION_DAYS": "0.01"},
}
COMMON = {"NEXUS10_RETENTION_ANNOUNCE_SECONDS": "0"}  # every working pass records its summary
DDL = """
create table if not exists session_seen (session_id text primary key references session(id) on delete cascade,
  seen_at real not null, seen_turn text);
create table if not exists session_review (session_id text primary key references session(id) on delete cascade,
  since real, reason text, merged_head text);
create table if not exists pending_input (id text primary key, session_id text not null references session(id)
  on delete cascade, mode text not null, parts text not null, created real not null, position integer not null,
  state text not null, message_id text, turn_id text, event_id integer, origin text);
create index if not exists pending_input_session on pending_input(session_id, state, position);
create table if not exists input_hold (session_id text primary key references session(id) on delete cascade);
"""


def build(out: Path, sessions: int, big_turns: int) -> None:
    from nexus.bench import fixture

    home = out.parent / "build-home"
    home.mkdir(parents=True, exist_ok=True)
    os.environ["NEXUS10_HOME"] = str(home)
    scale = dataclasses.replace(fixture.SCALES["small"], sessions=sessions, big_turns=big_turns, turns_max=6,
                                children_every=5, wire_every=2, wire_kb=60, huge_every=50, tree_files=10)
    fixture.generate(out, scale)
    db = sqlite3.connect(out)
    db.row_factory = sqlite3.Row
    db.execute("pragma foreign_keys = on")
    db.executescript(DDL)
    with db:
        age(db, random.Random(7))
    db.execute("pragma wal_checkpoint(truncate)")
    print(f"{out}: {out.stat().st_size >> 20} MiB,",
          {t: db.execute(f"select count(*) from {t}").fetchone()[0] for t in ("session", "event", "turn", "message")})
    db.close()
    shutil.rmtree(home)


def age(db: sqlite3.Connection, rng: random.Random) -> None:
    now = time.time()
    parents = {r["id"]: r["parent_id"] for r in db.execute("select id, parent_id from session order by rowid")}
    roots = [sid for sid, parent in parents.items() if parent is None]
    ages = {sid: AGES[i % len(AGES)] for i, sid in enumerate(roots)}
    ages[roots[0]] = 90 * DAY  # the big session: more turns than a session keeps
    for sid, parent in parents.items():
        if parent:
            ages[sid] = ages[parent]
    # A recent child under an old root keeps the whole tree unarchived.
    young = [sid for sid, parent in parents.items() if parent and ages[sid] > 7 * DAY][::4]
    ages.update(dict.fromkeys(young, 120))
    tables = [r[0] for r in db.execute("select name from sqlite_master where type = 'table'"
                                       " and name not like 'search_index%'")]
    for table in tables:
        columns = [c["name"] for c in db.execute(f"pragma table_info({table})")]
        times = [c for c in columns if c in TIMES]
        if table == "session":
            db.executemany("update session set created = ?, updated = ? where id = ?",
                           [(now - s - 60, now - s, sid) for sid, s in ages.items()])
        elif "session_id" in columns and times:
            sets = ", ".join(f"{c} = {c} - ?" for c in times)
            db.executemany(f"update {table} set {sets} where session_id = ?",
                           [(*[s] * len(times), sid) for sid, s in ages.items()])
    db.execute("update event_body set created = ?", (now - 90 * DAY,))
    turns = [r["id"] for r in db.execute("select id from turn order by rowid")]
    for i, turn in enumerate(turns):
        if i % 11 == 3:
            db.execute("update turn set status = 'failed', error = ? where id = ?", (ERROR, turn))
        elif i % 13 == 5:
            db.execute("update turn set status = 'interrupted' where id = ?", (turn,))
    picks = iter([sid for sid in roots[1:] if ages[sid] > DAY][::3])
    unseen = set()
    for kind in ("running", "recovery", "tool", "wait", "job", "keep", "pending", "archived", "legacy", "manager",
                 "unseen-finished", "unseen-failed"):
        for sid in itertools.islice(picks, 2):
            protect(db, kind, sid, now - ages[sid])
            if kind.startswith("unseen"):
                unseen.add(sid)
    for sid in roots:  # everything else has been seen
        if sid not in unseen:
            last = db.execute("select id from turn where session_id = ? and finished is not null"
                              " order by started desc limit 1", (sid,)).fetchone()
            db.execute("insert or ignore into session_seen values (?, ?, ?)", (sid, now, last and last[0]))
    for sid in [s for s in roots if ages[s] < DAY][::5]:
        db.execute("update session set archived = 1 where id = ? or parent_id = ?", (sid, sid))
    # Rows written before payloads were measured and images were stored by reference.
    db.execute("update event set payload_bytes = -1, stored_bytes = 0 where id % 17 = 0 and body_sha is null")
    image = "data:image/png;base64," + base64.b64encode(b"\x89PNG\r\n\x1a\n" + rng.randbytes(40_000)).decode()
    users = db.execute("select id, parts from message where role = 'user' order by rowid").fetchall()
    for row in users[::23]:
        parts = json.loads(row["parts"]) + [{"type": "image", "data_url": image, "name": "shot.png"}]
        db.execute("update message set parts = ? where id = ?", (json.dumps(parts), row["id"]))
    for i, seconds in enumerate((DAY, 6 * DAY, 8 * DAY, 30 * DAY)):
        for state in ("completed", "pending"):
            at = now - seconds
            done = state == "completed"
            db.execute("insert into mutation values (?, 'f', 'op', ?, ?, ?, 200, '{}', null, null, ?, ?)",
                       (f"key-{i}-{state}", roots[i], at, state, at if done else None, at + 7 * DAY if done else None))


def protect(db: sqlite3.Connection, kind: str, sid: str, at: float) -> None:
    turn = db.execute("select id from turn where session_id = ? order by rowid desc limit 1", (sid,)).fetchone()
    tid = turn[0] if turn else None
    if kind == "running":
        db.execute("update turn set status = 'running', finished = null where id = ?", (tid,))
    elif kind == "recovery":
        db.execute("update turn set status = 'interrupted', recovery = 'pending' where id = ?", (tid,))
    elif kind == "tool":
        db.execute("insert into turn_tool (turn_id, session_id, call_id, name, state, started) values"
                   " (?, ?, 'open-call', 'bash', 'started', ?)", (tid, sid, at))
    elif kind == "wait":
        db.execute("insert into wait_record values (?, 'question', 'q1', '{}', null, ?, null)", (sid, at))
    elif kind == "job":
        db.execute("insert into bash_job values (?, 'job_1', '{}', null)", (sid,))
    elif kind == "keep":
        db.execute("update session_diagnostics set keep = 1 where session_id = ?", (sid,))
    elif kind == "pending":
        db.execute("insert into pending_input (id, session_id, mode, parts, created, position, state) values"
                   " (?, ?, 'queue', '[{\"type\": \"text\", \"text\": \"later\"}]', ?, 1, 'pending')",
                   (f"inp_{sid[-12:]}", sid, at))
        db.execute("insert into input_hold values (?)", (sid,))
    elif kind == "archived":
        db.execute("update session set archived = 1 where id = ? or parent_id = ?", (sid, sid))
    elif kind == "legacy":
        db.execute("delete from session_diagnostics where session_id = ?", (sid,))
    elif kind == "manager":
        db.execute("update session set kind = 'manager' where id = ?", (sid,))
    elif kind == "unseen-failed":
        db.execute("update turn set status = 'failed', error = ? where id = ?", (ERROR, tid))


# -- running a Core ------------------------------------------------------------

ID = re.compile(r"\b([a-z]{3})_[0-9a-f]{19}\b")


def generated_ids(source: Path) -> set[str]:
    with contextlib.closing(sqlite3.connect(f"file:{source}?mode=ro", uri=True)) as db:
        return {m[0] for line in db.iterdump() for m in ID.finditer(line)}


class Rig:
    """A scratch home holding a copy of the database, and one Core on it."""

    def __init__(self, root: Path, source: Path, command: str, env: dict[str, str], fake: FakeProvider,
                 config: str = "") -> None:
        shutil.rmtree(root, ignore_errors=True)
        root.mkdir(parents=True, mode=0o700)
        user, self.home, work = make_home(root)
        if config:
            with open(self.home / "config.toml", "a") as out:
                out.write(config)
        self.db = self.home / "nexus.db"
        shutil.copyfile(source, self.db)
        self.known = generated_ids(source)
        self.core = Core(command, user, self.home, work, fake, {**COMMON, **env})

    def progress(self) -> tuple:
        try:
            with contextlib.closing(sqlite3.connect(f"file:{self.db}?mode=ro", uri=True)) as db:
                row = db.execute(
                    "select (select count(*) from event where type != 'log.retention'),"
                    " (select count(*) from event where payload_state = 'expired'), (select count(*) from turn),"
                    " (select count(*) from session where archived = 1), (select count(*) from mutation),"
                    " (select count(*) from event_body), (select count(*) from artifact),"
                    " (select pending_events + payload_cursor + turn_link_cursor + tool_output_cursor + image_cursor"
                    " + indexes_ready from storage_metrics)").fetchone()
                return (*row, db.execute("pragma freelist_count").fetchone()[0])
        except sqlite3.OperationalError:
            return ()

    def settle(self, quiet: float = 12, limit: float = 400) -> float:
        """Wait until upkeep stops changing the database; returns how long it kept working."""
        start = changed = time.time()
        last: tuple = ()
        while time.time() - start < limit:
            now = self.progress()
            if now != last:
                last, changed = now, time.time()
            if time.time() - changed >= quiet:
                return changed - start
            if self.core.process and self.core.process.poll() is not None:
                raise RuntimeError(self.core.log.read_text()[-3000:])
            time.sleep(0.2)
        raise RuntimeError(f"upkeep did not settle in {limit}s: {last}")


def integrity(path: Path) -> list[str]:
    with contextlib.closing(sqlite3.connect(path)) as db:
        out = [r[0] for r in db.execute("pragma integrity_check")]
        out += [f"foreign key: {tuple(r)}" for r in db.execute("pragma foreign_key_check")]
        try:
            db.execute("insert into search_index(search_index, rank) values('integrity-check', 1)")
        except sqlite3.DatabaseError as error:
            out.append(f"fts: {error}")
        db.rollback()
        metrics = db.execute("select event_count, body_count, pending_events from storage_metrics").fetchone()
        real = db.execute("select (select count(*) from event), (select count(*) from event_body),"
                          " (select count(*) from event where payload_bytes < 0)").fetchone()
        if metrics != real:
            out.append(f"storage_metrics {metrics} but {real}")
        lost = db.execute("select count(*) from event where body_sha is not null and body_sha not in"
                          " (select sha from event_body)").fetchone()[0]
        if lost:
            out.append(f"{lost} events with a missing body")
        lost = db.execute("select count(*) from event_body_child where child not in (select sha from event_body)"
                          " or parent not in (select sha from event_body)").fetchone()[0]
        if lost:
            out.append(f"{lost} dangling body links")
    return out


SIZES = ("payload_bytes", "stored_bytes", "event_stored_bytes", "raw_bytes")


def dump(rig: Rig, started: float) -> dict[str, list[str]]:
    """Every table as sorted lines; times written during the run and random ids are replaced."""
    ids: dict[str, str] = {}

    def clean(value: Any) -> str:
        if isinstance(value, bytes):
            value = hashlib.sha256(value).hexdigest()
        text = value if isinstance(value, str) else json.dumps(value)
        text = text.replace(str(rig.home.parent), "<root>")
        # Ids made during the run are random: number them by first appearance.
        text = ID.sub(lambda m: m[0] if m[0] in rig.known else ids.setdefault(m[0], f"<{m[1]}{len(ids)}>"), text)
        text = re.sub(r"\b1\d{9}(\.\d+)?", lambda m: "<now>" if float(m[0]) >= started - 5 else m[0], text)
        return re.sub(r'("(?:elapsed_ms|free_disk_bytes|disk_free_bytes|db_bytes|wal_bytes|database_bytes|retained_bytes|payload_bytes|stored_event_bytes|after_bytes|file_bytes|page_count)": ?)[\d.]+',
                      r"\1<n>", text)

    out: dict[str, list[str]] = {}
    with contextlib.closing(sqlite3.connect(f"file:{rig.db}?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        for name, sql in db.execute("select name, sql from sqlite_master where type = 'table' order by name").fetchall():
            if name in ("search_index_data", "search_index_idx", "search_index_content", "search_index_docsize",
                        "search_index_config", "sqlite_sequence"):
                continue
            order = "" if "WITHOUT ROWID" in (sql or "").upper() else " order by rowid"
            lines = []
            for found in db.execute(f'select * from "{name}"{order}'):
                row = dict(found)
                if name == "event_body":
                    if row["encoding"].endswith("zlib"):
                        row["body"] = zlib.decompress(row["body"]).decode(errors="replace")
                    row.pop("stored_bytes")  # the two compressors need not agree on bytes; checked in the metrics
                # Byte counts vary with how many digits a time printed with; `integrity` checks the totals.
                lines.append(" | ".join(f"{k}={'<bytes>' if k in SIZES and v > 0 else clean(v)}" for k, v in row.items()))
            out[name] = lines
        out["(schema)"] = [f"{r[0]} {r[1]}" for r in db.execute("select type, name from sqlite_master order by 1, 2")]
        out["(pragmas)"] = [f"{p}={db.execute(f'pragma {p}').fetchone()[0]}"
                            for p in ("user_version", "auto_vacuum", "freelist_count")]
        # Not compared: deflate output and printed times differ by some bytes, so the file by some pages.
        pages = db.execute("pragma page_count").fetchone()[0]
        print(f"  pages: {pages}")
    out["(files)"] = sorted(
        clean(f"{p.relative_to(rig.home)} {hashlib.sha256(p.read_bytes()).hexdigest()[:16]}")
        for p in rig.home.rglob("*")
        if p.is_file() and p.relative_to(rig.home).parts[0] not in ("cache", "logs")
        and ".db" not in p.name and not p.name.startswith(("daemon", ".")) and p.name not in ("auth.json", "config.toml"))
    return out


def report(label: str, a: dict[str, list[str]], b: dict[str, list[str]], skip: tuple[str, ...] = ()) -> int:
    bad = 0
    for name in sorted(a.keys() | b.keys()):
        x, y = a.get(name, []), b.get(name, [])
        if name in skip or x == y:
            continue
        bad += 1
        print(f"  DIFF {label} {name}: {len(x)} and {len(y)} rows")
        pairs = enumerate(itertools.zip_longest(x, y, fillvalue=""))
        for i, (p, q) in itertools.islice(((i, pq) for i, pq in pairs if pq[0] != pq[1]), 3):
            at = next((n for n, (c, d) in enumerate(zip(p, q)) if c != d), min(len(p), len(q)))
            print(f"    row {i}\n      a: {p[max(0, at - 150):at + 200]}\n      b: {q[max(0, at - 150):at + 200]}")
    return bad


def summary(rig: Rig) -> str:
    with contextlib.closing(sqlite3.connect(f"file:{rig.db}?mode=ro", uri=True)) as db:
        def one(sql: str) -> int:
            return db.execute(sql).fetchone()[0]

        events = dict(db.execute("select type, count(*) from event where type in ('log.retention', 'session.compacted',"
                                 " 'session.archived') group by 1").fetchall())
        expired = one("select count(*) from event where payload_state = 'expired'")
        return (f"events={one('select count(*) from event')} expired={expired} turns={one('select count(*) from turn')}"
                f" archived={one('select count(*) from session where archived=1')}"
                f" bodies={one('select count(*) from event_body')} artifacts={one('select count(*) from artifact')}"
                f" mutations={one('select count(*) from mutation')} floor={one('select floor from log')}"
                f" free={one('pragma freelist_count')} {events}")


def settled_run(rig: Rig) -> float:
    rig.core.start()
    try:
        return rig.settle()
    finally:
        rig.core.stop()


def compare(args: argparse.Namespace, fake: FakeProvider) -> int:
    bad = 0
    print("source integrity:", integrity(args.db))
    for profile in args.profiles.split(","):
        env = PROFILES[profile]
        results = {}
        started = time.time()
        for name, command in (("python", "python"), ("rust", f"{args.rust} serve")):
            # The same path for both: the Core hashes paths into what it stores.
            rig = Rig(args.work / f"cmp-{profile}", args.db, command, env, fake)
            seconds = settled_run(rig)
            first = dump(rig, started)
            print(f"[{profile}] {name}: worked {seconds:.1f}s; {summary(rig)}\n  integrity: {integrity(rig.db)}")
            settled_run(rig)
            second = dump(rig, started)
            changed = sorted(t for t in first.keys() | second.keys() if first.get(t) != second.get(t))
            print(f"  second run: {summary(rig)}; integrity {integrity(rig.db)}\n  second run changed: {changed}")
            # `nexus db compact`, the offline upkeep job, with the daemon stopped.
            cli = [sys.executable, "-m", "nexus"] if command == "python" else [str(args.rust)]
            done = subprocess.run([*cli, "db", "compact", "--apply"], env=rig.core.env, capture_output=True, text=True,
                                  cwd=rig.home, check=False)
            offline = json.loads(done.stdout) if done.returncode == 0 else {"failed": done.stderr[-600:]}
            print("  db compact:", {k: v for k, v in offline.items() if k not in ("backup", "path", "generation")})
            results[name] = (first, second, dump(rig, started), integrity(rig.db))
            shutil.rmtree(rig.home.parent)
        py, rs = results["python"], results["rust"]
        for stage, i in (("first", 0), ("second", 1), ("compacted", 2)):
            bad += report(f"[{profile}] {stage} (python, rust)", py[i], rs[i])
        print(f"[{profile}] compacted integrity: python {py[3]}, rust {rs[3]}")
    print("differences:", bad)
    return int(bad > 0)


def kill(args: argparse.Namespace, fake: FakeProvider) -> int:
    env = {"NEXUS10_RETENTION_BATCH_SIZE": "100", "NEXUS10_RETENTION_CATCHUP_DELAY_SECONDS": "0.3",
           "NEXUS10_RETENTION_STARTUP_DELAY_SECONDS": "0.5"}
    rust = f"{args.rust} serve"
    started = time.time()
    rig = Rig(args.work / "kill", args.db, rust, env, fake)
    total = settled_run(rig)
    reference = dump(rig, started)
    print(f"uninterrupted: worked {total:.1f}s; {summary(rig)}")
    rig = Rig(args.work / "kill", args.db, rust, env, fake)
    rng = random.Random(args.seed)
    for n in range(args.kills):
        rig.core.start()
        before = rig.progress()
        # The first two as the first pass starts; the rest after a random share of the work.
        wait = (0.45, 0.6)[n] if n < 2 else rng.uniform(0.6, max(1.0, 1.6 * total / args.kills))
        time.sleep(wait)
        rig.core.stop(crash=True)
        print(f"kill {n + 1} after {wait:.2f}s: changed={before != rig.progress()} {summary(rig)}"
              f" integrity={integrity(rig.db)}")
    settled_run(rig)
    final = dump(rig, started)
    print(f"after the kills: {summary(rig)}; integrity {integrity(rig.db)}")
    # Pass records and event numbers depend on how the work was cut up.
    bad = report("(uninterrupted, killed)", reference, final, skip=("event", "log", "(pragmas)", "preference"))

    def rows(lines: list[str]) -> list[str]:
        return sorted(re.sub(r"^id=\S+ \| |seq=\S+ \| |time=\S+ \| ", "", line) for line in lines
                      if "type=log.retention " not in line and "type=session.compacted " not in line)

    bad += report("(uninterrupted, killed) events without ids", {"event": rows(reference["event"])},
                  {"event": rows(final["event"])})
    print("differences:", bad)
    return int(bad > 0)


# -- the long run --------------------------------------------------------------


def footprint(pid: int) -> float:
    """macOS's physical footprint in MiB."""
    out = subprocess.run(["footprint", "-f", "bytes", "-p", str(pid)], capture_output=True, text=True, check=False).stdout
    found = re.search(r"Footprint: (\d+) B", out)
    return int(found[1]) / (1 << 20) if found else 0.0


def lines_of(*command: str) -> int:
    return len(subprocess.run(command, capture_output=True, text=True, check=False).stdout.splitlines()) - 1


def soak(args: argparse.Namespace, fake: FakeProvider) -> int:
    import httpx

    env = {"NEXUS10_SESSION_EVENT_IDLE_SECONDS": "90", "NEXUS10_WIRE_SUCCESS_RETENTION_SECONDS": "30",
           "NEXUS10_WIRE_FAILURE_RETENTION_SECONDS": "60", "NEXUS10_KEEP_TURNS": "3",
           "NEXUS10_TURN_RETENTION_DAYS": "0.002", "NEXUS10_MUTATION_RETENTION_DAYS": "0.002",
           "NEXUS10_RETENTION_ANNOUNCE_SECONDS": "60", "NEXUS10_RECLAIM_THRESHOLD_BYTES": "65536"}
    rig = Rig(args.work / "soak", args.db, "python" if args.python else f"{args.rust} serve", env, fake,
              config="\n[sessions]\nauto_archive_idle_seconds = 120\n")
    core = rig.core
    core.start()
    client = httpx.Client(base_url=f"http://127.0.0.1:{core.port}", headers={"authorization": f"Bearer {core.token}"},
                          timeout=60, trust_env=False)
    latencies: list[float] = []
    errors: list[str] = []
    live: list[str] = []
    turns = created = deleted = number = 0

    def call(method: str, path: str, **kw: Any) -> Any:
        start = time.perf_counter()
        response = client.request(method, path, **kw)
        latencies.append((time.perf_counter() - start) * 1000)
        if response.status_code >= 400:
            errors.append(f"{method} {path}: {response.status_code} {response.text[:200]}")
            return None
        return response.json() if response.content else None

    start = minute = time.time()
    print("minute footprint_MiB fds threads wal_MiB db_MiB p50_ms p99_ms max_ms turns created deleted errors", flush=True)
    try:
        while number <= args.minutes:
            if not live or turns % 4 == 0:
                made = call("POST", "/api/session", json={"directory": str(core.work), "model": RESPONSES})
                if made:
                    live.append(made["id"])
                    created += 1
            sid = random.choice(live[-4:])
            fake.add(Reply(text="done " + "x " * 2000))
            call("POST", f"/api/session/{sid}/prompt", json={"text": f"turn {turns} " + "y " * 500})
            deadline = time.time() + 30
            while (call("GET", f"/api/session/{sid}") or {}).get("status") != "idle" and time.time() < deadline:
                time.sleep(0.05)
            turns += 1
            call("GET", "/api/session")
            call("GET", f"/api/session/{sid}/message")
            if len(live) > 12:
                call("DELETE", f"/api/session/{live.pop(0)}")
                deleted += 1
            time.sleep(0.5)
            if time.time() >= minute:
                if core.process.poll() is not None:
                    raise RuntimeError(core.log.read_text()[-3000:])
                pid = core.process.pid
                wal = rig.db.with_name("nexus.db-wal")
                ordered = sorted(latencies) or [0]
                print(f"{number} {footprint(pid):.0f} {lines_of('lsof', '-p', str(pid))}"
                      f" {lines_of('ps', '-M', '-p', str(pid))}"
                      f" {wal.stat().st_size / (1 << 20) if wal.exists() else 0:.1f} {rig.db.stat().st_size / (1 << 20):.1f}"
                      f" {statistics.median(ordered):.1f} {ordered[int(0.99 * (len(ordered) - 1))]:.1f} {ordered[-1]:.0f}"
                      f" {turns} {created} {deleted} {len(errors)}", flush=True)
                latencies.clear()
                number += 1
                minute += 60
    finally:
        core.stop()
    print(f"ran {(time.time() - start) / 60:.1f} min; {summary(rig)}; integrity {integrity(rig.db)}")
    print("errors:", errors[:5])
    print("log ERROR/panic lines:",
          [line for line in core.log.read_text().splitlines() if "ERROR" in line or "panic" in line][:8])
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["build", "compare", "kill", "soak"])
    parser.add_argument("db", type=Path)
    parser.add_argument("--rust", type=lambda p: Path(p).resolve())
    parser.add_argument("--work", type=Path, default=Path("/tmp/nx-upkeep"))
    parser.add_argument("--profiles", default="default,pressure")
    parser.add_argument("--sessions", type=int, default=300)
    parser.add_argument("--big-turns", type=int, default=600)
    parser.add_argument("--kills", type=int, default=8)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--minutes", type=int, default=60)
    parser.add_argument("--python", action="store_true", help="soak the Python Core instead")
    args = parser.parse_args()
    args.db = args.db.resolve()
    args.work = args.work.resolve()
    args.work.mkdir(parents=True, exist_ok=True)
    if args.command == "build":
        build(args.db, args.sessions, args.big_turns)
        return 0
    fake = FakeProvider()
    return {"compare": compare, "kill": kill, "soak": soak}[args.command](args, fake)


if __name__ == "__main__":
    raise SystemExit(main())
