"""A Core process on a scratch home, an HTTP client that records what it sees, and normalization."""
from __future__ import annotations

import base64
import bisect
import contextlib
import fcntl
import hashlib
import itertools
import json
import os
import re
import shlex
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import threading
import time
import zlib
from pathlib import Path
from typing import Any, Callable

import httpx
from fake_provider import FakeProvider, Reply

HERE = Path(__file__).resolve().parent
CORE_DIR = HERE.parent
MODELS = {"openai": "gpt-6-test", "groq": "llama-test", "anthropic": "claude-sonnet-4-5"}
RESPONSES, CHAT, MESSAGES = "openai/gpt-6-test", "groq/llama-test", "claude/claude-sonnet-4-5"

# A scratch path's printed length changes token counts and request Content-Length: keep the resolved base the same
# length on macOS (`/private/tmp/...`) and Linux (`/tmp/...`) and for every uid. Existing goldens were recorded with
# a 20-character base (`/private/tmp/nxp-501`).
_SCRATCH_NAME = f"p{os.getuid() % 1_000_000:06d}"
SCRATCH_PARENT = Path("/tmp") / _SCRATCH_NAME
if len(str(SCRATCH_PARENT.resolve())) < 20:
    SCRATCH_PARENT = Path("/tmp") / (_SCRATCH_NAME + "x" * (20 - len(str(SCRATCH_PARENT.resolve()))))
SCRATCH_BASE = SCRATCH_PARENT.resolve()


def catalog() -> dict:
    def provider(pid: str, model: str) -> dict:
        return {"id": pid, "name": pid, "models": {model: {
            "id": model, "name": model, "tool_call": True, "reasoning": True, "attachment": True,
            "reasoning_options": [{"type": "effort", "values": ["low", "medium", "high"]}],
            "modalities": {"input": ["text", "image"], "output": ["text"]},
            "limit": {"context": 200000, "output": 32000},
            "cost": {"input": 1, "output": 2, "cache_read": 0.1, "cache_write": 1.25}}}}

    return {pid: provider(pid, model) for pid, model in MODELS.items()}


def make_home(root: Path, rust: bool = False) -> tuple[Path, Path, Path]:
    """A scratch HOME, NEXUS10_HOME and workspace with fake credentials and a fresh model catalog."""
    user, home, work = root / "user", root / "home", root / "work"
    for path in (user, home, work, home / "cache"):
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
    (home / ".nexus10-home").write_text("{}\n")
    auth = home / "auth.json"
    auth.write_text(json.dumps({"openai": {"api_key": "sk-fake-openai"}, "groq": {"api_key": "gsk-fake-groq"}}))
    auth.chmod(0o600)
    config = home / "config.toml"
    text = ('[context]\ntitle_models = []\n\n[web]\nsearch_url = "http://search.invalid/search"\n\n'
            '[usage]\nrefresh_minutes = 1440\n')
    if rust:  # the ticket tool is Rust-only; keep it out of parity requests
        text += '\n[tickets]\ntool = false\n'
    config.write_text(text)
    config.chmod(0o600)
    (home / "cache" / "models.dev.json").write_text(json.dumps(catalog()))
    (work / "hello.txt").write_text("alpha\nbeta\ngamma\n")
    (work / "src").mkdir(exist_ok=True)
    (work / "src" / "main.py").write_text("def main():\n    return 'needle'\n")
    (user / ".gitconfig").write_text("[user]\nname = Parity\nemail = parity@example.invalid\n[init]\ndefaultBranch = main\n")
    return user, home, work


