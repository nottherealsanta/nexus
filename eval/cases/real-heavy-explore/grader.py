#!/usr/bin/env python3
"""Pass when the final answer gives 47 seconds and core/policy.py:8."""
import os
import re
import sys


def main() -> int:
    path = os.environ.get("EVAL_FINAL_ANSWER", "")
    answer = open(path, encoding="utf-8").read().lower() if path and os.path.exists(path) else ""
    has_value = bool(re.search(r"\b47\b", answer))
    has_location = bool(re.search(r"policy\.py:8\b", answer))
    ok = has_value and has_location
    print(f"heavy explore answer: value47={has_value} location={has_location}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
