"""Pluggable judged-metric hook (plan 86: a real-model judge is approved).

`get_judge("none")` returns NullJudge. `get_judge("claude-cli")` uses the existing
Claude Code CLI sign-in (no new secrets) as a real-model judge for resume
continuity. `score_content(item, turn)` and `score_resume(run)` return dicts of
1-5 scores and reasons. The report records whether judged metrics ran.
"""
from __future__ import annotations

import json
import re
import shutil
import subprocess


class NullJudge:
    name = "none (not implemented; user approved a real-model judge later)"

    def score_content(self, item: dict, turn: dict) -> dict | None:
        return None

    def score_resume(self, run: dict) -> dict | None:
        return None

    def describe(self) -> dict:
        return {
            "name": self.name,
            "enabled": False,
            "note": "Content correctness uses key_facts where provided; resume continuity "
            "and subjective quality need a real-model judge (approved, provider call not implemented).",
        }


_RESUME_PROMPT = """You are judging whether a voice assistant resumed a long reply naturally after a side question.

Original reply sentences the user heard: {heard}
Interrupted side question: {question}
Assistant's side answer: {side}
Sentences the assistant resumed with: {resumed}
Remaining original text not yet said when interrupted: {unheard}

Score 1-5 (1 = bad, 5 = excellent) for:
- continues: the resumed text continues the remaining original reply (same topic, characters, plot), from the interruption point
- no_restart: the resumed text does not restart or repeat already-heard sentences
- natural: the side answer is short and the transition ("Anyway, ...") sounds natural
Return ONLY a JSON object: {{"continues": n, "no_restart": n, "natural": n, "reason": "short reason"}}"""


class ClaudeCLIJudge:
    name = "claude-cli (real model judge via existing Claude Code sign-in)"

    def __init__(self, command: str = "claude", timeout: float = 120.0):
        self.command = command
        self.timeout = timeout
        self.cache: dict[str, dict] = {}

    def _ask(self, prompt: str) -> dict | None:
        if prompt in self.cache:
            return self.cache[prompt]
        try:
            proc = subprocess.run(
                [self.command, "-p", "--output-format", "text", prompt],
                capture_output=True, text=True, timeout=self.timeout,
            )
        except Exception:
            return None
        if proc.returncode != 0:
            return None
        out = proc.stdout.strip()
        match = re.search(r"\{.*\}", out, re.S)
        if not match:
            return None
        try:
            data = json.loads(match.group(0))
        except ValueError:
            return None
        self.cache[prompt] = data
        return data

    def score_content(self, item: dict, turn: dict) -> dict | None:
        return None

    def score_resume(self, run: dict) -> dict | None:
        metrics = run.get("interruption_metrics") or {}
        if not metrics.get("resumed_text"):
            return None
        prompt = _RESUME_PROMPT.format(
            heard=" | ".join(metrics.get("heard_sentences") or []) or "(none)",
            question=run.get("input_text") or "",
            side=" | ".join(metrics.get("side_sentences") or []) or "(none)",
            resumed=" | ".join(metrics.get("resumed_sentences") or []) or metrics.get("resumed_text"),
            unheard=" | ".join(metrics.get("unheard_sentences") or []) or "(none)",
        )
        data = self._ask(prompt)
        if data is None:
            return None
        return {"model": "claude-cli", **data}

    def describe(self) -> dict:
        return {
            "name": self.name,
            "enabled": True,
            "note": "Resume continuity scored 1-5 by the existing Claude Code CLI sign-in "
                    "(claude -p); no new secrets.",
        }


def get_judge(name: str = "none"):
    if name in ("none", "", None):
        return NullJudge()
    if name in ("claude", "claude-cli", "claude-cli:real"):
        if shutil.which("claude") is None:
            raise SystemExit("judge 'claude-cli' requested but the claude CLI is not on PATH")
        return ClaudeCLIJudge()
    raise SystemExit(
        f"judge {name!r} is not implemented; use 'none' or 'claude-cli'."
    )
