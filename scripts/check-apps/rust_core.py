#!/usr/bin/env python3
"""The scratch Core of `nexus check-apps` when it is the Rust one (NEXUS_CHECK_CORE=<nexus binary>).

The same replies as core.py, but from an HTTP provider the real binary is pointed at with its development setting.
"""
import contextlib
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "nexus-core/parity"))
sys.dont_write_bytecode = True

import httpx  # noqa: E402
from fake_provider import Reply, responses_events  # noqa: E402
from harness import catalog  # noqa: E402

CONTROL = Path(os.environ["CHECK_APPS_CONTROL"])
HOME = Path(os.environ["NEXUS10_HOME"])
MODEL = "openai/gpt-6-test"
FLOW = "flowchart LR\n  P[Plan] --> Q[Build]\n  Q --> R{Check}\n  R -->|yes| S[Ship]\n  R -->|no| P"
REPLIES = {
    "diagram tagged": f"Tagged diagram:\n\n```mermaid\n{FLOW}\n```\n\nEnd of tagged.",
    "diagram untagged": f"Untagged diagram:\n\n```\n{FLOW}\n```\n\nEnd of untagged.",
    "show code": 'Code:\n\n```python\ndef greet(name):\n    # say hello\n    return "hello " + str(42) + name\n```\n\nEnd of code.',
}
interrupted: set[str] = set()
count = 0


def call(name, **arguments):
    return Reply(tools=[(name, arguments)], usage=(5000, 40, 0))


def say(text):
    return Reply(text=text, usage=(5000, 40, 0))


def plan(request):
    """`(reply, held tag)` for one Responses request."""
    items = request["input"]
    users = [i for i, item in enumerate(items) if item.get("role") == "user"]
    content = items[users[-1]]["content"] if users else ""
    prompt = content if isinstance(content, str) else "".join(part.get("text", "") for part in content)
    prompt = prompt.strip().lower()
    rounds = [item for item in items[users[-1] + 1:] if item.get("type") == "function_call_output"] if users else []
    if not request.get("tools"):  # titles and other side requests
        return say("Check session"), None
    words = prompt.split()
    if words[:1] == ["hold"]:
        tag = "-".join(words[1:])
        if tag in interrupted:  # the same prompt again: Continue after an interrupt
            return say(f"continued {tag}"), None
        if rounds:
            return say(f"released {tag}"), None
        reply = call("read", path="README.md")
        reply.text = f"holding {tag} "
        return reply, tag
    if prompt.startswith("ask me") and not rounds:
        return call("ask", questions=[{"id": "way", "question": "Which way?", "options": [{"id": "l", "label": "Left"}]}]), None
    if prompt.startswith("run checks") and len(rounds) == 0:
        return call("write", path="checked.txt", content="checked\n"), None
    if prompt.startswith("run checks") and len(rounds) == 1:
        return call("bash", command="true smoke"), None
    return say(REPLIES.get(prompt, f"ack: {prompt}")), None


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_error(502, "no network in check-apps")

    do_CONNECT = do_GET

    def do_POST(self):
        global count
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        if not self.path.endswith("/responses"):
            return self.send_error(502, "no network in check-apps")
        count += 1
        reply, tag = plan(json.loads(body))
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("connection", "close")
        self.end_headers()
        self.close_connection = True
        told = False
        try:
            for name, data in responses_events(reply, count):
                # The text is out; the rest waits for the check. A comment line notices a client that left.
                if tag and told and name != "response.output_text.delta":
                    while not (CONTROL / f"release-{tag}").exists():
                        self.wfile.write(b": waiting\n\n")
                        self.wfile.flush()
                        time.sleep(0.1)
                    tag = None
                told = told or name == "response.output_text.delta"
                self.wfile.write(f"event: {name}\ndata: {json.dumps(data)}\n\n".encode())
                self.wfile.flush()
        except OSError:
            if tag:
                interrupted.add(tag)


def seed_database(env) -> None:
    """A database whose last chosen model is the scripted one, made by the binary itself in a home of its own."""
    home = HOME.parent / "seed-home"
    project = HOME.parent / "seed-project"
    for folder in (home, project):
        folder.mkdir(mode=0o700)
    shutil.copy(HOME / "auth.json", home)
    shutil.copytree(HOME / "cache", home / "cache")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    core = subprocess.Popen([os.environ["NEXUS_CHECK_CORE"], "serve"], env={**env, "NEXUS10_HOME": str(home), "NEXUS_PORT": str(port)})
    try:
        for _ in range(200):
            with contextlib.suppress(OSError, ValueError, httpx.TransportError):
                info = json.loads((home / "daemon.json").read_text())
                client = httpx.Client(base_url=info["url"], headers={"authorization": f"Bearer {info['token']}"}, trust_env=False)
                client.get("/api/info").raise_for_status()
                break
            time.sleep(0.05)
        made = client.post("/api/project", json={"path": str(project)}).raise_for_status().json()["id"]
        session = client.post("/api/session", json={"project": made}).raise_for_status().json()["id"]
        client.post(f"/api/session/{session}/model", json={"model": MODEL}).raise_for_status()
        client.delete(f"/api/session/{session}").raise_for_status()
        client.delete(f"/api/project/{made}").raise_for_status()
    finally:
        core.terminate()
        core.wait(10)
    for file in home.glob("nexus.db*"):
        shutil.move(file, HOME)


def main() -> None:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    auth = HOME / "auth.json"
    auth.write_text(json.dumps({"openai": {"api_key": "sk-fake"}}))
    auth.chmod(0o600)
    (HOME / "cache").mkdir(mode=0o700, exist_ok=True)
    (HOME / "cache/models.dev.json").write_text(json.dumps(catalog()))
    with (HOME / "config.toml").open("a") as config:
        config.write(f'\n[context]\ntitle_models = ["{MODEL}"]\n')
    env = {**os.environ, "NEXUS10_DEV": "1", "NEXUS_DEV_PROVIDER_BASE": base, "NEXUS_HOST": "127.0.0.1",
           "HTTP_PROXY": base, "HTTPS_PROXY": base, "NO_PROXY": "127.0.0.1,localhost",
           "NEXUS_DEV_DISK_LOW": str(CONTROL / "disk-low")}
    seed_database(env)
    core = subprocess.Popen([os.environ["NEXUS_CHECK_CORE"], "serve"], env=env)
    signal.signal(signal.SIGTERM, lambda *_: core.terminate())
    sys.exit(core.wait())


if __name__ == "__main__":
    main()
