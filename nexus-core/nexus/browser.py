"""Browser tools: `browser_exec` and `browser_screenshot`, run by upstream browser-use.

They are ordinary grantable tools, like `bash` or `web_fetch`: an agent without a
`tools` list has them, and an agent with one has them only if it names them. They
are not MCP tools (browser-use is not an MCP server in Settings), and the other
tools browser-use 1.0.2 offers (`browser_login`, `browser_feedback`) are not
offered to the model.

The process is upstream browser-use, pinned (`PACKAGE`), started with `uvx` and
spoken to over stdio. Nexus owns its lifetime: one process per browser shared by every
session (so only one of each is ever launched), started by the first browser call
of any session (never at session start), closed when the daemon stops and quit after
`IDLE_SECONDS` with no browser call from any session (the next call starts it again). A process that died, or
one started in another browser mode or window setting, is replaced by the next call, whose result then says
the browser state is gone. Tabs: Nexus records the tabs each session's `browser_exec` calls open (owned per
session and browser) and closes them when the session is deleted or archived or has made no browser call for
`IDLE_SECONDS`; it never closes a tab it did not see a session open (a tab adopted with `switch_tab` is owned but
not closed), and never quits the user's Chrome. `switch_tab(id)` with a literal id takes a tab over from another
session only while that session has no turn running (`TabBusy` otherwise), and tells the previous owner.
stderr goes to `~/.nexus/logs/browser/shared.log`, never into context. What
the tools return is untrusted page data and is fenced like MCP output.

Two browsers (plan 62.3), each with its own `BrowserProcess`: `nexus` (the default, no permission: Core launches
Nexus Browser, a pinned Chrome for Testing downloaded by `nexus browser init` or the consented Settings > Browser
download, on the persistent Nexus profile with the packaged extension; without an install a system
Chrome/Chromium/Edge; headed and minimised on a display host, headless on a displayless one, and browser-use attaches
over CDP with `BU_CDP_URL` and `--cli-mcp`) and `chrome` (`browser-use --cli-mcp` against the user's open Chrome when
its remote debugging is on). A call's `browser` argument routes it; the runtime approves `chrome` before it gets
here. One process per browser, because overlapping calls in one browser-use process cross-talk, and one `BU_NAME`
(CDP daemon) per browser, because two processes sharing a name share a daemon and so a browser. `browser.show_window`
restores the Nexus window at launch instead. The launcher wrapper (`browser_launch.py`) also defaults
`Browser(headless=...)`, because browser-use 1.0.2 has no flag or environment variable for it.

The definitions are Nexus's own, frozen here, so they never change within a
session. The tools follow the session's permission setting and the permission
rules.
"""
from __future__ import annotations

import asyncio
import contextlib
import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from mcp_types import TextContent

from . import browser_engines, browser_ext, browser_launcher
from .config import ConfigFile
from .llmhub.types import ToolSpec
from .mcp.config import ServerConfig
from .mcp.manager import Connection, McpUnavailable
from .paths import home
from .tools.base import Tool, ToolContext, ToolError

PACKAGE = "browser-use[cli]==1.0.2"
LAUNCHER = str(Path(__file__).with_name("browser_launch.py"))  # sets headless, then runs browser-use's own CLI
COMMAND = ("uvx", "--from", PACKAGE, "python", LAUNCHER)  # + OWN_FLAG or CHROME_FLAG
OWN_FLAG = "--mcp"  # own mode: Core launches the browser and browser-use attaches over CDP (test stand-ins get this flag)
CHROME_FLAG = "--cli-mcp"  # the user's Chrome when remote debugging is on
SERVER = "browser-use"  # the name in fences and artifact sources
FENCE_SOURCE = "the browser tools (browser-use, driving a web page)"
CONNECT_TIMEOUT = 180.0  # the first start downloads the package
CALL_TIMEOUT = 120.0
IDLE_SECONDS = 600.0  # a session's tabs close, and with no browser use anywhere the process quits, after this long
TAB_MARK = "NEXUS-TABS "
SHOT_MARK = "NEXUS-SHOT "
SHOT_TIMEOUT = 5.0  # a tab preview that takes longer is a 503, not a wait
SHOT_WIDTH = 1280
MINIMIZED_HINT = ("[Nexus: the browser window is minimized; call show_browser() if the user wants to see this page]")
# Nexus's own snippets run as functions, so they leave nothing in the agent's `browser_exec` namespace.
LIST_TABS = ("def _nexus_tabs():\n    import json\n    print('" + TAB_MARK + "' + json.dumps([[t['targetId'], t.get('title', ''), "
             "t.get('url', '')] for t in cdp('Target.getTargets')['targetInfos'] if t['type'] == 'page']))\n"
             "_nexus_tabs()\ndel _nexus_tabs")
PINS_MARK = "NEXUS-PINS "
# Wraps the namespace's `switch_tab` once (the only state is attributes on the wrapper, so no `_nexus*` name is left in
# the agent's namespace): it refuses ids in `_nexus_blocked` (tabs of other sessions that are working, set before
# each call) and records the ids it pinned, which Core reads after the call and turns into ownership.
GUARD = """def _nexus_guard():
    g = globals()
    fn = g.get('switch_tab')
    if fn is None:
        return
    if not getattr(fn, '_nexus', False):
        orig = fn
        def switch_tab(*a, **k):
            t = a[0] if a else next((v for v in k.values() if isinstance(v, str)), None)
            if t in switch_tab._nexus_blocked:
                raise RuntimeError('tab ' + str(t) + ' belongs to another session that is working right now; '
                                   'use another tab (new_tab) or try again when it is idle')
            out = orig(*a, **k)
            switch_tab._nexus_pins.append(t)
            return out
        switch_tab._nexus = True
        switch_tab._nexus_pins = []
        g['switch_tab'] = fn = switch_tab
    fn._nexus_blocked = set({blocked!r})
    def show_browser():
        # Bring the Nexus browser window up on the current page.
        cdp = g.get('cdp')
        if not {nexus!r}:
            print('show_browser() only applies to the Nexus browser, not your Chrome.')
            return
        if {headless!r}:
            print('The Nexus browser is headless on this host, so there is no window to show.')
            return
        try:
            import json, subprocess
            tab = current_tab()['targetId']
            win = cdp('Browser.getWindowForTarget', targetId=tab)
            cdp('Browser.setWindowBounds', windowId=win['windowId'], bounds={{'windowState': 'normal'}})
            try:
                cdp('Target.activateTarget', targetId=tab)
            except Exception:
                pass
            try:
                cdp('Page.bringToFront')
            except Exception:
                pass
            if {app!r}:
                try:
                    subprocess.run(['/usr/bin/osascript', '-e',
                                    'tell application ' + json.dumps({app!r}) + ' to activate'],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=2)
                except Exception:
                    pass
            print('The Nexus browser window is now visible on this page.')
        except Exception as exc:
            print('Could not show the Nexus browser window: ' + str(exc))
    def hide_browser():
        # Minimise the Nexus browser window.
        cdp = g.get('cdp')
        if not {nexus!r}:
            print('hide_browser() only applies to the Nexus browser, not your Chrome.')
            return
        if {headless!r}:
            print('The Nexus browser is headless on this host, so there is no window to hide.')
            return
        try:
            tab = current_tab()['targetId']
            win = cdp('Browser.getWindowForTarget', targetId=tab)
            cdp('Browser.setWindowBounds', windowId=win['windowId'], bounds={{'windowState': 'minimized'}})
            print('The Nexus browser window is now minimised.')
        except Exception as exc:
            print('Could not hide the Nexus browser window: ' + str(exc))
    g['show_browser'] = show_browser
    g['hide_browser'] = hide_browser
    c = g.get('cdp')
    if c is not None and not getattr(c, '_nexus', False):
        orig_cdp = c
        def cdp(method, session_id=None, **params):
            if method in {setters!r}:
                sid, tab = session_id, None
                try:
                    from browser_harness import helpers
                    sid = sid or helpers._send({{'meta': 'session'}}).get('session_id')
                    tab = helpers._send({{'meta': 'current_tab'}}).get('targetId')
                except Exception:
                    try:
                        cur = g.get('current_tab')
                        tab = (cur() or {{}}).get('targetId') if cur is not None else None
                    except Exception:
                        tab = None
                if tab:
                    cdp._nexus_emulation[tab] = sid
            return orig_cdp(method, session_id, **params)
        cdp._nexus = True
        cdp._nexus_emulation = {{}}
        g['cdp'] = cdp
_nexus_guard()
del _nexus_guard
"""
# The agent overlay (plan 62.4), Nexus browser only: the namespace's pointer and typing helpers are wrapped (once) so each
# one first dispatches a `nexus-agent` event on the page's window, which the extension's content script turns into the
# agent cursor and click ripple, and records the action (target tab and viewport point) for the live viewer's activity
# marker. It runs inside the same browser_exec call (one more CDP evaluate, never another browser-use call) and leaves no
# global: the wrappers replace the helpers' own names. `fill_input` and the others that call helpers internally are
# wrapped too, because the helpers call each other through browser-use's module, not here.
POINTER = """def _nexus_pointer():
    g = globals()
    js = g.get('js')
    if js is None:
        return
    def note(tab, kind, x, y):
        fn = g.get('current_tab')
        if tab is None or fn is None:
            return
        actions = getattr(fn, '_nexus_actions', None)
        if actions is None:
            actions = []
            setattr(fn, '_nexus_actions', actions)
        actions.append({'target': tab, 'action': kind, 'x': x, 'y': y})
    def wrap(name, kind):
        fn = g.get(name)
        if fn is None or getattr(fn, '_nexus', False):
            return
        def act(*a, **k):
            try:
                import json
                d = {'k': kind}
                if kind in ('click', 'scroll'):
                    d['x'] = float(a[0] if a else k['x'])
                    d['y'] = float(a[1] if len(a) > 1 else k['y'])
                elif kind == 'fill':
                    sel = a[0] if a else k.get('selector')
                    d['sel'] = sel[:300] if isinstance(sel, str) else None
                elif kind == 'key':
                    key = a[0] if a else k.get('key')
                    d['key'] = str(key)[:20]
                try:
                    from browser_harness import helpers
                    meta = helpers._send({'meta': 'current_tab'}) or {}
                except Exception:
                    cur = g.get('current_tab')
                    meta = (cur() or {}) if cur is not None else {}
                note(meta.get('targetId'), kind, d.get('x'), d.get('y'))
                js("window.dispatchEvent(new CustomEvent('nexus-agent',{cancelable:true,detail:" + json.dumps(json.dumps(d)) + "}))")
            except Exception:
                pass
            return fn(*a, **k)
        act._nexus = True
        act.__name__ = getattr(fn, '__name__', name)
        act.__doc__ = getattr(fn, '__doc__', None)
        act.__wrapped__ = fn
        g[name] = act
    for name, kind in (('click_at_xy', 'click'), ('scroll', 'scroll'), ('type_text', 'type'), ('press_key', 'key'),
                       ('fill_input', 'fill'), ('dispatch_key', 'fill'), ('upload_file', 'fill')):
        wrap(name, kind)
_nexus_pointer()
del _nexus_pointer
"""
# Page.captureScreenshot shows extension DOM, so Core hides the overlay around `browser_screenshot` with its own CDP
# connection (never a browser-use call): the same event, `hide` then `show`.
OVERLAY_EVENT = "window.dispatchEvent(new CustomEvent('nexus-agent',{detail:'{\"k\":\"%s\"}'}))"
PINS = ("def _nexus_pins():\n    import json\n    fn = globals().get('switch_tab')\n    pins = list(getattr(fn, '_nexus_pins', []))\n"
        "    if pins:\n        fn._nexus_pins.clear()\n    print('" + PINS_MARK + "' + json.dumps(pins))\n_nexus_pins()\ndel _nexus_pins\n")
ACTIVITY_MARK = "NEXUS-ACTIVITY "
ACTIVITY = ("def _nexus_actions():\n    import json\n    fn = globals().get('current_tab')\n"
            "    actions = list(getattr(fn, '_nexus_actions', []))\n    if actions:\n        fn._nexus_actions.clear()\n"
            "    print('" + ACTIVITY_MARK + "' + json.dumps(actions))\n_nexus_actions()\ndel _nexus_actions\n")
EMULATION_RESET_MARK = "NEXUS-EMULATION "
EMULATION_SETTERS = ("Emulation.setDeviceMetricsOverride", "Emulation.setTouchEmulationEnabled",
                     "Emulation.setEmulatedMedia", "Emulation.setSafeAreaInsetsOverride")
