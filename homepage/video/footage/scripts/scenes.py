"""Scripted scenes for the demo Core: what the fake model does, step by step.

The main scene is chosen per Core by NEXUS_DEMO_SCENE (sync, subagents, code). Sub agents are recognised by a key
phrase in their first prompt (CHILD_KEYS), so the visible prompts stay natural.

Each request to the model is "step N" of its actor, N = how many assistant messages the conversation already has
(so a turn that continues after tool results, or after a child reported back, simply moves on). A step is a `Step`:
thought, text, and tool calls (real tools: they run in the session's workspace). To add a scene: add a key phrase in
`CHILD_KEYS` (children), a `<actor>_step(req, n)` function, and a workspace in `WORKSPACES`. Steps may look at the conversation
(`last_results`, `user_texts`) to branch, e.g. to react to a steer.
"""
from __future__ import annotations

import json
import os
import re
from dataclasses import dataclass, field

from nexus.llmhub.types import Text, ToolCall, ToolResult


@dataclass
class Step:
    think: str = ""
    text: str = ""
    calls: list[tuple[str, str]] = field(default_factory=list)  # (tool name, JSON arguments)
    pause_before: float = 0.0  # seconds of nothing before the step starts streaming
    think_chunk: int = 5
    think_delay: float = 0.03
    text_chunk: int = 4
    text_delay: float = 0.035
    call_gap: float = 0.15
    usage: tuple[int, int, int, int] | None = None


def tool(name: str, /, **args) -> tuple[str, str]:
    return name, json.dumps(args)


def chunks(text: str, n: int):
    for i in range(0, len(text), n):
        yield text[i : i + n]


def user_texts(req) -> list[str]:
    return ["".join(p.text for p in m.parts if isinstance(p, Text)) for m in req.messages if m.role == "user"]


def assistant_steps(req) -> int:
    return sum(1 for m in req.messages if m.role == "assistant")


def last_results(req) -> list[str]:
    out = []
    for m in req.messages[-1:]:
        for p in m.parts:
            if isinstance(p, ToolResult):
                out.append(p.output)
    return out


def all_results(req) -> list[tuple[str, str]]:
    names = {p.id: p.name for m in req.messages if m.role == "assistant" for p in m.parts if isinstance(p, ToolCall)}
    return [(names.get(p.call_id, "?"), p.output) for m in req.messages for p in m.parts if isinstance(p, ToolResult)]


def actor_of(req) -> str:
    first = (user_texts(req) or [""])[0]
    if any(t.startswith("[Nexus fork]") for t in user_texts(req)):
        return "forkchild"
    for actor, key in CHILD_KEYS.items():
        if key in first:
            return actor
    return os.environ.get("NEXUS_DEMO_SCENE", "sync")


# a child is recognised by a phrase in its first user message
CHILD_KEYS = {"scout": "Read-only. Find how requests", "api": "per-client token bucket", "docs": "Document the rate limits"}


def pick(req) -> Step:
    actor = actor_of(req)
    return ACTORS[actor](req, assistant_steps(req))


# ---------------------------------------------------------------- scene 2: sync

RETRY_PATCH = """*** Begin Patch
*** Update File: retry.py
@@
-def retry(fn, attempts=3, delay=0.5):
-    for i in range(attempts):
-        try:
-            return fn()
-        except Exception:
-            time.sleep(delay)
-    return None
+def retry(fn, attempts=3, delay=0.5):
+    for i in range(attempts):
+        try:
+            return fn()
+        except Exception:
+            if i == attempts - 1:
+                raise
+            time.sleep(delay * 2**i)
*** End Patch"""

SYNC_SUMMARY = """Fixed `retry()` in `retry.py`:

- the last failure is **re-raised** instead of silently returning `None`
- the delay now doubles on every attempt (0.5s, 1s, 2s)

All 3 tests pass. The flaky test was hiding a swallowed exception."""


