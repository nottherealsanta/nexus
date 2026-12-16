"""Keep the local voice resident or stop it after the last Manager call."""
from __future__ import annotations

import asyncio
import os
import time
from typing import Any


class Lifecycle:
    def __init__(self, supervisor: Any, manager: Any, *, idle_seconds: float | None = None,
                 interval: float = 0.25) -> None:
        self.supervisor = supervisor
        self.manager = manager
        self.idle_seconds = idle_seconds if idle_seconds is not None else float(os.getenv("NEXUS_LFM_IDLE_SECONDS", "120"))
        self.interval = interval
        self.idle_since: float | None = None
        self.start_task: asyncio.Task[Any] | None = None
        self.warm_attempted = False
        self.call_start_task: Any = lambda: None

    async def run(self) -> None:
        try:
            while True:
                settings = self.manager.settings()
                call = self.manager.call
                active = bool(call and call.active)
                if settings["lfm_warm"] or active:
                    self.idle_since = None
                elif self.idle_since is None:
                    self.idle_since = time.monotonic()
                if not settings["lfm_warm"]:
                    self.warm_attempted = False
                elif not self.warm_attempted and self.supervisor.status()["state"] != "ready":
                    self.warm_attempted = True
                    if self.start_task is None or self.start_task.done():
                        self.start_task = asyncio.create_task(self.supervisor.start())
                if (not settings["lfm_warm"] and not active and self.idle_since is not None
                        and time.monotonic() - self.idle_since >= self.idle_seconds
                        and self.supervisor.status()["state"] in ("ready", "starting")):
                    if self.start_task is not None and not self.start_task.done():
                        self.start_task.cancel()
                        await asyncio.gather(self.start_task, return_exceptions=True)
                    call_start = self.call_start_task()
                    if call_start is not None and not call_start.done():
                        call_start.cancel()
                        await asyncio.gather(call_start, return_exceptions=True)
                    await self.supervisor.stop()
                await asyncio.sleep(self.interval)
        finally:
            if self.start_task is not None:
                self.start_task.cancel()
                await asyncio.gather(self.start_task, return_exceptions=True)
            await self.supervisor.stop()