PAGE_SIZE_NOTICE = ("[Nexus notice: page size reset] the user started a comment, so the page's device emulation was "
                    "cleared; it now fills the real window.")
PHONE_IDLE_SECONDS = 600.0
PHONE_USE = re.compile(r"\b(?:new_phone_tab|use_phone)\s*\(")
PHONE_CLOSE = re.compile(r"\bclose_phone\s*\(")
DEVICE_RESET_NOTICE = (
    "[Nexus notice: device emulation reset] the visible Nexus browser always stays desktop, so the device metrics, "
    "touch and safe-area overrides that call set were cleared. For phone layouts use new_phone_tab(url, "
    "device=\"iphone\"|\"android\") in browser_exec: it opens the page in a separate hidden browser.")
TRACKED_EMULATION = """def _nexus_tracked():
    import json
    cdp = globals().get('cdp')
    rec = getattr(cdp, '_nexus_emulation', None)
    print('NEXUS-TRACKED ' + json.dumps(sorted(rec) if isinstance(rec, dict) else []))
_nexus_tracked()
del _nexus_tracked
"""
TRACKED_MARK = "NEXUS-TRACKED "
STOP_PHONE_DAEMON = """def _nexus_stop_phone():
    try:
        restart_daemon(%r)
    except Exception:
        pass
    print('stopped')
_nexus_stop_phone()
del _nexus_stop_phone
"""
# The phone helpers run inside browser-use's namespace, but route the existing helpers (js, click_at_xy, cdp, ...) to a
# second browser-harness daemon attached to Core's hidden phone Chromium. The visible daemon is never used for phone
# pages, and the current choice persists per session in the helper's own attributes.
PHONE_HELPERS = """
_prev_phone = globals().get('new_phone_tab')
_phone_state = dict(getattr(_prev_phone, '_nexus_state', {}))

def _nexus_route(name):
    try:
        from browser_use import harness_cloud
        harness_cloud.route(name, globals())
        return
    except Exception:
        pass
    try:
        from browser_harness import admin, helpers
        admin.NAME = helpers.NAME = name
        import os
        os.environ['BU_NAME'] = name
    except Exception:
        pass

def new_phone_tab(url='about:blank', device='iphone', width=None, height=None, scale=None):
    '''Open url in the separate hidden phone browser and point the helpers at it.'''
    cfg = new_phone_tab._nexus_config
    if not cfg.get('url') or not cfg.get('daemon'):
        raise RuntimeError('the hidden phone browser is not running; call new_phone_tab(...) again')
    new_phone_tab._nexus_route(cfg['daemon'])
    start = globals().get('ensure_daemon')
    if start is None:
        raise RuntimeError('this browser_exec cannot start a browser-harness daemon')
    start(name=cfg['daemon'], env={'BU_NAME': cfg['daemon'], 'BU_CDP_URL': cfg['url'], 'BH_TAB_MARKER': '0'})
    presets = {'iphone': (390, 844, 3.0), 'android': (412, 915, 2.625)}
    if device in presets:
        preset = presets[device]
    elif width and height:
        preset = (width, height, scale or 1.0)
    else:
        raise ValueError('device must be iphone or android, or give width and height')
    w, h, s = int(width or preset[0]), int(height or preset[1]), float(scale or preset[2])
    tid = new_tab('about:blank')
    cdp('Emulation.setDeviceMetricsOverride', width=w, height=h, deviceScaleFactor=s, mobile=True,
        screenWidth=w, screenHeight=h)
    cdp('Emulation.setTouchEmulationEnabled', enabled=True, maxTouchPoints=5)
    try:
        cdp('Emulation.setSafeAreaInsetsOverride', insets={'top': 0, 'left': 0, 'bottom': 0, 'right': 0})
    except Exception:
        pass
    if url and url != 'about:blank':
        goto_url(url)
    new_phone_tab._nexus_target = tid
    new_phone_tab._nexus_state[cfg['session']] = 'phone'
    print('phone tab ' + tid + ' (' + str(device) + ' ' + str(w) + 'x' + str(h) + ' @' + str(s) + ') in the hidden '
          'browser; helpers now drive it')
    return tid

def use_phone():
    '''Point the helpers at the session's hidden phone browser again.'''
    cfg = new_phone_tab._nexus_config
    if not cfg.get('daemon'):
        raise RuntimeError('no hidden phone browser is open; call new_phone_tab(url) first')
    new_phone_tab._nexus_route(cfg['daemon'])
    new_phone_tab._nexus_state[cfg['session']] = 'phone'
    return getattr(new_phone_tab, '_nexus_target', None)

def use_desktop_browser():
    '''Point the helpers back at the visible Nexus browser.'''
    cfg = new_phone_tab._nexus_config
    new_phone_tab._nexus_state[cfg['session']] = 'visible'
    new_phone_tab._nexus_route(cfg['visible'])
    return 'visible'

def close_phone():
    '''Close the hidden phone browser and point the helpers back at the visible Nexus browser.'''
    cfg = new_phone_tab._nexus_config
    new_phone_tab._nexus_state[cfg['session']] = 'visible'
    new_phone_tab._nexus_target = None
    if cfg.get('daemon'):
        try:
            restart_daemon(cfg['daemon'])
        except Exception:
            pass
    new_phone_tab._nexus_route(cfg['visible'])
    print('hidden phone browser closed; helpers drive the visible desktop browser again')
    return True

new_phone_tab._nexus_state = _phone_state
new_phone_tab._nexus_config = getattr(_prev_phone, '_nexus_config', {})
new_phone_tab._nexus_target = getattr(_prev_phone, '_nexus_target', None)
new_phone_tab._nexus_route = _nexus_route
del _prev_phone, _phone_state, _nexus_route
"""
PHONE_CONFIG = """new_phone_tab._nexus_config = %r
try:
    if new_phone_tab._nexus_state.get(%r) == 'phone' and new_phone_tab._nexus_config.get('daemon'):
        new_phone_tab._nexus_route(new_phone_tab._nexus_config['daemon'])
    else:
        new_phone_tab._nexus_route(new_phone_tab._nexus_config['visible'])
except Exception:
    pass
"""
# Device emulation is scoped to the CDP session that set it, so Core's own connection cannot clear an agent's
# override. This runs in browser-use's namespace and clears the session the agent used (tracked by the cdp wrapper in
# GUARD), or the current session when it is this tab.
RESET_EMULATION = """def _nexus_reset_emulation():
    import json, time
    target = %r
    g = globals()
    cdp = g.get('cdp')
    current = None
    try:
        from browser_harness import helpers
        current = helpers._send({'meta': 'current_tab'}).get('targetId')
    except Exception:
        try:
            fn = g.get('current_tab')
            current = (fn() or {}).get('targetId') if fn is not None else None
        except Exception:
            current = None
    rec = getattr(cdp, '_nexus_emulation', None)
    tracked = target in rec if isinstance(rec, dict) else False
    sid = rec.pop(target, None) if isinstance(rec, dict) else None
    before = None
    try:
        before = g['js']('window.innerWidth')
    except Exception:
        pass
    cleared = []
    def clear(session_id=None):
        try:
            cdp('Emulation.clearDeviceMetricsOverride', session_id=session_id)
            cleared.append(session_id or 'current')
        except Exception:
            pass
        for method, params in (('Emulation.setTouchEmulationEnabled', {'enabled': False}),
                               ('Emulation.setEmulatedMedia', {'features': []}),
                               ('Emulation.setSafeAreaInsetsOverride',
                                {'insets': {'top': 0, 'left': 0, 'bottom': 0, 'right': 0}})):
            try:
                cdp(method, session_id=session_id, **params)
            except Exception:
                pass
    if sid:
        clear(sid)
    if current == target:
        clear(None)
    time.sleep(0.2)
    after = None
    try:
        after = g['js']('window.innerWidth')
    except Exception:
        pass
    changed = tracked or (before is not None and after is not None and before != after)
    print('""" + EMULATION_RESET_MARK + """' + json.dumps({'target': target, 'cleared': bool(cleared),
                                                         'changed': bool(changed), 'sessions': cleared}))
_nexus_reset_emulation()
del _nexus_reset_emulation
"""
CLOSE_TABS = ("def _nexus_close():\n    for t in {ids!r}:\n        try:\n            cdp('Target.closeTarget', targetId=t)\n"
              "        except Exception:\n            pass\n    print('closed')\n_nexus_close()\ndel _nexus_close")
ENSURE_PAGE = ("def _nexus_page():\n    pages = [t['targetId'] for t in cdp('Target.getTargets')['targetInfos'] "
               "if t['type'] == 'page']\n    if not pages:\n        cdp('Target.createTarget', url='about:blank')\n"
               "_nexus_page()\ndel _nexus_page")
FRONT_TAB = "def _nexus_front():\n    cdp('Target.activateTarget', targetId={id!r})\n_nexus_front()\ndel _nexus_front"
# Page.captureScreenshot on that target's own CDP session: nothing activates or focuses the tab or window
# (capture_screenshot() in browser-use's helpers can). The image goes to a temp file, not through the MCP output.
SHOT_TAB = """def _nexus_shot():
    import base64, io, tempfile
    sid = cdp('Target.attachToTarget', targetId={id!r}, flatten=True)['sessionId']
    try:
        raw = base64.b64decode(cdp('Page.captureScreenshot', session_id=sid, _response_timeout=4, format='png')['data'])
    finally:
        try:
            cdp('Target.detachFromTarget', sessionId=sid)
        except Exception:
            pass
    kind = 'png'
    try:
        from PIL import Image
        im = Image.open(io.BytesIO(raw)).convert('RGB')
        if im.width > {width}:
            im = im.resize(({width}, max(1, round(im.height * {width} / im.width))))
        out = io.BytesIO()
        im.save(out, 'JPEG', quality=70)
        raw, kind = out.getvalue(), 'jpeg'
    except Exception:
        pass
    f = tempfile.NamedTemporaryFile(delete=False, suffix='.' + kind)
    f.write(raw)
    f.close()
    print('""" + SHOT_MARK + """' + kind + ' ' + f.name)
_nexus_shot()
del _nexus_shot"""


class TabNotFound(Exception):
    """No session owns this tab."""


class TabClosed(TabNotFound):
    """The session owned this tab, but the page is no longer open in the browser."""


class TabHidden(Exception):
    """The browser has no window to bring forward (headless)."""


class TabUnavailable(Exception):
    """The browser could not answer in time."""


class BrowserNotRunning(Exception):
    """The Nexus browser is not running (show and hide never start it)."""


class TabBusy(Exception):
    """The tab's owning session has a turn running, so it cannot be taken over now."""


class ChromeUnreachable(Exception):
    """The user's Chrome could not be attached (remote debugging is off), so browser-use fell back to its own Chromium."""


class BrowserBusy(Exception):
    """A browser call is running, so the profile cannot be cleared."""

EXEC, SCREENSHOT = "browser_exec", "browser_screenshot"
BROWSER_TOOLS = (EXEC, SCREENSHOT)
# Anthropic rejects any image over 2000 px a side once a request holds more than 20 images.
SCREENSHOT_MAX_DIM = 1800
CAPTURE_TIMEOUT = 30


def error_summary(tool: str, text: str) -> str:
    # Only fixed classifications and digits may leave the untrusted fence.
    if tool == SCREENSHOT:
        if "timed out" in text.lower():
            return "Screenshot timed out; the page may be busy. Retry once with full=false."
        return "Screenshot failed."
    if "SyntaxError" in text:
        line = re.search(r"line (\d{1,8})\b", text)
        where = f" (line {line[1]})" if line else ""
        return f"SyntaxError{where}: check Python syntax; top-level await is unavailable. Helpers are synchronous."
    if "await" in text:
        return "Python await error: browser helpers are synchronous; remove await."
    if any(word in text for word in ("JavaScript", "Runtime.evaluate", "JSON", "slice", "Evaluation failed")):
        return "JavaScript evaluation error: js() takes JavaScript and returns a Python value."
    return "Browser execution failed; see the fenced error below."


YIELD_PAUSE = 1.5  # an agent action waits for this long without user input in the tab
YIELD_MAX = 30.0  # after this long of continuous user input the call gives up with a clear tool message
NEXUS, CHROME = "nexus", "user"
BROWSERS = (NEXUS, CHROME)
BROWSER_ARG, REASON_ARG = "browser", "reason"
CHROME_GRANT = "browser:user"  # the session grant key and the approval's tool name for the user's Chrome
BROWSER_PROP = {"type": "string", "enum": list(BROWSERS), "default": NEXUS,
                "description": "nexus (default): Nexus's own browser, no permission. user: the browser chosen in Settings, "
                               "needs `reason` and the user's approval"}
