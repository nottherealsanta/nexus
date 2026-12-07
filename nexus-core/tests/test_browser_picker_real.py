"""Opt-in real-engine isolated-world CDP probe."""
import asyncio
import json
import os
import socket
import tempfile
from pathlib import Path

import httpx
import pytest
import uvicorn
from test_browser import _session, env  # noqa: F401

from nexus import browser_launcher


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
async def test_real_picker(monkeypatch):
    monkeypatch.setenv('NEXUS10_HOME', '/tmp/nexus-picker-real-test')
    monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
    launched = await browser_launcher.launch()
    try:
        picker, target = launched.picker, launched.target
        await asyncio.wait_for(picker.ready[target], 10)
        session = picker.sessions[target]
        await launched.cdp.send('Page.navigate', {'url': 'data:text/html,<button id="pay" style="position:absolute;left:40px;top:40px;width:100px;height:50px">Pay</button>'}, session_id=session)
        await asyncio.sleep(1)
        await picker.command(target, {'mode': 'element'})
        events = []
        picker.on_event = lambda target, event: events.append(event)
        for kind in ('mouseMoved', 'mousePressed', 'mouseReleased'):
            await launched.cdp.send('Input.dispatchMouseEvent', {'type': kind, 'x': 60, 'y': 60, 'button': 'left', 'clickCount': 1}, session_id=session)
        for _ in range(40):
            if events:
                break
            await asyncio.sleep(.05)
        assert events and events[0]['pin']['selector'] == '#pay', events
        main = await launched.cdp.send('Runtime.evaluate', {'expression': 'typeof window.__nexusPick'}, session_id=session)
        assert main['result']['value'] == 'undefined'
        main = await launched.cdp.send('Runtime.evaluate', {'expression': "[...document.querySelectorAll('*')].every(e => e.shadowRoot === null)", 'returnByValue': True}, session_id=session)
        assert main['result']['value'] is True
        await launched.cdp.send('Page.navigate', {'url': 'data:text/html,<h1 id="next">Next</h1>'}, session_id=session)
        await asyncio.sleep(.3)
        await picker.command(target, {'mode': 'element'})
        second = (await launched.cdp.send('Target.createTarget', {'url': 'about:blank'}))['targetId']
        for _ in range(100):
            if second in picker.ready:
                break
            await asyncio.sleep(.05)
        await asyncio.wait_for(picker.ready[second], 10)
        await picker.command(second, {'mode': 'element'})
    finally:
        await launched.close()


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
@pytest.mark.parametrize('check_popup', [False, True], ids=['global-sse', 'popup'])
async def test_real_popup_and_global_sse(env, monkeypatch, check_popup):  # noqa: F811
    from nexus.server import build_app

    rt, _, _, _, _ = env
    with tempfile.TemporaryDirectory(prefix='nexus-picker-', dir='/tmp') as home:
        monkeypatch.setenv('NEXUS10_HOME', home)
        monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
        sid = await _session(env)
        launched = await browser_launcher.launch()
        rt.browser.nexus.launched = launched
        launched.picker.on_event = rt.browser.nexus._picker_event
        rt.browser.nexus.owned[sid] = {launched.target}
        app = build_app(rt, token='t', url='http://127.0.0.1')
        sock = socket.socket()
        sock.bind(('127.0.0.1', 0))
        sock.listen(128)
        port = sock.getsockname()[1]
        server = uvicorn.Server(uvicorn.Config(app, lifespan='off', log_level='error'))
        task = asyncio.create_task(server.serve(sockets=[sock]))
        try:
            while not server.started:
                await asyncio.sleep(.01)
            picker = launched.picker
            await asyncio.wait_for(picker.ready[launched.target], 10)
            session = picker.sessions[launched.target]
            markup = '<button style="width:200px;height:100px" onclick="window.popupAttempted=true;window.open(\'https://example.com/\',\'_blank\')">Open</button>'
            await launched.cdp.send('Runtime.evaluate', {
                'expression': 'document.body.innerHTML=' + json.dumps(markup),
            }, session_id=session)
            target = launched.target
            await picker.command(target, {'mode': 'element'})
            async with httpx.AsyncClient(timeout=10) as client:  # noqa: SIM117
                async with client.stream('GET', f'http://127.0.0.1:{port}/api/event',
                                         headers={'authorization': 'Bearer t'}) as response:
                    assert response.status_code == 200
                    lines = response.aiter_lines()
                    while await anext(lines) != 'event: server.connected':
                        pass
                    await launched.cdp.send('Input.dispatchMouseEvent', {
                        'type': 'mousePressed', 'x': 20, 'y': 20, 'button': 'left', 'clickCount': 1,
                    }, session_id=picker.sessions[target])
                    await launched.cdp.send('Input.dispatchMouseEvent', {
                        'type': 'mouseReleased', 'x': 20, 'y': 20, 'button': 'left', 'clickCount': 1,
                    }, session_id=picker.sessions[target])
                    while True:
                        line = await asyncio.wait_for(anext(lines), 10)
                        if line == 'event: browser.pick':
                            break
                    data = await anext(lines)
                    assert '"kind":"pick"' in data and target in data
            if not check_popup:
                return
            await picker.command(target, {'mode': 'off'})
            before = set(picker.sessions)
            for kind in ('mousePressed', 'mouseReleased'):
                await launched.cdp.send('Input.dispatchMouseEvent', {
                    'type': kind, 'x': 30, 'y': 30, 'button': 'left', 'clickCount': 1,
                }, session_id=session)
            attempted = await launched.cdp.send('Runtime.evaluate', {
                'expression': 'window.popupAttempted === true', 'returnByValue': True,
            }, session_id=session)
            assert attempted['result']['value'] is True
            for _ in range(100):
                new = set(picker.ready) - before
                if new:
                    break
                await asyncio.sleep(.05)
            assert new, 'engine did not create a page target for the window.open popup'
            popup = next(iter(new))
            await asyncio.wait_for(picker.ready[popup], 10)
            for _ in range(100):
                targets = (await launched.cdp.send('Target.getTargets'))['targetInfos']
                popup_url = next(t['url'] for t in targets if t['targetId'] == popup)
                if not popup_url.startswith('data:text/html,nexus-gateway-'):
                    break
                await asyncio.sleep(.05)
            assert not popup_url.startswith('data:text/html,nexus-gateway-'), popup_url
            await picker.command(popup, {'mode': 'element'})
        finally:
            server.should_exit = True
            await asyncio.wait_for(task, 10)
            await rt.shutdown()
            sock.close()
        assert not list(Path(home, 'run').glob('*.sock'))
