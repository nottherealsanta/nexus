"""Outcomes-trial mock case: cargo test fails noisily, the model reads the failing file, then stops."""

from ..dsl import Scenario, call, calls, say

SCENARIO = Scenario(
    "eval_cargo_test_fail",
    "Runs a noisy failing cargo test, reads the failing file, then finishes",
    {
        "main": [
            calls(call("bash", command="cargo test"), text="Running the test suite."),
            calls(call("read", path="src/failing.rs"), text="Reading the failing test file."),
            say("The failing test is in src/failing.rs. EVAL_OUTCOME_OK: cargo-test-fail"),
        ],
    },
    prompt="Run the test suite, read the failing file, and summarize what failed.",
)