def sync_step(req, n: int) -> Step:
    if len([t for t in user_texts(req)]) > 1:  # a follow-up typed in a client
        return Step(
            think="A jitter test needs a seeded random source so it stays deterministic.",
            text="Sure. I'll add a jitter option with a seeded random source and a test for it, "
                 "so the backoff stays reproducible.",
            pause_before=0.4,
        )
    if n == 0:
        return Step(
            think="The user wants the flaky retry test fixed. Read the helper first, then run the tests to see how it fails.",
            calls=[tool("read", path="retry.py"),
                   tool("bash", command="python3 -m unittest -q 2>&1 | tail -n 12", timeout=30)],
            pause_before=0.6,
        )
    if n == 1:
        return Step(
            think="Two bugs: the final exception is swallowed (returns None) and the delay is constant. Patch both.",
            text="Found it. The last failure is swallowed, and the delay never grows. Fixing both.",
            calls=[tool("patch", patch=RETRY_PATCH)],
        )
    if n == 2:
        return Step(
            think="Run the whole suite again to confirm.",
            calls=[tool("bash", command="python3 -m unittest -v 2>&1 | tail -n 12", timeout=30)],
            pause_before=0.3,
        )
    return Step(text=SYNC_SUMMARY, text_chunk=3, text_delay=0.045, pause_before=0.3)


# ---------------------------------------------------------------- scene 4: sub agents

SCOUT_PROMPT = ("Read-only. Find how requests reach the API in this repo and where rate limiting "
                "would hook in. Reply with the files, the functions and one recommendation, in five lines.")
API_PROMPT = ("Replace the fixed-window limiter in limiter.py with a per-client token bucket "
              "(capacity 100, refill 10/s) and keep `allow(client, now=None)` as the interface. Run the tests.")
DOCS_PROMPT = ("Document the rate limits in docs/api.md under '## Rate limits': the limit, "
               "the 429 response and the Retry-After header.")

DOCS_PATCH = """*** Begin Patch
*** Update File: docs/api.md
@@
 ## Rate limits
 
-Not documented yet.
+Each client may send **100 requests per window**. Past that the API answers `429 Too Many Requests`
+with a `Retry-After` header (seconds until the next request is allowed).
*** End Patch"""

TOKEN_BUCKET = '''"""Per-client token bucket limiter."""
import time

CAPACITY = 100
REFILL_PER_SECOND = 10
buckets = {}


def allow(client, now=None):
    now = time.time() if now is None else now
    tokens, stamp = buckets.get(client, (CAPACITY, now))
    tokens = min(CAPACITY, tokens + (now - stamp) * REFILL_PER_SECOND)
    if tokens < 1:
        buckets[client] = (tokens, now)
        return False
    buckets[client] = (tokens - 1, now)
    return True
'''


def session_ids(req) -> dict[str, str]:
    """Child ids by marker, read from the `session` tool results the orchestrator has seen."""
    ids: dict[str, str] = {}
    calls = {p.id: p for m in req.messages if m.role == "assistant" for p in m.parts if isinstance(p, ToolCall)}
    for m in req.messages:
        for p in m.parts:
            if isinstance(p, ToolResult) and p.call_id in calls and calls[p.call_id].name == "session":
                found = re.search(r"\b(ses_[A-Za-z0-9]+|[0-9a-f]{8,}(?:-[0-9a-f]{4,})*)\b", p.output)
                args = calls[p.call_id].arguments
                marker = next((a for a, k in CHILD_KEYS.items() if k in args), None)
                if found and marker:
                    ids[marker] = found.group(1)
    return ids


