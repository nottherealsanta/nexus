"""Isolated-world picker on Core's engine CDP connection."""
from __future__ import annotations

import asyncio
import contextlib
import json
from pathlib import Path
from typing import Any

from .browser_cdp import CDP

SOURCE = Path(__file__).with_name('browser_picker.js').read_text(encoding='utf-8')
WORLD = 'nexus-picker'
BINDING = '__nexusPick'


class Picker:
    def __init__(self, cdp: CDP) -> None:
        self.cdp = cdp
        self.sessions: dict[str, str] = {}
        self.ready: dict[str, asyncio.Task[None]] = {}
        self.pending: set[str] = set()
        self.on_event: Any = lambda target, data: None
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
        elif method == 'Runtime.bindingCalled' and params.get('name') == BINDING:
            target = next((t for t, s in self.sessions.items() if s == message.get('sessionId')), None)
            if target is not None:
                try:
                    data = json.loads(params.get('payload', ''))
                    if isinstance(data, dict) and data.get('kind') in ('pick', 'cancel', 'pin_moved'):
                        self.on_event(target, data)
                except (ValueError, TypeError):
                    pass

    async def attach(self, target: str) -> None:
        session = (await self.cdp.send('Target.attachToTarget', {'targetId': target, 'flatten': True}))['sessionId']
        self.sessions[target] = session
        await self.cdp.send('Page.enable', session_id=session)
        await self.cdp.send('Runtime.enable', session_id=session)
        await self.cdp.send('Runtime.addBinding', {'name': BINDING, 'executionContextName': WORLD}, session_id=session)
        await self.cdp.send('Page.addScriptToEvaluateOnNewDocument',
                            {'source': SOURCE, 'worldName': WORLD, 'runImmediately': True}, session_id=session)

    async def command(self, target: str, command: dict[str, Any]) -> None:
        task = self.ready.get(target)
        if task is not None:
            await task
        session = self.sessions.get(target)
        if not session:
            raise ValueError('picker is not attached to this tab')
        tree = await self.cdp.send('Page.getFrameTree', session_id=session)
        frame = tree['frameTree']['frame']['id']
        world = await self.cdp.send('Page.createIsolatedWorld', {'frameId': frame, 'worldName': WORLD}, session_id=session)
        result = await self.cdp.send('Runtime.evaluate', {
            'expression': f'globalThis.__nexusPicker({json.dumps(command)})',
            'contextId': world['executionContextId'], 'returnByValue': True,
        }, session_id=session)
        if result.get('exceptionDetails'):
            raise ValueError('picker is unavailable on this page')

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
        await self.command(target, {'action': 'visibility', 'visible': False})
        try:
            result = await self.cdp.send('Page.captureScreenshot', {'format': 'png'}, session_id=session)
        finally:
            with contextlib.suppress(Exception):
                await self.command(target, {'action': 'visibility', 'visible': True})
        return base64.b64decode(result['data'], validate=True), size['width'], size['height']

    def close(self) -> None:
        with contextlib.suppress(ValueError):
            self.cdp.listeners.remove(self.event)
        for task in self.ready.values():
            if not task.done():
                task.cancel()
