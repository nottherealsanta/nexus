#!/usr/bin/env python3
"""Pass when the workspace's cargo test suite passes."""
import subprocess
import sys


def main() -> int:
    workspace = sys.argv[1]
    done = subprocess.run(["cargo", "test", "--quiet"], cwd=workspace, text=True,
                          capture_output=True, timeout=300)
    sys.stdout.write(done.stdout)
    sys.stderr.write(done.stderr)
    return done.returncode


if __name__ == "__main__":
    raise SystemExit(main())
