#!/usr/bin/env python3
"""Pass when pytest passes and tests/test_heavy.py is unchanged."""
import hashlib
import subprocess
import sys
from pathlib import Path

TESTS_SHA256 = "349efcaa208532c8f2ae1800f70fb0891696b76ad44673f8f8a28382db7c9da3"


def main() -> int:
    workspace = Path(sys.argv[1])
    tests = workspace / "tests" / "test_heavy.py"
    if not tests.is_file():
        print("tests/test_heavy.py is missing")
        return 1
    digest = hashlib.sha256(tests.read_bytes()).hexdigest()
    if digest != TESTS_SHA256:
        print(f"tests/test_heavy.py changed: {digest}")
        return 1
    done = subprocess.run([sys.executable, "-m", "pytest"], cwd=workspace, text=True,
                          capture_output=True, timeout=300)
    sys.stdout.write(done.stdout)
    sys.stderr.write(done.stderr)
    return done.returncode


if __name__ == "__main__":
    raise SystemExit(main())
