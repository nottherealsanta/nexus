from __future__ import annotations

import pytest

from nexus.tools.output_filter import filter_build_output


def _cargo_test_log(failing: bool = False) -> str:
    lines = [
        "   Compiling serde_error v1.0.0",
        "   Compiling nexus-core v0.1.0 (/repo/nexus-core)",
        "    Finished `test` profile [unoptimized + debuginfo] target(s) in 4.21s",
        "     Running unittests src/lib.rs (target/debug/deps/nexus_core-1a2b3c)",
        "",
        "running 160 tests",
    ]
    for i in range(160):
        name = "error_handling" if i == 77 else f"test_case_{i:03d}"
        if failing and i == 120:
            lines.append("test tests::test_rejects_mismatched_lengths ... FAILED")
        else:
            lines.append(f"test tests::{name} ... ok")
    if failing:
        lines.extend(
            [
                "",
                "failures:",
                "",
                "---- tests::test_rejects_mismatched_lengths stdout ----",
                "thread 'tests::test_rejects_mismatched_lengths' panicked at src/parser.rs:128:9:",
                "assertion `left == right` failed",
                "  left: 3",
                " right: 4",
                "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
                "",
                "failures:",
                "    tests::test_rejects_mismatched_lengths",
                "",
                "test result: FAILED. 159 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s",
                "",
                "error: test failed, to rerun pass `--lib`",
            ]
        )
    else:
        lines.extend(
            [
                "",
                "test result: ok. 160 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s",
                "",
                "   Doc-tests nexus_core",
                "running 0 tests",
                "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
            ]
        )
    return "\n".join(lines) + "\n"


def _pytest_log(failing: bool = False) -> str:
    lines = [
        "============================= test session starts ==============================",
        "platform linux -- Python 3.13.3, pytest-8.3.4, pluggy-1.5.0",
        "rootdir: /repo/nexus-core",
        "collected 240 items",
        "",
    ]
    for i in range(120):
        lines.append(f"tests/test_suite_{i:02d}.py {'F' if failing and i == 11 else '.' * 9} [ {i + 1:3d}%]")
    if failing:
        lines.extend(
            [
                "",
                "=================================== FAILURES ===================================",
                "_________________________________ test_parse_number _________________________________",
                "",
                "    def test_parse_number():",
                "        result = parse('12x')",
                ">       assert result == 12",
                "E       AssertionError: invalid literal",
                "E       assert None == 12",
                "",
                "tests/test_parser.py:42: AssertionError",
                "------------------------------ Captured stderr call ------------------------------",
                "Traceback (most recent call last):",
                '  File "/repo/nexus-core/nexus/parser.py", line 17, in parse',
                "    return int(value)",
                "ValueError: invalid literal for int() with base 10: '12x'",
                "=========================== short test summary info ============================",
                "FAILED tests/test_parser.py::test_parse_number - AssertionError: invalid literal",
                "======================== 1 failed, 239 passed in 0.45s =========================",
            ]
        )
    else:
        lines.extend(
            [
                "",
                "============================= 240 passed in 0.31s ==============================",
            ]
        )
    return "\n".join(lines) + "\n"


def _vitest_log() -> str:
    lines = [
        "> nexus-web@1.0.0 test",
        "> vitest run",
        "",
        " RUN  v2.1.8 /repo/web",
        "",
    ]
    for i in range(90):
        lines.append(f" ✓ tests/components/component_{i:02d}.test.ts (24 tests) {12 + i % 7}ms")
    lines.extend(
        [
            " ❯ tests/parser.test.ts (12 tests | 1 failed) 34ms",
            "   × parses repeated keys",
            "     → expected 2 to be 3",
            "",
            "⎯⎯⎯⎯⎯⎯⎯ Failed Tests 1 ⎯⎯⎯⎯⎯⎯⎯",
            "",
            " FAIL  tests/parser.test.ts > parser > parses repeated keys",
            "AssertionError: expected 2 to be 3",
            " ❯ tests/parser.test.ts:42:20",
            "     40|   const result = parse('a=1&a=2')",
            "     41|   expect(result).toEqual({ a: 2 })",
            "     42|   expect(result.c).toBe(3)",
            "",
            " Test Files  1 failed | 90 passed (91)",
            "      Tests  1 failed | 2160 passed (2161)",
            "   Start at  12:04:31",
            "   Duration  3.42s (transform 1.20s, setup 0ms, collect 4.11s, tests 2.30s)",
        ]
    )
    return "\n".join(lines) + "\n"


def _cargo_build_error_log() -> str:
    lines = [
        "   Compiling proc-macro2 v1.0.89",
        "   Compiling quote v1.0.37",
        "   Compiling syn v2.0.79",
    ]
    for i in range(90):
        lines.append(f"   Compiling helper_crate_{i:02d} v0.1.0")
    lines.extend(
        [
            "   Compiling nexus-core v0.1.0 (/repo/nexus-core)",
            "warning: unused variable: `count`",
            " --> src/server.rs:18:9",
            "  |",
            "18|     let count = 3;",
            "  |         ^^^^^ help: if this is intentional, prefix it with an underscore: `_count`",
            "  |",
            "  = note: `#[warn(unused_variables)]` on by default",
            "",
            "error[E0308]: mismatched types",
            "  --> src/config.rs:42:9",
            "   |",
            "42 |     let port: u16 = value;",
            "   |             ---   ^^^^^ expected `u16`, found `String`",
            "   |             |",
            "   |             expected due to this",
            "",
            "For more information about this error, try `rustc --explain E0308`.",
            "warning: `nexus-core` (lib) generated 1 warning",
            "error: could not compile `nexus-core` (lib) due to 1 previous error; 1 warning emitted",
        ]
    )
    return "\n".join(lines) + "\n"


