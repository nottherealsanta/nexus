#!/usr/bin/env python3
"""A real Nexus Core ASGI app (nexus.server.build_app, real store, bus, HTTP API, SSE) whose provider
is scripted, for visual and interaction tests without provider calls. Same trick as
nexus-core/tests/test_server.py (`Scripted`); nexus-core is imported, never edited.

  cd nexus-core && NEXUS10_HOME=<mode-700 dir> NEXUS_PORT=4812 uv run python ../nexus-nsh/e2e/scripted_core.py

It writes <home>/daemon.json like `nexus daemon start`, so both clients discover it the same way.
Prompt text picks the script: "scenario" runs a multi-step review with thoughts, tools, a patch, a
failure, a child and an image; "mermaid" answers with the shared Mermaid scenario; "think" streams
reasoning so the live group and footer can be seen; "tool" asks for a bash call (waits for
approval), "slow" streams text slowly, "fail" reads a missing file, "ask" calls the `ask` tool,
anything else answers with Markdown.
Set NEXUS_USAGE_FIXTURE=1 to serve the shared provider-usage scenario, with resets relative to
startup time, instead of querying real providers. Both GET and refresh use the same fixture.
"""
import asyncio
import json
import os
import secrets
import signal
import sys
import time
from pathlib import Path

from nexus import runtime as runtime_module
from nexus.daemon import _write_info, info_path
from nexus.llmhub.types import Done, PartDone, Reasoning, ReasoningDelta, Text, TextDelta, ToolCall, Usage
from nexus.server import build_app, make_runtime
from nexus.store import Store
from nexus.paths import home

MD = """Here is what I found.

- The loader reads `config.toml` once
- Retries are bounded (3 attempts)

```python
def load(path):
    return tomllib.loads(path.read_text())
```

Let me know if you want the same change in `cli.py`."""

SCENARIO = """## Timeline review

The footer is only part of a **finished** turn: while the model is still working, the live thought
belongs in the activity group and the turn has no footer yet.

```python
def build_rows(messages, turns):
    return group_activities(rows)
```

- [x] thoughts and tools share one group
- [x] failed tools stay visible
- [ ] footer waits for the turn to finish

The child session and image are below; open either to inspect it."""

MERMAID = json.loads(
    (Path(__file__).resolve().parents[2] / "interface/scenarios/mermaid.json").read_text(encoding="utf-8")
)["messages"][1]["parts"][0]["text"]

PATCH = """*** Begin Patch
*** Update File: README.md
@@
-# Nexus demo
+# Nexus demo workspace
*** End Patch"""


def prompt_of(req) -> str:
    for message in reversed(req.messages):
        if message.role == "user":
            return "".join(getattr(part, "text", "") for part in message.parts).lower()
    return ""


def assistant_steps(req) -> int:
    return sum(1 for message in req.messages if message.role == "assistant")