def subagents_step(req, n: int) -> Step:
    ids = session_ids(req)
    if n == 0:
        return Step(
            think="Unfamiliar code and a change in two places. Scout first, then split the work between two builders.",
            text="Plan: a scout maps the request path, then two builders work in parallel.",
            calls=[tool("session", agent="scout", prompt=SCOUT_PROMPT, title="Scout: request path", wait=False)],
            pause_before=0.5,
        )
    if n == 1:
        return Step(text="Scout is reading the code. I'll wait for its brief.", pause_before=0.2)
    if n == 2:
        return Step(
            think="The brief names limiter.py and docs/api.md as the only edit points. Two independent builders.",
            text="Brief received: limiter.py and docs/api.md. Starting two builders.",
            calls=[
                tool("session", agent="build", prompt=API_PROMPT, title="Build: token bucket", wait=False),
                tool("session", agent="build", prompt=DOCS_PROMPT, title="Build: API docs", wait=False),
            ],
            pause_before=0.4,
        )
    if n == 3:
        api = ids.get("api")
        calls = [tool("message_session", session=api,
                      message="Change of plan: also export `reset(client)` so tests can clear one bucket.")] if api else []
        return Step(think="The token bucket needs a test hook. Tell the builder before it finishes.",
                    text="Change of plan for the limiter builder: it needs a `reset` hook.", calls=calls, pause_before=0.5)
    if n == 4:
        return Step(text="Both builders are working. I'll review when they report.", pause_before=0.2)
    scout = ids.get("scout")
    if n == 5:
        return Step(text="One builder is done. Waiting for the other.", pause_before=0.2)
    if n == 6 and scout:
        return Step(
            text="Both done. One follow-up for the scout, which already knows the code.",
            calls=[tool("message_session", session=scout, message="Which other endpoints skip the limiter? List them.")],
            pause_before=0.3,
        )
    return Step(text="Rate limiting is in: token bucket in `limiter.py` with a `reset` hook, documented in `docs/api.md`.",
                pause_before=0.3)


def scout_step(req, n: int) -> Step:
    if len(user_texts(req)) > 1:
        return Step(text="Only `GET /health` and `GET /metrics` bypass `check()` in api.py.", pause_before=0.5)
    if n == 0:
        return Step(think="Find the request handlers first.",
                    calls=[tool("grep", pattern="def ", path="."), tool("read", path="api.py")], pause_before=1.0)
    if n == 1:
        return Step(think="The limiter lives in limiter.py. Check how it is used.",
                    calls=[tool("read", path="limiter.py"), tool("grep", pattern="allow\\(", path=".")], pause_before=1.2)
    return Step(
        text="api.py `handle()` calls `limiter.allow(client)` before routing. limiter.py keeps a fixed window per "
             "client in a module dict. Docs: docs/api.md has an empty 'Rate limits' section. "
             "Recommend: swap the algorithm inside `allow()`, keep its signature, document it.",
        text_chunk=3, pause_before=1.0,
    )


def api_step(req, n: int) -> Step:
    steered = any("Change of plan" in t for t in user_texts(req)[1:]) or any(
        "Change of plan" in o for _, o in all_results(req))
    if n == 0:
        return Step(think="Read the current limiter and its test.",
                    calls=[tool("read", path="limiter.py"), tool("read", path="test_limiter.py")], pause_before=1.4)
    if n == 1:
        return Step(think="Write the token bucket.", text="Replacing the fixed window with a token bucket.",
                    calls=[tool("write", path="limiter.py", content=TOKEN_BUCKET)], pause_before=2.2)
    if n == 2:
        return Step(think="Run the limiter tests.",
                    calls=[tool("bash", command="python3 -m unittest -q test_limiter 2>&1 | tail -n 8", timeout=30)],
                    pause_before=2.0)
    if steered and not any("reset" in c for c in re.findall(r"def reset", TOKEN_BUCKET)) and n == 3:
        return Step(
            text="Got the change of plan: adding `reset(client)`.",
            calls=[tool("edit", path="limiter.py", old_string="buckets = {}\n",
                        new_string="buckets = {}\n\n\ndef reset(client):\n    buckets.pop(client, None)\n")],
            pause_before=1.0)
    return Step(text="Token bucket in limiter.py, `allow()` unchanged, `reset(client)` added. Tests pass.",
                pause_before=1.2)


