import json, os, shutil, subprocess, sys, time
from pathlib import Path
sys.path.insert(0, '/tmp/nexus-spike-62/scripts')
from cdp import CDP, browser_ws, devtools_port

CFT = '/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
APP = '/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app'
BASE = ['--remote-debugging-port=0', '--no-first-run', '--no-default-browser-check',
        '--load-extension=/tmp/nexus-spike-62/ext', '--disable-extensions-except=/tmp/nexus-spike-62/ext']

def front():
    out = subprocess.run(['osascript', '-e', 'tell application "System Events" to get name of first application process whose frontmost is true'], capture_output=True, text=True).stdout.strip()
    return out

def restore_front():
    subprocess.run(['osascript', '-e', 'tell application "System Events" to set frontmost of first application process whose name is "ghostty" to true'], capture_output=True, text=True)
    time.sleep(0.4)

def kill(profile):
    subprocess.run(['pkill', '-f', f'user-data-dir={profile}'], capture_output=True)
    time.sleep(0.8)

def wait_port(profile, timeout=15):
    p = Path(profile) / 'DevToolsActivePort'
    end = time.time() + timeout
    while time.time() < end:
        if p.exists():
            try:
                return int(p.read_text().splitlines()[0])
            except Exception:
                pass
        time.sleep(0.1)
    raise TimeoutError(profile)

def run(name, args, opener=None, create_target=False):
    profile = f'/tmp/nexus-spike-62/profile/focus-{name}'
    shutil.rmtree(profile, ignore_errors=True)
    restore_front()
    before = front()
    if opener == 'open':
        cmd = ['open', '-g', '-n', '-a', APP, '--args', f'--user-data-dir={profile}', *BASE, *args]
    else:
        cmd = [CFT, f'--user-data-dir={profile}', *BASE, *args]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(2.5)
    launched = front()
    info = {}
    try:
        port = wait_port(profile)
        c = CDP(browser_ws(port))
        ts = c.send('Target.getTargets')['targetInfos']
        pages = [t for t in ts if t['type'] == 'page']
        info['targets'] = [(t['type'], t['url']) for t in ts if t['type'] in ('page', 'service_worker')]
        if create_target:
            r = c.send('Target.createTarget', url='http://127.0.0.1:8791/ping.html')
            time.sleep(1)
            ts = c.send('Target.getTargets')['targetInfos']
            pages = [t for t in ts if t['type'] == 'page']
            info['created'] = r['targetId']
        if pages:
            t = pages[0]
            try:
                w = c.send('Browser.getWindowForTarget', targetId=t['targetId'])
                info['window'] = w
                info['minimize'] = c.send('Browser.setWindowBounds', windowId=w['windowId'], bounds={'windowState': 'minimized'})
                time.sleep(1)
                info['bounds_after'] = c.send('Browser.getWindowBounds', windowId=w['windowId'])
            except Exception as e:
                info['window_error'] = repr(e)
        info['front_after_cdp'] = front()
        c.close()
    except Exception as e:
        info['error'] = repr(e)
    after = front()
    kill(profile)
    restore_front()
    print(json.dumps({'case': name, 'before': before, 'launched_front': launched, 'after': after, **info}, indent=1, default=str))

cases = [
    ('direct-baseline', [], None, False),
    ('direct-offscreen', ['--window-position=-10000,-10000'], None, False),
    ('direct-nostartup', ['--no-startup-window'], None, True),
    ('direct-silent', ['--silent-launch'], None, False),
    ('open-g', [], 'open', False),
    ('open-g-offscreen', ['--window-position=-10000,-10000'], 'open', False),
    ('open-g-nostartup', ['--no-startup-window'], 'open', True),
]
for name, args, opener, create in cases:
    run(name, args, opener, create)
