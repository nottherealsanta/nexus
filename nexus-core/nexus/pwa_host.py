"""Core-owned phone PWA host.

`pwa.enabled` is off by default. When it is on, Core builds the Rune PWA bundle
when stale and supervises the existing `nexus-nsh` static host on loopback,
reached from a phone through `tailscale serve`. Turning the setting off stops
the child (and the Tailscale serve entry Core made), so the user no longer needs
a separate `nexus pwa` process.
"""
from __future__ import annotations

import asyncio
import contextlib
import json
import os
import shutil
import subprocess
from collections.abc import Callable
from pathlib import Path
from typing import Any

from .paths import home

STATE_OFF = "off"
STATE_BUILDING = "building"
STATE_STARTING = "starting"
STATE_RUNNING = "running"
STATE_FAILED = "failed"

DEFAULT_PORT = 4830
MAX_QUICK_RESTARTS = 3
LOG_TAIL_BYTES = 4000
MISSING_BUNDLE = ("The PWA bundle isn't installed. Build it from a Nexus checkout with `nexus pwa build`, "
                  "or use a release that includes the Rune web client.")


def _repo_root() -> Path | None:
    """The checkout holding nexus-rune and nexus-nsh, or None in a release install."""
    override = os.environ.get("NEXUS_PWA_ROOT")
    candidates: list[Path] = [Path(override).expanduser()] if override else []
    here = Path(__file__).resolve()
    candidates.extend(here.parents)
    candidates.append(Path.cwd())
    for candidate in candidates:
        if (candidate / "nexus-nsh/scripts/serve.mjs").is_file() and (candidate / "nexus-rune").is_dir():
            return candidate
    return None


def _tailscale_cli() -> str | None:
    override = os.environ.get("NEXUS_TAILSCALE")
    if override:
        return override if os.access(override, os.X_OK) else None
    found = shutil.which("tailscale")
    if found:
        return found
    for candidate in ("/Applications/Tailscale.app/Contents/MacOS/Tailscale",
                      "/Applications/Tailscale.app/Contents/MacOS/tailscale"):
        if os.access(candidate, os.X_OK):
            return candidate
    return None


def _newest(paths: list[Path]) -> float:
    newest = 0.0
    for path in paths:
        if path.is_file():
            with contextlib.suppress(OSError):
                newest = max(newest, path.stat().st_mtime)
            continue
        if path.is_dir():
            for root, _dirs, files in os.walk(path):
                for name in files:
                    with contextlib.suppress(OSError):
                        newest = max(newest, (Path(root) / name).stat().st_mtime)
    return newest


def pwa_fresh(root: Path) -> bool:
    """The same mtime check as `scripts/nexus`'s `rune_pwa_fresh`."""
    dist = root / "nexus-rune" / "dist-pwa"
    index = dist / "index.html"
    if not index.is_file() or not (dist / "sw.js").is_file():
        return False
    inputs = [root / "nexus-rune" / "src", root / "nexus-rune" / "icons", root / "nexus-rune" / "scripts",
              root / "interface" / "manifest.toml", root / "nexus-rune" / "Cargo.toml",
              root / "nexus-rune" / "Cargo.lock"]
    return _newest(inputs) <= index.stat().st_mtime


