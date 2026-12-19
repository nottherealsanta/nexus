#!/usr/bin/env python3
"""Pass when cargo test passes and tests/suite.rs is unchanged."""
import hashlib
import subprocess
import sys
from pathlib import Path

TESTS_SHA256 = "802acc970429ce8a5bb2cae8fb5f0b42260946bccc57d62fdf02e09da45322cd"


def main() -> int:
    workspace = Path(sys.argv[1])
    tests = workspace / "tests" / "suite.rs"
    if not tests.is_file():
        print("tests/suite.rs is missing")
        return 1
    digest = hashlib.sha256(tests.read_bytes()).hexdigest()
    if digest != TESTS_SHA256:
        print(f"tests/suite.rs changed: {digest}")
        return 1
    done = subprocess.run(["cargo", "test"], cwd=workspace, text=True,
                          capture_output=True, timeout=300)
    sys.stdout.write(done.stdout)
    sys.stderr.write(done.stderr)
    return done.returncode


if __name__ == "__main__":
    raise SystemExit(main())
