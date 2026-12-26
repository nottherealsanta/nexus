#!/usr/bin/env python3
"""Test-only ACP v1 agent for the external-worker parity scenarios. Never a real CLI or provider.

The scenario is read from `acp-scenario.txt` in the workspace; every request is logged to `acp-log.jsonl`.
Scenarios: text, fail, auth, permission, cancel.
"""
import json
import sys
from pathlib import Path

SCENARIO = Path("acp-scenario.txt").read_text(encoding="utf-8").strip() if Path("acp-scenario.txt").exists() else "text"
LOG = Path("acp-log.jsonl")
SESSION = "acp-1"
MODES = {"currentModeId": "default",
         "availableModes": [{"id": "default", "name": "Default"}, {"id": "accept-edits", "name": "Accept edits"},
                            {"id": "auto", "name": "Auto"}, {"id": "plan", "name": "Plan"}]}
PROMPTS = 0
RESUMED = False


def log(value):
    with LOG.open("a", encoding="utf-8") as out:
        out.write(json.dumps(value) + "\n")


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def reply(request_id, result):
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def fail(request_id, code, message):
    send({"jsonrpc": "2.0", "id": request_id, "error": {"code": code, "message": message}})


def notify(method, params):
    send({"jsonrpc": "2.0", "method": method, "params": params})


def update(kind, **fields):
    notify("session/update", {"sessionId": SESSION, "update": {"sessionUpdate": kind, **fields}})


def read():
    line = sys.stdin.buffer.readline()
    if not line:
        return None
    value = json.loads(line)
    if isinstance(value, dict) and "method" in value:
        log({"method": value["method"], "params": value.get("params")})
    return value


def prompt(message):
    global PROMPTS
    PROMPTS += 1
    if SCENARIO == "fail":
        fail(message["id"], -32603, "the model crashed")
        return
    if SCENARIO == "cancel":
        Path("acp-marker.txt").write_text("started", encoding="utf-8")
        while True:
            incoming = read()
            if incoming is None:
                return
            if incoming.get("method") in ("session/cancel", "$/cancel_request"):
                Path("acp-marker.txt").write_text("cancelled", encoding="utf-8")
                reply(message["id"], {"stopReason": "cancelled"})
                return
    if SCENARIO == "permission":
        if not RESUMED:
            update("agent_message_chunk", content={"type": "text", "text": "before"})
            send({"jsonrpc": "2.0", "id": 100, "method": "session/request_permission", "params": {
                "sessionId": SESSION,
                "toolCall": {"toolCallId": "t1", "title": "Run the tests", "kind": "execute"},
                "options": [{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}],
            }})
            while True:
                incoming = read()
                if incoming is None:
                    return
                if incoming.get("id") == 100:
                    outcome = (incoming.get("result") or {}).get("outcome") or {}
                    log({"permission": outcome})
                    update("agent_message_chunk", content={"type": "text", "text": "first"})
                    reply(message["id"], {"stopReason": "end_turn", "usage": {
                        "inputTokens": 12, "outputTokens": 4, "cachedReadTokens": 0, "thoughtTokens": 0,
                        "totalTokens": 16}})
                    return
        else:
            update("agent_message_chunk", content={"type": "text", "text": "second"})
            reply(message["id"], {"stopReason": "end_turn"})
            return
    update("agent_message_chunk", content={"type": "text", "text": "answer"})
    reply(message["id"], {"stopReason": "end_turn"})


def main():
    if "--version" in sys.argv:
        print("1.5.14")
        return
    while True:
        message = read()
        if message is None:
            return
        method, request_id = message.get("method"), message.get("id")
        if method is None:
            continue
        params = message.get("params") or {}
        if method == "initialize":
            if SCENARIO == "auth":
                fail(request_id, -32000, "Authentication required")
            else:
                reply(request_id, {"protocolVersion": 1,
                                   "agentCapabilities": {"sessionCapabilities": {"resume": {}}},
                                   "agentInfo": {"name": "fake-worker-acp", "version": "1.5.14"}})
        elif method == "session/new":
            reply(request_id, {"sessionId": SESSION, "modes": MODES, "configOptions": []})
        elif method == "session/resume":
            global RESUMED
            RESUMED = True
            reply(request_id, {"modes": MODES, "configOptions": []})
        elif method == "session/set_model":
            reply(request_id, {"modelId": params.get("modelId")})
        elif method == "session/set_mode":
            reply(request_id, {})
        elif method == "session/set_config_option":
            reply(request_id, {"configOptions": []})
        elif method == "session/prompt":
            prompt(message)
        else:
            reply(request_id, {})


if __name__ == "__main__":
    main()
