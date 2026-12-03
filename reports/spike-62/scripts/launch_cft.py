"""Launch Chrome for Testing ourselves without stealing focus.

Usage: python launch_cft.py <profile> [--no-extension] [--headless] [--background-window]
       [--initial-url URL] [--minimize]
Prints JSON: {pid, port, ws, front_before, front_after, page}.
"""
import argparse, json, shutil, subprocess, sys, time
from pathlib import Path
sys.path.insert(0, '/tmp/nexus-spike-62/scripts')

CFT = '/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
EXT = '/tmp/nexus-spike-62/ext'

def front():
    return subprocess.run(['osascript', '-e', 'tell application "System Events" to get name of first application process whose frontmost is true'],
                          capture_output=True, text=True, timeout=10).stdout.strip()

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('profile')
    ap.add_argument('--no-extension', action='store_true')
    ap.add_argument('--headless', action='store_true')
    ap.add_argument('--background-window', action='store_true')
    ap.add_argument('--minimize', action='store_true')
    ap.add_argument('--initial-url', default='about:blank')
    a = ap.parse_args()
    profile = Path(a.profile)
    shutil.rmtree(profile, ignore_errors=True); profile.mkdir(parents=True)
    args = [f'--user-data-dir={profile}', '--remote-debugging-port=0', '--no-first-run', '--no-default-browser-check']
    if a.headless:
        args += ['--headless=new', '--window-size=1440,900']
    else:
        if not a.no_extension:
            args += [f'--disable-extensions-except={EXT}', f'--load-extension={EXT}']
        if a.background_window:
            args.append('--no-startup-window')  # no window at launch: macOS does not activate the app
        else:
            args.append(a.initial_url)
    before = front()
    proc = subprocess.Popen([CFT, *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    deadline = time.time() + 20
    port = ws = None
    while time.time() < deadline:
        p = profile / 'DevToolsActivePort'
        if p.exists():
            lines = p.read_text().splitlines()
            if lines and lines[0].strip().isdigit():
                port = int(lines[0]); ws = f'ws://127.0.0.1:{port}{lines[1].strip()}'; break
        time.sleep(0.1)
    if port is None:
        raise SystemExit('DevToolsActivePort did not appear')
    page = None
    if a.background_window:
        from cdp import CDP
        c = CDP(ws)
        page = c.send('Target.createTarget', url=a.initial_url, background=True)['targetId']
        if a.minimize:
            w = c.send('Browser.getWindowForTarget', targetId=page)
            c.send('Browser.setWindowBounds', windowId=w['windowId'], bounds={'windowState': 'minimized'})
        c.close()
    time.sleep(0.5)
    print(json.dumps({'pid': proc.pid, 'port': port, 'ws': ws, 'front_before': before,
                      'front_after': front(), 'page': page}))

if __name__ == '__main__':
    main()
