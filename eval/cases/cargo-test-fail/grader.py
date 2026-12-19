#!/usr/bin/env python3
"""Pass when the scripted cargo-test-fail run reached its final answer."""
import os
import sys

answer = ""
path = os.environ.get("EVAL_FINAL_ANSWER")
if path and os.path.exists(path):
    answer = open(path, encoding="utf-8").read()
ok = "EVAL_OUTCOME_OK: cargo-test-fail" in answer
print("cargo-test-fail outcome marker", "found" if ok else "missing")
sys.exit(0 if ok else 1)
