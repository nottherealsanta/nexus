"""Prepare a local WebRTC offer without creating an unowned provider call."""
from __future__ import annotations

import asyncio
import logging
from typing import Any

from .media import AiortcPeer

log = logging.getLogger(__name__)


class WarmPeer:
    def __init__(self, manager: Any, interval: float = 0.25) -> None:
        self.manager = manager
        self.interval = interval
        self.ready: tuple[Any, str] | None = None
        self.preparing: asyncio.Task[None] | None = None

    def take(self) -> tuple[Any, str] | None:
        ready, self.ready = self.ready, None
        return ready

    async def _prepare(self) -> None:
        peer = None
        try:
            peer = (self.manager.peer_factory or AiortcPeer)()
            offer = await peer.offer()
            self.ready = (peer, offer)
            peer = None
        except asyncio.CancelledError:
            raise
        except Exception:
            log.exception("Could not prepare GPT-Live WebRTC peer")
        finally:
            if peer is not None:
                await peer.close()

    async def _clear(self) -> None:
        if self.preparing is not None:
            self.preparing.cancel()
            await asyncio.gather(self.preparing, return_exceptions=True)
            self.preparing = None
        ready = self.take()
        if ready is not None:
            await ready[0].close()

    async def run(self) -> None:
        attempted = False
        try:
            while True:
                settings = self.manager.settings()
                enabled = settings["enabled"] and settings["mode"] == "live" and settings["live_warm"]
                call = self.manager.call
                active = bool(call and call.active)
                if not enabled:
                    attempted = False
                    await self._clear()
                elif not active and self.ready is None and not attempted:
                    attempted = True
                    self.preparing = asyncio.create_task(self._prepare())
                elif active:
                    attempted = False
                await asyncio.sleep(self.interval)
        finally:
            await self._clear()
