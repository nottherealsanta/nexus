"""Opt-in real-engine probe: Pause freezes CSS, a late transition, rAF/canvas, video and SVG; resume continues."""
import asyncio
import base64
import os

import pytest

from nexus import browser_launcher
from nexus.browser_hittest import HitTest
from nexus.browser_pause import AnimationPause

PAGE = r'''<!doctype html><style>
body{margin:0}
#k{position:absolute;left:0;top:10px;width:20px;height:20px;background:red;animation:k 2s linear infinite}
@keyframes k{from{margin-left:0}to{margin-left:200px}}
#t{position:absolute;left:0;top:60px;width:20px;height:20px;background:blue;transition:margin-left 2s linear}
#btn{position:absolute;left:10px;top:200px;width:100px;height:40px}
#btn:hover{background:yellow}
</style>
<div id=k></div><div id=t></div><button id=btn>Click</button>
<canvas id=c width=100 height=20 style="position:absolute;top:100px"></canvas>
<video id=v muted style="position:absolute;top:300px;width:100px"></video>
<svg style="position:absolute;top:130px" width=200 height=40><rect id=s width=20 height=20><animate attributeName="x" from="0" to="150" dur="2s" repeatCount="indefinite"/></rect></svg>
<script>
window.raf=0;window.tmo=0;window.itv=0;window.clicks=0;window.cv=0;
(function f(){window.raf++;cv++;const x=c.getContext('2d');x.clearRect(0,0,100,20);x.fillRect(cv%80,0,20,20);requestAnimationFrame(f)})();
(function g(){window.tmo++;setTimeout(g,16)})();
setInterval(()=>window.itv++,16);
btn.onclick=()=>window.clicks++;
const cs=document.createElement('canvas');cs.width=64;cs.height=64;const cx=cs.getContext('2d');
setInterval(()=>{cx.fillStyle='#'+(Math.random()*0xffffff|0).toString(16).padStart(6,'0');cx.fillRect(0,0,64,64)},30);
v.srcObject=cs.captureStream(30);v.play();
</script>
'''
SNAP = ("({cv: cv, tmo: tmo, k: getComputedStyle(k).marginLeft, t: getComputedStyle(t).marginLeft, "
        "svg: document.querySelector('svg').getCurrentTime(), video: v.currentTime, clicks: clicks})")


@pytest.mark.skipif(not os.environ.get('NEXUS_PICKER_REAL'), reason='requires a local CEF engine')
async def test_real_pause_freezes_and_resume_continues(monkeypatch):
    monkeypatch.setenv('NEXUS10_HOME', '/tmp/nexus-pause-real-test')
    monkeypatch.setenv('NEXUS_BROWSER_ENGINE', os.environ['NEXUS_PICKER_REAL'])
    launched = await browser_launcher.launch()
    try:
        await asyncio.wait_for(launched.picker.ready[launched.target], 10)
        session, target = launched.picker.sessions[launched.target], launched.target

        async def ev(expression):
            return (await launched.cdp.send('Runtime.evaluate', {'expression': expression, 'returnByValue': True},
                                            session_id=session))['result'].get('value')

        async def moved():
            first = await ev(SNAP)
            await asyncio.sleep(.6)
            return first, await ev(SNAP)

        url = 'data:text/html;base64,' + base64.b64encode(PAGE.encode()).decode()
        await launched.cdp.send('Page.navigate', {'url': url}, session_id=session)
        await asyncio.sleep(1)
        hit = HitTest(launched.cdp)
        pauser = AnimationPause(launched.cdp, hit)
        first, second = await moved()
        assert all(first[key] != second[key] for key in ('cv', 'tmo', 'k', 'svg', 'video')), (first, second)

        assert (await pauser.command(target, 'pause'))['paused'] is True
        await ev("t.style.marginLeft = '200px'")  # a transition that starts after the pause
        first, second = await moved()
        assert first == second and second['t'] == '0px', (first, second)
        assert await ev('v.paused')
        for kind in ('mouseMoved', 'mousePressed', 'mouseReleased'):  # still clickable and hit-testable
            await launched.cdp.send('Input.dispatchMouseEvent', {'type': kind, 'x': 50, 'y': 220, 'button': 'left',
                                                                 'clickCount': 1}, session_id=session)
        assert await ev('clicks') == 1
        assert (await hit.command(target, {'action': 'point', 'x': 50, 'y': 220}))['element']['selector'] == '#btn'

        assert (await pauser.command(target, 'resume'))['paused'] is False
        first, second = await moved()
        assert all(first[key] != second[key] for key in ('cv', 'tmo', 'k', 't', 'svg', 'video')), (first, second)

        await pauser.command(target, 'pause')
        await launched.cdp.send('Page.reload', session_id=session)
        await asyncio.sleep(1.5)
        assert (await pauser.command(target, 'state'))['paused'] is False
        first, second = await moved()
        assert first['cv'] != second['cv'] and first['k'] != second['k'], (first, second)
    finally:
        await launched.close()
