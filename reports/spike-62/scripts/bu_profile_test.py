import os, sys
for k,v in {'BH_HOME':'/tmp/nexus-spike-62/bh-profile','BH_RUNTIME_DIR':'/tmp/nexus-spike-62/bh-profile/runtime','BH_TMP_DIR':'/tmp/nexus-spike-62/bh-profile/tmp','BH_AGENT_WORKSPACE':'/tmp/nexus-spike-62/bh-profile/workspace','BH_TAB_MARKER':'0'}.items():
    os.environ[k]=v; os.makedirs(v,exist_ok=True)
from browser_use.mcp.cli_mcp import CLIMCPServer
CFT='/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
srv=CLIMCPServer(own_browser=True, executable_path=CFT, user_data_dir='/tmp/nexus-spike-62/profile/bu-persist', headless=True)
if sys.argv[1]=='set':
    code="goto_url('http://127.0.0.1:8791/ping.html'); time.sleep(.5); js(\"localStorage.setItem('nexus-spike','persisted-42')\"); print(js(\"localStorage.getItem('nexus-spike')\"))"
else:
    code="goto_url('http://127.0.0.1:8791/ping.html'); time.sleep(.5); print(js(\"localStorage.getItem('nexus-spike')\"))"
out,failed=srv._execute(code); print('FAILED',failed); print(out)