def docs_step(req, n: int) -> Step:
    if n == 0:
        return Step(think="Look at the docs file.", calls=[tool("read", path="docs/api.md")], pause_before=1.2)
    if n == 1:
        return Step(think="Fill the empty Rate limits section.", text="Writing the Rate limits section.",
                    calls=[tool("patch", patch=DOCS_PATCH)], pause_before=2.6)
    return Step(text="docs/api.md now documents the limit, the 429 response and Retry-After.", pause_before=1.5)


CODE_CELL = """import asyncio
r = await asyncio.gather(bash(command='ls'), read(path='limiter.py'), bash(command='python3 -m unittest'))
print(len(r), 'tool calls in one cell')
print(r[0])
print(r[2])"""


def code_step(req, n: int) -> Step:
    if n == 0:
        return Step(think="Three independent reads: batch them in one code cell instead of three round trips.",
                    text="Batching the inspection in one cell.", calls=[tool("code", code=CODE_CELL)], pause_before=0.5)
    return Step(text="One cell, three tool calls at once: the file list, the limiter source and the test run all came back in a single step, and the tests pass.", pause_before=0.3)


FORK_ARGS = [
    ("Option A: cache", "Explore option A for the slow /items endpoint: an in-memory TTL cache in api.py. Read only; report in four lines."),
    ("Option B: index", "Explore option B for the slow /items endpoint: a database index on the filter column. Read only; report in four lines."),
    ("Option C: paginate", "Explore option C for the slow /items endpoint: cursor pagination with a default page size. Read only; report in four lines."),
]
FORK_FINDINGS = {
    "option a": "Cache: 1 file to change, hit rate ~80% on repeated filters. Risk: stale reads for up to the TTL.",
    "option b": "Index: no code change, one migration. p95 drops about 6x, but writes get ~8% slower.",
    "option c": "Paginate: touches api.py and every client. Fixes memory, not latency, on its own.",
}


def forkchild_step(req, n: int) -> Step:
    marker = next(i for i, m in enumerate(req.messages) if m.role == "user" and any(
        isinstance(p, Text) and p.text.startswith("[Nexus fork]") for p in m.parts))
    k = sum(1 for m in req.messages[marker:] if m.role == "assistant")
    task = user_texts(req)[-1].lower()
    which = next((v for key, v in FORK_FINDINGS.items() if key in task), "No finding.")
    cached = 52_000 + 400 * k
    lag = 1.0 if "option a" in task else 2.4 if "option b" in task else 4.0  # reports arrive one by one
    if k == 0:
        return Step(think="Look at the code this option would touch.", calls=[tool("grep", pattern="def ", path=".")],
                    pause_before=1.2 * lag, usage=(cached + 1_800, cached, 120, 30))
    return Step(text=which, text_chunk=3, pause_before=1.4 * lag, usage=(cached + 2_400, cached + 1_800, 160, 0))


def fork_step(req, n: int) -> Step:
    reports = sum(1 for t in user_texts(req)[1:])
    if n == 0:
        return Step(think="Slow endpoint, three plausible fixes. Read the handler first.",
                    calls=[tool("read", path="api.py"), tool("read", path="limiter.py")], pause_before=0.6,
                    usage=(48_200, 0, 260, 90))
    if n == 1:
        return Step(think="I cannot tell which fix wins without trying each. Fork from here: every fork shares this prefix.",
                    text="Three candidates. Forking the session once per option, so each explores with the full context.",
                    calls=[tool("fork", prompt=p, title=t, wait=False) for t, p in FORK_ARGS], pause_before=0.5,
                    usage=(49_100, 48_000, 310, 120))
    if n == 2:
        return Step(text="Forks are running. I'll compare when they report.", pause_before=0.3, usage=(50_300, 49_000, 80, 0))
    if n in (3, 4):
        return Step(text=f"Report {n - 2} of 3 is in.", pause_before=0.3, usage=(52_000 + 600 * n, 50_800, 60, 0))
    return Step(text="Verdict: **index first** (no code change, ~6x on p95), then a short TTL cache for the hottest filter. "
                     "Skip pagination for now.", text_chunk=3, pause_before=0.5, usage=(56_400, 53_400, 240, 0))


