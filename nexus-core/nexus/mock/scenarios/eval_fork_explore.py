"""Outcomes-trial mock case: the main session forks an exploration and uses its short report."""

from ..dsl import Scenario, call, calls, say

SCENARIO = Scenario(
    "eval_fork_explore",
    "Forks an exploration that dumps a long log and reports back briefly",
    {
        "main": [
            calls(
                call(
                    "fork",
                    prompt="Inspect the log dump (seq 1 4000) and report the row count in one sentence.",
                    title="Explore log dump",
                    wait=True,
                ),
                text="Forking an exploration so the log stays out of my context.",
            ),
            say("Fork exploration complete. EVAL_OUTCOME_OK: fork-explore"),
        ],
        "fork": [
            calls(call("bash", command="seq 1 4000"), text="Dumping the log rows."),
            calls(call("read", path="README.md"), text="Checking what the fixture is."),
            say("Fork report: the log dump has rows 1 through 4000."),
        ],
    },
    prompt="Fork an exploration of the log dump and summarize what you found.",
)
