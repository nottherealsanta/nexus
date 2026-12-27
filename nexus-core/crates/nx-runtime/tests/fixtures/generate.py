"""Regenerate `checks.json` from the Python module: `uv run python crates/nx-runtime/tests/fixtures/generate.py`
from `nexus-core`."""
import json
from pathlib import Path

from nexus import checks

COMMANDS = [
    "pytest", "pytest -q tests/test_a.py", "pytest --collect-only", "py.test .", "python -m pytest -x -n 4",
    "python3.12 -u -m unittest", "python -c 'print(1)'", "uv run pytest", "uv run --directory /tmp pytest -q",
    "poetry run mypy src", "npx tsc --noEmit", "tsc -p .", "tsc -p web", "tsc --watch", "vitest run", "vitest list",
    "jest a.test.js", "ty check", "ty server", "ruff check .", "ruff format --check", "ruff format", "eslint . --fix",
    "cargo test", "cargo test -p nx-store", "cargo +nightly clippy --all-targets -- -D warnings", "cargo nextest run",
    "cargo fmt --check", "cargo fmt", "cargo test --no-run", "cargo check --manifest-path sub/Cargo.toml",
    "cargo --manifest-path=x build --features a", "npm test", "npm t", "npm run lint:fix", "pnpm --filter web typecheck",
    "yarn --cwd /tmp build", "bun test", "bun build", "bun run build", "go test ./...", "go vet ./pkg", "swift build",
    "make test", "make -C /tmp check-all", "make -n test", "just lint", "make deploy", "nexus check", "node --test",
    "node e2e.mjs", "node e2e.mjs one", "./ci.sh --all", "env FOO=1 pytest", "FOO=1 timeout -k 5 10m cargo test",
    "rustup run stable cargo build", "command -v pytest", "! pytest", "time nice -n 5 pytest", "if pytest; then echo ok; fi",
    "pytest || true", "false || pytest", "pytest; echo done", "pytest &", "pytest | tail -5", "pytest | head",
    "pytest | grep -q ok", "set -o pipefail; pytest | tail", "set -o pipefail && pytest | tail && echo x",
    "pytest | tail && ruff check", "ruff check && pytest", "ruff check; pytest", "cd /tmp && pytest", "cd /nope && pytest",
    "(cd /tmp && pytest) && pytest", "cd $HOME && pytest", "set +e\npytest", "f() { pytest; }", "echo 'pytest'",
    "echo \"unterminated pytest", "pytest 2>&1 | tee log.txt", "pytest > out.txt 2>&1", "cat <<EOF\npytest\nEOF\nruff check",
    "cargo test \\\n  -p x", "pytest # ruff check", "echo $(pytest)", "echo `pytest`", "case x in a) pytest;; esac",
    "git status && pytest", "pytest && git push", "cargo build 2>/dev/null | grep error", "a && pytest | cat",
    "pytest | sed -n 1p", "pytest | sed 5q", "trap 'x' EXIT; pytest", "source .venv/bin/activate && pytest", "", "ls",
]
RUNS = [
    [0, False, False, "", ""], [1, False, False, "", ""], [2, False, False, "", ""], [None, False, False, "", ""],
    [0, True, False, "", ""], [0, False, True, "", ""], [127, False, False, "", ""], [130, False, False, "", ""],
    [-9, False, False, "", ""], [0, False, False, " · hidden", ""], [0, False, False, "", "0 0"],
    [0, False, False, "", "1 0"], [1, False, False, "", "1 0"], [0, False, False, "", "141 0"],
]
LISTED = {"e2e": "node e2e.mjs", "ci": "./ci.sh --all"}

cases = []
for command in COMMANDS:
    found = checks.find(command, "/", LISTED)
    cases.append({
        "command": command,
        "found": {
            "checks": [[c.kind, c.name, c.directory, c.index, c.targets, c.widen, c.scope] for c in found.checks],
            "odd": found.odd, "missing": found.missing_directory, "negated": found.negated,
            "others": sorted(found.others),
        },
        "judged": [list(checks.judge(found, code, timed_out=t, killed=k, hidden=h, pipestatus=p))
                   for code, t, k, h, p in RUNS] if found.checks else [],
    })
Path(__file__).with_name("checks.json").write_text(json.dumps({"runs": RUNS, "cases": cases}, indent=1) + "\n")
