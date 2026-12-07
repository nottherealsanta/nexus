"""Opt-in real-engine comment screenshot probe."""
import asyncio
import os
import tempfile

import pytest

from nexus import browser_launcher


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
async def test_real_comment_screenshot(monkeypatch):
    home = tempfile.TemporaryDirectory(prefix='nxc-', dir='/private/tmp')
    monkeypatch.setenv('NEXUS10_HOME', home.name)
    monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
    launched = await browser_launcher.launch()
    try:
        picker, target = launched.picker, launched.target
        await asyncio.wait_for(picker.ready[target], 10)
        session = picker.sessions[target]
        await launched.cdp.send('Page.navigate', {'url': 'data:text/html,<h1>Comment screenshot</h1>'}, session_id=session)
        raw, width, height = await picker.screenshot(target)
        assert raw.startswith(b'\x89PNG\r\n\x1a\n') and width > 0 and height > 0
        result = await launched.cdp.send('Runtime.evaluate', {
            'expression': 'typeof window.__nexusPick', 'returnByValue': True,
        }, session_id=session)
        assert result['result']['value'] == 'undefined'
    finally:
        await launched.close()
        home.cleanup()
