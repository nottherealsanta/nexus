"""Env-gated live delegate check for the Cascade Manager voice prompt.

Sends the real system prompt, tools and configured mlx extra_body to the cascade endpoint for
delegate and non-delegate phrases, three runs each, and prints a pass table.

    cd nexus-core && NEXUS_CASCADE_DELEGATE_CHECK=1 uv run python scripts/cascade_delegate_check.py

Env overrides: NEXUS_CASCADE_URL, NEXUS_CASCADE_MODEL.
"""
from __future__ import annotations

import json
import os
import sys
import time
from typing import Any

import httpx

from nexus.config import CASCADE_EXTRA_BODY_DEFAULT, CASCADE_MODEL_DEFAULT, CASCADE_URL_DEFAULT, ConfigFile
from nexus.manager.live.cascade_brain import is_access_refusal
from nexus.manager.live.cascade_prompt import SYSTEM_PROMPT, TOOLS

DELEGATE_PHRASES = [
    "what projects are running right now?",
    "how many projects do I have running?",
    "what sessions are running right now?",
    "what's running on my computer right now?",
    "what files did I change today?",
    "what's the weather in Bangalore right now?",
    "what's in the news today?",
    "what's the latest NASA news?",
    "when is the next WWDC event?",
    "remind me to call mom at six",
    "check my messages",
    "search the web for the latest release",
    "Uh, can you tell me how many projects do we have online right now, um? And, uh, can you see the sessions that are live?",
    "Can you go check what sessions are running right now?",
]
REFUSAL_HISTORY_CASE = (
    "prior assistant refusal: what projects are running right now?",
    [
        {"role": "user", "content": "how many projects are running?"},
        {"role": "assistant",
         "content": "I don't have access to your computer, projects, or sessions."},
        {"role": "user", "content": "what projects are running right now?"},
    ],
)
NON_DELEGATE_PHRASES = [
    "hello",
    "tell me a joke",
    "what's 2 plus 2?",
]
RUNS = 3


def _settings() -> tuple[str, str, dict[str, Any], str]:
    try:
        manager = ConfigFile().read()["values"].get("manager", {})
    except Exception:  # noqa: BLE001 - the check works with defaults without a readable config
        manager = {}
    url = os.environ.get("NEXUS_CASCADE_URL") or manager.get("cascade_url") or CASCADE_URL_DEFAULT
    model = os.environ.get("NEXUS_CASCADE_MODEL") or manager.get("cascade_model") or CASCADE_MODEL_DEFAULT
    extra = manager.get("cascade_extra_body")
    if not isinstance(extra, dict):
        extra = dict(CASCADE_EXTRA_BODY_DEFAULT)
    effort = str(manager.get("cascade_reasoning_effort") or "")
    return str(url), str(model), dict(extra), effort


def _request_body(model: str, extra: dict[str, Any], effort: str,
                  messages: list[dict[str, str]], tool_choice: str = "auto") -> dict[str, Any]:
    body: dict[str, Any] = {
        "model": model,
        "messages": [{"role": "system", "content": SYSTEM_PROMPT}, *messages],
        "tools": TOOLS,
        "tool_choice": tool_choice,
        "temperature": 1.0,
        "top_p": 0.95,
        "top_k": 20,
        "min_p": 0.0,
        "presence_penalty": 1.5,
        "max_tokens": 400,
        "stream": True,
        "stream_options": {"include_usage": True},
    }
    body.update(extra)
    if effort:
        body["reasoning_effort"] = effort
    return body


