"""Pluggable judged-metric hook (plan 86: a real-model judge is approved).

Nothing here calls a provider. `get_judge("none")` returns NullJudge; a real
judge (provider call) can be plugged in later by providing an object with
`score_content(item, turn)` and `score_resume(run)` returning dicts of 1-5
scores and reasons. The report records whether judged metrics ran.
"""
from __future__ import annotations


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


def get_judge(name: str = "none"):
    if name in ("none", "", None):
        return NullJudge()
    raise SystemExit(
        f"judge {name!r} is not implemented yet; only 'none' is available. "
        "The pluggable hook lives in evals/judge.py (score_content/score_resume)."
    )
