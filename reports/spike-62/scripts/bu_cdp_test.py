import os, sys, json, time
for k,v in {
 'BH_HOME':'/tmp/nexus-spike-62/bh-cdp',
 'BH_RUNTIME_DIR':'/tmp/nexus-spike-62/bh-cdp/runtime',
 'BH_TMP_DIR':'/tmp/nexus-spike-62/bh-cdp/tmp',
 'BH_AGENT_WORKSPACE':'/tmp/nexus-spike-62/bh-cdp/workspace',
 'BH_TAB_MARKER':'0',
}.items():
    os.environ[k]=v; os.makedirs(v,exist_ok=True)
port=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-nexus.json').read())['port']
os.environ['BU_CDP_URL']=f'http://127.0.0.1:{port}'
sys.path.insert(0,'/tmp/nexus-spike-62/scripts')
from browser_use.mcp.cli_mcp import CLIMCPServer
srv=CLIMCPServer(own_browser=False)
code = r'''
import json, time
# Keep exactly one tab to start.
for t in list_tabs():
    if len(list_tabs()) > 1: close_tab(t['targetId'])
time.sleep(0.5)
print('tabs initial', json.dumps(list_tabs()))
a = new_tab('http://127.0.0.1:8791/ping.html?tab=a')
time.sleep(1.2)
b = new_tab('http://127.0.0.1:8791/ping.html?tab=b')
time.sleep(1.2)
tabs = list_tabs()
print('tabs after', json.dumps(tabs))
ta = [t for t in tabs if 'tab=a' in t['url']][0]
tb = [t for t in tabs if 'tab=b' in t['url']][0]
print('current before', json.dumps(current_tab()))
switch_tab(ta['targetId'])
time.sleep(0.3)
print('current after switch', json.dumps(current_tab()))
js("document.title='DRIVEN-A'; document.documentElement.dataset.driven='A'")
time.sleep(0.3)
print('a state', json.dumps({'title': js('document.title'), 'url': js('location.href')}))
switch_tab(tb['targetId']); time.sleep(0.3)
print('b state', json.dumps({'title': js('document.title'), 'url': js('location.href'), 'driven': js("document.documentElement.dataset.driven||null")}))
js("window.__clicks=0; document.addEventListener('click',()=>window.__clicks++)")
click_at_xy(50,50)
time.sleep(0.3)
print('b clicks', js('window.__clicks'))
switch_tab(ta['targetId']); time.sleep(0.3)
print('a clicks', js('window.__clicks||0'), 'a title', js('document.title'))
'''
out,failed=srv._execute(code)
print('FAILED:',failed); print(out)
