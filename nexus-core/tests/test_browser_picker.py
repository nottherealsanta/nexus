"""Core viewer picker routes."""
# ruff: noqa: F811
import asyncio
import json

import httpx
from test_browser import env  # noqa: F401
from test_browser_ext import _body, _pin

from nexus import browser_ext
from nexus.browser_cdp import CDP


async def test_cdp_overlapping_responses_keep_their_own_futures():
    class Socket:
        def __init__(self):
            self.sent = []
            self.incoming = asyncio.Queue()

        async def send(self, text):
            self.sent.append(json.loads(text))

        def __aiter__(self): return self

        async def __anext__(self): return await self.incoming.get()

        async def close(self): pass

    ws = Socket()
    cdp = CDP(ws)
    cdp._reader_task = asyncio.create_task(cdp._read())
    first = asyncio.create_task(cdp.send('first'))
    second = asyncio.create_task(cdp.send('second'))
    while len(ws.sent) < 2:
        await asyncio.sleep(0)
    await ws.incoming.put(json.dumps({'id': ws.sent[0]['id'], 'result': {'value': 1}}))
    assert (await first)['value'] == 1
    await ws.incoming.put(json.dumps({'id': ws.sent[1]['id'], 'result': {'value': 2}}))
    assert (await asyncio.wait_for(second, 1))['value'] == 2
    await cdp.close()


async def test_picker_routes(env):
    rt, _, _, _, _ = env
    from nexus.server import build_app
    app = build_app(rt, token='t', url='http://test')
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=('127.0.0.1', 123)),
                               base_url='http://test', headers={'authorization': 'Bearer t'})

    class Picker:
        def __init__(self): self.commands = []
        async def command(self, target, command): self.commands.append((target, command))
        async def screenshot(self, target): raise ValueError('no image')

    class Engine:
        picker = Picker()
        def alive(self): return True
        async def close(self): pass

    rt.browser.nexus.launched = Engine()
    rt.browser.nexus.owned['s'] = {'T1'}
    rt.browser.nexus.info['T1'] = ('Cart', 'https://shop.example/cart')
    try:
        assert (await client.post('/api/browser/tabs/T1/pick', json={'mode': 'element'})).status_code == 204
        assert (await client.post('/api/browser/tabs/missing/pick', json={'mode': 'off'})).status_code == 404
        assert (await client.post('/api/browser/tabs/T1/pick', json={'mode': 'off'}, headers={'x-forwarded-for': '1.2.3.4'})).status_code == 404
        pins = [_pin(html='<button id="pay">Pay now</button>'), {'region': True, 'selector': '', 'role': '', 'name': '', 'x': 30, 'y': 60, 'w': 250, 'h': 50, 'comment': 'Typo here', 'html': '<div>ignored for a region</div>'}]
        body = await rt.browser.comment_body('T1', pins)
        assert browser_ext.comment_message(body)[1] == browser_ext.comment_message(_body(pins=pins))[1]
        assert 'image' not in body
        seen = []
        rt.browser_comment = lambda body: seen.append(body) or {'session_id': 's', 'status': 'busy'}
        response = await client.post('/api/browser/tabs/T1/comment', json={'pins': pins})
        assert response.status_code == 202
        assert browser_ext.comment_message(seen[0])[1] == browser_ext.comment_message(_body(pins=pins))[1]
        assert Engine.picker.commands[-1] == ('T1', {'action': 'clear'})
        assert (await client.post('/api/browser/tabs/missing/comment', json={'pins': pins})).status_code == 404
        assert (await client.post('/api/browser/tabs/T1/comment', json={'pins': pins}, headers={'x-forwarded-for': '1.2.3.4'})).status_code == 404
    finally:
        rt.browser.nexus.launched = None
        await client.aclose()
        await rt.shutdown()
