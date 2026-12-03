import subprocess, time, shutil, json, sys
sys.path.insert(0,'/tmp/nexus-spike-62/scripts')
from cdp import CDP, browser_ws
CFT='/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
APP='/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app'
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
def launch(profile):
    shutil.rmtree(profile,ignore_errors=True); restore()
    args=[f'--user-data-dir={profile}','--remote-debugging-port=0','--no-first-run','--no-default-browser-check',f'--disable-extensions-except={EXT}',f'--load-extension={EXT}','--no-startup-window']
    subprocess.Popen([CFT,*args],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    port=wait(profile); time.sleep(1); return port

def show(name, fn):
    print('\n==',name,'==',flush=True); print('before',front(),flush=True)
    fn(); time.sleep(1.5); print('after',front(),flush=True)

def case_open_g_reopen(port):
    subprocess.run(['open','-g','-a',APP],check=True)
def case_open_reopen(port):
    subprocess.run(['open','-a',APP],check=True)
def case_cdp_background(port):
    c=CDP(browser_ws(port)); print('create',c.send('Target.createTarget',url='http://127.0.0.1:8791/ping.html',background=True),flush=True); c.close()
def case_cdp_newwindow(port):
    c=CDP(browser_ws(port)); print('create',c.send('Target.createTarget',url='http://127.0.0.1:8791/ping.html',newWindow=True,background=True),flush=True); c.close()
def case_cdp_then_min(port):
    c=CDP(browser_ws(port)); r=c.send('Target.createTarget',url='http://127.0.0.1:8791/ping.html'); tid=r['targetId']
    try:
        w=c.send('Browser.getWindowForTarget',targetId=tid); c.send('Browser.setWindowBounds',windowId=w['windowId'],bounds={'windowState':'minimized'}); print('minimized',w,flush=True)
    except Exception as e: print('min err',e,flush=True)
    c.close()

for name,fn in [('open -g reopen',case_open_g_reopen),('open reopen',case_open_reopen),('cdp create background',case_cdp_background),('cdp create newWindow background',case_cdp_newwindow),('cdp create then minimize',case_cdp_then_min)]:
    profile='/tmp/nexus-spike-62/profile/mit3-'+name.replace(' ','-')
    try:
        port=launch(profile); show(name, lambda: fn(port))
        c=CDP(browser_ws(port)); print('targets',[(t['type'],t['url']) for t in c.send('Target.getTargets')['targetInfos'] if t['type']=='page'],flush=True); c.close()
    finally:
        kill(profile); restore()
