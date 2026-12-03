import os, sys, json, time
env = {
 'BH_HOME': '/tmp/nexus-spike-62/bh',
 'BH_RUNTIME_DIR': '/tmp/nexus-spike-62/bh/runtime',
 'BH_TMP_DIR': '/tmp/nexus-spike-62/bh/tmp',
 'BH_AGENT_WORKSPACE': '/tmp/nexus-spike-62/bh/workspace',
}
for k,v in env.items():
    os.environ[k]=v
    os.makedirs(v, exist_ok=True)
sys.path.insert(0,'/tmp/nexus-spike-62/scripts')
import subprocess
def front():
    return subprocess.run(['osascript','-e','tell application "System Events" to get name of first application process whose frontmost is true'],capture_output=True,text=True).stdout.strip()
print('front before:', front())
from browser_use.mcp.cli_mcp import CLIMCPServer
CFT='/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'
srv = CLIMCPServer(own_browser=True, executable_path=CFT, user_data_dir='/tmp/nexus-spike-62/profile/bu-launch', headless=False)
code = """
import json, time
t = new_tab('http://127.0.0.1:8791/ping.html')
time.sleep(1)
print(json.dumps({
  'tab': t,
  'info': page_info(),
  'attr': js("document.documentElement.dataset.nexusSpike || null"),
  'sw': [x['url'] for x in cdp('Target.getTargets')['targetInfos'] if x['type']=='service_worker'],
  'tabs': list_tabs(),
}))
"""
out, failed = srv._execute(code)
print('FAILED:', failed)
print(out)
print('front after:', front())
# process args
print('--- chrome processes ---')
for pid in subprocess.run(['pgrep','-f','user-data-dir=/tmp/nexus-spike-62/profile/bu-launch'],capture_output=True,text=True).stdout.split():
    try:
        cmd=subprocess.run(['ps','-p',pid,'-o','command='],capture_output=True,text=True).stdout
        if '--type=' not in cmd:
            print(pid, cmd[:4000])
    except Exception as e: pass
