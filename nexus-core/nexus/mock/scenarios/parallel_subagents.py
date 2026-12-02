"""Parallel sub agents adapted from old Nexus parallel_subagents."""

from ..checks import no_unexpected_errors, tool_called
from ..dsl import Scenario, call, calls, say, verdict

SCENARIO = Scenario(
    "parallel_subagents",
    "Launches two sub agents in parallel",
    {
        "main": [
            calls(
                call("session", agent="scout", prompt="Read the project README and report its purpose."),
                call("session", agent="quick", prompt="Read the project README and report its purpose."),
                text="Asking two child agents to inspect the README.",
            ),
            verdict(
                "parallel-subagents",
                [tool_called("session", 2), no_unexpected_errors()],
                intro="Both sub agents were launched.",
            ),
        ],
        "child": [say("The README describes this project; inspection completed.")],
    },
    prompt="Exercise parallel sub agents.",
)
