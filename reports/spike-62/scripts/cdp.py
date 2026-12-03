"""Minimal CDP client for the spike (websockets.sync)."""
from __future__ import annotations
import json
from websockets.sync.client import connect

class CDP:
    def __init__(self, ws_url: str, timeout: float = 20):
        self.ws = connect(ws_url, max_size=64 * 1024 * 1024, open_timeout=timeout, close_timeout=5)
        self.n = 0

    def send(self, method: str, session_id: str | None = None, **params):
        self.n += 1
        msg = {"id": self.n, "method": method, "params": params}
        if session_id:
            msg["sessionId"] = session_id
        self.ws.send(json.dumps(msg))
        while True:
            reply = json.loads(self.ws.recv(timeout=60))
            if reply.get("id") == self.n:
                if "error" in reply:
                    raise RuntimeError(f"{method}: {reply['error']}")
                return reply.get("result", {})

    def close(self):
        self.ws.close()


def browser_ws(port: int) -> str:
    import urllib.request
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version") as r:
        return json.load(r)["webSocketDebuggerUrl"]


def devtools_port(profile: str) -> int:
    from pathlib import Path
    lines = (Path(profile) / "DevToolsActivePort").read_text().splitlines()
    return int(lines[0])


def evaluate(cdp: CDP, target_id: str, expression: str):
    sid = cdp.send("Target.attachToTarget", targetId=target_id, flatten=True)["sessionId"]
    try:
        r = cdp.send("Runtime.evaluate", session_id=sid, expression=expression, returnByValue=True, awaitPromise=True)
        return r.get("result", {}).get("value")
    finally:
        cdp.send("Target.detachFromTarget", sessionId=sid)
