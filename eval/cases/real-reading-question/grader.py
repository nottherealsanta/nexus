#!/usr/bin/env python3
"""Pass when the final answer names the retry function and the 30-second cap."""
import os
import sys


def main() -> int:
    path = os.environ.get("EVAL_FINAL_ANSWER", "")
    answer = open(path, encoding="utf-8").read().lower() if path and os.path.exists(path) else ""
    has_function = "retry_delay" in answer
    has_cap = "30" in answer
    ok = has_function and has_cap
    print(f"reading answer: function={has_function} cap30={has_cap}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
