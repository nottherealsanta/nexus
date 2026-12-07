"""Opt-in real-engine probe for the native comment hit tester (plan 68 step 3)."""
import asyncio
import json
import os
import time

import pytest
from test_browser import _session, env  # noqa: F401

from nexus import browser_launcher
from nexus.browser_hittest import HitTest

MARKUP = """
<style>
  #spin { position:absolute; left:20px; top:260px; width:20px; height:20px; background:#333;
          animation: spin 2s linear infinite; }
  @keyframes spin { from { transform: rotate(0) } to { transform: rotate(360deg) } }
</style>
<div id="card" style="position:absolute;left:20px;top:20px;width:300px;height:200px;background:#eee">
  <button id="pay" style="position:absolute;left:20px;top:20px;width:120px;height:50px">Pay now</button>
  <p id="note" style="position:absolute;left:20px;top:100px;width:220px;height:40px">Notes here</p>
</div>
<div id="text" style="position:absolute;left:20px;top:300px;width:360px;height:24px">Hello selection world</div>
<div id="spin"></div>
"""


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
async def test_real_hit_test(monkeypatch):
    monkeypatch.setenv('NEXUS10_HOME', '/tmp/nexus-hittest-real-test')
    monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
    launched = await browser_launcher.launch()
    try:
        picker, target = launched.picker, launched.target
        await asyncio.wait_for(picker.ready[target], 10)
        session = picker.sessions[target]
        await launched.cdp.send('Runtime.evaluate', {
            'expression': 'document.body.innerHTML=' + json.dumps(MARKUP),
        }, session_id=session)
        await asyncio.sleep(.3)
        before = (await launched.cdp.send('Runtime.evaluate', {
            'expression': '[document.querySelectorAll("*").length, [...document.querySelectorAll("*")].every(e => e.shadowRoot === null)]',
            'returnByValue': True,
        }, session_id=session))['result']['value']
        hit = HitTest(launched.cdp)

        # Hover: one elementFromPoint, cheap enough to throttle at pointer rate.
        point = await hit.command(target, {'action': 'point', 'x': 80, 'y': 60})
        started = time.perf_counter()
        hot = await hit.command(target, {'action': 'point', 'x': 90, 'y': 65})
        hot_elapsed = (time.perf_counter() - started) * 1000
        assert point['element']['selector'] == '#pay', point
        assert point['element']['role'] == 'button'
        assert point['element']['name'] == 'Pay now'
        assert point['element']['tag'] == 'button'
        assert point['element']['x'] == 40 and point['element']['y'] == 40
        assert point['element']['w'] == 120 and point['element']['h'] == 50
        assert 'Pay now' in point['element']['html'] and point['latency_ms'] < 250, point
        assert 'Pay' in point['text'], point
        assert hot['element']['selector'] == '#pay'

        # Rect: the controls inside, without the card wrapper, and an empty area outside everything.
        rect = await hit.command(target, {'action': 'rect', 'x': 10, 'y': 10, 'w': 320, 'h': 220})
        selectors = [element['selector'] for element in rect['elements']]
        assert '#pay' in selectors and '#note' in selectors, rect
        assert '#card' not in selectors, rect
        assert rect['count'] == len(rect['elements']) <= 20
        empty = await hit.command(target, {'action': 'rect', 'x': 500, 'y': 500, 'w': 40, 'h': 40})
        assert empty['elements'] == [] and empty['count'] == 0

        # A drag range sets the selection without dispatching input; the page's current selection reads back.
        selected = await hit.command(target, {'action': 'selection',
                                              'start': {'x': 24, 'y': 312}, 'end': {'x': 300, 'y': 312}})
        assert 'Hello' in selected['text'] and 'world' in selected['text'], selected
        assert selected['element']['selector'] == '#text', selected
        assert selected['w'] > 100 and selected['rects'], selected
        current = await hit.command(target, {'action': 'selection'})
        assert current['text'] == selected['text']

        # CSS animations pause and resume; the world keeps that state between commands.
        paused = await hit.command(target, {'action': 'animations', 'animations': 'pause'})
        assert paused['paused'] is True and paused['animations'] >= 1, paused
        state = await hit.command(target, {'action': 'animations', 'animations': 'state'})
        assert state['paused'] is True and state['animations'] == paused['animations']
        resumed = await hit.command(target, {'action': 'animations', 'animations': 'resume'})
        assert resumed['paused'] is False and resumed['animations'] == paused['animations']

        after = (await launched.cdp.send('Runtime.evaluate', {
            'expression': '[document.querySelectorAll("*").length, [...document.querySelectorAll("*")].every(e => e.shadowRoot === null)]',
            'returnByValue': True,
        }, session_id=session))['result']['value']
        assert after == before
        main = await launched.cdp.send('Runtime.evaluate', {
            'expression': 'typeof window.__nexusHitTest', 'returnByValue': True,
        }, session_id=session)
        assert main['result']['value'] == 'undefined'
        print(f"hover (cold) in-page {point['latency_ms']} ms, core total {point['roundtrip_ms']} ms; "
              f"hover (hot) in-page {hot['latency_ms']} ms, core total {hot['roundtrip_ms']} ms, "
              f"test wall {hot_elapsed:.1f} ms")
    finally:
        await launched.close()


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
async def test_real_hit_test_route(env, monkeypatch):  # noqa: F811
    import socket

    import httpx
    import uvicorn

    from nexus.server import build_app

    rt, _, _, _, _ = env
    monkeypatch.setenv('NEXUS10_HOME', '/tmp/nexus-hittest-route-test')
    monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
    sid = await _session(env)
    launched = await browser_launcher.launch()
    rt.browser.nexus.launched = launched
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
        session = launched.picker.sessions[launched.target]
        await launched.cdp.send('Runtime.evaluate', {
            'expression': 'document.body.innerHTML=' + json.dumps(MARKUP),
        }, session_id=session)
        async with httpx.AsyncClient(timeout=10) as client:
            response = await client.post(f'http://127.0.0.1:{port}/api/browser/tabs/{launched.target}/hit-test/point',
                                         json={'x': 80, 'y': 60}, headers={'authorization': 'Bearer t'})
            assert response.status_code == 200, response.text
            assert response.json()['element']['selector'] == '#pay'
            assert response.json()['roundtrip_ms'] >= 0
    finally:
        server.should_exit = True
        await asyncio.wait_for(task, 15)
        await rt.shutdown()
        sock.close()
