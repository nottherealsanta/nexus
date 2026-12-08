"""Pause animations (plan 68 D4): CDP playback rate, the main-world shim, and the navigation reset."""
import asyncio

import pytest

from nexus.browser_cdp import CDPError
from nexus.browser_hittest import HitTest
from nexus.browser_pause import SOURCE, AnimationPause


class FakeCDP:
    def __init__(self):
        self.calls = []
        self.listeners = []
        self.page = {'paused': False}
        self.fail = None

    async def send(self, method, params=None, *, session_id=None, timeout=20.0):
        self.calls.append((method, params or {}, session_id))
        if method == 'Target.attachToTarget':
            return {'sessionId': 'S1'}
        if method == 'Animation.setPlaybackRate' and self.fail:
            raise CDPError(self.fail)
        if method == 'Runtime.evaluate':
            expression = params['expression']
            if 'getAnimations' in expression:
                return {'result': {'value': 3}}
            action = expression[expression.rindex('(') + 1:-1].strip('"')
            if action == 'pause':
                self.page = {'paused': True}
                return {'result': {'value': {'paused': True, 'media': 2, 'svg': 1, 'images': 1, 'timers': 0, 'frames': 0}}}
            if action == 'resume':
                self.page = {'paused': False}
                return {'result': {'value': {'paused': False, 'media': 0, 'svg': 0, 'images': 0, 'timers': 4, 'frames': 0}}}
            return {'result': {'value': {'paused': self.page['paused']}}}
        return {}

    def methods(self):
        return [call[0] for call in self.calls]

    def navigate(self, **frame):
        for listener in self.listeners:
            listener({'method': 'Page.frameNavigated', 'sessionId': 'S1', 'params': {'frame': frame}})


def make():
    cdp = FakeCDP()
    return cdp, AnimationPause(cdp, HitTest(cdp))


async def test_pause_freezes_via_playback_rate_and_the_page_shim():
    cdp, pause = make()
    result = await pause.command('T1', 'pause')
    assert result == {'paused': True, 'animations': 3, 'media': 2, 'svg': 1, 'images': 1, 'timers': 0, 'frames': 0}
    rate = [call for call in cdp.calls if call[0] == 'Animation.setPlaybackRate']
    assert rate == [('Animation.setPlaybackRate', {'playbackRate': 0}, 'S1')]
    assert cdp.methods().index('Animation.enable') < cdp.methods().index('Animation.setPlaybackRate')
    shim = [call for call in cdp.calls if call[0] == 'Runtime.evaluate' and SOURCE in call[1]['expression']]
    assert shim and 'contextId' not in shim[0][1]  # the page's main world, not the isolated hit-test world
    assert (await pause.command('T1', 'state'))['paused'] is True


async def test_resume_restores_rate_and_reports_flushed_callbacks():
    cdp, pause = make()
    await pause.command('T1', 'pause')
    result = await pause.command('T1', 'resume')
    assert result['paused'] is False and result['timers'] == 4 and result['media'] == 2
    assert ('Animation.setPlaybackRate', {'playbackRate': 1}, 'S1') in cdp.calls
    assert cdp.methods()[-1] == 'Animation.disable'
    assert (await pause.command('T1', 'state'))['paused'] is False
    assert (await pause.command('T1', 'resume'))['paused'] is False  # resuming a running page is a no-op


async def test_state_of_an_unpaused_page_touches_nothing():
    cdp, pause = make()
    assert (await pause.command('T1', 'state'))['paused'] is False
    assert 'Animation.enable' not in cdp.methods()


async def test_main_frame_navigation_ends_the_pause():
    cdp, pause = make()
    await pause.command('T1', 'pause')
    cdp.navigate(id='sub', parentId='main')  # an iframe navigating keeps the pause
    assert 'T1' in pause.held
    cdp.navigate(id='main')
    await asyncio.gather(*pause.tasks)
    assert 'T1' not in pause.held
    assert cdp.calls[-2:] == [('Animation.setPlaybackRate', {'playbackRate': 1}, 'S1'),
                              ('Animation.disable', {}, 'S1')]
    assert (await pause.command('T1', 'state'))['paused'] is False


async def test_state_drops_a_pause_the_page_no_longer_holds():
    cdp, pause = make()
    await pause.command('T1', 'pause')
    cdp.page = {'paused': False}  # a new document the navigation event missed
    assert (await pause.command('T1', 'state'))['paused'] is False
    assert 'T1' not in pause.held


async def test_a_failed_pause_is_an_error_not_a_fake_pause():
    cdp, pause = make()
    cdp.fail = 'Animation domain unavailable'
    with pytest.raises(CDPError):
        await pause.command('T1', 'pause')
    assert 'T1' not in pause.held


async def test_unknown_action_is_rejected():
    _, pause = make()
    with pytest.raises(ValueError):
        await pause.command('T1', 'freeze')
