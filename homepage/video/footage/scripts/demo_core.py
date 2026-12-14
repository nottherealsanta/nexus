#!/usr/bin/env python3
"""A real Nexus Core (real store, bus, HTTP API, SSE, real tool execution) with a *scripted* model.

Run it from nexus-core so its venv is used (capture.sh does this):

    cd nexus-core && NEXUS10_HOME=<scratch home> NEXUS_PORT=47xxx uv run python <this file>

The model never calls a provider. Which scene runs is chosen by the first user message of the
conversation (`[demo:<scene>]` prefix, see scenes.py); children are chosen by the marker in the prompt the
orchestrator script gives them. Tools (read, grep, bash, edit, patch, session, message_session ...) are the
real ones, executed in the workspace the session belongs to.

Pacing: `STREAM_DELAY` seconds between text/thought chunks (NEXUS_DEMO_SPEED scales every delay, default 1).
"""
import asyncio
import os
import secrets
import signal
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from nexus import runtime as runtime_module
from nexus.daemon import _write_info, info_path
from nexus.llmhub.types import Done, PartDone, Reasoning, ReasoningDelta, Text, TextDelta, ToolCall, ToolArgsDelta, ToolCallStarted, Usage
from nexus.paths import home
from nexus.server import build_app, make_runtime
from nexus.store import Store

import scenes

SPEED = float(os.environ.get("NEXUS_DEMO_SPEED", "1"))


async def nap(seconds: float) -> None:
    await asyncio.sleep(seconds * SPEED)


class Scripted:
    """Turns a scene step (see scenes.Step) into the provider event stream."""

    name = "opencode"

    def body(self, req):
        return {"model": req.model, "messages": len(req.messages), "tools": [t.name for t in req.tools]}

    async def stream(self, req):
        step = scenes.pick(req)
        if step.pause_before:
            await nap(step.pause_before)
        if step.think:
            for chunk in scenes.chunks(step.think, step.think_chunk):
                yield ReasoningDelta(chunk)
                await nap(step.think_delay)
            yield PartDone(Reasoning(step.think))
        if step.text:
            full = ""
            for chunk in scenes.chunks(step.text, step.text_chunk):
                full += chunk
                yield TextDelta(chunk)
                await nap(step.text_delay)
            yield PartDone(Text(step.text))
        for i, (name, args) in enumerate(step.calls):
            cid = f"demo_{scenes.actor_of(req)}_{len(req.messages)}_{i}"
            yield ToolCallStarted(cid, name)
            yield ToolArgsDelta(cid, args)
            yield PartDone(ToolCall(cid, name, args))
            await nap(step.call_gap)
        used = step.usage or (4200 + 900 * len(req.messages), 3800 + 900 * len(req.messages), 180, 40)
        yield Usage(*used)
        yield Done("tool_calls" if step.calls else "end_turn")


def fixture_providers(store) -> None:
    """Pretend four providers are connected (no credentials, no network): Claude, OpenAI, Gemini (via GitHub Copilot)
    and a local Ollama. The catalog is a models.dev-shaped fixture; the scripted model answers for every ref."""
    from nexus import server
    from nexus.llmhub import catalog, hub

    def m(name, ctx, out, cin, cout, cread, date, reasoning=True):
        return {"name": name, "tool_call": True, "reasoning": reasoning, "limit": {"context": ctx, "output": out},
                "cost": {"input": cin, "output": cout, "cache_read": cread}, "release_date": date,
                "modalities": {"input": ["text", "image"], "output": ["text"]}}

    data = {
        "anthropic": {"models": {
            "claude-opus-4-5": m("Claude Opus 4.5", 200000, 64000, 5.0, 25.0, 0.5, "2025-11-24"),
            "claude-sonnet-4-5": m("Claude Sonnet 4.5", 200000, 64000, 3.0, 15.0, 0.3, "2025-09-29"),
            "claude-haiku-4-5": m("Claude Haiku 4.5", 200000, 64000, 1.0, 5.0, 0.1, "2025-10-15"),
        }},
        "openai": {"models": {
            "gpt-5.1": m("GPT-5.1", 400000, 128000, 1.25, 10.0, 0.125, "2025-11-13"),
            "gpt-5-mini": m("GPT-5 mini", 400000, 128000, 0.25, 2.0, 0.025, "2025-08-07"),
        }},
        "github-copilot": {"models": {
            "gemini-3-pro-preview": m("Gemini 3 Pro", 1000000, 64000, 2.0, 12.0, 0.2, "2025-11-18"),
            "gemini-2.5-pro": m("Gemini 2.5 Pro", 1000000, 64000, 1.25, 10.0, 0.31, "2025-06-17"),
        }},
        "opencode-go": {"models": {
            "deepseek-v4.1-flash-1214": m("deepseek-v4.1-flash-1214", 256000, 64000, 0.1, 0.4, 0.01, "2026-12-14"),
        }},
    }

    async def load(*args, **kwargs):
        return data, "fixture"

    async def ollama(*args, **kwargs):
        return [catalog.ModelInfo("ollama", n, n, None, None, False, (), None, None, None, d)
                for n, d in (("qwen3-coder:30b", "2025-10-02"), ("llama3.3:70b", "2025-08-12"), ("gpt-oss:20b", "2025-08-05"))]

    live = ["claude", "openai", "copilot", "ollama", "opencode"]
    catalog.load = load
    catalog.discover_ollama = ollama
    hub.connected = lambda: list(live)
    runtime_module.connected = lambda: list(live)
    server.connected = lambda: list(live)
    store.set_preference("model.last", "opencode/deepseek-v4.1-flash-1214")


def main() -> None:
    import uvicorn

    port = int(os.environ.get("NEXUS_PORT", "47810"))
    h = home()
    h.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(h, 0o700)
    provider = Scripted()
    runtime_module.provider_for = lambda ref: (provider, ref.partition("/")[2] or "m")
    store = Store(h / "nexus.db")
    store.set_preference("model.last", "opencode/deepseek-v4.1-flash-1214")
    if os.environ.get("NEXUS_DEMO_PROVIDERS") == "1":
        fixture_providers(store)
    rt = make_runtime(store)
    token = secrets.token_urlsafe(32)
    url = f"http://127.0.0.1:{port}"
    app = build_app(rt, token=token, url=url)
    _write_info({"url": url, "pid": os.getpid(), "token": token, "started": time.time()})
    try:
        uvicorn.run(app, host="127.0.0.1", port=port, log_level="warning", timeout_graceful_shutdown=2)
    finally:
        try:
            info_path().unlink()
        except OSError:
            pass


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    main()