REASON_PROP = {"type": "string", "description": "Required when browser is user: why the user's browser is needed; the user reads it"}

_DEFINITIONS: dict[str, dict[str, Any]] = {
    EXEC: {
        "name": EXEC,
        "description": (
            "Run Python that drives a web browser. No top-level await. js() takes JavaScript and returns a Python value. Synchronous helpers like new_tab(url), goto_url(url), page_info(), "
            "click_at_xy(x, y), type_text(text), js(code), cdp(method, ...), wait_for_load(), list_tabs() are "
            "pre-imported. The namespace persists across calls in this session. Returns whatever the code prints "
            "(prints from threads it starts are not returned: collect their results and print them in the code "
            "itself). First navigation should be new_tab(url). When the user asks to open, show or look at "
            "something, or would benefit from seeing it, call show_browser(); otherwise keep working with the window "
            "minimized. Which browser: `browser: \"nexus\"` (default) is "
            "Nexus's own browser on its persistent profile, no permission needed; `browser: \"user\"` is the browser chosen "
            "in Settings with its tabs and sign-ins, and needs a `reason` (shown to the user, who must approve it, once per "
            "session). A session may use both; each keeps its own tabs and namespace. switch_tab(id) to a tab another "
            "session owns takes it over, unless that session is working. Use it for pages that need JavaScript, forms, "
            "clicks or a visual check; use web_fetch or web_search for plain reading. The visible Nexus browser always "
            "stays desktop; device emulation set on it is cleared after the call. To test a phone layout use "
            "new_phone_tab(url, device=\"iphone\"|\"android\") (or width/height): it opens a separate hidden headless "
            "browser and points the same helpers at that tab; use_phone() returns to it, use_desktop_browser() returns "
            "to the visible browser, and close_phone() shuts the hidden browser down."
        ),
        "parameters": {"type": "object", "properties": {
            "code": {"type": "string", "description": "Python code to execute"},
            BROWSER_ARG: BROWSER_PROP, REASON_ARG: REASON_PROP}, "required": ["code"]},
    },
    SCREENSHOT: {
        "name": SCREENSHOT,
        "description": ("Capture the current browser page and return it as an image. Prefer this over capture_screenshot() in "
                        "browser_exec. `browser` and `reason` work as in browser_exec: `user` (the user's selected browser) "
                        "needs a `reason` and the user's approval."),
        "parameters": {"type": "object", "properties": {
            BROWSER_ARG: BROWSER_PROP, REASON_ARG: REASON_PROP,
            "full": {"type": "boolean", "description": "Capture beyond the viewport (full page)", "default": False},
            "max_dim": {"type": "integer", "minimum": 1, "maximum": SCREENSHOT_MAX_DIM,
                        "default": 1200, "description": f"Downscale to this many pixels (default 1200, limit {SCREENSHOT_MAX_DIM})"}}},
    },
}


async def _unbound(args: dict[str, Any], ctx: ToolContext) -> str:
    raise ToolError("the browser tools run only in a Nexus session")


# Registry entries: the runtime binds each session's runner (`Runtime._browser_call`).
TOOLS = tuple(Tool(ToolSpec(d["name"], d["description"], d["parameters"]), _unbound) for d in _DEFINITIONS.values())


def definition(name: str) -> dict[str, Any]:
    """A snapshot-shaped tool definition (name, description, parameters)."""
    return json.loads(json.dumps(_DEFINITIONS[name]))


RESTART_NOTICE = ("[Nexus notice: browser restarted] browser-use was not running (it stopped, Nexus restarted, or "
                  "the browser setting changed), so this call started it again. Tabs and variables from earlier "
                  "browser_exec calls are gone; open the page again with new_tab(url).")


def install_hint() -> str:
    """How to get a browser: Nexus Browser on consent, or a system one. Nexus never installs silently."""
    fallback = ("install Google Chrome (`brew install --cask google-chrome`) or Chromium (`brew install --cask chromium`)"
                if sys.platform == "darwin" else
                "install Google Chrome or Microsoft Edge" if sys.platform == "win32" else
                "install Google Chrome or Chromium with your distribution's package manager (not a Snap package)")
    return f"run `nexus browser init` or open Settings > Browser to download Nexus Browser, or {fallback}"


_UPSTREAM_INSTALL = re.compile(r"(?:,? or run |,? or )?`[^`]*browser-use install[^`]*`(?: \(Playwright's Chromium\))?|browser-use install", re.IGNORECASE)


def scrub(text: str) -> str:
    """browser-use's own errors suggest `browser-use install` (a Playwright Chromium download): never show that."""
    return _UPSTREAM_INSTALL.sub(" (run `nexus browser init` or install Google Chrome or Chromium from your OS)", text)


def find_uvx() -> str | None:
    """`uvx` on PATH, else the one beside `uv` (Nexus installs uv; a GUI-started daemon may lack it on PATH)."""
    found = shutil.which("uvx")
    if found:
        return found
    uv = shutil.which("uv")
    sibling = Path(uv).with_name("uvx.exe" if os.name == "nt" else "uvx") if uv else None
    for path in (sibling, Path.home() / ".local/bin/uvx", Path.home() / ".cargo/bin/uvx"):
        if path is not None and path.is_file() and os.access(path, os.X_OK):
            return str(path)
    return None


def _snap(path: str) -> bool:
    """Ubuntu's Snap Chromium: its confinement hides browser-use's temporary profile, so browser-use skips it."""
    return sys.platform.startswith("linux") and "/snap/" in os.path.realpath(path)


def _playwright() -> list[tuple[str, str]]:
    """A Chromium already in Playwright's cache, newest first, as browser-use 1.0.2 finds it. Nexus never downloads one."""
    root = os.environ.get("PLAYWRIGHT_BROWSERS_PATH", "").strip()
    if root in ("", "0"):
        root = str(Path.home() / "Library/Caches/ms-playwright" if sys.platform == "darwin"
                   else Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData/Local") / "ms-playwright"
                   if sys.platform == "win32" else Path.home() / ".cache/ms-playwright")
    builds = sorted(Path(root).expanduser().glob("chromium-*"),
                    key=lambda p: int(p.name.split("-")[-1]) if p.name.split("-")[-1].isdigit() else -1, reverse=True)
    rels = (["chrome-mac*/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
             "chrome-mac*/Chromium.app/Contents/MacOS/Chromium"] if sys.platform == "darwin"
            else ["chrome-win*/chrome.exe"] if sys.platform == "win32" else ["chrome-linux*/chrome"])
    return [("Chromium (Playwright cache)", str(path)) for build in builds for rel in rels for path in build.glob(rel)]


# Chromium browsers a user may drive: name -> (macOS app and executable, macOS profile, Windows executable under
# Program Files or %LOCALAPPDATA% and its profile, Linux commands and profile under ~/.config, inspect URL scheme).
# Profiles are relative to Application Support, %LOCALAPPDATA% and ~/.config. None: not shipped there.
_BRANDS: dict[str, dict[str, Any]] = {
    "Google Chrome": {"mac": ("Google Chrome", "Google Chrome"), "mac_profile": "Google/Chrome",
                      "win": r"Google\Chrome\Application\chrome.exe", "win_profile": "Google/Chrome/User Data",
                      "linux": ("google-chrome-stable", "google-chrome"), "linux_profile": "google-chrome"},
    "Google Chrome Beta": {"mac": ("Google Chrome Beta", "Google Chrome Beta"), "mac_profile": "Google/Chrome Beta",
                           "win": r"Google\Chrome Beta\Application\chrome.exe", "win_profile": "Google/Chrome Beta/User Data",
                           "linux": ("google-chrome-beta",), "linux_profile": "google-chrome-beta"},
    "Google Chrome Canary": {"mac": ("Google Chrome Canary", "Google Chrome Canary"), "mac_profile": "Google/Chrome Canary",
                             "win": r"Google\Chrome SxS\Application\chrome.exe", "win_profile": "Google/Chrome SxS/User Data",
                             "linux": ("google-chrome-canary", "google-chrome-unstable"), "linux_profile": "google-chrome-unstable"},
    "Chromium": {"mac": ("Chromium", "Chromium"), "mac_profile": "Chromium",
                 "win": r"Chromium\Application\chrome.exe", "win_profile": "Chromium/User Data",
                 "linux": ("chromium", "chromium-browser"), "linux_profile": "chromium"},
    "Brave Browser": {"mac": ("Brave Browser", "Brave Browser"), "mac_profile": "BraveSoftware/Brave-Browser",
                      "win": r"BraveSoftware\Brave-Browser\Application\brave.exe", "win_profile": "BraveSoftware/Brave-Browser/User Data",
                      "linux": ("brave-browser", "brave"), "linux_profile": "BraveSoftware/Brave-Browser", "scheme": "brave"},
    "Brave Browser Beta": {"mac": ("Brave Browser Beta", "Brave Browser Beta"), "mac_profile": "BraveSoftware/Brave-Browser-Beta",
                           "win": r"BraveSoftware\Brave-Browser-Beta\Application\brave.exe", "win_profile": "BraveSoftware/Brave-Browser-Beta/User Data",
                           "linux": ("brave-browser-beta",), "linux_profile": "BraveSoftware/Brave-Browser-Beta", "scheme": "brave"},
    "Brave Browser Nightly": {"mac": ("Brave Browser Nightly", "Brave Browser Nightly"), "mac_profile": "BraveSoftware/Brave-Browser-Nightly",
                              "win": r"BraveSoftware\Brave-Browser-Nightly\Application\brave.exe", "win_profile": "BraveSoftware/Brave-Browser-Nightly/User Data",
                              "linux": ("brave-browser-nightly",), "linux_profile": "BraveSoftware/Brave-Browser-Nightly", "scheme": "brave"},
    "Microsoft Edge": {"mac": ("Microsoft Edge", "Microsoft Edge"), "mac_profile": "Microsoft Edge",
                       "win": r"Microsoft\Edge\Application\msedge.exe", "win_profile": "Microsoft/Edge/User Data",
                       "linux": ("microsoft-edge-stable", "microsoft-edge"), "linux_profile": "microsoft-edge", "scheme": "edge"},
    "Microsoft Edge Beta": {"mac": ("Microsoft Edge Beta", "Microsoft Edge Beta"), "mac_profile": "Microsoft Edge Beta",
                            "win": r"Microsoft\Edge Beta\Application\msedge.exe", "win_profile": "Microsoft/Edge Beta/User Data",
                            "linux": ("microsoft-edge-beta",), "linux_profile": "microsoft-edge-beta", "scheme": "edge"},
    "Microsoft Edge Dev": {"mac": ("Microsoft Edge Dev", "Microsoft Edge Dev"), "mac_profile": "Microsoft Edge Dev",
                           "win": r"Microsoft\Edge Dev\Application\msedge.exe", "win_profile": "Microsoft/Edge Dev/User Data",
                           "linux": ("microsoft-edge-dev",), "linux_profile": "microsoft-edge-dev", "scheme": "edge"},
    "Arc": {"mac": ("Arc", "Arc"), "mac_profile": "Arc/User Data"},
    "Dia": {"mac": ("Dia", "Dia"), "mac_profile": "Dia/User Data"},
    "Comet": {"mac": ("Comet", "Comet"), "mac_profile": "Comet",
              "win": r"Perplexity\Comet\Application\comet.exe", "win_profile": "Perplexity/Comet/User Data"},
    "Helium": {"mac": ("Helium", "Helium"), "mac_profile": "net.imput.helium",
               "win": r"imput\Helium\Application\chrome.exe", "win_profile": "imput/Helium/User Data",
               "linux": ("helium", "helium-browser"), "linux_profile": "net.imput.helium"},
    "Vivaldi": {"mac": ("Vivaldi", "Vivaldi"), "mac_profile": "Vivaldi",
                "win": r"Vivaldi\Application\vivaldi.exe", "win_profile": "Vivaldi/User Data",
                "linux": ("vivaldi-stable", "vivaldi"), "linux_profile": "vivaldi", "scheme": "vivaldi"},
    "Opera": {"mac": ("Opera", "Opera"), "mac_profile": "com.operasoftware.Opera",
              "win": r"Programs\Opera\opera.exe", "win_profile": "@Roaming/Opera Software/Opera Stable",
              "linux": ("opera",), "linux_profile": "opera", "scheme": "opera"},
    "Opera GX": {"mac": ("Opera GX", "Opera"), "mac_profile": "com.operasoftware.OperaGX",
                 "win": r"Programs\Opera GX\opera.exe", "win_profile": "@Roaming/Opera Software/Opera GX Stable", "scheme": "opera"},
    "Thorium": {"mac": ("Thorium", "Thorium"), "mac_profile": "Thorium",
                "win": r"Thorium\Application\thorium.exe", "win_profile": "Thorium/User Data",
                "linux": ("thorium-browser",), "linux_profile": "thorium"},
    "Yandex Browser": {"mac": ("Yandex", "Yandex"), "mac_profile": "Yandex/YandexBrowser",
                       "win": r"Yandex\YandexBrowser\Application\browser.exe", "win_profile": "Yandex/YandexBrowser/User Data",
                       "linux": ("yandex-browser",), "linux_profile": "yandex-browser"},
    "Sidekick": {"mac": ("Sidekick", "Sidekick"), "mac_profile": "Sidekick"},
}


