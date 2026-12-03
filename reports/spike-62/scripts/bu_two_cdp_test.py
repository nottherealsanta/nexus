import os, sys, json, time, threading
for k,v in {'BH_HOME':'/tmp/nexus-spike-62/bh-two-cdp','BH_RUNTIME_DIR':'/tmp/nexus-spike-62/bh-two-cdp/runtime','BH_TMP_DIR':'/tmp/nexus-spike-62/bh-two-cdp/tmp','BH_AGENT_WORKSPACE':'/tmp/nexus-spike-62/bh-two-cdp/workspace','BH_TAB_MARKER':'0'}.items():
    os.environ[k]=v; os.makedirs(v,exist_ok=True)
os.environ.pop('BU_CDP_URL',None); os.environ.pop('BU_CDP_WS',None)
from browser_use.mcp.cli_mcp import CLIMCPServer
from browser_use.browser import Browser
pa=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-nexus.json').read())['port']
pb=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-standin.json').read())['port']
A=CLIMCPServer(own_browser=False); A._browser=Browser(cdp_url=f'http://127.0.0.1:{pa}')
B=CLIMCPServer(own_browser=False); B._browser=Browser(cdp_url=f'http://127.0.0.1:{pb}')
def show(name,s,code):
    out,failed=s._execute(code); print(name,'FAILED',failed,out.strip())
show('A tab', A, "new_tab('http://127.0.0.1:8791/ping.html?from=A'); time.sleep(1); print(js('location.href'))")
show('B tab', B, "new_tab('http://127.0.0.1:8791/ping.html?from=B'); time.sleep(1); print(js('location.href'))")
show('A again', A, "print(js('location.href'))")
show('B again', B, "print(js('location.href'))")
box={}
def a_call():
    out,failed=A._execute("print('A start', js('location.href')); time.sleep(1.5); print('A later', js('location.href'))")
    box['a']=(failed,out)
t=threading.Thread(target=a_call); t.start(); time.sleep(.4)
show('B concurrent', B, "time.sleep(1.0); print('B run', js('location.href'))")
t.join(); print('A concurrent result', box['a'])
show('A reread', A, "print('A reread', js('location.href'))")
show('A ext', A, "print(json.dumps({'attr':js(\"document.documentElement.dataset.nexusSpike||null\"),'loop':js(\"document.documentElement.dataset.nexusLoopback||null\")}))")
show('B ext', B, "print(json.dumps({'attr':js(\"document.documentElement.dataset.nexusSpike||null\"),'loop':js(\"document.documentElement.dataset.nexusLoopback||null\")}))")
