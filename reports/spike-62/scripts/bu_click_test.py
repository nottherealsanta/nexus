import os, sys, json, time
for k,v in {'BH_HOME':'/tmp/nexus-spike-62/bh-cdp','BH_RUNTIME_DIR':'/tmp/nexus-spike-62/bh-cdp/runtime','BH_TMP_DIR':'/tmp/nexus-spike-62/bh-cdp/tmp','BH_AGENT_WORKSPACE':'/tmp/nexus-spike-62/bh-cdp/workspace','BH_TAB_MARKER':'0'}.items():
    os.environ[k]=v; os.makedirs(v,exist_ok=True)
port=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-nexus.json').read())['port']
os.environ['BU_CDP_URL']=f'http://127.0.0.1:{port}'
from browser_use.mcp.cli_mcp import CLIMCPServer
srv=CLIMCPServer(own_browser=False)
code=r'''
import json, time
tabs=list_tabs()
ta=[t for t in tabs if 'tab=a' in t['url']][0]
tb=[t for t in tabs if 'tab=b' in t['url']][0]
switch_tab(ta['targetId']); time.sleep(.3)
js("window.__clicks=0; document.addEventListener('click',()=>window.__clicks++); document.body.style.minHeight='800px'")
print('a before', js('window.__clicks'))
click_at_xy(100,100); time.sleep(.5)
print('a after click', js('window.__clicks'))
switch_tab(tb['targetId']); time.sleep(.3)
js("window.__clicks=0; document.addEventListener('click',()=>window.__clicks++); document.body.style.minHeight='800px'")
print('b before', js('window.__clicks'))
click_at_xy(120,120); time.sleep(.5)
print('b after click', js('window.__clicks'))
print('a clicks still', (switch_tab(ta['targetId']), js('window.__clicks'))[1])
'''
out,failed=srv._execute(code); print('FAILED',failed); print(out)
