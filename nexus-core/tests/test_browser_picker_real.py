"""Opt-in real-engine isolated-world CDP probe."""
import asyncio
import os

import pytest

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
