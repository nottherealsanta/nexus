"""Capture comment screenshots on Core's engine CDP connection."""
from __future__ import annotations

import asyncio
import contextlib
from typing import Any

from .browser_cdp import CDP


class Picker:
    def __init__(self, cdp: CDP) -> None:
        self.cdp = cdp
        self.sessions: dict[str, str] = {}
        self.ready: dict[str, asyncio.Task[None]] = {}
        self.pending: set[str] = set()
        cdp.listeners.append(self.event)

    def event(self, message: dict[str, Any]) -> None:
        method, params = message.get('method'), message.get('params', {})
        if method in ('Target.attachedToTarget', 'Target.targetInfoChanged', 'Target.targetCreated') and params.get('targetInfo', {}).get('type') == 'page':
            target = params['targetInfo']['targetId']
            if target not in self.pending:
                self.pending.add(target)
                task = asyncio.create_task(self.attach(target))
                self.ready[target] = task
        elif method == 'Target.detachedFromTarget':
            session = params.get('sessionId')
            for target, current in list(self.sessions.items()):
                if current == session:
                    self.sessions.pop(target, None)
                    self.ready.pop(target, None)
                    self.pending.discard(target)
        elif method == 'Target.targetDestroyed':
            target = params.get('targetId')
            self.sessions.pop(target, None)
            task = self.ready.pop(target, None)
            if task is not None and not task.done():
                task.cancel()
            self.pending.discard(target)

    async def attach(self, target: str) -> None:
        session = (await self.cdp.send('Target.attachToTarget', {'targetId': target, 'flatten': True}))['sessionId']
        self.sessions[target] = session
        await self.cdp.send('Page.enable', session_id=session)
        await self.cdp.send('Runtime.enable', session_id=session)

    async def screenshot(self, target: str) -> tuple[bytes, float, float]:
        import base64
        task = self.ready.get(target)
        if task is not None:
            await task
        session = self.sessions[target]
        dimensions = await self.cdp.send('Runtime.evaluate', {
            'expression': '({width:innerWidth,height:innerHeight})', 'returnByValue': True,
        }, session_id=session)
        size = dimensions['result']['value']
        result = await self.cdp.send('Page.captureScreenshot', {'format': 'png'}, session_id=session)
        return base64.b64decode(result['data'], validate=True), size['width'], size['height']

    def close(self) -> None:
        with contextlib.suppress(ValueError):
            self.cdp.listeners.remove(self.event)
        for task in self.ready.values():
            if not task.done():
                task.cancel()
