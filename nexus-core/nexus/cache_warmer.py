"""Per-session scheduling for zero-output prompt-cache refreshes."""
from __future__ import annotations

import asyncio
import time
from collections.abc import Awaitable, Callable


class CacheWarmer:
    """Keep one dispatched request alive only while its session is waiting.

    The owner supplies an immutable refresh operation and drives the waiting
    state. A miss or failure disarms the operation until the next real request.
    """

    def __init__(self, *, sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
                 clock: Callable[[], float] = time.monotonic,
                 long_delay: float = 3300, short_delay: float = 270,
                 long_ttl: float = 3600, short_ttl: float = 300,
                 max_age: float = 86400) -> None:
        self._sleep = sleep
        self._clock = clock
        self._delays = {"long": long_delay, "short": short_delay}
        self._ttls = {"long": long_ttl, "short": short_ttl}
        self._max_age = max_age
        self._refresh: Callable[[], Awaitable[bool]] | None = None
        self._last_dispatch = 0.0
        self._real_dispatch = 0.0
        self._delay = 0.0
        self._ttl = 0.0
        self._waiting = False
        self._task: asyncio.Task[None] | None = None

    def now(self) -> float:
        """The scheduler's clock, so an owner can pass a dispatch time in the same time base."""
        return self._clock()

    async def stop(self) -> None:
        self._refresh = None
        await self._cancel()

    async def _cancel(self) -> None:
        task, self._task = self._task, None
        if task is not None:
            task.cancel()
            try:
                await task
            except asyncio.CancelledError:
                pass

    async def arm(self, retention: str, dispatched: float,
                  refresh: Callable[[], Awaitable[bool]]) -> None:
        await self.stop()
        if retention not in self._delays:
            return
        self._real_dispatch = self._last_dispatch = dispatched
        self._delay = self._delays[retention]
        self._ttl = self._ttls[retention]
        self._refresh = refresh
        self._start()

    async def waiting(self, value: bool) -> None:
        self._waiting = value
        if value:
            self._start()
        else:
            await self._cancel()

    def _start(self) -> None:
        if self._waiting and self._refresh is not None and self._task is None:
            self._task = asyncio.create_task(self._run())

    async def _run(self) -> None:
        try:
            while self._waiting and self._refresh is not None:
                now = self._clock()
                deadline = self._real_dispatch + self._max_age
                next_refresh = self._last_dispatch + self._delay
                if next_refresh >= deadline or now >= deadline or now >= self._last_dispatch + self._ttl:
                    self._refresh = None
                    return
                await self._sleep(max(0.0, next_refresh - now))
                if not self._waiting or self._refresh is None:
                    return
                now = self._clock()
                if now >= deadline or now >= self._last_dispatch + self._ttl:
                    self._refresh = None
                    return
                self._last_dispatch = now
                try:
                    hit = await self._refresh()
                except asyncio.CancelledError:
                    raise
                except Exception:  # noqa: BLE001 - background failures disarm the warmer
                    self._refresh = None
                    return
                if not hit:
                    self._refresh = None
                    return
        finally:
            if self._task is asyncio.current_task():
                self._task = None
