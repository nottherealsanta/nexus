"""Pause animations for an engine tab (plan 68 D4).

Three layers freeze a page, all through Core's engine CDP connection:

* CSS animations, transitions and Web Animations: `Animation.setPlaybackRate(0)` on the tab's target. It governs the
  document timeline, so animations and transitions started while paused are frozen too.
* requestAnimationFrame and timer callbacks, SVG SMIL, media (`<video>`, `<audio>`) and GIFs: `browser_pause.js` in
  the page's main world, since a page's own scripts are what it has to stop. The isolated hit-test world cannot patch
  them. Input, hover and hit testing keep working because nothing blocks the page's event loop.
* State is Core's: a main-frame navigation or reload (`Page.frameNavigated`) ends the pause and sets the playback
  rate back, so the page runs and `state` reports `paused: false`.

CDP virtual time (`Emulation.setVirtualTimePolicy`) was tried and rejected: it stops timers but not rAF or CSS, and
leaving `pause` fast-forwards every pending timer instead of returning to real time.
"""
from __future__ import annotations

import asyncio
import json
from pathlib import Path
from typing import Any

from .browser_cdp import CDP, CDPError
from .browser_hittest import HitTest

SOURCE = Path(__file__).with_name('browser_pause.js').read_text(encoding='utf-8')
ACTIONS = ('pause', 'resume', 'state')
EMPTY = {'animations': 0, 'media': 0, 'svg': 0, 'images': 0, 'timers': 0, 'frames': 0}


class AnimationPause:
    """Per-target pause state on one CDP connection; shares `HitTest`'s page sessions."""

    def __init__(self, cdp: CDP, hit: HitTest) -> None:
        self.cdp = cdp
        self.hit = hit
        self.held: dict[str, dict[str, int]] = {}
        self.locks: dict[str, asyncio.Lock] = {}
        self.tasks: set[asyncio.Task[None]] = set()
        cdp.listeners.append(self._event)

    def _event(self, message: dict[str, Any]) -> None:
        if message.get('method') != 'Page.frameNavigated' or 'parentId' in message.get('params', {}).get('frame', {}):
            return
        for target, session in list(self.hit.sessions.items()):
            if session == message.get('sessionId') and target in self.held:
                self.held.pop(target, None)
                task = asyncio.get_running_loop().create_task(self._release(target, session))
                self.tasks.add(task)
                task.add_done_callback(self.tasks.discard)

    async def _release(self, target: str, session: str) -> None:
        try:
            await self.cdp.send('Animation.setPlaybackRate', {'playbackRate': 1}, session_id=session, timeout=5)
            await self.cdp.send('Animation.disable', session_id=session, timeout=5)
        except (CDPError, TimeoutError, OSError):
            pass

    async def _main(self, session: str, action: str) -> dict[str, Any]:
        result = await self.cdp.send('Runtime.evaluate', {
            'expression': f'({SOURCE})({json.dumps(action)})', 'returnByValue': True,
        }, session_id=session, timeout=15)
        value = result.get('result', {}).get('value')
        if result.get('exceptionDetails') or not isinstance(value, dict):
            raise CDPError('the page did not accept the animation command')
        return value

    async def command(self, target: str, action: str) -> dict[str, Any]:
        if action not in ACTIONS:
            raise ValueError('action must be pause, resume or state')
        async with self.locks.setdefault(target, asyncio.Lock()):
            session = await self.hit.session(target)
            if action != 'pause' and target not in self.held:
                return {'paused': False, **EMPTY}
            if action == 'state':
                # A new document the navigation event missed has no shim state; do not keep claiming a pause.
                if not (await self._main(session, 'state')).get('paused'):
                    self.held.pop(target, None)
                    await self._release(target, session)
                    return {'paused': False, **EMPTY}
                return {'paused': True, **self.held[target]}
            if action == 'pause':
                await self.cdp.send('Animation.enable', session_id=session, timeout=10)
                try:
                    await self.cdp.send('Animation.setPlaybackRate', {'playbackRate': 0}, session_id=session, timeout=10)
                    page = await self._main(session, 'pause')
                except BaseException:
                    await self._release(target, session)
                    raise
                animations = (await self.cdp.send('Runtime.evaluate', {
                    'expression': 'document.getAnimations().length', 'returnByValue': True,
                }, session_id=session, timeout=10)).get('result', {}).get('value', 0)
                self.held[target] = {'animations': int(animations or 0), 'media': page['media'], 'svg': page['svg'],
                                     'images': page['images'], 'timers': 0, 'frames': page['frames']}
                return {'paused': True, **self.held[target]}
            counts = self.held.pop(target, EMPTY)
            try:
                page = await self._main(session, 'resume')
            finally:
                await self._release(target, session)
            return {'paused': False, **counts, 'timers': page['timers']}
