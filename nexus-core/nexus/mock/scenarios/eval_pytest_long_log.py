"""Outcomes-trial mock case: a long failing pytest log, a second read step, then stop."""

from ..dsl import Scenario, call, calls, say

SCENARIO = Scenario(
    "eval_pytest_long_log",
    "Runs ~300 pytest tests with two long failures, reads the test file, then finishes",
    {
        "main": [
            calls(call("bash", command="python -m pytest -q"), text="Running the test suite."),
            calls(call("read", path="tests/test_pricing.py"), text="Reading the failing test file."),
            say("Two cases fail in tests/test_pricing.py. EVAL_OUTCOME_OK: pytest-long-log"),
        ],
    },
    prompt="Run the test suite, inspect the failing test, and summarize the two failures.",
)