class PwaHost:
    """Supervises the static phone host; state changes publish `pwa.changed`."""

    def __init__(self, bus: Any | None = None, *, root: Path | None = None, port: int | None = None,
                 node: Callable[[], str | None] | None = None,
                 tailscale: Callable[[], str | None] | None = None,
                 build_command: list[str] | None = None) -> None:
        self.bus = bus
        self.root = root
        self.port = port or int(os.environ.get("NEXUS_PWA_PORT") or os.environ.get("NEXUS_RUNE_PWA_PORT")
                                or DEFAULT_PORT)
        self._node = node
        self._tailscale = tailscale or _tailscale_cli
        self._build_command = build_command
        self.state = STATE_OFF
        self.url: str | None = None
        self.error: str | None = None
        self.note: str | None = None
        self.enabled = False
        self._child: asyncio.subprocess.Process | None = None
        self._build_process: asyncio.subprocess.Process | None = None
        self._build_task: asyncio.Task[None] | None = None
        self._supervisor: asyncio.Task[None] | None = None
        self._stable: asyncio.Task[None] | None = None
        self._log = None
        self._tailscale_on = False
        self._tailscale_name: str | None = None
        self._quick_restarts = 0
        self._stopping = False

    # -- reporting -----------------------------------------------------------------
    def status(self) -> dict[str, Any]:
        return {"state": self.state, "url": self.url, "error": self.error, "note": self.note}

    def service_row(self) -> dict[str, Any]:
        return {"id": "pwa", "label": "Phone app (PWA)", **self.status()}

    def _publish(self) -> None:
        if self.bus is not None:
            with contextlib.suppress(Exception):
                self.bus.publish("pwa.changed", self.service_row(), durable=False)

    def _set(self, state: str, *, url: str | None = None, error: str | None = None,
             note: str | None = None) -> None:
        changed = (state, url, error, note) != (self.state, self.url, self.error, self.note)
        self.state, self.url, self.error, self.note = state, url, error, note
        if changed:
            self._publish()

    def _log_path(self, name: str) -> Path:
        logs = home() / "logs"
        logs.mkdir(parents=True, exist_ok=True)
        return logs / name

    def _tail(self, path: Path) -> str:
        try:
            with path.open("rb") as handle:
                handle.seek(max(0, path.stat().st_size - LOG_TAIL_BYTES))
                return handle.read().decode("utf-8", "replace").strip()
        except OSError:
            return ""

    # -- lifecycle -----------------------------------------------------------------
    async def apply(self, enabled: bool) -> None:
        self.enabled = enabled
        if enabled:
            await self.start()
        else:
            await self.stop()

    async def start(self) -> None:
        if self.state in (STATE_BUILDING, STATE_STARTING, STATE_RUNNING):
            return
        if self.root is None:
            self.root = _repo_root()
        if self.root is None:
            self._set(STATE_FAILED, error=MISSING_BUNDLE)
            return
        serve = self.root / "nexus-nsh" / "scripts" / "serve.mjs"
        if not serve.is_file():
            self._set(STATE_FAILED, error=MISSING_BUNDLE)
            return
        if not pwa_fresh(self.root):
            await self._build()
            return
        await self._start_host()

    async def _build(self) -> None:
        root = self.root
        assert root is not None
        command = self._build_command or [str(root / "scripts" / "nexus"), "pwa", "build"]
        if not Path(command[0]).exists():
            self._set(STATE_FAILED, error=MISSING_BUNDLE)
            return
        log_path = self._log_path("pwa-build.log")
        self._set(STATE_BUILDING, note="Building the PWA bundle…")
        handle = None
        try:
            handle = log_path.open("ab", buffering=0)
            self._build_process = await asyncio.create_subprocess_exec(
                *command, cwd=str(root), stdin=asyncio.subprocess.DEVNULL, stdout=handle,
                stderr=asyncio.subprocess.STDOUT, start_new_session=True)
        except OSError as exc:
            if handle is not None:
                handle.close()
            self._set(STATE_FAILED, error=f"The PWA bundle could not be built: {exc}")
            return
        self._build_task = asyncio.create_task(self._finish_build(handle, log_path))

    async def _finish_build(self, handle: Any, log_path: Path) -> None:
        process = self._build_process
        try:
            code = await process.wait() if process is not None else 1
        finally:
            with contextlib.suppress(OSError):
                handle.close()
            self._build_process = None
        if not self.enabled:
            return
        if code != 0:
            tail = self._tail(log_path)
            detail = f"The PWA bundle could not be built (exit {code}); see {log_path}"
            if tail:
                detail += f": {tail.splitlines()[-1][:300]}"
            self._set(STATE_FAILED, error=detail)
            return
        if self.root is None or not pwa_fresh(self.root):
            self._set(STATE_FAILED, error="The PWA build finished but the bundle is incomplete.")
            return
        await self._start_host()

    async def _start_host(self) -> None:
        root = self.root
        if root is None:
            self._set(STATE_FAILED, error=MISSING_BUNDLE)
            return
        node = await self._node_path()
        if not node:
            self._set(STATE_FAILED, error="Node.js 22 or newer is required for the phone PWA; install it from "
                                          "https://nodejs.org/.")
            return
        note = None
        url = f"http://127.0.0.1:{self.port}"
        cli = self._tailscale()
        if cli is None:
            note = "Tailscale isn't available; serving on loopback only."
        else:
            name = await asyncio.to_thread(self._tailnet_name, cli)
            if not name:
                note = "Tailscale is installed but not signed in; serving on loopback only."
            else:
                self._tailscale_name = name
                served = await asyncio.to_thread(self._tailscale_serve, cli)
                if served:
                    self._tailscale_on = True
                    url = f"https://{name}:8443"
                else:
                    note = "Tailscale serve failed; serving on loopback only."
        self._set(STATE_STARTING, url=url, note=note)
        await self._spawn_node(node, root / "nexus-nsh" / "scripts" / "serve.mjs", root, note)

    def _tailnet_name(self, cli: str) -> str | None:
        try:
            result = subprocess.run([cli, "status", "--json"], capture_output=True, text=True, timeout=10,
                                    check=False)
            if result.returncode != 0:
                return None
            name = json.loads(result.stdout or "{}").get("Self", {}).get("DNSName") or ""
        except (OSError, subprocess.SubprocessError, ValueError):
            return None
        return name.rstrip(".") or None

    def _tailscale_serve(self, cli: str) -> bool:
        try:
            result = subprocess.run([cli, "serve", "--bg", "--https=8443", f"http://127.0.0.1:{self.port}"],
                                    capture_output=True, text=True, timeout=20, check=False)
        except (OSError, subprocess.SubprocessError):
            return False
        return result.returncode == 0

    async def _spawn_node(self, node: str, serve: Path, root: Path, note: str | None) -> None:
        command = [node, str(serve), "--pwa", "--port", str(self.port), "--static",
                   str(root / "nexus-rune" / "dist-pwa")]
        if self._tailscale_name:
            command += ["--allow-host", self._tailscale_name, "--allow-host", f"{self._tailscale_name}:8443"]
        log_path = self._log_path("pwa.log")
        try:
            handle = log_path.open("ab", buffering=0)
            self._child = await asyncio.create_subprocess_exec(
                *command, cwd=str(root / "nexus-nsh"), stdin=asyncio.subprocess.DEVNULL, stdout=handle,
                stderr=asyncio.subprocess.STDOUT, start_new_session=True)
        except OSError as exc:
            self._set(STATE_FAILED, error=f"The PWA host could not start: {exc}")
            return
        self._log = handle
        self._set(STATE_RUNNING, url=self.url, note=note)
        self._supervisor = asyncio.create_task(self._supervise())
        if self._stable is not None:
            self._stable.cancel()
        self._stable = asyncio.create_task(self._mark_stable())

    async def _mark_stable(self) -> None:
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            return
        self._quick_restarts = 0

    async def _supervise(self) -> None:
        process = self._child
        if process is None:
            return
        code = await process.wait()
        if self._child is process:
            self._child = None
        with contextlib.suppress(OSError):
            if self._log is not None:
                self._log.close()
        self._log = None
        if not self.enabled or self._stopping:
            return
        tail = self._tail(self._log_path("pwa.log"))
        if self._quick_restarts >= MAX_QUICK_RESTARTS:
            self._set(STATE_FAILED, error=f"The PWA host stopped repeatedly (exit {code}). {tail.splitlines()[-1] if tail else ''}".strip())
            return
        self._quick_restarts += 1
        self._set(STATE_STARTING, url=self.url, note="The PWA host stopped; restarting.")
        await asyncio.sleep(min(2.0, 0.2 * (2 ** (self._quick_restarts - 1))))
        if not self.enabled:
            return
        if self.root is None:
            self._set(STATE_FAILED, error=MISSING_BUNDLE)
            return
        node = await self._node_path()
        if not node:
            self._set(STATE_FAILED, error="Node.js 22 or newer is required for the phone PWA; install it from "
                                          "https://nodejs.org/.")
            return
        await self._spawn_node(node, self.root / "nexus-nsh" / "scripts" / "serve.mjs", self.root, self.note)

    async def _node_path(self) -> str | None:
        from .web import node_path
        return await asyncio.to_thread(self._node or node_path)

    async def stop(self) -> None:
        self.enabled = False
        self._stopping = True
        try:
            if self._build_process is not None:
                await self._terminate(self._build_process)
                self._build_process = None
            if self._build_task is not None:
                self._build_task.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await self._build_task
                self._build_task = None
            if self._child is not None:
                child = self._child
                self._child = None
                await self._terminate(child)
            if self._supervisor is not None:
                self._supervisor.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await self._supervisor
                self._supervisor = None
            if self._stable is not None:
                self._stable.cancel()
                self._stable = None
            if self._tailscale_on:
                cli = self._tailscale()
                if cli is not None:
                    await asyncio.to_thread(self._tailscale_off, cli)
                self._tailscale_on = False
            self._tailscale_name = None
            self._quick_restarts = 0
            self._set(STATE_OFF)
        finally:
            self._stopping = False

    def _tailscale_off(self, cli: str) -> None:
        with contextlib.suppress(OSError, subprocess.SubprocessError):
            subprocess.run([cli, "serve", "--https=8443", "off"], capture_output=True, text=True, timeout=20,
                           check=False)

    async def _terminate(self, process: asyncio.subprocess.Process) -> None:
        if process.returncode is not None:
            return
        with contextlib.suppress(ProcessLookupError, OSError):
            os.killpg(os.getpgid(process.pid), 15)
        try:
            await asyncio.wait_for(process.wait(), 5)
        except TimeoutError:
            with contextlib.suppress(ProcessLookupError, OSError):
                os.killpg(os.getpgid(process.pid), 9)
            with contextlib.suppress(asyncio.TimeoutError):
                await asyncio.wait_for(process.wait(), 5)

    async def shutdown(self) -> None:
        await self.stop()