def mcp_step(req, n: int) -> Step:
    if n == 0:
        return Step(think="The shop-db MCP server is connected. Search its tools for pending orders.",
                    calls=[tool("mcp_tool_search", query="orders pending status")], pause_before=0.6)
    if n == 1:
        return Step(text="Found it: `orders_by_status`. Calling it.",
                    calls=[tool("mcp_call", tool="shop-db/orders_by_status", arguments={"status": "pending"})], pause_before=0.4)
    if n == 2:
        return Step(think="Two pending. Look up the bigger one.",
                    calls=[tool("mcp_call", tool="shop-db/orders_lookup", arguments={"order_id": "A-1044"})], pause_before=0.5)
    return Step(text="Two orders are pending: **A-1043** (Jon Ito, $54.00) and **A-1044** (Lena Voss, $310.99: monitor arm, webcam).",
                text_chunk=3, pause_before=0.4)


SKILL_MD = """---
name: release-notes
description: Write release notes for a change in the team's format (headline, bullets, upgrade note).
---
# Release notes

Write `RELEASE_NOTES.md` with exactly this shape:

1. A one-line headline in the imperative ("Retry now backs off").
2. Up to three user-facing bullets, no internal jargon.
3. An `Upgrade:` line, or `Upgrade: none`.
"""

NOTES = """# Retry now backs off

- Failed calls wait longer between attempts (0.5s, 1s, 2s).
- The last error is raised instead of being swallowed.
- No more silent `None` results.

Upgrade: none
"""


def skills_step(req, n: int) -> Step:
    texts = user_texts(req)
    if len(texts) == 1:  # the warm-up turn, played before recording
        return Step(text="`retry()` in retry.py is fixed: it re-raises the last error and backs off.", pause_before=0.2)
    steps_since = 0
    for m in reversed(req.messages):
        if m.role == "user":
            break
        if m.role == "assistant":
            steps_since += 1
    if steps_since == 0:
        return Step(think="The release-notes skill just appeared in this project. Load it before writing.",
                    text="A `release-notes` skill exists now. Loading it.",
                    calls=[tool("skill", name="release-notes")], pause_before=0.8)
    if steps_since == 1:
        return Step(think="Follow the skill's three-part shape.", text="Writing RELEASE_NOTES.md in the skill's format.",
                    calls=[tool("write", path="RELEASE_NOTES.md", content=NOTES)], pause_before=0.8)
    return Step(text="Done: `RELEASE_NOTES.md` follows the skill: headline, three bullets, `Upgrade: none`.",
                text_chunk=3, pause_before=0.5)


def providers_step(req, n: int) -> Step:
    if len(user_texts(req)) > 1:
        return Step(text=f"Now answering on **{req.model}**. Same session, same context, different model: "
                         "nothing was lost in the switch.", pause_before=0.4)
    if n == 0:
        return Step(think="Read the helper before describing it.", calls=[tool("read", path="retry.py")], pause_before=0.5)
    return Step(text="`retry()` calls a function up to `attempts` times and sleeps `delay` seconds between tries. "
                     "It swallows the last error, which is the bug.", pause_before=0.3)


ACTORS = {
    "skills": skills_step,
    "mcp": mcp_step,
    "fork": fork_step,
    "forkchild": forkchild_step,
    "providers": providers_step,
    "code": code_step,
    "sync": sync_step,
    "subagents": subagents_step,
    "scout": scout_step,
    "api": api_step,
    "docs": docs_step,
}

# ---------------------------------------------------------------- workspaces (seeded before the clip)