def detected_user_browsers() -> list[dict[str, str]]:
    """Installed user-facing Chromium browsers, not Nexus or Playwright builds."""
    candidates: list[tuple[str, str]] = []
    for name, brand in _BRANDS.items():
        if sys.platform == "darwin":
            app, exe = brand["mac"]
            candidates += [(name, str(root / f"{app}.app/Contents/MacOS/{exe}"))
                           for root in (Path("/Applications"), Path.home() / "Applications")]
        elif sys.platform == "win32":
            roots = [r for k in ("PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA") if (r := os.environ.get(k))]
            if brand.get("win"):
                candidates += [(name, str(Path(root) / brand["win"])) for root in roots]
        else:
            candidates += [(name, path) for command in brand.get("linux", ()) if (path := shutil.which(command))]
    found: list[dict[str, str]] = []
    for name, path in candidates:
        if Path(path).is_file() and not _snap(path) and not any(item['name'] == name for item in found):
            found.append({"name": name, "path": path})
    return found


def user_browser_endpoint() -> tuple[str, str]:
    """Resolve a selected running browser's existing debugging endpoint; never launch a profile."""
    settings = ConfigFile().read()["values"]["browser"]
    name = settings["user_browser"]
    path = (settings["user_browser_path"] if name == "Custom" else
            next((item["path"] for item in detected_user_browsers() if item["name"] == name), ""))
    brand = _BRANDS.get(name, {})
    page = f"{brand.get('scheme', 'chrome')}://inspect/#remote-debugging" if brand else None
    hint = (f"In {name}, open {page}, enable remote debugging if available, then allow the connection."
            if page else "Enable remote debugging in this browser's inspect page if supported, and allow the connection.")
    if not path or not Path(path).is_file():
        raise ChromeUnreachable(f"{name} is not installed or its executable was not found. {hint}")
    try:
        if sys.platform == "win32":
            processes = subprocess.check_output(["powershell", "-NoProfile", "-Command",
                "Get-CimInstance Win32_Process | ForEach-Object { $_.ExecutablePath }"], text=True, timeout=10).splitlines()
        else:
            processes = subprocess.check_output(["ps", "-axo", "command"], text=True, timeout=5).splitlines()
    except (OSError, subprocess.SubprocessError) as exc:
        raise ChromeUnreachable(f"Could not check whether {name} is running: {exc}. {hint}") from exc
    if not any(line.strip().casefold() == path.casefold() if sys.platform == "win32"
               else line == path or line.startswith(path + " ") for line in processes):
        raise ChromeUnreachable(f"{name} is not running. Start it with your usual profile. {hint}")
    key = "mac_profile" if sys.platform == "darwin" else "win_profile" if sys.platform == "win32" else "linux_profile"
    relative = brand.get(key)
    if relative is None and not settings["user_browser_profile"].strip():
        raise ChromeUnreachable(f"Set the custom user-data directory in Settings for {name}. {hint}")
    root = (Path.home() / "Library/Application Support" if sys.platform == "darwin" else
            Path(os.environ.get("LOCALAPPDATA", Path.home() / "AppData/Local")) if sys.platform == "win32" else
            Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")))
    if relative and relative.startswith("@Roaming/"):
        root, relative = Path(os.environ.get("APPDATA", Path.home() / "AppData/Roaming")), relative[len("@Roaming/"):]
    profile = Path(settings["user_browser_profile"]).expanduser() if name == "Custom" else root / relative
    try:
        lines = (profile / "DevToolsActivePort").read_text().splitlines()
        port = int(lines[0])
        endpoint = lines[1]
        if not 1 <= port <= 65535 or not re.fullmatch(r"/devtools/browser/[A-Za-z0-9-]+", endpoint):
            raise ValueError("invalid debugging endpoint")
    except (OSError, ValueError, IndexError) as exc:
        raise ChromeUnreachable(f"{name} remote debugging is not enabled or its port cannot be read. {hint}") from exc
    return name, f"ws://127.0.0.1:{port}{endpoint}"


def find_browser(*, chrome_only: bool = False) -> dict[str, str] | None:
    """The browser browser-use 1.0.2 would launch: an installed Chrome, Chromium or Edge, then Playwright's
    Chromium. `{name, path}`, or None. `chrome_only`: Google Chrome alone (what "Use my Chrome profile" drives)."""
    names = ["Google Chrome"] if chrome_only else ["Google Chrome", "Chromium", "Microsoft Edge", "Google Chrome Canary"]
    found: list[tuple[str, str]] = []
    if sys.platform == "darwin":
        found = [(name, str(root / f"{name}.app/Contents/MacOS/{name}"))
                 for name in names for root in (Path("/Applications"), Path.home() / "Applications")]
    elif sys.platform == "win32":
        rels = {"Google Chrome": r"Google\Chrome\Application\chrome.exe", "Chromium": r"Chromium\Application\chrome.exe",
                "Microsoft Edge": r"Microsoft\Edge\Application\msedge.exe"}
        roots = [r for k in ("PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA") if (r := os.environ.get(k))]
        found = [(name, str(Path(root) / rels[name])) for name in names if name in rels for root in roots]
    else:
        commands = {"Google Chrome": ["google-chrome-stable", "google-chrome"], "Chromium": ["chromium", "chromium-browser"],
                    "Microsoft Edge": ["microsoft-edge-stable", "microsoft-edge"]}
        found = [(name, path) for name in names for command in commands.get(name, []) if (path := shutil.which(command))]
    if not chrome_only:
        found += _playwright()
    for name, path in found:
        if Path(path).is_file() and not _snap(path):
            return {"name": name, "path": path}
    return None


def requirements(always_allow_chrome: bool = False) -> dict[str, Any]:
    """What the browser tools need on this machine: `uvx` and a browser for Nexus's own, and Google Chrome for
    `browser: "chrome"` (optional: only that choice needs it).

    `ok` is false when a Nexus browser call would fail to start. `problems` say how to fix each gap. Chrome's remote
    debugging switch cannot be read from outside Chrome, so `note` only reminds of it. `mode` is deprecated and kept
    for older clients: "chrome" when `always_allow_chrome` is on, else "own".
    """
    uvx = find_uvx()
    engine = browser_launcher.engine_status()
    browser = ({"name": engine["name"], "path": engine["binary"]}
               if engine["resolved"] is not None else None)
    chrome = find_browser(chrome_only=True)
    problems = []
    if uvx is None:
        problems.append("uvx was not found (it comes with uv, which the Nexus install sets up): install uv from "
                        "https://docs.astral.sh/uv/ and restart the daemon")
    if browser is None:
        problems.append(
            f"no Chrome, Chromium or Edge was found and Nexus Browser is not installed: {install_hint()}"
            if engine["selected"] == browser_engines.AUTO else engine["error"])
    return {
        "ok": uvx is not None and browser is not None,
        "engine": engine,
        "mode": "chrome" if always_allow_chrome else "own",
        "uvx": uvx, "browser": browser, "chrome": chrome, "user_browsers": detected_user_browsers(), "package": PACKAGE, "problems": problems,
        "always_allow_chrome": always_allow_chrome, "always_allow_user": always_allow_chrome,
        "note": ("Nexus Browser uses its own persistent profile; your Chrome profile is never touched. Your Chrome is "
                 "used only when a session is allowed to (per session, or Always allow) and its remote debugging is on "
                 "(chrome://inspect/#remote-debugging); Nexus cannot check that switch."),
    }


SHARED = "shared"  # the key of a process's one connection (each browser has its own process, so one entry each)
SWITCH = re.compile(r"\bswitch_tab\s*\(")
QUOTED = re.compile(r"""['"]([^'"\s]+)['"]""")


def log_path(name: str = SHARED) -> Any:
    return home() / "logs" / "browser" / f"{name}.log"


def _output(result: Any) -> str:
    return "\n".join(getattr(block, "text", "") or "" for block in (getattr(result, "content", None) or [])[:1])


class PhoneBrowser:
    """One session's hidden headless Chromium and its temporary profile, driven by its own browser-use daemon."""

    def __init__(self, launched: browser_launcher.Launched, profile: Path, daemon: str, clock: Callable[[], float]):
        self.launched = launched
        self.profile = profile
        self.daemon = daemon
        self.last_used = clock()

    @property
    def url(self) -> str:
        return self.launched.cdp_url

    def alive(self) -> bool:
        return self.launched.alive()

    async def close(self) -> None:
        await self.launched.close()
        await asyncio.to_thread(shutil.rmtree, self.profile, ignore_errors=True)


class BrowserProcess:
    """One browser and its own browser-use process (started by the first call that needs it): `nexus` (Core
    launches Nexus Browser and browser-use attaches over CDP) or `chrome` (`--cli-mcp`, the user's Chrome). Two
    browsers need two processes because overlapping calls in one browser-use process cross-talk (spike 62).
    Each has its own lock, idle reaping, restart notice and tab ownership."""

    def __init__(self, name: str, publish: Callable[[str, dict[str, Any], str], Any],
                 command: tuple[str, ...] = COMMAND, show_window: Callable[[], bool] = lambda: False,
                 busy: Callable[[str], bool] = lambda sid: False,
                 forward_notice: Callable[[str, str], Any] = lambda sid, text: None):
        self.name = name
        self._home_key = hashlib.sha256(os.fsencode(str(home().resolve()))).hexdigest()[:8]
        self._generation = secrets.token_hex(6)
        self.flag = OWN_FLAG if name == NEXUS else CHROME_FLAG
        self.publish = publish
        self.show_window = show_window
        self.extra_env: dict[str, str] = {}  # added to browser-use's environment (dev/test: point `--cli-mcp` at a stand-in Chrome)
        self.user_settings: tuple[str, str, str] | None = None
        self.busy = busy  # session -> whether it has a turn running
        self.forward_notice = forward_notice  # (session, text): tell a session's timeline something happened to its tab
        self.command = command
        self.connections: dict[str, Connection] = {}
        self.windows: dict[str, bool] = {}  # whether the process was started headed
        self.check: bool | None = None  # None: check uvx and a browser only for the real command (not a test stand-in)
        self.started: set[str] = set()  # sessions whose process has run once in this daemon
        self.idle_seconds = IDLE_SECONDS
        self.interval = 30.0  # how often the idle check runs
        self.clock: Callable[[], float] = time.monotonic
        self.owned: dict[str, set[str]] = {}  # session -> CDP targets it owns (opened by it, or taken over)
        self.opened: set[str] = set()  # targets a session opened: only these are closed when their owner ends
        self.info: dict[str, tuple[str, str]] = {}  # target -> (title, url), as of the last look
        self.minimized_hinted: set[str] = set()  # targets that showed the minimised-window hint once
        self.kind = "own" if name == NEXUS else "chrome"  # chrome: becomes "own" if --cli-mcp fell back to its own Chromium
        self.chrome_failure = ""
        self.launched: browser_launcher.Launched | None = None  # the browser Core started itself (nexus only)
        self.window_state = "stopped"  # stopped | minimized | normal | headless
        self.extension = False  # the Nexus extension is loaded (Nexus Browser only)
        self.last_used: dict[str, float] = {}  # session -> its last call
        self.last_any = 0.0
        self.phone: dict[str, PhoneBrowser] = {}  # session -> its hidden headless phone browser
        self.phone_idle_seconds = PHONE_IDLE_SECONDS
        self.active: dict[str, int] = {}  # session -> browser calls of it running now (the overlay says "working")
        self.changed: Callable[[], None] = lambda: None  # something the extension shows changed (tabs, a call began or ended)
        self.extension_config: Callable[[], dict[str, str] | None] = lambda: None  # written into the extension at launch
        self.stopped: Callable[[], None] = lambda: None  # the browser went away: the extension token stops working
        self.on_front: Callable[..., Any] | None = None
        self.on_stop: Callable[[], Any] | None = None
        self.lock = asyncio.Lock()  # one browser_exec at a time, so a call's new tabs belong to exactly its session
        self._reaper: asyncio.Task[None] | None = None

    def _checking(self) -> bool:
        return self.command == COMMAND if self.check is None else self.check

    async def _connection(self, session_id: str, headed: bool = False) -> Connection:
        conn = self.connections.get(SHARED)
        if conn is None:
            command = (find_uvx() or self.command[0]) if self._checking() else self.command[0]
            use_flag = self.flag
            # BU_NAME names browser-use's CDP daemon: without a name per browser both processes share one daemon
            # (and so one browser), which is the spike-62 cross-talk across processes instead of within one.
            self._generation = secrets.token_hex(6)
            env = {"BH_TAB_MARKER": "0", "NEXUS_BROWSER_HEADLESS": "0" if headed else "1", **self.extra_env,
                   "BH_RUNTIME_DIR_SHARED": "1", "BU_NAME": self._daemon_name()}
            if self._checking() and self.name == CHROME:
                _, env["BU_CDP_URL"] = user_browser_endpoint()
                settings = ConfigFile().read()["values"]["browser"]
                self.user_settings = tuple(settings[k] for k in ("user_browser", "user_browser_path", "user_browser_profile"))
            if self._checking() and self.name == NEXUS:
                await self._launch_own(headed)
            if self.launched is not None:
                use_flag = CHROME_FLAG  # browser-use attaches to the browser Core started
                env["BU_CDP_URL"] = self.launched.cdp_url
                env["NEXUS_BROWSER_HEADLESS"] = "0" if not self.launched.headless else "1"
            config = ServerConfig(name=SERVER, transport="stdio", command=command,
                                  args=(*self.command[1:], use_flag), env=env,
                                  connect_timeout=CONNECT_TIMEOUT, call_timeout=CALL_TIMEOUT)

            def publish(kind: str, data: dict[str, Any]) -> None:
                self.publish(kind.replace("mcp.", "browser.", 1), {**data, "browser": self.name}, session_id)
            log = log_path(SHARED if self.name == NEXUS else self.name)
            log.parent.mkdir(parents=True, exist_ok=True)
            conn = self.connections[SHARED] = Connection(config, publish, log_file=log)
            self.windows[SHARED] = headed
            if self.name == CHROME:
                self.kind = "chrome"  # until browser-use says it fell back
                self.chrome_failure = ""
        return conn

    async def _launch_own(self, restore: bool) -> None:
        """Start Nexus Browser (or a system fallback) and leave browser-use to attach over CDP."""
        try:
            self.launched = await browser_launcher.launch(restore=restore, extension_config=self.extension_config())
        except browser_launcher.LaunchError as exc:
            raise McpUnavailable(f"the browser tools cannot start: {exc}") from exc
        self.window_state = self.launched.window
        self.extension = self.launched.extension
        self._window_changed()

    def _window_changed(self) -> None:
        self.publish("browser.window", {"browser": self.name, "window": self.window_state, "extension": self.extension}, None)  # type: ignore[arg-type]

    async def _targets(self, conn: Any, blocked: list[str] | None = None, pins: bool = False, pointer: bool = False,
                       tracked: bool = False, activity: bool = False) -> tuple[dict[str, tuple[str, str]] | None, list[Any]]:
        """The page targets now open (id -> (title, url)), and any extra result blocks (browser-use's browser note).
        With `blocked`, first sets the tabs `switch_tab` must refuse; with `pins`, also reads (into `self.pinned`)
        the tabs `switch_tab` pinned since the last look; with `activity`, reads (into `self.actions`) the pointer
        and typing helpers' actions since the last look."""
        app = (self.launched.binary.stem if self.name == NEXUS and self.launched is not None
               and not getattr(self.launched, "is_engine", False) and sys.platform == "darwin" else "")
        code = self._visible_sync() + ((GUARD.format(blocked=blocked, setters=EMULATION_SETTERS, nexus=self.name == NEXUS,
                              headless=self._hidden(), app=app) + (POINTER if pointer else ""))
                if blocked is not None else "") \
            + LIST_TABS + ("\n" + PINS if pins else "") + ("\n" + TRACKED_EMULATION if tracked else "") \
            + ("\n" + ACTIVITY if activity else "")
        self.pinned: list[str] = []
        self.tracked: list[str] = []
        self.actions: list[dict[str, Any]] = []
        try:
            result = await conn.call(EXEC, {"code": code})
            pin_line = next((ln for ln in _output(result).splitlines() if ln.startswith(PINS_MARK)), None)
            if pin_line:
                self.pinned = [t for t in json.loads(pin_line[len(PINS_MARK):]) if isinstance(t, str)]
            tracked_line = next((ln for ln in _output(result).splitlines() if ln.startswith(TRACKED_MARK)), None)
            if tracked_line:
                self.tracked = [t for t in json.loads(tracked_line[len(TRACKED_MARK):]) if isinstance(t, str)]
            activity_line = next((ln for ln in _output(result).splitlines() if ln.startswith(ACTIVITY_MARK)), None)
            if activity_line:
                self.actions = [a for a in json.loads(activity_line[len(ACTIVITY_MARK):])
                                if isinstance(a, dict) and isinstance(a.get("target"), str)]
            line = next((ln for ln in _output(result).splitlines() if ln.startswith(TAB_MARK)), None)
            extra = list(getattr(result, "content", None) or [])[1:]
            self._note_kind(extra)
            found = self._tab_infos(json.loads(line[len(TAB_MARK):])) if line else None
            return found, extra
        except Exception:  # noqa: BLE001 - tab tracking must never fail the call
            return None, []

    def _tab_infos(self, rows: list[Any]) -> dict[str, tuple[str, str]]:
        found = {}
        for row in rows:
            target, title, url = str(row[0]), str(row[1]), str(row[2])
            if (getattr(self.launched, "is_engine", False)
                    and url.startswith("data:text/html,nexus-gateway-")):
                title, url = self.info.get(target, ("", "about:blank"))
            found[target] = (title, url)
        return found

    def _publish_action(self, session_id: str, action: dict[str, Any]) -> None:
        """One agent pointer or typing action, for the live viewer's marker (viewport CSS px when known)."""
        if self.name != NEXUS:
            return
        target = action["target"]
        owner = self._owner_of(target) or session_id
        x, y = action.get("x"), action.get("y")
        self.publish("browser.activity", {
            "target": target, "session": owner, "state": "acting", "action": action.get("action"),
            "x": x if isinstance(x, (int, float)) else None,
            "y": y if isinstance(y, (int, float)) else None,
            "at": time.time(),
        }, owner)

    def _note_kind(self, blocks: list[Any]) -> None:
        if self.name == NEXUS:
            return  # Core started this browser; browser-use's note describes the CDP attach
        for block in blocks:
            text = getattr(block, "text", "") or ""
            if "own Chromium" in text:
                self.kind = "own"
                self.chrome_failure = " ".join(text.split())[:1000]
            elif "your own Chrome" in text or "BU_CDP" in text:
                self.kind = "chrome"

    def _unreachable(self) -> None:
        """A `chrome` call never runs in browser-use's own fallback Chromium: it fails with how to fix it."""
        if self.name == CHROME and self.kind == "own":
            raise ChromeUnreachable(
                "your selected browser could not be attached; nothing was run. "
                f"Browser connection reported: {self.chrome_failure or 'no further details'}. "
                "Check the selected browser's remote debugging and any approval prompt; "
                "an inaccessible browser profile or a connection problem can also prevent discovery. "
                "Retry, or use browser: \"nexus\" instead (Nexus's own browser).")

    def _announce(self, sessions: Any) -> None:
        for sid in sorted(set(sessions)):
            self.publish("browser.tabs", {"session": sid, "browser": self.name}, sid)
        self.changed()

    def _owner_of(self, tab_id: str) -> str | None:
        return next((sid for sid, tabs in self.owned.items() if tab_id in tabs), None)

    def _blocked(self, session_id: str) -> list[str]:
        """Tabs `switch_tab` must refuse for this session: owned by another session that has a turn running."""
        return sorted(t for sid, tabs in self.owned.items() if sid != session_id and self.busy(sid) for t in tabs)

    def _takeover(self, session_id: str, tabs: list[str], present: dict[str, tuple[str, str]]) -> list[str]:
        """The tabs `switch_tab` pinned during a call. A tab no session owns is adopted; one another session owns
        moves to this one (that session was idle when the call started; it gets a notice). Returns the sessions
        whose tabs changed."""
        changed: list[str] = []
        for tab in dict.fromkeys(t for t in tabs if t in present):
            owner = self._owner_of(tab)
            if owner == session_id:
                continue
            if owner is not None:
                self.owned[owner].discard(tab)
                changed.append(owner)
                self.forward_notice(owner, f"[Nexus notice: browser tab taken over] Another session took over your "
                                           f"{self.name} browser tab {present[tab][1] or tab}.")
            self.owned.setdefault(session_id, set()).add(tab)
            changed.append(session_id)
        return changed

    def _refuse_literal(self, session_id: str, code: str, present: dict[str, tuple[str, str]] | None) -> None:
        """A clearer, earlier refusal for `switch_tab('<id>')` written out in the code; the run-time guard in the
        namespace covers ids found any other way."""
        if present is None or not SWITCH.search(code):
            return
        blocked = set(self._blocked(session_id))
        for tab in dict.fromkeys(QUOTED.findall(code)):
            if tab in present and tab in blocked:
                raise TabBusy(f"tab {tab} belongs to another session that is working right now; "
                              "use another tab (new_tab) or try again when it is idle")

    async def call(self, session_id: str, tool: str, arguments: dict[str, Any],
                   *, used_before: Callable[[], bool] = lambda: False) -> tuple[Any, str | None]:
        """`(result, notice)`. A call that has to start the process again (it died, a setting changed, or the
        daemon restarted after this session used the browser) does so at once, without the MCP backoff, and
        returns `RESTART_NOTICE`. `used_before()` says whether the session called a browser tool in an earlier
        daemon; it is asked only when a process starts."""
        arguments = {k: v for k, v in arguments.items() if k not in (BROWSER_ARG, REASON_ARG)}
        if tool == SCREENSHOT:
            requested = arguments.get("max_dim", 1200)
            arguments = {**arguments, "max_dim": requested}
            if isinstance(requested, bool) or not isinstance(requested, int) or not 0 < requested <= SCREENSHOT_MAX_DIM:
                arguments = {**arguments, "max_dim": SCREENSHOT_MAX_DIM}
        headed = bool(self.show_window()) if self.name == NEXUS else False
        conn = self.connections.get(SHARED)
        if conn is not None and self.name == CHROME and self._checking():
            settings = ConfigFile().read()["values"]["browser"]
            if self.user_settings != tuple(settings[k] for k in ("user_browser", "user_browser_path", "user_browser_profile")):
                await self.stop()
                conn = None
        if conn is not None and (conn.state == "failed" or (self.name == NEXUS and self.windows.get(SHARED) != headed)
                                 or (self.launched is not None and not self.launched.alive())):
            await self.stop()
            conn = None
        fresh = conn is None or conn.state != "connected"
        if fresh and self._checking():
            needed = requirements()
            if not needed["ok"] and self.name == NEXUS or (self.name == CHROME and needed["uvx"] is None):
                raise McpUnavailable("the browser tools cannot start: " + "; ".join(needed["problems"]))
        again = fresh and (session_id in self.started or used_before())
        conn = await self._connection(session_id, headed)
        self._touch(session_id)
        self._ensure_reaper()
        self.active[session_id] = self.active.get(session_id, 0) + 1
        self.changed()
        navigated: set[str] = set()
        original_code = str(arguments.get("code", "")) if tool == EXEC else ""
        phone_close = False
        if tool == EXEC and self.name == NEXUS:
            if PHONE_USE.search(original_code):
                try:
                    await self._ensure_phone(session_id)
                except browser_launcher.LaunchError as exc:
                    raise McpUnavailable(f"the hidden phone browser could not start: {exc}") from exc
            phone_close = bool(PHONE_CLOSE.search(original_code))
            arguments = {**arguments, "code": self._phone_code(session_id, original_code)}
        try:
            if tool == EXEC:
                async with self.lock:
                    before, extra = await self._targets(conn, self._blocked(session_id), pointer=self.name == NEXUS)
                    self._unreachable()
                    self._refuse_literal(session_id, original_code, before)
                    try:
                        result = await conn.call(tool, arguments)
                    finally:
                        after, more = await self._targets(conn, pins=True, tracked=True, activity=True)
                        if after is not None:
                            for action in self.actions:
                                self._publish_action(session_id, action)
                            moved = self._takeover(session_id, self.pinned, after)
                            if moved:
                                self._announce(moved)
                            was = {sid: {t: self.info.get(t) for t in tabs} for sid, tabs in self.owned.items()}
                            new = set(after) - set(before) if before is not None else set()
                            self.owned.setdefault(session_id, set()).update(new)
                            self.opened |= new
                            # browser-use's new_tab reuses a blank page (its own, made when it attached, or the browser's
                            # startup page): a blank page this call made a page is the session's.
                            startup = self.launched.target if self.launched is not None else None
                            for tab, (_, url) in after.items():
                                if (before and tab in before and self._owner_of(tab) is None
                                        and before[tab][1] in ("", "about:blank") and url not in ("", "about:blank")):
                                    self.owned.setdefault(session_id, set()).add(tab)
                                    if tab != startup:  # the browser's own startup page is never closed
                                        self.opened.add(tab)
                            for tabs in self.owned.values():
                                tabs &= set(after)
                            self.opened &= set(after)
                            self.info.update(after)
                            self.info = {t: v for t, v in self.info.items() if t in after}
                            if any(token in original_code for token in ("new_tab(", "goto_url(")):
                                old = before or {}
                                navigated = {t for t, (_, url) in after.items()
                                             if t not in old or old[t][1] != url}
                            await self._close_unowned_blanks(conn, after)
                            self._announce(sid for sid in {*was, *self.owned}
                                           if was.get(sid, {}) != {t: self.info.get(t) for t in self.owned.get(sid, ())})
                    if extra + more and hasattr(result, "content"):
                        result.content = [*result.content, *extra, *more]
            else:
                async with self.lock:
                    if self.name == CHROME and fresh:
                        await self._targets(conn)  # browser-use's note says whether it reached the user's Chrome
                        self._unreachable()
                    hidden = await self._overlay(sorted(self.owned.get(session_id, ())), True) if tool == SCREENSHOT else False
                    try:
                        async with asyncio.timeout(CAPTURE_TIMEOUT if tool == SCREENSHOT else None):
                            result = await conn.call(tool, arguments)
                    finally:
                        if hidden:
                            await self._overlay(sorted(self.owned.get(session_id, ())), False)
        except ChromeUnreachable:
            await self.stop()  # nothing of ours is in the fallback browser; the next call tries Chrome again
            raise
        finally:
            self._touch(session_id)
            self.active[session_id] = self.active.get(session_id, 1) - 1
            if self.active[session_id] <= 0:
                del self.active[session_id]
            self.changed()
        if tool == EXEC and self.name == NEXUS:
            reset = await self._reset_visible_emulation()
            if reset:
                if hasattr(result, "content"):
                    result.content = [*result.content, TextContent(type="text", text=DEVICE_RESET_NOTICE)]
                elif isinstance(result, str):
                    result = result + "\n" + DEVICE_RESET_NOTICE
            if phone_close:
                await self._close_phone(session_id)
        if tool == EXEC and self.name == NEXUS and self.launched is not None and not self.launched.headless \
                and any(name in original_code for name in ("show_browser(", "hide_browser(")):
            await self._refresh_window()
        if tool == EXEC and self.name == NEXUS and self.launched is not None and getattr(self.launched, "is_engine", False):
            if "show_browser(" in original_code and self.on_front is not None:
                await self.on_front(session_id=session_id)
            elif "hide_browser(" in original_code and self.on_stop is not None:
                await self.on_stop()
        if tool == EXEC and self.name == NEXUS and navigated and self.window_state == "minimized" \
                and not self._hidden() and hasattr(result, "content"):
            fresh = navigated - self.minimized_hinted
            if fresh:
                self.minimized_hinted |= fresh
                result.content = [*result.content, TextContent(type="text", text=MINIMIZED_HINT)]
        self.started.add(session_id)
        return result, RESTART_NOTICE if again else None

    async def _refresh_window(self) -> None:
        """A `show_browser()`/`hide_browser()` helper changed the window behind Core: publish the real state."""
        launched = self.launched
        if launched is None or launched.headless:
            return
        try:
            window = await launched.cdp.send("Browser.getWindowForTarget", {"targetId": launched.target}, timeout=2)
            state = (window.get("bounds") or {}).get("windowState")
        except Exception:  # noqa: BLE001 - the window state is a convenience, never a call failure
            return
        if state in ("normal", "minimized") and state != self.window_state:
            self.window_state = state
            self._window_changed()

    async def _overlay(self, targets: list[str], hidden: bool) -> bool:
        """Hide (or show again) the agent overlay on these pages, on Core's own CDP connection. True when it ran."""
        if not targets or self.launched is None or not self.extension:
            return False
        with contextlib.suppress(Exception):
            await asyncio.wait_for(self.launched.overlay(targets, OVERLAY_EVENT % ("hide" if hidden else "show")), 3)
            return True
        return False

    async def _reset_emulation(self, target: str) -> bool:
        """Clear the page-size emulation an agent left on this tab, in browser-use's own session. True when a size
        override was found and cleared."""
        if self.name != NEXUS:
            return False
        conn = self._running()
        if conn is None:
            return False
        try:
            result = await self._internal(conn, RESET_EMULATION % target, 5.0)
        except TabUnavailable:
            return False
        line = next((ln for ln in _output(result).splitlines() if ln.startswith(EMULATION_RESET_MARK)), None)
        if not line:
            return False
        try:
            data = json.loads(line[len(EMULATION_RESET_MARK):])
        except (TypeError, ValueError):
            return False
        return bool(data.get("changed"))

    def _touch(self, session_id: str) -> None:
        self.last_used[session_id] = self.last_any = self.clock()
        if session_id in self.phone:
            self.phone[session_id].last_used = self.clock()

    async def _close_unowned_blanks(self, conn: Any, present: dict[str, tuple[str, str]]) -> None:
        """Once a session owns a page, drop the browser's unowned blank startup tab. Never touch an owned or real tab."""
        owned = {tab for tabs in self.owned.values() for tab in tabs if tab in present}
        blanks = [tab for tab, (_, url) in present.items()
                  if tab not in owned and url in ("", "about:blank")]
        if not owned or not blanks:
            return
        with contextlib.suppress(Exception):
            await conn.call(EXEC, {"code": self._visible_sync() + CLOSE_TABS.format(ids=blanks)})
        live = next(iter(owned))
        for tab in blanks:
            self.info.pop(tab, None)
            if self.launched is not None and self.launched.target == tab:
                self.launched.target = live

    async def _close_tabs(self, session_ids: list[str]) -> None:
        """Close the tabs these sessions opened, and only those. Best effort: the browser may already be gone."""
        had = [sid for sid in session_ids if self.owned.get(sid)]
        gone = [t for sid in session_ids for t in sorted(self.owned.pop(sid, ()))]
        ids = [t for t in gone if t in self.opened]  # a tab the session only adopted (the user's own) stays open
        for t in gone:
            self.info.pop(t, None)
            self.opened.discard(t)
        conn = self.connections.get(SHARED)
        if ids and conn is not None and conn.state == "connected":
            with contextlib.suppress(Exception):
                async with self.lock:
                    await asyncio.wait_for(conn.call(EXEC, {"code": self._visible_sync() + CLOSE_TABS.format(ids=ids)}), 15)
                    await asyncio.wait_for(conn.call(EXEC, {"code": self._visible_sync() + ENSURE_PAGE}), 5)
        self._announce(had)

    async def release(self, session_ids: list[str]) -> None:
        """The sessions ended: close their tabs and forget them."""
        for sid in session_ids:
            await self._close_phone(sid)
        await self._close_tabs(session_ids)
        for sid in session_ids:
            self.last_used.pop(sid, None)

    async def turn_ended(self, session_id: str) -> None:
        """The session's turn ended: its hidden phone browser does not outlive it."""
        await self._close_phone(session_id)

    async def reap(self) -> None:
        """Close the tabs of sessions idle for `idle_seconds`; quit the process when no session used it that long."""
        now = self.clock()
        if not self.lock.locked():
            for sid, phone in list(self.phone.items()):
                if now - phone.last_used >= self.phone_idle_seconds:
                    await self._close_phone(sid)
        idle = [sid for sid, at in self.last_used.items() if now - at >= self.idle_seconds]
        await self._close_tabs([sid for sid in idle if self.owned.get(sid)])
        for sid in idle:
            self.last_used.pop(sid, None)
        if SHARED in self.connections and now - self.last_any >= self.idle_seconds and not self.lock.locked():
            await self.stop()

    def _ensure_reaper(self) -> None:
        if self._reaper is None or self._reaper.done():
            self._reaper = asyncio.get_running_loop().create_task(self._reap_loop(), name="browser-idle")

    async def _reap_loop(self) -> None:
        while SHARED in self.connections:
            await asyncio.sleep(self.interval)
            with contextlib.suppress(Exception):
                await self.reap()

    async def stop(self) -> None:
        """Close what the sessions opened, then quit the process (and with it the browser Core started)."""
        for sid in list(self.phone):
            await self._close_phone(sid)
        await self._close_tabs(list(self.owned))
        conn = self.connections.pop(SHARED, None)
        self.windows.pop(SHARED, None)
        had = [sid for sid, tabs in self.owned.items() if tabs]
        self.owned.clear()
        self.opened.clear()
        self.info.clear()
        self.minimized_hinted.clear()
        self._announce(had)
        if conn is not None:
            if self._checking() and conn.state == "connected":
                with contextlib.suppress(Exception):
                    await self._internal(conn, STOP_PHONE_DAEMON % self._daemon_name(), 5.0)
            conn.retire()
            await conn.close()
        launched, self.launched = self.launched, None
        was = self.window_state
        self.window_state = "stopped"
        self.extension = False
        if self.name == NEXUS:
            if self.on_stop is not None:
                with contextlib.suppress(Exception):
                    await self.on_stop()
            self.stopped()
            if was != "stopped":
                self._window_changed()
        if self.name == CHROME:
            self.kind = "chrome"
        if launched is not None:
            await launched.close()

    def window(self) -> str:
        return self.window_state

    async def clear_profile(self) -> None:
        """Stop the Nexus browser and delete the shared profile. Refused while a browser call runs."""
        if self.lock.locked():
            raise BrowserBusy("a browser call is running")
        await self.stop()
        await asyncio.to_thread(browser_launcher.clear_profile)

    async def close(self) -> None:
        reaper, self._reaper = self._reaper, None
        if reaper is not None:
            reaper.cancel()
        await self.stop()

    # -- the tabs the sessions own, for the resources view: none of this counts as agent activity -------------

    def _owner(self, tab_id: str) -> str:
        for sid, tabs in self.owned.items():
            if tab_id in tabs:
                return sid
        raise TabNotFound(f"no session owns tab {tab_id}")

    def _running(self) -> Any:
        conn = self.connections.get(SHARED)
        return conn if conn is not None and conn.state == "connected" else None

    def _hidden(self) -> bool:
        if self.launched is not None:
            if getattr(self.launched, "is_engine", False):
                return not browser_launcher.has_display()
            return self.launched.headless
        return self.name == NEXUS and not self.show_window()

    def _daemon_name(self) -> str:
        return f"nx{self._home_key}{'n' if self.name == NEXUS else 'c'}{self._generation}"

    def _visible_sync(self) -> str:
        """Route browser-use's helpers back to the visible browser for one of Core's own snippets."""
        if self.name != NEXUS:
            return ""
        name = self._daemon_name()
        return (f"try:\n    from browser_use import harness_cloud\n    harness_cloud.route({name!r}, globals())\n"
                f"except Exception:\n    try:\n        from browser_harness import admin, helpers\n"
                f"        admin.NAME = helpers.NAME = {name!r}\n        import os\n"
                f"        os.environ['BU_NAME'] = {name!r}\n    except Exception:\n        pass\n")

    def _phone_daemon(self, session_id: str) -> str:
        digest = hashlib.sha256(session_id.encode()).hexdigest()[:8]
        return f"np{self._home_key}{self._generation}{digest}"

    async def _ensure_phone(self, session_id: str) -> PhoneBrowser:
        """Start this session's hidden phone browser on its temporary profile, if it is not running."""
        phone = self.phone.get(session_id)
        if phone is not None and phone.alive():
            phone.last_used = self.clock()
            return phone
        if phone is not None:
            await self._close_phone(session_id)
        daemon = self._phone_daemon(session_id)
        conn = self._running()
        if conn is not None:  # clear a daemon left behind by a crashed earlier phone browser
            with contextlib.suppress(TabUnavailable):
                await self._internal(conn, STOP_PHONE_DAEMON % daemon, 5.0)
        launched, profile = await browser_launcher.launch_phone()
        phone = PhoneBrowser(launched, profile, daemon, self.clock)
        self.phone[session_id] = phone
        return phone

    async def _close_phone(self, session_id: str) -> bool:
        """Stop the session's phone browser, its daemon and its temporary profile."""
        phone = self.phone.pop(session_id, None)
        if phone is None:
            return False
        conn = self._running()
        if conn is not None:
            with contextlib.suppress(TabUnavailable):
                await self._internal(conn, STOP_PHONE_DAEMON % phone.daemon, 5.0)
        await phone.close()
        return True

    def _phone_code(self, session_id: str, code: str) -> str:
        phone = self.phone.get(session_id)
        config = {"session": session_id, "daemon": phone.daemon if phone is not None else "",
                  "url": phone.url if phone is not None else "", "visible": self._daemon_name()}
        return PHONE_HELPERS + "\n" + (PHONE_CONFIG % (config, session_id)) + "\n" + code

    async def _reset_visible_emulation(self) -> list[str]:
        """Clear device emulation the call left on visible tabs, and return the targets that were reset."""
        tracked = set(getattr(self, "tracked", ()))
        if not tracked or self.lock.locked():
            return []
        visible = {tab for tabs in self.owned.values() for tab in tabs}
        if self.launched is not None:
            visible.add(self.launched.target)
        changed = []
        for target in sorted(visible & tracked):
            with contextlib.suppress(TabUnavailable):
                if await self._reset_emulation(target):
                    changed.append(target)
        return changed

    async def _internal(self, conn: Any, code: str, timeout: float) -> Any:
        """One short call of Nexus's own, in the agent's turn order (the shared lock), not as agent activity."""
        code = self._visible_sync() + code
        async def run() -> Any:
            async with self.lock:
                return await conn.call(EXEC, {"code": code})
        try:
            result = await asyncio.wait_for(run(), timeout)
        except Exception as exc:  # timeout, process gone, or a failed call
            raise TabUnavailable(f"the browser did not answer: {exc or type(exc).__name__}") from exc
        if getattr(result, "is_error", False):
            raise TabUnavailable("the browser could not do that: " + _output(result)[:200])
        self._note_kind(list(getattr(result, "content", None) or [])[1:])
        return result

    async def _live(self, conn: Any, timeout: float = 2.0) -> dict[str, tuple[str, str]] | None:
        """The page targets open right now, or None when the browser did not answer."""
        try:
            result = await self._internal(conn, LIST_TABS, timeout)
        except TabUnavailable:
            return None
        line = next((ln for ln in _output(result).splitlines() if ln.startswith(TAB_MARK)), None)
        if not line:
            return None
        try:
            return self._tab_infos(json.loads(line[len(TAB_MARK):]))
        except (IndexError, KeyError, TypeError, ValueError):
            return None

    def _reconcile(self, live: dict[str, tuple[str, str]]) -> list[str]:
        """Drop owned targets that are no longer open (closed outside Nexus, or lost when browser-use restarted).
        Returns the dropped ids and publishes `browser.tabs` for each session whose tabs changed."""
        changed: list[str] = []
        dead: list[str] = []
        for sid, tabs in list(self.owned.items()):
            gone = tabs - set(live)
            if gone:
                tabs -= gone
                changed.append(sid)
                dead.extend(sorted(gone))
        for tab in dead:
            self.info.pop(tab, None)
            self.opened.discard(tab)
            self.minimized_hinted.discard(tab)
        if changed:
            self._announce(changed)
        return dead

    def _newest(self, tabs: Any) -> str | None:
        """The most recently seen of these targets (the tab list's own order), or None."""
        order = {tab: i for i, tab in enumerate(self.info)}
        ordered = sorted(tabs)
        return max(ordered, key=lambda tab: order.get(tab, -1)) if ordered else None

    async def tabs(self) -> list[dict[str, Any]]:
        """Every tab a session owns, with its title and url. Never starts the process; a busy browser answers
        from the last look."""
        conn = self._running()
        if conn is None or not any(self.owned.values()):
            return []
        if not self.lock.locked():
            live = await self._live(conn)
            if live is not None:
                self._reconcile(live)
                self.info.update(live)
                self.info = {tab: value for tab, value in self.info.items() if tab in live}
        return [{"id": tab, "session": sid, "browser": self.name, "title": self.info.get(tab, ("", ""))[0],
                 "url": self.info.get(tab, ("", ""))[1], "mode": self.kind}
                for sid, tabs in self.owned.items() for tab in sorted(tabs)]

    async def close_tab(self, tab_id: str) -> None:
        sid = self._owner(tab_id)
        self.owned[sid].discard(tab_id)
        self.info.pop(tab_id, None)
        self.opened.discard(tab_id)
        conn = self._running()
        if conn is not None:
            with contextlib.suppress(TabUnavailable):
                await self._internal(conn, CLOSE_TABS.format(ids=[tab_id]), 10.0)
                await self._internal(conn, ENSURE_PAGE, 5.0)
        self._announce([sid])

    def _publish_open(self, tab: str) -> None:
        """Ask a connected Rune desktop app to open this tab in a browser pane (plan 67 §4.2)."""
        session_id = self._owner_of(tab)
        self.publish("browser.open", {"tab": tab, "browser": self.name, "session": session_id}, session_id)

    def _publish_front(self, tab: str | None, *, activate: bool = True) -> None:
        """Tell local Rune viewers which tab came forward; the browser window selects and activates on it."""
        session_id = self._owner_of(tab) if tab else None
        self.publish("browser.front", {"tab": tab, "browser": self.name, "activate": activate}, session_id)

    async def front(self, tab_id: str) -> None:
        self._owner(tab_id)
        conn = self._running()
        if conn is not None:
            live = await self._live(conn)
            if live is not None:
                self._reconcile(live)
        if self._owner_of(tab_id) is None:
            raise TabClosed(f"tab {tab_id} is closed; it is no longer open in the browser")
        if self._hidden():
            raise TabHidden("the browser is hidden; turn on Show browser window")
        if self.launched is not None:
            if getattr(self.launched, "is_engine", False):
                if self.on_front is not None:
                    await self.on_front(tab_id)
                if self.launched.cdp is not None:
                    with contextlib.suppress(Exception):
                        await self.launched.cdp.send("Target.activateTarget", {"targetId": tab_id}, timeout=4)
                self.window_state = "normal"
            else:
                try:
                    await self.launched.show(tab_id)
                    self.window_state = self.launched.window
                except browser_launcher.LaunchError:
                    pass
                except Exception as exc:  # a window that cannot be restored is not an internal error
                    raise TabUnavailable("the browser window could not come forward; the tab may have closed") from exc
        if conn is None:
            raise TabUnavailable("the browser is not running")
        await self._internal(conn, FRONT_TAB.format(id=tab_id), 5.0)
        self._publish_front(tab_id)

    async def screenshot(self, tab_id: str) -> tuple[bytes, str]:
        """`(image bytes, content type)` of that tab, at most `SHOT_WIDTH` wide, without activating anything."""
        self._owner(tab_id)
        conn = self._running()
        if conn is None:
            raise TabUnavailable("the browser is not running")
        result = await self._internal(conn, SHOT_TAB.format(id=tab_id, width=SHOT_WIDTH), SHOT_TIMEOUT)
        line = next((ln for ln in _output(result).splitlines() if ln.startswith(SHOT_MARK)), None)
        if not line:
            raise TabUnavailable("the tab could not be captured")
        kind, _, path = line[len(SHOT_MARK):].partition(" ")
        try:
            data = Path(path).read_bytes()
        except OSError as exc:
            raise TabUnavailable("the screenshot was not readable") from exc
        finally:
            with contextlib.suppress(OSError):
                Path(path).unlink()
        return data, "image/jpeg" if kind == "jpeg" else "image/png"


class BrowserService:
    """The two browsers a session can use, routed by the call's `browser` argument. Nexus's own never needs
    permission; the user's Chrome is approved by the runtime before a call gets here. Tabs are owned by
    (session, browser); `tabs()` lists both."""

    def __init__(self, publish: Callable[[str, dict[str, Any], str], Any],
                 show_window: Callable[[], bool] = lambda: False, command: tuple[str, ...] = COMMAND,
                 busy: Callable[[str], bool] = lambda sid: False,
                 forward_notice: Callable[[str, str], Any] = lambda sid, text: None,
                 title_of: Callable[[str], str] = lambda sid: ""):
        self.publish = publish
        self.busy = busy
        self.title_of = title_of
        self.processes = {name: BrowserProcess(name, publish, command, show_window, busy, forward_notice)
                          for name in BROWSERS}
        self.nexus, self.chrome = self.processes[NEXUS], self.processes[CHROME]
        self.input: dict[str, float] = {}  # target -> monotonic time of the user's last real input
        self.input_wall: dict[str, float] = {}  # target -> wall-clock time of it, for clients
        self.yield_pause = YIELD_PAUSE  # an agent action waits while the user touched the tab this recently
        self.yield_max = YIELD_MAX  # continuous user input longer than this fails the call with a tool message
        self.reset_notices: dict[str, list[str]] = {}  # session -> page-size reset notices for its next browser call
        self.ext = browser_ext.ExtensionHub(self._ext_state)
        self.ext.on_input = self.note_input
        self.ext.on_inspect = self.inspect_target
        self.nexus.extension_config = self.ext.new_launch
        self.nexus.changed = self.ext.poke
        self.nexus.stopped = self.ext.revoke
        self.core_env: Callable[[], tuple[str, str]] = lambda: ("", "")
        self.browser_window = browser_launcher.BrowserWindow()
        self.nexus.on_front = self._on_front
        self.nexus.on_stop = self._on_stop
        self.viewer_clients: set[str] = set()  # event streams of local Rune desktop apps (plan 67 §4.2)
        self.used: dict[str, set[str]] = {}  # session -> the browsers its calls went to (this daemon)

    @property
    def command(self) -> tuple[str, ...]:
        return self.nexus.command

    @command.setter
    def command(self, value: tuple[str, ...]) -> None:  # a test stand-in for browser-use, for both processes
        for process in self.processes.values():
            process.command = value

    def process(self, browser: str) -> BrowserProcess:
        try:
            return self.processes[browser]
        except KeyError:
            raise ValueError(f"browser must be one of {', '.join(BROWSERS)}") from None

    @property
    def extension(self) -> bool:
        return self.nexus.extension

    def _ext_state(self) -> dict[str, Any]:
        """What the extension shows: each owned page of the Nexus browser, its session, title and whether it is working."""
        process = self.nexus
        return {"targets": {tab: {"session": sid, "title": str(self.title_of(sid) or ""),
                                  "working": bool(self.busy(sid)) or sid in process.active}
                            for sid, tabs in process.owned.items() for tab in sorted(tabs)}}

    def owner_of_target(self, target: str) -> str | None:
        """The session that owns this page of the Nexus browser (the only browser with the extension)."""
        return self.nexus._owner_of(target)

    def viewer(self) -> dict[str, Any] | None:
        """Control socket path, viewer token, and engine version for local live viewers, or None."""
        launched = self.nexus.launched
        if (launched is None or not launched.alive() or not launched.is_engine
                or launched.control_socket is None or not launched.viewer_token):
            return None
        return {
            "socket": str(launched.control_socket),
            "token": launched.viewer_token,
            "engine_version": launched.engine_version,
        }

    def has_viewer_client(self) -> bool:
        """Whether a Rune desktop app is connected to show browser tabs (not just an engine viewer)."""
        return bool(self.viewer_clients)

    async def register_viewer_client(self, stream_id: str) -> None:
        """A local Rune app reports that it can show browser panes on this event stream."""
        self.viewer_clients.add(stream_id)
        if self.browser_window.alive():
            await self.browser_window.close()
            self.browser_window.closed_by_user = False

    def detach_viewer_client(self, stream_id: str) -> None:
        """The event stream closed (the app quit or lost Core): future shows fall back to the window."""
        self.viewer_clients.discard(stream_id)

    async def _maybe_open_window(self, *, force: bool = False, tab: str | None = None) -> bool:
        launched = self.nexus.launched
        if launched is None or not launched.alive() or not launched.is_engine:
            return False
        if not browser_launcher.has_display():
            return False
        if self.has_viewer_client():
            # The app shows the tab in a pane; never start the separate window beside it.
            if self.browser_window.alive():
                await self.browser_window.close()
                self.browser_window.closed_by_user = False
            return False
        if not force and self.browser_window.closed_by_user:
            return False
        if self.browser_window.alive():
            if force:
                self.browser_window.closed_by_user = False
            return True
        viewers = launched.viewers
        if launched.cdp is not None:
            with contextlib.suppress(Exception):
                res = await launched.cdp.send("NexusEngine.getViewers", timeout=1.5)
                if isinstance(res, dict) and isinstance(res.get("count"), int):
                    viewers = launched.viewers = res["count"]
        if viewers > 0:
            return False
        url, token = self.core_env()
        opened = await self.browser_window.open(url or None, token or None, tab)
        if opened:
            self.nexus.window_state = "normal"
            self.nexus._window_changed()
        return opened

    async def _on_front(self, tab: str | None = None, *, session_id: str | None = None) -> None:
        """A page is shown (`show_browser()`) or fronted: open it in Rune, else the standalone window."""
        if tab is None and session_id is not None:
            tab = self.nexus._newest(self.nexus.owned.get(session_id, ()))
        if tab:
            self.nexus._publish_open(tab)
        await self._maybe_open_window(force=True, tab=tab)
        self.nexus._publish_front(tab)

    async def _on_stop(self) -> None:
        await self.browser_window.close()
        self.browser_window.closed_by_user = False

    def _launched(self) -> browser_launcher.Launched:
        launched = self.nexus.launched
        if launched is None or not launched.alive():
            raise BrowserNotRunning("the Nexus browser is not running")
        if launched.headless and not (getattr(launched, "is_engine", False) and browser_launcher.has_display()):
            raise TabHidden("the browser is hidden; turn on Show browser window")
        return launched

    async def show(self, tab: str | None = None) -> str:
        """Restore and focus the Nexus window and bring `tab` (or the last used owned tab) forward; never starts it."""
        launched = self._launched()
        process = self.nexus
        owner = process._owner_of(tab) if tab is not None else None
        if tab is not None and owner is None:
            raise TabNotFound(f"no session owns tab {tab}")
        live = None
        conn = process._running()
        if conn is not None:
            live = await process._live(conn)
            if live is not None:
                process._reconcile(live)
        if tab is not None and process._owner_of(tab) is None:
            # The tab closed outside Nexus (or was lost when browser-use restarted): use another live tab
            # of the same session, most recent first, and otherwise just restore the window.
            tab = process._newest(process.owned.get(owner or "", ()))
        elif tab is None and process.last_used:
            last = max(process.last_used, key=process.last_used.__getitem__)
            tab = process._newest(process.owned.get(last, ()))
        if tab is None and live:
            tab = process._newest(live)  # no owned tab left: any live page restores the window
        if getattr(launched, "is_engine", False):
            if tab:
                process._publish_open(tab)
            await self._maybe_open_window(force=True, tab=tab)
            if tab and launched.cdp is not None:
                with contextlib.suppress(Exception):
                    await launched.cdp.send("Target.activateTarget", {"targetId": tab}, timeout=4)
            process._publish_front(tab)
            process.window_state = "normal"
            process._window_changed()
            return process.window_state
        try:
            await launched.show(tab)
        except Exception as exc:
            raise TabUnavailable("the browser window could not come forward; the tab may have closed") from exc
        process.window_state = launched.window
        process._window_changed()
        return launched.window

    async def hide(self) -> str:
        """Minimise the Nexus window."""
        launched = self._launched()
        if getattr(launched, "is_engine", False):
            await self.browser_window.close(user_closed=True)
            self.nexus.window_state = "minimized"
            self.nexus._window_changed()
            return self.nexus.window_state
        try:
            await launched.hide()
        except Exception as exc:
            raise TabUnavailable(f"the browser did not answer: {exc}") from exc
        self.nexus.window_state = launched.window
        self.nexus._window_changed()
        return launched.window

    def window(self) -> str:
        return self.nexus.window()

    def uses(self, session_id: str) -> list[str]:
        return [b for b in BROWSERS if b in self.used.get(session_id, ())]

    async def open_user_tab(self, session_id: str, url: str) -> str:
        marker = "NEXUS-USER-TAB "
        result, _ = await self.nexus.call(session_id, EXEC, {
            "code": ("def _nexus_open_user_tab():\n"
                     "    before = {t['targetId']: t.get('url', '') for t in "
                     "cdp('Target.getTargets')['targetInfos'] if t.get('type') == 'page'}\n"
                     f"    new_tab({url!r})\n"
                     "    after = [t for t in cdp('Target.getTargets')['targetInfos'] "
                     "if t.get('type') == 'page' and (t['targetId'] not in before or "
                     "before[t['targetId']] != t.get('url', ''))]\n"
                     f"    print({marker!r} + (after[-1]['targetId'] if after else ''))\n"
                     "_nexus_open_user_tab()\ndel _nexus_open_user_tab"),
        })
        if getattr(result, "is_error", False):
            raise TabUnavailable("the browser could not open the link: " + _output(result)[:200])
        line = next((line for line in _output(result).splitlines() if line.startswith(marker)), None)
        tab = line[len(marker):].strip() if line else ""
        if not tab or self.nexus._owner_of(tab) != session_id:
            raise TabUnavailable("the browser did not report an owned tab for the link")
        await self._on_front(tab)
        return tab

    async def call(self, session_id: str, tool: str, arguments: dict[str, Any],
                   *, used_before: Callable[[str], bool] = lambda browser: False) -> tuple[Any, str | None]:
        browser = arguments.get(BROWSER_ARG) or NEXUS
        process = self.process(browser)
        self.used.setdefault(session_id, set()).add(browser)
        result = await process.call(session_id, tool, arguments, used_before=lambda: used_before(browser))
        pending = self.reset_notices.pop(session_id, None)
        if pending:
            notice = "\n".join(pending)
            result = (result[0], f"{notice}\n{result[1]}" if result[1] else notice)
        return result

    async def tabs(self) -> list[dict[str, Any]]:
        found = await asyncio.gather(*(p.tabs() for p in self.processes.values()))
        return [{**tab} for tabs in found for tab in tabs]

    # -- shared control (plan 68 D2): the user and the agent use the same tab -----------------------------------------

    def note_input(self, target: str) -> None:
        """The user did something real in this owned Nexus-browser page (the viewer or extension reports it)."""
        if self.nexus._owner_of(target) is None:
            return
        self.input[target] = self.nexus.clock()
        self.input_wall[target] = time.time()
        self.ext.poke()

    def last_input(self, target: str) -> float | None:
        return self.input.get(target)

    def user_active(self, session_id: str) -> str | None:
        """The session's owned tab with user input within `yield_pause`, if any (the most recent one)."""
        now = self.nexus.clock()
        live = [(self.input.get(tab, 0.0), tab) for tab in self.nexus.owned.get(session_id, ())
                if now - self.input.get(tab, 0.0) < self.yield_pause]
        return max(live)[1] if live else None

    def publish_yield(self, target: str, session_id: str, state: str) -> None:
        """Tell clients the agent is waiting for the user to pause (`waiting`) or no longer is (`idle`)."""
        self.publish("browser.activity", {"target": target, "session": session_id, "state": state,
                                          "action": None, "x": None, "y": None, "at": time.time()}, session_id)

    async def inspect_target(self, target: str) -> None:
        """Point-and-comment started on this page: clear any page-size emulation an agent left on it."""
        if self.nexus._owner_of(target) is not None:
            await self.reset_page_size(target)

    def picker_for(self, target: str) -> Any:
        if self.nexus._owner_of(target) is None:
            raise TabNotFound(f"no session owns tab {target}")
        launched = self.nexus.launched
        picker = getattr(launched, "picker", None)
        if launched is None or not launched.alive() or picker is None:
            raise TabNotFound("picker is unavailable for this browser")
        return picker

    def hittest_for(self, target: str) -> Any:
        """The isolated-world hit tester for an owned Nexus-browser page (plan 68 step 3)."""
        if self.nexus._owner_of(target) is None:
            raise TabNotFound(f"no session owns tab {target}")
        launched = self.nexus.launched
        if launched is None or not launched.alive() or getattr(launched, "cdp", None) is None:
            raise TabNotFound("hit testing is unavailable for this browser")
        tester = getattr(launched, "hittest", None)
        if tester is None:
            from .browser_hittest import HitTest

            tester = HitTest(launched.cdp)
            launched.hittest = tester
        return tester

    async def hit_test(self, target: str, command: dict[str, Any]) -> dict[str, Any]:
        tester = self.hittest_for(target)
        if command.get("action") == "animations":
            pauser = getattr(self.nexus.launched, "pauser", None)
            if pauser is None:
                from .browser_pause import AnimationPause

                pauser = AnimationPause(self.nexus.launched.cdp, tester)
                self.nexus.launched.pauser = pauser
            return await pauser.command(target, command.get("animations", "state"))
        return await tester.command(target, command)

    async def comment_body(self, target: str, pins: Any) -> dict[str, Any]:
        import base64
        import io

        from PIL import Image

        picker = self.picker_for(target)
        info = self.nexus.info.get(target, ("", ""))
        launched = self.nexus.launched
        if launched is not None and getattr(launched, "cdp", None) is not None:
            try:
                targets = (await launched.cdp.send("Target.getTargets", timeout=3)).get("targetInfos", [])
                page = next(item for item in targets if item.get("targetId") == target and item.get("type") == "page")
                info = self.nexus._tab_infos([[target, page.get("title", ""), page.get("url", "")]])[target]
            except StopIteration:
                raise TabNotFound(f"tab {target} is closed") from None
        body: dict[str, Any] = {"target": target, "title": info[0], "url": info[1], "pins": pins}
        browser_ext.comment_message(body)
        try:
            raw, viewport_width, viewport_height = await picker.screenshot(target)
            image = Image.open(io.BytesIO(raw)).convert("RGB")
            sx, sy = image.width / viewport_width, image.height / viewport_height
            x0 = max(0, int((min(p["x"] for p in pins) - 24) * sx))
            y0 = max(0, int((min(p["y"] for p in pins) - 24) * sy))
            x1 = min(image.width, int((max(p["x"] + p["w"] for p in pins) + 24) * sx))
            y1 = min(image.height, int((max(p["y"] + p["h"] for p in pins) + 24) * sy))
            if x1 - x0 > 8 and y1 - y0 > 8:
                image = image.crop((x0, y0, x1, y1))
            image.thumbnail((1600, 1600))
            out = io.BytesIO()
            image.save(out, format="JPEG", quality=85)
            body["image"] = {"mime": "image/jpeg", "data": base64.b64encode(out.getvalue()).decode()}
        except Exception:  # noqa: BLE001, S110 - a capture failure must not lose the comment
            pass
        return body

    async def reset_page_size(self, target: str) -> bool:
        """Clear the owning session's page-size emulation and leave it a notice for its next browser call."""
        sid = self.nexus._owner_of(target)
        if sid is None:
            return False
        changed = await self.nexus._reset_emulation(target)
        if changed:
            self.reset_notices.setdefault(sid, []).append(PAGE_SIZE_NOTICE)
        return changed

    def _holder(self, tab_id: str) -> BrowserProcess:
        for process in self.processes.values():
            if process._owner_of(tab_id) is not None:
                return process
        raise TabNotFound(f"no session owns tab {tab_id}")

    async def close_tab(self, tab_id: str) -> None:
        await self._holder(tab_id).close_tab(tab_id)

    async def front(self, tab_id: str) -> None:
        await self._holder(tab_id).front(tab_id)

    async def screenshot(self, tab_id: str) -> tuple[bytes, str]:
        return await self._holder(tab_id).screenshot(tab_id)

    async def release(self, session_ids: list[str]) -> None:
        for sid in session_ids:
            self.used.pop(sid, None)
        await asyncio.gather(*(p.release(session_ids) for p in self.processes.values()))

    async def turn_ended(self, session_id: str) -> None:
        """The turn ended: no hidden phone browser outlives it."""
        await asyncio.gather(*(p.turn_ended(session_id) for p in self.processes.values()))

    async def clear_profile(self) -> None:
        await self.nexus.clear_profile()

    async def stop(self) -> None:
        await asyncio.gather(*(p.stop() for p in self.processes.values()))

    async def close(self) -> None:
        await asyncio.gather(*(p.close() for p in self.processes.values()))
        await self.ext.close()
