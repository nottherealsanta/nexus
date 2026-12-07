"""Opt-in end-to-end browser-harness isolation against two real CEF engines."""
import os
import sys
import tempfile
from pathlib import Path

import pytest

from nexus import browser


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
async def test_two_homes_and_engine_restart_use_distinct_harness_daemons(monkeypatch):
    monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
    monkeypatch.setenv('UV_PYTHON', sys.executable)
    monkeypatch.setenv('NEXUS_RUNE_BIN', '/nonexistent')
    with tempfile.TemporaryDirectory(prefix='nx-iso-', dir='/tmp') as root:
        home1, home2 = Path(root) / 'one', Path(root) / 'two'
        home1.mkdir()
        home2.mkdir()
        monkeypatch.setenv('NEXUS10_HOME', str(home1))
        first = browser.BrowserProcess(browser.NEXUS, lambda *args: None)
        monkeypatch.setenv('NEXUS10_HOME', str(home2))
        second = browser.BrowserProcess(browser.NEXUS, lambda *args: None)
        for process in (first, second):
            process.extra_env.update(UV_PYTHON=sys.executable, BH_RUNTIME_DIR=str(Path(root) / 'r'))
        try:
            monkeypatch.setenv('NEXUS10_HOME', str(home1))
            try:
                result, _ = await first.call('s1', browser.EXEC, {'code': "new_tab('data:text/html,<title>FirstHome</title>'); wait_for_load()"})
            except Exception:
                print((home1 / 'logs/browser/shared.log').read_text())
                raise
            assert not result.is_error
            name1 = first._daemon_name()
            first_id = first.launched.target
            first_port = first.launched.port
            assert (await first.launched.cdp.send('Target.getTargets'))['targetInfos']

            monkeypatch.setenv('NEXUS10_HOME', str(home2))
            result, _ = await second.call('s2', browser.EXEC, {'code': "new_tab('data:text/html,<title>SecondHome</title>'); wait_for_load()"})
            assert not result.is_error
            assert name1 != second._daemon_name()
            ids1 = {t['targetId'] for t in (await first.launched.cdp.send('Target.getTargets'))['targetInfos']}
            ids2 = {t['targetId'] for t in (await second.launched.cdp.send('Target.getTargets'))['targetInfos']}
            assert ids1.isdisjoint(ids2)
            assert set(first.info).issubset(ids1) and first.info
            assert set(second.info).issubset(ids2) and second.info

            monkeypatch.setenv('NEXUS10_HOME', str(home1))
            await first.launched.close()
            result, notice = await first.call('s1', browser.EXEC, {'code': "new_tab('data:text/html,<title>Restarted</title>'); wait_for_load()"})
            assert not result.is_error and notice == browser.RESTART_NOTICE
            assert first._daemon_name() != name1 and first.launched.port != first_port
            ids3 = {t['targetId'] for t in (await first.launched.cdp.send('Target.getTargets'))['targetInfos']}
            assert first_id not in ids3 and set(first.info).issubset(ids3) and first.info
        finally:
            monkeypatch.setenv('NEXUS10_HOME', str(home1))
            await first.close()
            monkeypatch.setenv('NEXUS10_HOME', str(home2))
            await second.close()
