import asyncio

import pytest

from nexus.cache_warmer import CacheWarmer


class Clock:
    def __init__(self):
        self.now = 0.0
        self.waiters = []

    async def sleep(self, delay):
        future = asyncio.get_running_loop().create_future()
        self.waiters.append((self.now + delay, future))
        await future

    async def advance(self, seconds):
        self.now += seconds
        for deadline, future in self.waiters:
            if deadline <= self.now and not future.done():
                future.set_result(None)
        await asyncio.sleep(0)
        await asyncio.sleep(0)


@pytest.mark.asyncio
async def test_waiting_repeats_and_miss_disarms():
    clock = Clock()
    warmer = CacheWarmer(clock=lambda: clock.now, sleep=clock.sleep, long_delay=10, max_age=100)
    calls = []

    async def refresh():
        calls.append(clock.now)
        return len(calls) < 2

    await warmer.arm("long", clock.now, refresh)
    await warmer.waiting(True)
    await asyncio.sleep(0)
    await clock.advance(10)
    await clock.advance(10)
    await clock.advance(50)
    assert calls == [10, 20]
    await warmer.stop()


@pytest.mark.asyncio
async def test_stop_cancels_an_inflight_refresh():
    clock = Clock()
    warmer = CacheWarmer(clock=lambda: clock.now, sleep=clock.sleep, short_delay=10)
    started, cancelled = asyncio.Event(), asyncio.Event()

    async def refresh():
        started.set()
        try:
            await asyncio.Future()
        finally:
            cancelled.set()

    await warmer.arm("short", clock.now, refresh)
    await warmer.waiting(True)
    await asyncio.sleep(0)
    await clock.advance(10)
    await started.wait()
    await warmer.stop()
    assert cancelled.is_set()


@pytest.mark.asyncio
async def test_waiting_pause_and_continuous_age_cap():
    clock = Clock()
    warmer = CacheWarmer(clock=lambda: clock.now, sleep=clock.sleep, long_delay=10, max_age=25)
    calls = []

    async def refresh():
        calls.append(clock.now)
        return True

    await warmer.arm("long", clock.now, refresh)
    await warmer.waiting(True)
    await asyncio.sleep(0)
    await clock.advance(10)
    await warmer.waiting(False)
    await clock.advance(5)
    await warmer.waiting(True)
    await asyncio.sleep(0)
    await clock.advance(5)
    await clock.advance(10)
    assert calls == [10, 20]
    await warmer.stop()


@pytest.mark.asyncio
async def test_no_retention_and_refresh_error_do_not_rearm():
    clock = Clock()
    warmer = CacheWarmer(clock=lambda: clock.now, sleep=clock.sleep, short_delay=10)
    calls = []

    async def refresh():
        calls.append(clock.now)
        raise RuntimeError("refresh failed")

    await warmer.waiting(True)
    await warmer.arm("none", clock.now, refresh)
    await clock.advance(20)
    assert not calls
    await warmer.arm("short", clock.now, refresh)
    await asyncio.sleep(0)
    await clock.advance(10)
    await clock.advance(20)
    assert calls == [30]
    await warmer.stop()


@pytest.mark.asyncio
@pytest.mark.parametrize("elapsed,expected", [(14, [14]), (15, [])])
async def test_resume_after_expiry_disarms(elapsed, expected):
    clock = Clock()
    warmer = CacheWarmer(clock=lambda: clock.now, sleep=clock.sleep, short_delay=10, short_ttl=15)
    calls = []

    async def refresh():
        calls.append(clock.now)
        return True

    await warmer.arm("short", 0, refresh)
    await clock.advance(elapsed)
    await warmer.waiting(True)
    await asyncio.sleep(0)
    await clock.advance(0)
    assert calls == expected
    await warmer.stop()
