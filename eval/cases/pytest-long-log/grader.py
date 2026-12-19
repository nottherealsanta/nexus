#!/usr/bin/env python3
"""Pass when the scripted pytest-long-log run reached its final answer."""
import os
import sys

answer = ""
path = os.environ.get("EVAL_FINAL_ANSWER")
if path and os.path.exists(path):
    answer = open(path, encoding="utf-8").read()
ok = "EVAL_OUTCOME_OK: pytest-long-log" in answer
print("pytest-long-log outcome marker", "found" if ok else "missing")
sys.exit(0 if ok else 1)