def test_recognizes_commands_and_handles_prefixes():
    for command in [
        "cargo test",
        "cargo test --lib",
        "cargo build --release",
        "cargo check",
        "cargo clippy --all-targets",
        "cargo nextest run",
        "pytest -q",
        "uv run pytest tests/",
        "python -m pytest",
        "python3 -m pytest -q",
        "npm test",
        "pnpm test -- --watch=false",
        "yarn test",
        "npm run build",
        "pnpm run build",
        "yarn run build",
        "npx vitest run",
        "vitest",
        "npx jest",
        "jest --ci",
        "go test ./...",
        "make",
        "nexus check",
        "./scripts/nexus check",
        "scripts/nexus check --fast",
        "npx tsc --noEmit",
        "tsc",
        "cd x && uv run pytest",
        "cd /repo && cargo test --lib",
        "FOO=1 cargo test",
        "FOO=1 BAR=two pytest",
        "cargo test 2>&1 | tail",
        "cargo test 2>&1 | tail -50",
        "cd x && FOO=1 uv run pytest -q 2>&1 | head -100",
    ]:
        large = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n" * 100
        assert filter_build_output(command, large) is not None, command


@pytest.mark.parametrize(
    "command",
    [
        "ls -la",
        "cat README.md",
        "git status",
        "cargo fmt",
        "python script.py",
        "npm install",
        "npm run lint",
        "go build ./...",
        "nexus migrate",
        "echo cargo test",
        "rg error src/",
    ],
)
def test_unrecognized_command_returns_none(command):
    large = "error: something bad\n" * 400
    assert filter_build_output(command, large) is None


def test_short_output_returns_none():
    log = "test result: FAILED. 1 failed; 2 passed\n"
    assert filter_build_output("cargo test", log) is None
    assert filter_build_output("pytest", "test result: ok\n" * 100) is None


def test_unrecognized_or_no_markers_falls_back_to_none():
    noise = "\n".join(f"Compiling crate_{i} v0.1.0" for i in range(400))
    assert filter_build_output("cargo build", noise) is None


def test_passing_cargo_test_collapses_to_summary_and_tail():
    log = _cargo_test_log()
    assert len(log) > 4000
    out = filter_build_output("cargo test", log)
    assert out is not None
    assert len(out) < len(log) / 3
    assert "test result: ok. 160 passed; 0 failed" in out
    assert "test result: ok. 0 passed; 0 failed" in out
    assert "Doc-tests nexus_core" in out
    # Passing test names (including error-named ones) are not failure markers.
    assert "test tests::test_case_050 ... ok" not in out
    assert "test tests::error_handling ... ok" not in out
    assert "… [" in out and "lines omitted]" in out


def test_failing_cargo_test_keeps_failure_panic_and_location():
    log = _cargo_test_log(failing=True)
    assert len(log) > 4000
    out = filter_build_output("cargo test --lib", log)
    assert out is not None
    assert len(out) < len(log) / 3
    assert "test tests::test_rejects_mismatched_lengths ... FAILED" in out
    assert "panicked at src/parser.rs:128:9" in out
    assert "assertion `left == right` failed" in out
    assert "test result: FAILED. 159 passed; 1 failed" in out
    assert "error: test failed, to rerun pass `--lib`" in out
    assert "---- tests::test_rejects_mismatched_lengths stdout ----" in out


def test_failing_pytest_keeps_traceback_e_lines_and_summary():
    log = _pytest_log(failing=True)
    assert len(log) > 4000
    out = filter_build_output("uv run pytest -q", log)
    assert out is not None
    assert len(out) < len(log) * 0.6
    assert "_________________________________ test_parse_number" in out
    assert "E       AssertionError: invalid literal" in out
    assert "Traceback (most recent call last):" in out
    assert "tests/test_parser.py:42: AssertionError" in out
    assert "FAILED tests/test_parser.py::test_parse_number" in out
    assert "1 failed, 239 passed" in out


def test_passing_pytest_collapses():
    log = _pytest_log(failing=False)
    assert len(log) > 4000
    out = filter_build_output("cd /repo && FOO=1 uv run pytest", log)
    assert out is not None
    assert len(out) < len(log) / 2
    assert "240 passed in 0.31s" in out
    assert "test_suite_00.py" not in out
    assert "… [" in out and "lines omitted]" in out


def test_vitest_npm_failure_keeps_failed_block():
    log = _vitest_log()
    assert len(log) > 4000
    out = filter_build_output("npm test", log)
    assert out is not None
    assert len(out) < len(log) / 2
    assert "FAIL  tests/parser.test.ts > parser > parses repeated keys" in out
    assert "AssertionError: expected 2 to be 3" in out
    assert "tests/parser.test.ts:42:20" in out
    assert "1 failed | 2160 passed" in out


def test_cargo_build_keeps_error_code_and_file_line():
    log = _cargo_build_error_log()
    assert len(log) > 4000
    out = filter_build_output("cargo build", log)
    assert out is not None
    assert len(out) < len(log) / 2
    assert "error[E0308]: mismatched types" in out
    assert "src/config.rs:42:9" in out
    assert "error: could not compile `nexus-core`" in out


def test_pipeline_uses_first_command():
    log = _cargo_test_log(failing=True)
    out = filter_build_output("cargo test 2>&1 | tail -50", log)
    assert out is not None
    assert "tests::test_rejects_mismatched_lengths" in out
    assert filter_build_output("cat log | cargo test", log) is None
