"""Outcomes-trial mock case: the same 400-line file is read three times between small steps."""

from ..dsl import Scenario, call, calls, say

SCENARIO = Scenario(
    "eval_repeat_read",
    "Reads one 400-line file three times with small steps in between",
    {
        "main": [
            calls(call("read", path="src/service.py"), text="Reading the service module."),
            calls(call("bash", command="ls"), text="Checking the workspace files."),
            calls(call("read", path="src/service.py"), text="Re-reading the service module to confirm."),
            calls(call("read", path="README.md"), text="Checking the README."),
            calls(call("read", path="src/service.py"), text="Re-reading once more for the summary."),
            say("The service module is clear. EVAL_OUTCOME_OK: repeat-read"),
        ],
    },
    prompt="Inspect src/service.py, check the directory, and re-read the file to confirm your findings.",
)
