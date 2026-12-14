#!/usr/bin/env python3
"""Talk to a demo Core over its public HTTP API (stdlib only).

  drive.py <home> seed <scene> <workspace-dir>   create workspace files + project + (idle) session; prints JSON ids
  drive.py <home> prompt <session-id> <text>     send a user message (what a client does when you press enter)
  drive.py <home> start <session-id> <scene>     send the scene's first prompt
  drive.py <home> status <session-id>
"""
import json
import sys
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))


def api(home, method, path, body=None):
    d = json.loads((Path(home) / "daemon.json").read_text())
    req = urllib.request.Request(
        d["url"] + path, method=method, data=json.dumps(body).encode() if body is not None else None,
        headers={"authorization": f"Bearer {d['token']}", "content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=20) as r:
        t = r.read().decode()
    return json.loads(t) if t else None


def main():
    home, cmd, *a = sys.argv[1:]
    if cmd == "seed":
        import scenes
        scene, ws = a
        ws = Path(ws)
        files = scenes.WORKSPACES.get(scene) or scenes.WORKSPACES[scenes.WORKSPACE_FROM.get(scene, "subagents")]
        for rel, text in files.items():
            (ws / rel).parent.mkdir(parents=True, exist_ok=True)
            (ws / rel).write_text(text)
        name = scenes.PROJECTS.get(scene, "shop-api")
        proj = api(home, "POST", "/api/project", {"path": str(ws), "name": name})
        s = api(home, "POST", "/api/session", {"project": proj["id"], "agent": scenes.AGENTS[scene]})
        api(home, "PATCH", f"/api/session/{s['id']}", {"title": scenes.TITLES[scene]})
        print(json.dumps({"project": proj["id"], "session": s["id"]}))
    elif cmd == "prompt":
        api(home, "POST", f"/api/session/{a[0]}/prompt", {"text": a[1]})
    elif cmd == "start":
        import scenes
        api(home, "POST", f"/api/session/{a[0]}/prompt", {"text": scenes.PROMPTS[a[1]]})
    elif cmd == "status":
        print(json.dumps(api(home, "GET", f"/api/session/{a[0]}")))


if __name__ == "__main__":
    main()
