import os, sys, json, time
for k,v in {'BH_HOME':'/tmp/nexus-spike-62/bh-focus','BH_RUNTIME_DIR':'/tmp/nexus-spike-62/bh-focus/runtime','BH_TMP_DIR':'/tmp/nexus-spike-62/bh-focus/tmp','BH_AGENT_WORKSPACE':'/tmp/nexus-spike-62/bh-focus/workspace','BH_TAB_MARKER':'0'}.items():
    os.environ[k]=v; os.makedirs(v,exist_ok=True)
from browser_use.mcp.cli_mcp import CLIMCPServer
from browser_use.browser import Browser
pa=json.loads(open('/tmp/nexus-spike-62/logs/launch-cdp-nexus.json').read())['port']
A=CLIMCPServer(own_browser=False); A._browser=Browser(cdp_url=f'http://127.0.0.1:{pa}')
code=r'''
import json, time
t = new_tab('http://127.0.0.1:8791/ping.html?click=1'); time.sleep(1)
print('page', js('location.href'), 'focus', js('document.hasFocus()'))
js("document.body.innerHTML='<button id=b style=\"width:400px;height:300px\">click me</button><input id=i>'; window.__clicks=0; document.addEventListener('click',()=>window.__clicks++)")
print('before focus emu click', js('window.__clicks'))
click_at_xy(100,100); time.sleep(.3)
print('before focus emu after click', js('window.__clicks'))
print('enable', cdp('Emulation.setFocusEmulationEnabled', enabled=True))
print('focused now', js('document.hasFocus()'))
js("window.__clicks=0")
click_at_xy(100,100); time.sleep(.3)
print('after focus emu click', js('window.__clicks'))
js("document.getElementById('i').focus()")
type_text('hello-emu')
time.sleep(.3)
print('typed', js("document.getElementById('i').value"))
'''
out,failed=A._execute(code); print('FAILED',failed); print(out)
