"""Start and monitor the local LFM voice process without loading models in Core."""
from __future__ import annotations

import asyncio
import contextlib
import json
import logging
import os
import shutil
import signal
import socket
from pathlib import Path
from typing import Any

import websockets

log = logging.getLogger(__name__)


def voice_dir() -> Path:
    override = os.environ.get("NEXUS_LFM_VOICE_DIR")
    return Path(override).expanduser() if override else Path(__file__).resolve().parents[4] / "lfm-voice"


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class Supervisor:
    def __init__(self, directory: Path | None = None, *, startup_timeout: float = 300) -> None:
        self.directory = directory or voice_dir()
        self.startup_timeout = startup_timeout
        self.process: asyncio.subprocess.Process | None = None
        self.port: int | None = None
        self.state = "absent"
        self.error: str | None = None
        self.rate: int | None = None
        self.trelis: bool | None = None
        self._lock = asyncio.Lock()
        self._log_task: asyncio.Task[None] | None = None

    def status(self) -> dict[str, Any]:
        if self.process is not None and self.process.returncode is not None and self.state in ("starting", "ready"):
            self.state = "error"
            self.error = f"LFM server exited with status {self.process.returncode}"
        return {"state": self.state, "pid": self.process.pid if self.process and self.process.returncode is None else None,
                "rate": self.rate, "trelis": self.trelis, "error": self.error}

    @property
    def url(self) -> str:
        if self.port is None:
            raise RuntimeError("LFM server is not running")
        return f"http://127.0.0.1:{self.port}"

    async def start(self) -> None:
        async with self._lock:
            if self.status()["state"] == "ready":
                return
            if not (self.directory / "pyproject.toml").is_file():
                self.state, self.error = "absent", f"LFM voice project not found: {self.directory}"
                return
            uv = shutil.which("uv")
            if uv is None:
                self.state, self.error = "runtime_missing", "uv is not installed"
                return
            self.state, self.error = "starting", None
            self.rate, self.trelis = None, None
            self.port = free_port()
            env = {**os.environ, "HF_HUB_OFFLINE": "1"}
            try:
                self.process = await asyncio.create_subprocess_exec(
                    uv, "run", "--project", str(self.directory), "python", "-m", "lfm_voice", "serve",
                    "--tools", "manager", "--barge", "trelis", "--port", str(self.port),
                    stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT,
                    env=env, start_new_session=True,
                )
                self._log_task = asyncio.create_task(self._logs(self.process))
                await asyncio.wait_for(self._wait_ready(), timeout=self.startup_timeout)
            except (OSError, TimeoutError, ValueError) as exc:
                self.state, self.error = "error", str(exc) or "LFM server readiness timed out"
                await self._stop_process()

    async def _logs(self, process: asyncio.subprocess.Process) -> None:
        assert process.stdout is not None
        while line := await process.stdout.readline():
            log.info("lfm-voice: %s", line.decode(errors="replace").rstrip())

    async def _wait_ready(self) -> None:
        assert self.port is not None and self.process is not None
        while True:
            if self.process.returncode is not None:
                raise ValueError(f"LFM server exited with status {self.process.returncode}")
            try:
                async with websockets.connect(f"ws://127.0.0.1:{self.port}/voice", origin=self.url,
                                              open_timeout=1) as ws:
                    message = json.loads(await asyncio.wait_for(ws.recv(), 1))
                    if message.get("type") == "ready":
                        self.rate, self.trelis = message.get("rate"), message.get("trelis")
                        self.state = "ready"
                        return
            except (OSError, TimeoutError, websockets.WebSocketException):
                await asyncio.sleep(0.2)

    async def _stop_process(self) -> None:
        process, self.process = self.process, None
        if process is not None and process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGTERM)
            try:
                await asyncio.wait_for(process.wait(), 5)
            except TimeoutError:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(process.pid, signal.SIGKILL)
                await process.wait()
        if self._log_task is not None:
            await self._log_task
            self._log_task = None
        self.port = None

    async def stop(self) -> None:
        async with self._lock:
            await self._stop_process()
            self.state, self.error, self.rate, self.trelis = "absent", None, None, None