class Scripted:
    name = "scripted"

    def body(self, req):
        return {"model": req.model, "messages": len(req.messages), "tools": [t.name for t in req.tools]}

    async def stream(self, req):
        prompt = prompt_of(req)
        last = req.messages[-1]
        if "scenario" in prompt:
            step = assistant_steps(req)
            if step == 0:
                yield PartDone(Reasoning("Map the timeline renderer before touching the footer."))
                yield PartDone(Reasoning("Check how activity groups collect thoughts and tools."))
                yield PartDone(ToolCall("s_bash", "bash", json.dumps({"command": "rg -n 'footer|Thinking' nexus-nsh/src/ui/timeline.tsx", "timeout": 20})))
                yield PartDone(ToolCall("s_read", "read", json.dumps({"path": "nexus-nsh/src/ui/timeline.tsx"})))
                yield PartDone(ToolCall("s_grep", "grep", json.dumps({"pattern": "thinking", "path": "nexus-nsh/src"})))
                yield Usage(5_200, 3_000, 60, 40)
                yield Done("tool_calls")
                return
            if step == 1:
                yield PartDone(Reasoning("The footer is pushed for the last message even while the turn runs."))
                yield PartDone(Reasoning("Move the live thought into the running group and hide the footer."))
                yield PartDone(ToolCall("s_patch", "patch", json.dumps({"patch": PATCH})))
                yield PartDone(ToolCall("s_fail", "read", json.dumps({"path": "missing-notes.txt"})))
                yield Usage(5_900, 3_400, 140, 30)
                yield Done("tool_calls")
                return
            if step == 2:
                yield PartDone(Reasoning("Show a child session beside the live turn."))
                yield PartDone(ToolCall("s_child", "session", json.dumps({"agent": "scout", "prompt": "List the files touched by the timeline fix and return one line.", "wait": False})))
                yield PartDone(ToolCall("s_image", "read", json.dumps({"path": "clipboard.png"})))
                yield Usage(6_100, 3_500, 90, 20)
                yield Done("tool_calls")
                return
            yield PartDone(Reasoning("Finished the review; write the result."))
            for chunk in SCENARIO.split("\n"):
                yield TextDelta(chunk + "\n")
            yield PartDone(Text(SCENARIO))
            yield Usage(7_200, 4_200, 220, 0)
            yield Done("end_turn")
            return
        if "think" in prompt:
            if assistant_steps(req) == 0:
                yield PartDone(Reasoning("Check the live renderer before the long think."))
                yield PartDone(ToolCall("t_read", "read", json.dumps({"path": "nexus-nsh/src/ui/timeline.tsx"})))
                yield Usage(480, 0, 12, 0)
                yield Done("tool_calls")
                return
            text = ("Reading the timeline renderer. The footer is painted before the live thought; "
                    "move the thought into the activity group and keep the footer for the end. ") * 4
            for _ in range(300):
                yield ReasoningDelta(text)
                await asyncio.sleep(0.25)
            yield PartDone(Reasoning(text))
            yield Usage(900, 0, 30, 12)
            yield Done("end_turn")
            return
        if "fail" in prompt:
            if assistant_steps(req) == 0:
                yield PartDone(Reasoning("Check the missing notes file before changing anything."))
                yield PartDone(ToolCall("f_read", "read", json.dumps({"path": "missing-notes.txt"})))
                yield Done("tool_calls")
            else:
                yield PartDone(Reasoning("The read failed; report it plainly."))
                yield TextDelta("The notes file is missing, so I stopped before changing anything.")
                yield PartDone(Text("The notes file is missing, so I stopped before changing anything."))
                yield Usage(480, 0, 18, 0)
                yield Done("end_turn")
            return
        if "mermaid" in prompt:
            for chunk in MERMAID.split("\n"):
                yield TextDelta(chunk + "\n")
            yield PartDone(Text(MERMAID))
            yield Usage(120, 0, 40, 0)
            yield Done("end_turn")
            return
        if "browse" in prompt:  # the browser tools, against the stand-in browser-use server
            steps = [
                ToolCall("b_exec", "browser_exec", json.dumps({"code": "new_tab('https://example.com')\nprint(page_info())"})),
                ToolCall("b_shot", "browser_screenshot", json.dumps({"full": True})),
            ]
            step = assistant_steps(req)
            if step < len(steps):
                yield PartDone(steps[step])
                yield Done("tool_calls")
            else:
                yield PartDone(Text("The page loaded; the screenshot is above."))
                yield Done("end_turn")
            return
        if "lineedit" in prompt:  # read config.py, then edit it by line range under the version `read` printed
            step = assistant_steps(req)
            if step == 0:
                yield PartDone(ToolCall("le_read", "read", json.dumps({"path": "config.py"})))
                yield Done("tool_calls")
            elif step == 1:
                shown = "".join(getattr(part, "output", "") or "" for part in last.parts)
                version = shown.split("[version ", 1)[1].split("]", 1)[0] if "[version " in shown else "000000"
                lines = [{"start": 2, "end": 3, "text": "DEBUG = False\nTIMEOUT = 30\nRETRIES = 3\n"}, {"start": 1, "end": 0, "text": "# settings\n"}]
                yield PartDone(ToolCall("le_edit", "edit", json.dumps({"path": "config.py", "version": version, "lines": lines})))
                yield Done("tool_calls")
            else:
                yield TextDelta("Updated config.py.")
                yield PartDone(Text("Updated config.py."))
                yield Done("end_turn")
            return
        if last.role == "tool":  # after an ordinary tool result: finish
            yield TextDelta("Done. The command finished; output is above.")
            yield PartDone(Text("Done. The command finished; output is above."))
            yield Usage(120, 0, 14, 0)
            yield Done("end_turn")
            return
        if "tool" in prompt:
            yield PartDone(Reasoning("The user wants a directory listing; I will run ls."))
            yield PartDone(ToolCall("call_1", "bash", json.dumps({"command": "ls -la src/ && echo done", "timeout": 20})))
            yield Done("tool_calls")
        elif "readability" in prompt:
            fixture = json.loads((Path(__file__).resolve().parents[2] / "interface/scenarios/question-readability.json").read_text())
            yield PartDone(ToolCall("call_q", "ask", json.dumps({"questions": fixture["questions"]})))
            yield Done("tool_calls")
        elif "ask" in prompt:
            yield PartDone(ToolCall("call_q", "ask", json.dumps({"questions": [{"id": "db", "question": "Which database should the migration target?", "options": [{"id": "pg", "label": "PostgreSQL"}, {"id": "sq", "label": "SQLite"}], "multiple": False, "allow_free_text": False}]})))
            yield Done("tool_calls")
        elif "slow" in prompt:
            for word in ("Streaming ", "a ", "long ", "reply ", "word ", "by ", "word… ") * 6:
                yield TextDelta(word)
                await asyncio.sleep(0.6)
            yield PartDone(Text("Streaming a long reply word by word…"))
            yield Done("end_turn")
        else:
            yield PartDone(Reasoning("Check the loader module, then summarise."))
            for chunk in MD.split("\n"):
                yield TextDelta(chunk + "\n")
            yield PartDone(Text(MD))
            yield Usage(80, 0, 60, 0)
            yield Done("end_turn")


