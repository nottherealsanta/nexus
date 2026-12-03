import subprocess, time, shutil, json, sys
sys.path.insert(0,'/tmp/nexus-spike-62/scripts')
from cdp import CDP, browser_ws
CFT='/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
EXT='/tmp/nexus-spike-62/ext'
def front(): return subprocess.run(['osascript','-e','tell application "System Events" to get name of first application process whose frontmost is true'],capture_output=True,text=True,timeout=10).stdout.strip()
def restore(): subprocess.run(['osascript','-e','tell application "System Events" to set frontmost of first application process whose name is "ghostty" to true'],capture_output=True,timeout=10); time.sleep(.5)
def kill(profile): subprocess.run(['pkill','-f',f'user-data-dir={profile}'],capture_output=True); time.sleep(1)
def wait(profile):
    p=f'{profile}/DevToolsActivePort'
    for _ in range(300):
        try: return int(open(p).read().split()[0])
        except Exception: time.sleep(.1)
    raise TimeoutError(profile)
profile='/tmp/nexus-spike-62/profile/nostartup-applescript'
shutil.rmtree(profile,ignore_errors=True); restore(); print('before:',front(),flush=True)
args=[f'--user-data-dir={profile}','--remote-debugging-port=0','--no-first-run','--no-default-browser-check',f'--disable-extensions-except={EXT}',f'--load-extension={EXT}','--no-startup-window']
subprocess.Popen([CFT,*args],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
time.sleep(2.5); print('after launch:',front(),flush=True)
try:
    a=subprocess.run(['osascript','-e','tell application "Google Chrome for Testing" to make new window'],capture_output=True,text=True,timeout=10)
    print('applescript:',a.returncode,repr(a.stdout.strip()),repr(a.stderr.strip()),flush=True)
except subprocess.TimeoutExpired:
    print('applescript TIMEOUT',flush=True)
time.sleep(2); print('after applescript window:',front(),flush=True)
port=wait(profile); c=CDP(browser_ws(port)); ts=c.send('Target.getTargets')['targetInfos']
print('targets:',[(t['type'],t['url']) for t in ts if t['type'] in ('page','service_worker')],flush=True)
pages=[t for t in ts if t['type']=='page']
if pages:
    w=c.send('Browser.getWindowForTarget',targetId=pages[0]['targetId']); print('window',w,flush=True)
    c.send('Browser.setWindowBounds',windowId=w['windowId'],bounds={'windowState':'minimized'}); time.sleep(1)
    print('bounds',c.send('Browser.getWindowBounds',windowId=w['windowId']),'front',front(),flush=True)
    c.send('Browser.setWindowBounds',windowId=w['windowId'],bounds={'windowState':'normal'})
    c.send('Target.activateTarget',targetId=pages[0]['targetId']); time.sleep(1.2)
    print('after show/activate front:',front(),flush=True)
c.close(); kill(profile); restore()
