"""Isolated-world hit testing for the native browser comment overlay (plan 68 step 3).

Rune draws the hover box, drag rectangle, text selection and markers itself; this module answers what is at a
viewport point or inside a rectangle, which text is selected and which animations can be paused. Every command
runs in a named isolated world through Core's engine CDP connection, so it creates no DOM and the page's main
world can neither see nor call it. All coordinates and sizes are viewport CSS pixels.
"""
from __future__ import annotations

import json
import time
from pathlib import Path
from typing import Any

from .browser_cdp import CDP, CDPError

SOURCE = Path(__file__).with_name('browser_hittest.js').read_text(encoding='utf-8')
WORLD = 'nexus-hittest'
ACTIONS = ('point', 'rect', 'selection', 'animations')


class HitTest:
    """Per-target isolated worlds on one CDP connection. The world is created on first use and recreated after a
    navigation (the evaluate then fails with a stale context and the command retries once)."""

    def __init__(self, cdp: CDP) -> None:
        self.cdp = cdp
        self.sessions: dict[str, str] = {}
        self.contexts: dict[str, tuple[str, int]] = {}

    async def session(self, target: str) -> str:
        session = self.sessions.get(target)
        if session is not None:
            return session
        session = (await self.cdp.send('Target.attachToTarget', {'targetId': target, 'flatten': True}))['sessionId']
        self.sessions[target] = session
        await self.cdp.send('Page.enable', session_id=session)
        await self.cdp.send('Runtime.enable', session_id=session)
        return session

    async def context(self, target: str) -> tuple[str, int]:
        cached = self.contexts.get(target)
        if cached is not None:
            return cached
        session = await self.session(target)
        tree = await self.cdp.send('Page.getFrameTree', session_id=session)
        frame = tree['frameTree']['frame']['id']
        world = await self.cdp.send('Page.createIsolatedWorld',
                                    {'frameId': frame, 'worldName': WORLD}, session_id=session)
        context = world['executionContextId']
        # The same named world is reused on later calls, so this installs once per document. The script's own
        # guard makes a reinstall harmless.
        await self.cdp.send('Runtime.evaluate', {'expression': SOURCE, 'contextId': context}, session_id=session)
        self.contexts[target] = (session, context)
        return session, context

    def forget(self, target: str) -> None:
        self.contexts.pop(target, None)
        self.sessions.pop(target, None)

    async def command(self, target: str, command: dict[str, Any]) -> dict[str, Any]:
        started = time.perf_counter()
        expression = f'globalThis.__nexusHitTest({json.dumps(command)})'
        for attempt in (1, 2):
            session, context = await self.context(target)
            try:
                result = await self.cdp.send('Runtime.evaluate', {
                    'expression': expression, 'contextId': context, 'returnByValue': True,
                }, session_id=session, timeout=15)
            except CDPError:
                self.forget(target)
                if attempt == 2:
                    raise
                continue
            if result.get('exceptionDetails'):
                self.forget(target)
                if attempt == 2:
                    raise ValueError('hit testing is unavailable on this page')
                continue
            value = result.get('result', {}).get('value')
            if not isinstance(value, dict):
                raise TypeError('hit testing returned no result')
            value['roundtrip_ms'] = round((time.perf_counter() - started) * 1000, 2)
            return value
        raise ValueError('hit testing is unavailable on this page')