WORKSPACES: dict[str, dict[str, str]] = {
    "skills": {},
    "mcp": {},
    "fork": {},
    "providers": {},
    "code": {},
    "sync": {
        "retry.py": '''import time


def retry(fn, attempts=3, delay=0.5):
    for i in range(attempts):
        try:
            return fn()
        except Exception:
            time.sleep(delay)
    return None
''',
        "test_retry.py": '''import unittest
from unittest import mock

import retry


class RetryTest(unittest.TestCase):
    def test_returns_first_success(self):
        self.assertEqual(retry.retry(lambda: 7), 7)

    def test_raises_after_last_attempt(self):
        def boom():
            raise ValueError("down")

        with mock.patch("time.sleep"):
            with self.assertRaises(ValueError):
                retry.retry(boom, attempts=3)

    def test_backoff_doubles(self):
        def boom():
            raise ValueError("down")

        with mock.patch("time.sleep") as sleep:
            with self.assertRaises(ValueError):
                retry.retry(boom, attempts=3, delay=1)
        self.assertEqual([c.args[0] for c in sleep.call_args_list], [1, 2])


if __name__ == "__main__":
    unittest.main()
''',
        "README.md": "# retry-kit\n\nSmall helpers for flaky network calls.\n",
    },
    "subagents": {
        "api.py": '''import limiter


def check(client):
    return limiter.allow(client)


def handle(client, path):
    if path not in ("/health", "/metrics") and not check(client):
        return 429, "Too Many Requests"
    return 200, "ok"
''',
        "limiter.py": '''"""Fixed-window limiter."""
import time

WINDOW = 60
LIMIT = 100
hits = {}


def allow(client, now=None):
    now = time.time() if now is None else now
    start, count = hits.get(client, (now, 0))
    if now - start >= WINDOW:
        start, count = now, 0
    hits[client] = (start, count + 1)
    return count < LIMIT
''',
        "test_limiter.py": '''import unittest

import limiter


class LimiterTest(unittest.TestCase):
    def test_allows_under_limit(self):
        self.assertTrue(limiter.allow("a", now=1000.0))

    def test_blocks_burst(self):
        results = [limiter.allow("b", now=2000.0) for _ in range(150)]
        self.assertFalse(results[-1])


if __name__ == "__main__":
    unittest.main()
''',
        "docs/api.md": "# API\n\n## Endpoints\n\n- `GET /health`\n- `GET /metrics`\n- `GET /items`\n\n## Rate limits\n\nNot documented yet.\n",
        "README.md": "# shop-api\n\nA small HTTP API.\n",
    },
}

WORKSPACE_FROM = {"skills": "sync", "mcp": "subagents", "fork": "subagents", "providers": "sync"}
PROJECTS = {"skills": "retry-kit", "mcp": "shop-api", "fork": "shop-api", "sync": "retry-kit", "providers": "retry-kit"}
PROMPTS = {
    "skills": "Summarise what changed in retry.py.",
    "mcp": "Which orders are still pending? Use the shop database.",
    "fork": "The /items endpoint is slow. Not sure whether to cache, index or paginate: explore the options and pick one.",
    "providers": "What does the retry helper do?",
    "code": "Check the limiter: list the files, read it and run the tests.",
    "sync": "The retry test is flaky. Can you find out why and fix it?",
    "subagents": "Add rate limiting to the API and document it.",
}
TITLES = {"skills": "Release notes with a new skill", "mcp": "Pending orders via MCP", "fork": "Speed up /items", "providers": "Switch models mid-session", "code": "Batch inspection in one cell", "sync": "Fix the flaky retry", "subagents": "Add API rate limiting"}
AGENTS = {"skills": "build", "mcp": "build", "fork": "build", "providers": "build", "code": "build", "sync": "build", "subagents": "orchestrate"}


# ---------------------------------------------------------------- scene 9 montage: one short scene per feature

def _first_user(req) -> str:
    return (user_texts(req) or [""])[0]