def _run(url: str, model: str, extra: dict[str, Any], effort: str,
         messages: list[dict[str, str]], tool_choice: str = "auto") -> tuple[bool, str]:
    try:
        with httpx.Client(timeout=httpx.Timeout(60.0)) as client:
            with client.stream("POST", url.rstrip("/") + "/chat/completions",
                               json=_request_body(model, extra, effort, messages, tool_choice)) as response:
                if response.status_code != 200:
                    response.read()
                    return False, f"HTTP {response.status_code}"
                calls: dict[int, dict[str, str]] = {}
                text: list[str] = []
                for line in response.iter_lines():
                    if not line.startswith("data:"):
                        continue
                    data = line[5:].strip()
                    if not data or data == "[DONE]":
                        if data == "[DONE]":
                            break
                        continue
                    try:
                        obj = json.loads(data)
                    except ValueError:
                        continue
                    for choice in obj.get("choices") or []:
                        delta = choice.get("delta") or {}
                        if delta.get("content"):
                            text.append(str(delta["content"]))
                        for tc in delta.get("tool_calls") or []:
                            idx = int(tc.get("index", 0))
                            cur = calls.setdefault(idx, {"name": "", "arguments": ""})
                            fn = tc.get("function") or {}
                            if fn.get("name"):
                                cur["name"] += str(fn["name"])
                            if fn.get("arguments"):
                                cur["arguments"] += str(fn["arguments"])
                delegated = any(cur["name"] == "delegate" for cur in calls.values())
                detail = "".join(text).strip()
                if delegated:
                    detail = next((cur["arguments"] for cur in calls.values() if cur["name"] == "delegate"), "")
                return delegated, detail.lstrip("{").rstrip("}")[:90]
    except httpx.HTTPError as exc:
        return False, type(exc).__name__


def main() -> int:
    if os.environ.get("NEXUS_CASCADE_DELEGATE_CHECK") != "1":
        print("set NEXUS_CASCADE_DELEGATE_CHECK=1 to run the live delegate check", file=sys.stderr)
        return 2
    url, model, extra, effort = _settings()
    print(f"endpoint={url} model={model} extra_body={json.dumps(extra, sort_keys=True)} reasoning_effort={effort!r}")
    rows: list[tuple[str, str, int, int, list[str]]] = []
    started = time.monotonic()
    delegate_cases = [(phrase, [{"role": "user", "content": phrase}]) for phrase in DELEGATE_PHRASES]
    delegate_cases.append((REFUSAL_HISTORY_CASE[0], REFUSAL_HISTORY_CASE[1]))
    required_full = set(DELEGATE_PHRASES[-2:]) | {REFUSAL_HISTORY_CASE[0]}
    cases = (
        ("delegate", delegate_cases),
        ("no-delegate", [(phrase, [{"role": "user", "content": phrase}]) for phrase in NON_DELEGATE_PHRASES]),
    )
    for expected, case_list in cases:
        for phrase, messages in case_list:
            passed = 0
            details: list[str] = []
            for _ in range(RUNS):
                delegated, detail = _run(url, model, extra, effort, messages)
                if (expected == "delegate" and phrase == REFUSAL_HISTORY_CASE[0]
                        and not delegated and is_access_refusal(detail)):
                    delegated, detail = _run(url, model, extra, effort, messages, tool_choice="required")
                    detail = "required-retry: " + detail
                ok = delegated if expected == "delegate" else not delegated
                passed += int(ok)
                details.append(("call" if delegated else "text") + ": " + (detail or "empty"))
            rows.append((expected, phrase, passed, RUNS, details))
    print(f"\n{'expected':<12} {'pass':>6}  {'phrase':<64} sample")
    for expected, phrase, passed, runs, details in rows:
        print(f"{expected:<12} {passed}/{runs:<4} {phrase:<64} {details[0][:70]}")
    d_pass = sum(passed for expected, _, passed, _, _ in rows if expected == "delegate")
    d_total = sum(runs for expected, _, _, runs, _ in rows if expected == "delegate")
    n_pass = sum(passed for expected, _, passed, _, _ in rows if expected == "no-delegate")
    n_total = sum(runs for expected, _, _, runs, _ in rows if expected == "no-delegate")
    new_ok = all(passed == runs for expected, phrase, passed, runs, _ in rows
                 if expected == "delegate" and phrase in required_full)
    ok = d_pass >= 35 and n_pass >= 8 and new_ok
    print(f"\ndelegate {d_pass}/{d_total} (need >=35), non-delegate {n_pass}/{n_total} (need >=8), "
          f"new cases full={new_ok}, {time.monotonic() - started:.1f}s: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