@contextlib.contextmanager
def scratch(name: str):
    """A scenario's directory. The path is the same in every run, because the Core hashes paths into what it
    returns; a lock makes a concurrent run of the same scenario wait."""
    base = SCRATCH_BASE
    base.mkdir(mode=0o700, exist_ok=True)
    with open(base / f"{name}.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        root = base / name
        shutil.rmtree(root, ignore_errors=True)
        root.mkdir(mode=0o700)
        try:
            yield root
        finally:
            shutil.rmtree(root, ignore_errors=True)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Core:
    def __init__(self, command: str, user: Path, home: Path, work: Path, fake: FakeProvider, extra_env: dict[str, str]) -> None:
        self.command = [sys.executable, "-m", "nexus", "serve"] if command == "python" else shlex.split(command)
        self.home, self.work, self.port = home, work, free_port()
        self.log = home.parent / "core.log"
        date = "2030-01-02T03:04:05Z"
        self.env = {
            "PATH": "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(user), "USER": "parity", "SHELL": "/bin/bash",
            "LANG": "en_US.UTF-8", "TZ": "UTC", "TMPDIR": str(home),
            "NEXUS10_HOME": str(home), "NEXUS_PORT": str(self.port), "NEXUS_HOST": "127.0.0.1",
            "NEXUS10_DEV": "1", "NEXUS_DEV_PROVIDER_BASE": fake.url,
            "HTTP_PROXY": fake.url, "HTTPS_PROXY": fake.url, "ALL_PROXY": "", "NO_PROXY": "127.0.0.1,localhost",
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-fake", "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_DATE": date, "GIT_COMMITTER_DATE": date, **extra_env}
        if sidecar := os.environ.get("NEXUS_SIDECAR_PYTHON"):  # one without the voice extra (README.md)
            self.env["NEXUS_SIDECAR_PYTHON"] = sidecar
        self.process: subprocess.Popen | None = None
        self.token = ""
        self.version = self.code = ""

    def start(self) -> None:
        info = self.home / "daemon.json"
        info.unlink(missing_ok=True)
        with open(self.log, "a") as log:
            self.process = subprocess.Popen(self.command, cwd=self.home, env=self.env, stdin=subprocess.DEVNULL,
                                            stdout=log, stderr=log, start_new_session=True)
        deadline = time.time() + 60
        while time.time() < deadline:
            try:
                data = json.loads(info.read_text())
                if data.get("pid") == self.process.pid:
                    self.token = data["token"]
                    response = httpx.get(f"http://127.0.0.1:{self.port}/api/info",
                                         headers={"authorization": f"Bearer {self.token}"}, timeout=5, trust_env=False)
                    response.raise_for_status()
                    self.version = response.json().get("version") or ""
                    self.code = response.json().get("code") or ""
                    return
            except (OSError, ValueError, httpx.HTTPError):
                pass
            if self.process.poll() is not None:
                break
            time.sleep(0.05)
        raise RuntimeError(f"Core did not start:\n{self.log.read_text()[-3000:]}")

    def stop(self, *, crash: bool = False) -> None:
        process, self.process = self.process, None
        if process is None:
            return
        if not crash:
            process.terminate()
            try:
                process.wait(10)
            except subprocess.TimeoutExpired:
                pass
        # The group holds whatever the Core started (kernels, jobs, MCP servers).
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        process.wait(10)
        # A Core can replace itself with a detached one (`/api/restart`); this home is ours, so that one is too.
        with contextlib.suppress(OSError, ValueError, KeyError):
            pid = json.loads((self.home / "daemon.json").read_text())["pid"]
            if pid != process.pid:
                os.kill(pid, signal.SIGKILL)


class Events:
    """One SSE subscription, collected on a thread."""

    def __init__(self, core: Core, path: str, headers: dict[str, str] | None = None) -> None:
        self.items: list[dict] = []
        self.status = 0
        self.headers: dict[str, str] = {}
        self.last = time.time()
        self.ready = threading.Event()
        self.closed = False
        self.client = httpx.Client(base_url=f"http://127.0.0.1:{core.port}", timeout=None, trust_env=False,
                                   headers={"authorization": f"Bearer {core.token}", **(headers or {})})
        threading.Thread(target=self._read, args=(path,), daemon=True).start()
        if not self.ready.wait(15):
            raise RuntimeError(f"no events from {path}")

    def _read(self, path: str) -> None:
        try:
            with self.client.stream("GET", path) as response:
                self.status, self.headers = response.status_code, dict(response.headers)
                event: dict[str, Any] = {}
                for line in response.iter_lines():
                    if line.startswith(":"):
                        continue
                    if line:
                        key, _, value = line.partition(": ")
                        event[key] = value
                        continue
                    if "data" in event:
                        event["data"] = parse(event["data"])
                    if event:
                        self.items.append(event)
                        self.last = time.time()
                        self.ready.set()
                    event = {}
        except (httpx.HTTPError, RuntimeError, OSError):
            pass
        finally:
            self.ready.set()

    def quiet(self, seconds: float = 0.4, limit: float = 10) -> None:
        start = time.time()
        while time.time() - max(self.last, start) < seconds and time.time() < start + limit:
            time.sleep(0.05)

    def close(self) -> None:
        self.client.close()


def parse(text: str) -> Any:
    try:
        return json.loads(text)
    except ValueError:
        return text


class Ctx:
    """What a scenario sees. Every call is over HTTP; `obs` is what must be the same for both Cores."""

    def __init__(self, command: str, root: Path, extra_env: dict[str, str] | None = None) -> None:
        self.root = root
        user, home, work = make_home(root, command != "python")
        self.home, self.work = home, work
        self.fake = FakeProvider()
        self.core = Core(command, user, home, work, self.fake, extra_env or {})
        self.obs: list[Any] = []
        self.hits: list[tuple[str, str]] = []
        self.streams: list[Events] = []
        self.main: Events | None = None
        self.ids: list[tuple[str, str]] = []  # (kind, random value) with no recognizable shape

    def start(self) -> None:
        self.core.start()
        self.client = httpx.Client(base_url=f"http://127.0.0.1:{self.core.port}", timeout=30, trust_env=False,
                                   headers={"authorization": f"Bearer {self.core.token}", "accept-encoding": "identity"})
        self.main = self.subscribe("/api/event")

    def subscribe(self, path: str, headers: dict[str, str] | None = None) -> Events:
        self.hits.append(("GET", path.split("?")[0]))
        stream = Events(self.core, path, headers)
        self.streams.append(stream)
        return stream

    def restart(self, *, crash: bool = False, between: Callable[[], None] | None = None) -> None:
        """`between` runs while no Core is up, so its changes to the home are never seen happening."""
        self.flush_events()
        self.core.stop(crash=crash)
        self.note("restart", {"crash": crash})
        if between:
            between()
        self.start()

    def flush_events(self) -> None:
        if self.main is None:
            return
        self.main.quiet()
        self.obs.append({"events": list(self.main.items)})
        self.main.close()
        self.main = None

    def stop(self) -> None:
        for stream in self.streams:
            stream.close()
        self.core.stop()
        self.fake.close()

    def note(self, label: str, value: Any) -> None:
        self.obs.append({"note": label, "value": value})

    def raw(self, method: str, path: str, **kwargs: Any) -> httpx.Response:
        """A request that is not recorded (polling)."""
        self.hits.append((method, path.split("?")[0]))
        return self.client.request(method, path, **kwargs)

    def call(self, method: str, path: str, body: Any = None, *, show: bool = True, **kwargs: Any) -> Any:
        if body is not None:
            kwargs["json"] = body
        response = self.raw(method, path, **kwargs)
        kind = response.headers.get("content-type", "")
        content = response.content
        parsed: Any = None
        if kind.startswith("application/json"):
            parsed = response.json()
        elif content:
            try:
                parsed = content.decode()
            except UnicodeDecodeError:
                parsed = {"base64": base64.b64encode(content).decode()}
        entry = {"request": f"{method} {path}", "status": response.status_code, "type": kind}
        if show:
            entry["body"] = parsed
        self.obs.append(entry)
        return parsed

    def websocket(self, path: str) -> None:
        """A WebSocket handshake without frames to send: the status line, and the close code if Core closes at once."""
        self.hits.append(("WS", path.split("?")[0]))
        with socket.create_connection(("127.0.0.1", self.core.port), timeout=10) as sock:
            sock.sendall((f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{self.core.port}\r\nConnection: Upgrade\r\n"
                          "Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n"
                          "Sec-WebSocket-Key: cGFyaXR5cGFyaXR5cGFyaQ==\r\n\r\n").encode())
            stream = sock.makefile("rb")
            entry: dict[str, Any] = {"request": f"WS {path}", "status": int(stream.readline().split()[1])}
            while stream.readline().strip():
                pass
            if entry["status"] == 101:
                head = stream.read(2)
                if len(head) == 2 and head[0] & 0x0F == 8:
                    entry["close"] = int.from_bytes(stream.read(head[1] & 0x7F)[:2], "big")
        self.obs.append(entry)

    def get(self, path: str, **kw: Any) -> Any:
        return self.call("GET", path, **kw)

    def post(self, path: str, body: Any = None, **kw: Any) -> Any:
        return self.call("POST", path, body, **kw)

    def patch(self, path: str, body: Any = None, **kw: Any) -> Any:
        return self.call("PATCH", path, body, **kw)

    def put(self, path: str, body: Any = None, **kw: Any) -> Any:
        return self.call("PUT", path, body, **kw)

    def delete(self, path: str, **kw: Any) -> Any:
        return self.call("DELETE", path, **kw)

    def wait(self, what: str, check, timeout: float = 30) -> Any:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if value := check():
                return value
            time.sleep(0.05)
        raise RuntimeError(f"timed out waiting for {what}\n{self.core.log.read_text()[-2000:]}")

    def session(self, model: str = RESPONSES, **body: Any) -> str:
        return self.post("/api/session", {"directory": str(self.work), "model": model, **body})["id"]

    def idle(self, sid: str, timeout: float = 30) -> None:
        self.wait("idle", lambda: self.raw("GET", f"/api/session/{sid}").json().get("status") == "idle", timeout)
        if self.main:
            self.main.quiet()

    def prompt(self, sid: str, text: str, *replies: Reply, **body: Any) -> Any:
        if replies:
            self.fake.add(*replies)
        result = self.post(f"/api/session/{sid}/prompt", {"text": text, **body})
        self.idle(sid)
        return result

    def transcript(self, sid: str) -> None:
        self.get(f"/api/session/{sid}/message")


def dump_database(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {}
    db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        schema = db.execute("select type, name, sql from sqlite_master order by type, name").fetchall()
        tables: dict[str, Any] = {}
        for kind, name, sql in schema:
            # Full-text shadow tables hold the tokenized form of rows dumped through the virtual table itself.
            virtual = [n for k, n, s in schema if (s or "").startswith("CREATE VIRTUAL")]
            if kind != "table" or name == "sqlite_sequence" or any(
                    name == f"{v}_{part}" for v in virtual for part in ("data", "idx", "content", "docsize", "config")):
                continue
            cursor = db.execute(f'select * from "{name}"')
            columns = [c[0] for c in cursor.description]
            rows = [dict(zip(columns, row)) for row in cursor]
            for row in rows:
                if name == "event_body":
                    open_body(row)
                for key, value in row.items():
                    if isinstance(value, bytes):
                        row[key] = parse_blob(value)
                    # Byte counts depend on how many digits a time or id printed with; the content is compared itself.
                    elif key.endswith("_bytes") and value > 0:
                        row[key] = "<bytes>"
            if name == "mutation":
                for row in rows:  # a hash of the request's method, path (with its ids) and body
                    row["fingerprint"] = "<request-hash>"
            if name == "event":
                for row in rows:  # filled in by the maintenance timer, whenever it happens to have run
                    row["expires"] = "<expires>"
                # Shutdown closes all MCP servers at once (`asyncio.gather`), so which of them is gone first varies.
                for _, run in itertools.groupby(rows, key=lambda r: r["type"] == "mcp.disconnected"):
                    run = list(run)
                    if run[0]["type"] == "mcp.disconnected":
                        for row, data in zip(run, sorted(r["data"] for r in run)):
                            row["data"] = data
            if name == "preference":  # where the maintenance timer got to
                rows = [r for r in rows if not (str(r.get("name")).startswith("storage.") and str(r.get("name")).endswith("cursor"))]
            if name == "event_body_child":
                # The table's own order follows the hashes.
                order = {sha: i for i, (sha,) in enumerate(db.execute("select sha from event_body order by rowid"))}
                rows.sort(key=lambda r: (order.get(r["parent"], -1), order.get(r["child"], -1)))
            if rows:
                tables[name] = rows
        return {"user_version": db.execute("pragma user_version").fetchone()[0],
                "schema": [list(row) for row in schema], "tables": tables}
    finally:
        db.close()


def open_body(row: dict[str, Any]) -> None:
    """Show a stored payload as text, and say whether its content address is right."""
    raw = row["body"]
    if row["encoding"].endswith("zlib"):
        raw = zlib.decompress(raw)
    prefix = b"request-tree-v1\0" if row["encoding"].startswith("tree-v1:") else b""
    row["sha_matches"] = hashlib.sha256(prefix + raw).hexdigest() == row["sha"]
    row["body"] = raw.decode(errors="backslashreplace")


def parse_blob(value: bytes) -> Any:
    try:
        return {"text": value.decode()}
    except UnicodeDecodeError:
        return {"base64": base64.b64encode(value).decode()}


UNTIMELY = ("session.attention", "log.retention")  # published by tasks on their own clock


def republications(rows: list[dict[str, Any]]) -> set[int]:
    """Both Cores announce an unfinished transcript again every 5 s until they stop, so how many of those a run has
    depends on how long it lasts. They are the `recorder.state` events that say nothing new, seconds after the last."""
    found: set[int] = set()
    last: tuple[dict[str, Any], float] | None = None
    for row in sorted((r for r in rows if r["type"] == "recorder.state"), key=lambda r: r["id"]):
        data = json.loads(row["data"])
        said = {k: v for k, v in data.items() if k not in ("revision", "lag_seconds", "reason")}
        if last and data.get("reason") == "transcription" and said == last[0] and row["time"] - last[1] >= 4:
            found.add(row["id"])
        last = (said, row["time"])
    return found


def settle_attention(raw: dict[str, Any]) -> dict[str, Any]:
    """Core publishes `session.attention` and `log.retention` from tasks of their own, so where they land among other
    events, and how many times, differs between runs. Take those events out and close the gaps in the numbering; every
    other event keeps its order and count. The last attention value each session was given is kept. The recorder's
    timed `republications` go the same way."""
    rows = raw["database"].get("tables", {}).get("event", [])
    repeats = republications(rows)
    taken = sorted(r["id"] for r in rows if r["type"] in UNTIMELY or r["id"] in repeats)

    def untimely(v: dict[str, Any]) -> bool:
        holder = v.get("data") if "event" in v else v
        return bool({v.get("type"), v.get("event")} & set(UNTIMELY)) or (
            "recorder.state" in (v.get("type"), v.get("event")) and isinstance(holder, dict) and holder.get("id") in repeats)

    last: dict[str, Any] = {}
    for row in rows:
        if row["type"] == "session.attention":
            last[row["session_id"]] = row["data"]

    # A cursor past the end was made up by a scenario: whether the retention timer had run by then must not move it.
    end = max((r["id"] for r in rows), default=0)
    attention = sorted(r["id"] for r in rows if r["type"] == "session.attention")

    def number(n: int) -> int:
        return n - bisect.bisect_right(taken if n <= end else attention, n)

    def walk(value: Any, key: str = "") -> Any:
        if isinstance(value, list):
            events = [v for v in value if isinstance(v, dict) and untimely(v)]
            if not events:
                return [walk(v, key) for v in value]
            # `seq` counts live events too, so it has its own gaps, per list. A restart starts it again: `gone` is the
            # events taken out since the last one.
            out, gone, last_seq = [], 0, 0
            for item in value:
                holder = item.get("data") if isinstance(item, dict) and "event" in item else item
                seq = holder.get("seq") if isinstance(holder, dict) else None
                if type(seq) is int:
                    if seq < last_seq:
                        gone = 0
                    last_seq = seq
                if item in events:
                    gone += type(seq) is int
                    continue
                if type(seq) is int:
                    holder["seq"] -= gone
                out.append(walk(item, key))
            return out
        if isinstance(value, dict):
            return {k: walk(v, k) for k, v in value.items()}
        if type(value) is int and key in ("id", "event_id", "head", "watermark", "floor", "resumed_from", "first_id", "last_id",
                                          "event_count", "event_after", "turn_link_cursor", "payload_cursor", "head_high"):
            return number(value)
        if isinstance(value, str):
            return re.sub(r"\b(log_[0-9a-f]{16}):(\d+)\b", lambda m: f"{m[1]}:{number(int(m[2]))}", value)
        return value

    settled = walk(raw)
    settled["attention"] = last
    return settled


class Normalizer:
    """Ids, times, ports, paths and tokens become placeholders numbered in first-seen order. Nothing else changes."""

    def __init__(self, ctx: Ctx) -> None:
        root = str(ctx.root)
        self.literal = [(os.path.realpath(root), "<TMP>"), (root, "<TMP>"), (str(CORE_DIR), "<CORE>")]
        self.ports: dict[str, str] = {str(ctx.fake.port): "<FAKEPORT>"}
        self.bodies: set[str] = set()  # content addresses of stored payloads, which hold ids and times
        self.seen: dict[str, dict[str, str]] = {}
        self.pattern = re.compile(
            r"(?P<stream>stream_[A-Za-z0-9_-]{24})"
            r"""|(?P<measured>(?P<mkey>(?:ttfb|duration_s|duration_ms|elapsed_s|elapsed_ms|seconds|fetch_id|lease_expires_in)\\*": ?"?|(?:output_tps|tokens_per_sec)\\*": ?|fingerprint\\*": ?\\*"sha256:|logs/mcp/projects/)[\w.+-]+)"""
            r"|(?P<kernel_s>(?:(?<= · )|(?<=u00b7 ))\d+\.\d\d s(?= \\*[·u]))"
            r"|(?P<gb>\d+\.\d(?= GB free))"
            r"|(?P<sha>(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f]))"
            r"|(?P<nanos>(?<![\w.])1[6-9]\d{17}(?![\w.]))"
            r"|(?P<id>(?<![A-Za-z])(?:[a-z]{2,12}_)[0-9a-f]{12,}(?![0-9a-f]))"
            r"|(?P<uuid>[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})"
            r"|(?P<datetime>\d{4}-\d\d-\d\d[T ]\d\d:\d\d(?::\d\d(?:\.\d+)?)?(?:Z|[+-]\d\d:?\d\d)?)"
            r"|(?P<date>\b20\d\d-\d\d-\d\d\b)"
            r"|(?P<stamp>(?<!\d)20\d{6}-\d{6}(?!\d))"
            r"|(?P<epoch>(?<![\w.])1[6-9]\d{8}(?:\d{3}|\.\d+)?(?![\w.]))")

    def port(self, port: int) -> None:
        self.ports[str(port)] = "<PORT>"

    def token(self, value: str, label: str = "token") -> None:
        if value:
            self.literal.append((value, f"<{label}>"))

    def text(self, text: str) -> str:
        for old, new in self.literal:
            text = text.replace(old, new)
        for old, new in self.ports.items():
            # Not the decimals of a timestamp, or a stored header's body length, that happen to equal a port.
            text = re.sub(rf'(?<![0-9a-f])(?<!\d\.)(?<!content-length":"){old}(?![0-9a-f])', new, text)

        def replace(match: re.Match) -> str:
            kind, value = match.lastgroup or "", match.group()
            if match.group("measured"):
                return match.group("mkey") + "<measured>"
            if kind == "sha" and value not in self.bodies:
                return value  # a hash of something other than a stored payload must be equal as it is
            if kind in ("datetime", "date", "stamp", "epoch", "nanos", "kernel_s", "gb"):
                return f"<{kind}>"  # which two instants fell in the same second is chance
            if kind == "id":
                kind = value.split("_")[0]
            table = self.seen.setdefault(kind, {})
            return table.setdefault(value, f"<{kind}:{len(table) + 1}>")

        return self.pattern.sub(replace, text)

    def value(self, value: Any, key: str = "") -> Any:
        if isinstance(value, dict):
            # A stored length that matches its stored text is derived from it (and from the times inside it).
            data = value.get("data")
            if isinstance(data, str):
                value = {k: ("<len(data)>" if k in ("payload_bytes", "stored_bytes") and v == len(data.encode()) else v)
                         for k, v in value.items()}
            return {self.text(k): "<measured>" if k in ("output_tps", "tokens_per_sec", "lease_expires_in", "last_used", "seconds")
                    else self.value(v, k) for k, v in value.items()}
        if isinstance(value, list):
            if len(value) == 2 and value[0] == "content-length":
                return value  # a header of a provider request: a length can equal a port too
            return [self.value(v, key) for v in value]
        if isinstance(value, str):
            # JSON kept as a string (database columns, provider bodies) keeps its bytes; only the matches change.
            return self.text(value)
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            # Progress of the maintenance timer; a measured time, which a fast Core rounds to 0.0.
            if key.endswith("_cursor") or key == "reasoning_seconds":
                return f"<{key}>"
            if 1.6e9 < value < 2.0e9 or 1.6e12 < value < 2.0e12 or 1.6e18 < value < 2.0e18:
                return "<time>"
            if value and re.search(r"(_ms|_s|seconds|elapsed|duration|age|mtime|mtime_ns|uptime|pid|port|ttfb|tps|free_bytes|total_bytes|payload_bytes|stored_bytes|body_bytes|wire_bytes|raw_bytes|original_bytes)$", key):
                return f"<{key}>"
        return value


def run_scenario(name: str, scenario, command: str, keep: Path | None = None) -> tuple[dict, list[tuple[str, str]]]:
    """Run one scenario on a new Core and fake provider; return normalized observations and the routes reached."""
    with contextlib.nullcontext(keep) if keep else scratch(name) as root:
        return run_in(root, name, scenario, command)


def run_in(root: Path, name: str, scenario, command: str) -> tuple[dict, list[tuple[str, str]]]:
    ctx = Ctx(command, root, getattr(scenario, "env", None))
    normal = Normalizer(ctx)
    try:
        ctx.start()
        normal.port(ctx.core.port)
        normal.token(ctx.core.token)
        normal.token(ctx.core.version, "version")
        normal.token(ctx.core.code, "code")  # a fingerprint of the Core's own code
        scenario(ctx)
        ctx.flush_events()
        for port in getattr(ctx, "ports", []):
            normal.port(port)
        for label, value in ctx.ids:
            normal.token(value, label)
        ctx.core.stop()
        raw = {"scenario": name, "observations": ctx.obs, "provider": ctx.fake.requests, "escaped": sorted(set(ctx.fake.escaped)),
               "database": dump_database(ctx.home / "nexus.db")}
        normal.bodies = {row["sha"] for row in raw["database"].get("tables", {}).get("event_body", [])}
        return normalize_machine(normal.value(settle_attention(raw))), ctx.hits
    finally:
        ctx.stop()


STT_MODELS = {"mlx-community/cohere-transcribe-2.0-nano-8bit", "moondream/parakeet-redux"}


def normalize_machine(value: Any) -> Any:
    """Replace values that describe the machine (not either Core), applied to the golden and the actual answer.

    Exact fields only, so a real difference in what the Cores answer is still a diff.
    """
    if isinstance(value, dict):
        out: dict[str, Any] = {}
        for key, item in value.items():
            if key == "ticket" and item is None:
                continue  # Rust-only session link, absent from the Python golden; parity runs without the tool
            if value.get("id") == "ripgrep" and key in ("path", "version", "install_command"):
                out[key] = f"<rg_{key}>"
            elif value.get("kind") == "directory" and key == "size":
                out[key] = "<directory_size>"
            elif value.get("repo") in STT_MODELS and key in ("repo", "revision", "size", "cache_path"):
                out[key] = f"<stt_{key}>"
            elif key == "runtime" and isinstance(item, dict):
                out[key] = {k: (f"<runtime_{k}>" if k in ("kind", "state", "detail") else normalize_machine(v))
                            for k, v in item.items()}
            elif key == "stt_model" and isinstance(item, str):
                out[key] = "<stt_model>"
            elif key == "max_memory_mb" and isinstance(item, (int, float)) and not isinstance(item, bool):
                out[key] = "<max_memory_mb>"
            elif key == "revision" and isinstance(item, str) and re.fullmatch(r"[0-9a-f]{64}", item):
                out[key] = "<revision>"
            elif key == "server" and isinstance(item, str) and item.startswith("/") and Path(item).name == "python3":
                out[key] = "<python3>"
            else:
                out[key] = normalize_machine(item)
        return out
    if isinstance(value, list):
        return [normalize_machine(item) for item in value]
    if isinstance(value, str):
        # The Rust-only session link, also inside JSON kept as a string.
        value = re.sub(r',? ?"ticket": ?null', "", value)
        value = re.sub(r',? ?\\"ticket\\": ?null', "", value)
        return re.sub(r'("revision": ?")([0-9a-f]{64})(")', r"\1<revision>\3", value)
    return value