def m_ask_step(req, n: int) -> Step:
    if n == 0:
        q = [{"id": "store", "question": "Which cache should the /items endpoint use?",
              "options": [{"id": "ttl", "label": "In-memory TTL cache", "preview": "No new dependency; 30 s expiry, per process."},
                          {"id": "redis", "label": "Redis", "preview": "Shared between workers; needs a server."},
                          {"id": "none", "label": "Paginate instead", "preview": "No cache; smaller responses."}]}]
        return Step(think="Two reasonable designs. The trade-off is the user's call.",
                    text="Before I touch api.py I need one decision.", calls=[tool("ask", questions=q)], pause_before=0.5)
    return Step(text="Going with the **in-memory TTL cache**: no new dependency, 30 s expiry. Adding it to `api.py` now.",
                pause_before=0.4)


AUTOMATION_FILE = """---
description: Run the tests every weekday morning and report failures
cron: "0 9 * * 1-5"
agent: build
notify: failures
---
Run the unit tests. If any fail, find the cause and tell me in one short message.
"""


def m_automation_step(req, n: int) -> Step:
    if n == 0:
        return Step(think="A recurring check is an automation. Creating one always needs the user's approval.",
                    text="I'll set up a weekday 9:00 test run.",
                    calls=[tool("automation", action="create", name="morning-tests", content=AUTOMATION_FILE)], pause_before=0.5)
    return Step(text="Created `morning-tests`: it runs the tests at 9:00 on weekdays and tells you only when something fails.",
                pause_before=0.4)


def m_worktree_step(req, n: int) -> Step:
    res = all_results(req)
    if n == 0:
        return Step(think="Work on the fix in its own worktree so the main checkout stays clean.",
                    text="Looking at the repository first.", calls=[tool("worktree", action="list")], pause_before=0.5)
    if n == 1:
        return Step(text="Creating a worktree for the fix.",
                    calls=[tool("worktree", action="create", branch="fix/retry-backoff")])
    if n == 2:
        m = re.search(r"(/[^\s\"',]*fix-retry-backoff)", res[-1][1]) if res else None
        return Step(text="Moving this session into it.",
                    calls=[tool("change_session_directory", directory=m.group(1) if m else ".")])
    return Step(text="Now working in the `fix/retry-backoff` worktree; the main checkout is untouched.", pause_before=0.3)


MERMAID_TEXT = """Here is how a request flows through the API:

```mermaid
flowchart LR
    C[Client] --> A[api.py handle]
    A --> L{limiter.allow}
    L -- yes --> H[Handler]
    L -- no --> R[429 + Retry-After]
    H --> C
    R --> C
```

The limiter runs before every handler, so a rejected request never reaches your code."""


def m_mermaid_step(req, n: int) -> Step:
    return Step(think="A diagram says it faster than a paragraph.", text=MERMAID_TEXT, text_chunk=24, text_delay=0.03, pause_before=0.4)


def m_plain_step(req, n: int) -> Step:
    """manager / inspector / terminal: one small real turn so the session has a timeline behind the UI."""
    if n == 0:
        return Step(think="Read the helper before describing it.", calls=[tool("read", path="retry.py")], pause_before=0.4)
    return Step(text="`retry()` calls a function up to `attempts` times and sleeps `delay` seconds between tries. "
                     "It swallows the last error, which is the bug.", pause_before=0.3)


ACTORS.update({"m_ask": m_ask_step, "m_automation": m_automation_step, "m_worktree": m_worktree_step,
               "m_mermaid": m_mermaid_step, "m_manager": m_plain_step, "m_inspector": m_plain_step,
               "m_terminal": m_plain_step})
