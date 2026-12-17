"""Scratch Nexus Core for the through-Core evaluation (plan 86 suite 15).

Starts `nexus-core/scripts/scripted_manager_core.py` with a throwaway
`NEXUS10_HOME` under /tmp (never ~/.nexus), opens its event stream to hold a
Manager call, and exposes the events, audit rows and sessions the runner checks.
"""
from __future__ import annotations

import http.client
import json
import os
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
LFM = HERE.parent
ROOT = LFM.parent
CORE_DIR = ROOT / "nexus-core"
OUT = HERE / "out"


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


class CoreContext:
    def __init__(self, mode: str, *, model: str = "mock/manager_demo", seed: str = "eval",
                 barge: str = "trelis", delegate_timeout: float = 5.0):
        self.mode = mode
        self.model = model
        self.seed = seed
        self.port = free_port()
        self.address = f"127.0.0.1:{self.port}"
        self.url = f"http://{self.address}"
        self.home = Path(tempfile.mkdtemp(prefix="nexus-core-eval-", dir="/tmp"))
        self.proc: subprocess.Popen | None = None
        self.log_path: Path | None = None
        self.token: str | None = None
        self.stream_id: str | None = None
        self.events: list[dict] = []
        self._events_lock = threading.Lock()
        self._sse_conn: http.client.HTTPConnection | None = None
        self._sse_thread: threading.Thread | None = None
        self._connected = threading.Event()
        self._sse_error: str | None = None
        self.projects: dict[str, str] = {}
        self._barge = barge
        self._delegate_timeout = delegate_timeout

    # -- startup -----------------------------------------------------------
    def start(self, timeout: float = 300.0) -> None:
        if self.model != "mock/manager_demo":
            auth = Path.home() / ".nexus" / "auth.json"
            if not auth.is_file():
                raise RuntimeError(f"real Manager model needs provider auth at {auth} (read-only copy); not found")
            shutil.copyfile(auth, self.home / "auth.json")
            os.chmod(self.home / "auth.json", 0o600)
        os.chmod(self.home, 0o700)
        OUT.mkdir(parents=True, exist_ok=True)
        self.log_path = OUT / f"core-{self.port}.log"
        env = os.environ.copy()
        env["NEXUS10_HOME"] = str(self.home)
        env["NEXUS_PORT"] = str(self.port)
        env["NEXUS_LFM_VOICE_DIR"] = str(LFM)
        env["LFM_MODEL"] = self.mode
        env["LFM_BARGE"] = self._barge
        env["LFM_DELEGATE_TIMEOUT"] = str(self._delegate_timeout)
        env["NEXUS_LFM_IDLE_SECONDS"] = "3600"
        env["NEXUS_SCRIPTED_MODEL"] = self.model
        if self.seed:
            env["NEXUS_SCRIPTED_SEED"] = self.seed
        else:
            env.pop("NEXUS_SCRIPTED_SEED", None)
        env["PYTHONUNBUFFERED"] = "1"
        uv = shutil.which("uv") or "uv"
        cmd = [uv, "run", "--project", str(CORE_DIR), "python", "scripts/scripted_manager_core.py"]
        log = open(self.log_path, "w")
        self.proc = subprocess.Popen(cmd, cwd=str(CORE_DIR), env=env, stdout=log, stderr=subprocess.STDOUT,
                                     start_new_session=True)
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            if self.proc.poll() is not None:
                tail = self.log_path.read_text()[-3000:] if self.log_path.exists() else ""
                raise RuntimeError(f"Core exited early with {self.proc.returncode}: {tail}")
            info = self.home / "daemon.json"
            if info.is_file():
                try:
                    data = json.loads(info.read_text())
                    self.token = data["token"]
                    status = self._request("GET", "/api/manager")
                    if status.get("enabled") is not None:
                        break
                except Exception as exc:  # noqa: BLE001 - server not listening yet
                    last = exc
            time.sleep(0.2)
        else:
            tail = self.log_path.read_text()[-3000:] if self.log_path.exists() else ""
            raise RuntimeError(f"Core did not become ready: {last}; log: {tail}")
        self._start_sse()
        if not self._connected.wait(30.0):
            raise RuntimeError(f"Core event stream did not connect: {self._sse_error}")
        if self.model != "mock/manager_demo":
            self._request("POST", "/api/manager/consent", {"accept": True, "version": 1})
        # Hold the Manager call; this starts the LFM supervisor inside Core.
        self._request("POST", "/api/manager/start", {
            "stream_id": self.stream_id, "client_id": "evals", "audio": True})
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            if self.proc.poll() is not None:
                tail = self.log_path.read_text()[-3000:] if self.log_path.exists() else ""
                raise RuntimeError(f"Core exited while starting LFM voice: {tail}")
            try:
                state = self._request("GET", "/api/manager/lfm")
            except Exception as exc:  # noqa: BLE001
                last = exc
                time.sleep(0.4)
                continue
            if state.get("state") == "ready":
                self.projects = {p["id"]: p["name"] for p in self._request("GET", "/api/project")}
                return
            if state.get("state") == "error":
                raise RuntimeError(f"Core LFM supervisor failed: {state}; log: {self._tail_log()}")
            last = state
            time.sleep(0.4)
        raise RuntimeError(f"Core LFM voice did not become ready: {last}; log: {self._tail_log()}")

    def _tail_log(self, n: int = 3000) -> str:
        try:
            return self.log_path.read_text()[-n:] if self.log_path else ""
        except OSError:
            return ""

    def voice_path(self) -> str:
        assert self.token and self.stream_id
        return f"/api/manager/lfm/voice?token={self.token}&stream_id={self.stream_id}"

    # -- HTTP --------------------------------------------------------------
    def _request(self, method: str, path: str, body: dict | None = None):
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.url + path, data=data, method=method)
        req.add_header("authorization", f"Bearer {self.token}")
        if body is not None:
            req.add_header("content-type", "application/json")
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read()
        return json.loads(raw) if raw else None

    def _start_sse(self) -> None:
        assert self.token
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=None)
        conn.putrequest("GET", "/api/event")
        conn.putheader("authorization", f"Bearer {self.token}")
        conn.putheader("accept", "text/event-stream")
        conn.endheaders()
        resp = conn.getresponse()
        self._sse_conn = conn

        def read() -> None:
            event = None
            data_lines: list[str] = []
            try:
                while True:
                    raw = resp.readline()
                    if not raw:
                        return
                    line = raw.decode("utf-8", "replace").rstrip("\r\n")
                    if line == "":
                        if event and data_lines:
                            payload = json.loads("\n".join(data_lines))
                            if event == "server.connected":
                                self.stream_id = payload.get("stream_id")
                                self._connected.set()
                            elif isinstance(payload, dict):
                                with self._events_lock:
                                    self.events.append(payload)
                        event = None
                        data_lines = []
                        continue
                    if line.startswith("event:"):
                        event = line[6:].strip()
                    elif line.startswith("data:"):
                        data_lines.append(line[5:].lstrip())
            except Exception as exc:  # noqa: BLE001
                self._sse_error = f"{type(exc).__name__}: {exc}"
                self._connected.set()

        self._sse_thread = threading.Thread(target=read, name="core-events", daemon=True)
        self._sse_thread.start()

    # -- state evidence ----------------------------------------------------
    def mark(self) -> dict:
        audit = self._request("GET", "/api/manager/audit?limit=500") or []
        sessions = self._request("GET", "/api/session?kind=user") or []
        with self._events_lock:
            idx = len(self.events)
        return {
            "event_index": idx,
            "audit_max": max((int(r["id"]) for r in audit), default=0),
            "session_ids": {s["id"] for s in sessions},
        }

    def evidence(self, mark: dict) -> dict:
        with self._events_lock:
            new_events = list(self.events[mark["event_index"]:])
        audit = self._request("GET", "/api/manager/audit?limit=500") or []
        new_audit = sorted([r for r in audit if int(r["id"]) > int(mark["audit_max"])],
                           key=lambda r: int(r["id"]))
        current = self._request("GET", "/api/session?kind=user") or []
        if not self.projects:
            self.projects = {p["id"]: p["name"] for p in self._request("GET", "/api/project")}
        new_sessions = [s for s in current if s["id"] not in mark["session_ids"]]
        for s in new_sessions:
            s["project_name"] = self.projects.get(s.get("project_id"), s.get("project_id"))
        return {
            "events": new_events,
            "acts": [e.get("data") or {} for e in new_events if e.get("type") == "manager.acted"],
            "speech": [str((e.get("data") or {}).get("text") or "") for e in new_events
                       if (e.get("type") == "manager.speech")
                       or (e.get("type") == "manager.caption"
                           and (e.get("data") or {}).get("role") == "manager"
                           and (e.get("data") or {}).get("text"))],
            "cards": [e.get("data") for e in new_events if e.get("type") == "manager.card"],
            "audit": new_audit,
            "new_sessions": new_sessions,
            "event_types": [e.get("type") for e in new_events],
        }

    def close(self) -> None:
        try:
            if self._sse_conn is not None and self._sse_conn.sock is not None:
                self._sse_conn.sock.shutdown(socket.SHUT_RDWR)
        except Exception:
            pass
        proc = self.proc
        if proc is not None and proc.poll() is None:
            pids = {proc.pid}
            try:
                import psutil

                p = psutil.Process(proc.pid)
                pids.update(child.pid for child in p.children(recursive=True))
            except Exception:
                pass
            for pid in pids:
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                for pid in pids:
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                proc.wait(timeout=5)
            for pid in pids - {proc.pid}:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        if self._sse_thread is not None:
            self._sse_thread.join(timeout=2)
        try:
            if self._sse_conn is not None:
                self._sse_conn.close()
        except Exception:
            pass
        try:
            shutil.rmtree(self.home, ignore_errors=True)
        except Exception:
            pass