def main() -> None:
    import uvicorn

    port = int(os.environ.get("NEXUS_PORT", "4812"))
    h = home()
    h.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(h, 0o700)
    provider = Scripted()
    runtime_module.provider_for = lambda ref: (provider, ref.partition("/")[2] or "m")
    agents = h / "agents"
    agents.mkdir(mode=0o700, parents=True, exist_ok=True)
    (agents / "scenario.md").write_text(
        "---\n"
        "description: Multi-step visual scenario with child sessions\n"
        "mode: all\n"
        "control: [session]\n"
        "---\n"
        "You run the visual timeline scenario.\n"
    )
    store = Store(h / "nexus.db")
    store.set_preference("model.last", "scripted/m")
    if os.environ.get("NEXUS_CLAUDE_DIRECT_FIXTURE") == "1":
        from nexus import provider_usage, server
        from nexus.llmhub import catalog

        scenario = json.loads((Path(__file__).resolve().parents[2] / "interface/scenarios/claude-direct.json").read_text())
        server.connected = lambda: [] if os.environ.get("NEXUS_CLAUDE_DIRECT_DISCONNECTED") == "1" else ["claude-direct"]
        server.SIGN_INS = dict(server.SIGN_INS)
        server.SIGN_INS["claude-direct"] = type("FixtureAuth", (), {"methods": tuple(scenario["provider"]["methods"])})
        model = scenario["model"]
        async def fixture_catalog(*args, **kwargs):
            return {"anthropic": {"models": {model["id"]: {"name": "Claude Haiku 4.5", "tool_call": True,
                    "reasoning": True, "limit": {"context": model["context"], "output": model["max_output"]},
                    "modalities": {"input": ["text", "image"], "output": ["text"]}}}}}, "fixture"
        async def direct_usage():
            return {"fetched": time.time(), "providers": [scenario["usage"]]}
        catalog.load = fixture_catalog
        provider_usage.providers_usage = direct_usage
        store.set_preference("model.last", model["ref"])
    if os.environ.get("NEXUS_USAGE_FIXTURE") == "1":
        from nexus import provider_usage

        async def fixture_usage():
            now = time.time()
            scenario = json.loads((Path(__file__).resolve().parents[2] / "interface/scenarios/provider-usage.json").read_text())
            scenario["fetched"] = now
            for provider in scenario["providers"]:
                for window in provider.get("windows", []):
                    if window.get("period_seconds"):
                        window["resets_at"] = now + window["period_seconds"] * 0.6
                credits = provider.get("reset_credits")
                if isinstance(credits, dict):
                    credits["expires_at"] = [now - 1 + float(e) for e in credits.get("expires_at", [])]
            return scenario

        provider_usage.providers_usage = fixture_usage
        store.db.execute("create table if not exists provider_usage_cache (id integer primary key, snapshot text not null)")
        store.db.execute("insert or replace into provider_usage_cache (id, snapshot) values (1, ?)", (json.dumps(asyncio.run(fixture_usage())),))
        store.db.commit()
    rt = make_runtime(store)
    # No real browser: the browser tools run against the test stand-in for browser-use.
    rt.browser.command = (sys.executable, str(Path(__file__).resolve().parents[2] / "nexus-core/tests/fixtures/browser_fixture.py"))
    token = secrets.token_urlsafe(32)
    url = f"http://127.0.0.1:{port}"
    app = build_app(rt, token=token, url=url)
    _write_info({"url": url, "pid": os.getpid(), "token": token, "started": time.time()})
    try:
        uvicorn.run(app, host="127.0.0.1", port=port, log_level="warning", timeout_graceful_shutdown=2)
    finally:
        try:
            if json.loads(info_path().read_text()).get("pid") == os.getpid():
                info_path().unlink()
        except (OSError, ValueError):
            pass


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    main()