_M = {"m_ask": ("sync", "retry-kit", "Add a cache to /items", "Add a cache to the /items endpoint."),
      "m_automation": ("sync", "retry-kit", "Run the tests every morning", "Run the tests every weekday morning and tell me if they fail."),
      "m_worktree": ("sync", "retry-kit", "Fix the retry backoff", "Fix the retry backoff in its own worktree."),
      "m_mermaid": ("subagents", "shop-api", "How requests flow", "Draw how a request flows through the API."),
      "m_manager": ("sync", "retry-kit", "What does retry do?", "What does the retry helper do?"),
      "m_inspector": ("sync", "retry-kit", "What does retry do?", "What does the retry helper do?"),
      "m_terminal": ("sync", "retry-kit", "What does retry do?", "What does the retry helper do?")}
for _k, (_from, _proj, _title, _prompt) in _M.items():
    WORKSPACES[_k] = {}
    WORKSPACE_FROM[_k] = _from
    PROJECTS[_k] = _proj
    PROMPTS[_k] = _prompt
    TITLES[_k] = _title
    AGENTS[_k] = "build"
ACTORS["m_manager"] = m_ask_step
PROMPTS["m_manager"] = "Add a cache to the /items endpoint."
TITLES["m_manager"] = "Add a cache to /items"
ACTORS["m_code"] = code_step
WORKSPACES["m_code"] = {}
WORKSPACE_FROM["m_code"] = "subagents"
PROJECTS["m_code"] = "shop-api"
PROMPTS["m_code"] = PROMPTS["code"]
TITLES["m_code"] = TITLES["code"]
AGENTS["m_code"] = "build"

# scene 6 lives in scenes_browser.py (imported last: it needs Step/tool from this module)
import scenes_browser  # noqa: E402

_BROWSER_SCENES = ("browser", "browser_comment", "browser_comment_tui", "browser_page")
ACTORS.update({k: scenes_browser.browser_step for k in _BROWSER_SCENES})
for _k in _BROWSER_SCENES:
    WORKSPACES[_k] = scenes_browser.BROWSER_FILES
    PROJECTS[_k] = "acme-pricing"
    PROMPTS[_k] = "Open the pricing page on localhost, try the yearly toggle and show me how it looks."
    TITLES[_k] = "Check the pricing page"
    AGENTS[_k] = "build"


# firecrawl: the real local Firecrawl scrapes a public page, the scripted model summarises what the tool returned
def firecrawl_step(req, n: int) -> Step:
    if n == 0:
        return Step(think="This is a web page, not a file in the repo: read it with Firecrawl.",
                    text="Reading the page with Firecrawl.",
                    calls=[tool("firecrawl", action="scrape", url="https://example.com")], pause_before=0.8)
    res = " ".join(last_results(req))
    ok = "Example Domain" in res
    return Step(text=("Scraped as Markdown: the page is titled \"Example Domain\" and says it is for use in documentation "
                      "examples, with one link to more information." if ok else "The scrape did not return the page; see the tool result."),
                pause_before=0.6)


ACTORS["firecrawl"] = firecrawl_step
WORKSPACES["firecrawl"] = {}
WORKSPACE_FROM["firecrawl"] = "subagents"
PROJECTS["firecrawl"] = "shop-api"
PROMPTS["firecrawl"] = "Read https://example.com and tell me what it says."
TITLES["firecrawl"] = "Read a web page"
AGENTS["firecrawl"] = "build"


# skills: the Core only declares the `skill` tool when the session starts with at least one skill, so seed one
# (the release-notes skill is then added mid-session and loaded by name)
WORKSPACES["skills"] = {**WORKSPACES["sync"], ".agents/skills/code-review/SKILL.md": """---
name: code-review
description: Review a diff for bugs, missing tests and unclear names before it ships.
---
# Code review

Read the diff, list problems by severity, and say what test would catch each.
""", "team-skills/release-notes/SKILL.md": SKILL_MD}


# every project shows as shop-api (the phone header shows the project name; the footer shows ~/code/shop-api)
for _k in list(PROJECTS):
    PROJECTS[_k] = "shop-api"
PROJECTS.setdefault("firecrawl", "shop-api")
