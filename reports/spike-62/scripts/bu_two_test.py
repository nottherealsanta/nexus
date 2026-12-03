import os, sys, json, time, threading
for k,v in {'BH_HOME':'/tmp/nexus-spike-62/bh-two','BH_RUNTIME_DIR':'/tmp/nexus-spike-62/bh-two/runtime','BH_TMP_DIR':'/tmp/nexus-spike-62/bh-two/tmp','BH_AGENT_WORKSPACE':'/tmp/nexus-spike-62/bh-two/workspace','BH_TAB_MARKER':'0'}.items():
    os.environ[k]=v; os.makedirs(v,exist_ok=True)
os.environ.pop('BU_CDP_URL',None); os.environ.pop('BU_CDP_WS',None)
sys.path.insert(0,'/tmp/nexus-spike-62/scripts')
from browser_use.mcp.cli_mcp import CLIMCPServer
from browser_use.browser import Browser
CFT='/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
port_a=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-nexus.json').read())['port']
port_b=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-standin.json').read())['port']
A=CLIMCPServer(own_browser=True, executable_path=CFT, user_data_dir='/tmp/nexus-spike-62/profile/bu-launched-a', headless=True)
B=CLIMCPServer(own_browser=False)
B._browser=Browser(cdp_url=f'http://127.0.0.1:{port_b}')
def run(s, code):
    out,failed=s._execute(code); return failed, out
# warm both; each call re-routes in _attach
print('A warm:', run(A, "print(json.dumps({'who':'A','url':js('location.href'),'tabs':list_tabs()}))")[1])
print('B warm:', run(B, "print(json.dumps({'who':'B','url':js('location.href'),'tabs':list_tabs()}))")[1])
# sequential re-route: A again should be A
print('A again:', run(A, "print(json.dumps({'who':'A','url':js('location.href')}))")[1])
# named tabs
print('A newtab:', run(A, "switch_tab(new_tab('http://127.0.0.1:8791/ping.html?browser=launched')); time.sleep(1); print(js('location.href'))")[1])
print('B newtab:', run(B, "switch_tab(new_tab('http://127.0.0.1:8791/ping.html?browser=standin2')); time.sleep(1); print(js('location.href'))")[1])
# concurrent: A sleeps then reads URL while B runs
box={}
def a_call():
    out,failed=A._execute("print('A starts', js('location.href')); time.sleep(1.5); print('A later', js('location.href'))")
    box['a']=(failed,out)
t=threading.Thread(target=a_call); t.start(); time.sleep(0.4)
out_b,failed_b=B._execute("time.sleep(1.0); print('B runs', js('location.href'))")
t.join()
print('CONCURRENT A result:', box['a'])
print('CONCURRENT B result:', (failed_b,out_b))
# serialized A again
print('A after concurrent:', run(A, "print('A reread', js('location.href'))")[1])
