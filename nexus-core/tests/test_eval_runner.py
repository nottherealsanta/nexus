import importlib.util
import math
import sqlite3
from pathlib import Path

import pytest

_RUNNER_PATH = Path(__file__).resolve().parents[2] / "eval" / "run_trials.py"
_spec = importlib.util.spec_from_file_location("eval_run_trials", _RUNNER_PATH)
runner = importlib.util.module_from_spec(_spec)
assert _spec.loader is not None
_spec.loader.exec_module(runner)


def _case(root: Path, text: str, *, fixture: bool = True) -> Path:
    case = root / "demo"
    case.mkdir(parents=True)
    if fixture:
        (case / "fixture").mkdir()
        (case / "fixture" / "hello.txt").write_text("hello\n")
    (case / "case.toml").write_text(text)
    return case


def test_parse_case_reads_required_fields_and_defaults(tmp_path):
    case_dir = _case(
        tmp_path,
        'prompt = "Do the thing"\nmodel = "mock/demo"\ngrader = "python grader.py {workspace}"\n',
    )
    case = runner.parse_case(case_dir)
    assert case["name"] == "demo"
    assert case["prompt"] == "Do the thing"
    assert case["model"] == "mock/demo"
    assert case["grader"] == "python grader.py {workspace}"
    assert case["fixture_dir"] == case_dir / "fixture"
    assert case["wall_seconds"] == 300.0
    assert case["max_requests"] == 40
    assert case["agent"] == "build"
    assert case["permission"] == "allow"


def test_parse_case_honors_caps_and_rejects_bad_values(tmp_path):
    case_dir = _case(
        tmp_path,
        'prompt = "p"\nmodel = "m"\ngrader = "g"\nwall_seconds = 12\nmax_requests = 3\n'
        'agent = "orchestrate"\npermission = "ask"\nfixture_dir = "fixture"\n',
    )
    case = runner.parse_case(case_dir)
    assert case["wall_seconds"] == 12.0
    assert case["max_requests"] == 3
    assert case["agent"] == "orchestrate"
    assert case["permission"] == "ask"

    missing = _case(tmp_path / "missing", 'prompt = "p"\nmodel = "m"\n', fixture=False)
    with pytest.raises(ValueError, match="grader"):
        runner.parse_case(missing)

    no_fixture = _case(tmp_path / "nofix", 'prompt = "p"\nmodel = "m"\ngrader = "g"\n', fixture=False)
    with pytest.raises(ValueError, match="fixture"):
        runner.parse_case(no_fixture)

    bad = _case(
        tmp_path / "bad",
        'prompt = "p"\nmodel = "m"\ngrader = "g"\nmax_requests = 0\n',
    )
    with pytest.raises(ValueError, match="max_requests"):
        runner.parse_case(bad)


def test_select_cases_matches_names_and_globs(tmp_path, monkeypatch):
    cases = tmp_path / "cases"
    for name in ("cargo-test-fail", "real-python-bug", "repeat-read"):
        directory = cases / name
        (directory / "fixture").mkdir(parents=True)
        (directory / "case.toml").write_text(f'prompt="p"\nmodel="m"\ngrader="g"\n')
    monkeypatch.setattr(runner, "CASES_DIR", cases)
    assert [c["name"] for c in runner.select_cases("real-*")] == ["real-python-bug"]
    assert [c["name"] for c in runner.select_cases("repeat-read,cargo-test-fail")] == ["cargo-test-fail", "repeat-read"]
    with pytest.raises(ValueError, match="no cases match"):
        runner.select_cases("does-not-exist")


def test_cost_usd_uses_uncached_cached_and_output_prices():
    prices = {
        "p/m": {"input": 2.0, "output": 10.0, "cache_read": 0.5},
        "p/n": {"input": 1.0, "output": 3.0, "cache_read": None},
    }
    usage = {
        "p/m": {"input": 1_000_000, "cached": 400_000, "output": 100_000},
        "p/n": {"input": 1_000_000, "cached": 500_000, "output": 0},
    }
    # p/m: 600k*2/1M + 400k*0.5/1M + 100k*10/1M = 1.2 + 0.2 + 1.0
    # p/n: cache_read falls back to input price: 500k*1/1M + 500k*1/1M = 1.0
    assert runner.cost_usd(usage, prices) == pytest.approx(3.4)
    assert runner.cost_usd(usage, {"p/m": prices["p/m"]}) is None
    assert runner.cost_usd({"mock/x": {"input": 5, "cached": 1, "output": 2}},
                           {"mock/x": {"input": 0.0, "output": 0.0, "cache_read": 0.0}}) == 0.0


def test_cost_ceiling_refuses_after_spent_plus_estimate_exceeds():
    spent, estimate = 0.0, 0.0
    assert not runner.would_exceed(spent, estimate, 1.0)
    spent, estimate = runner.next_budget(spent, estimate, 0.4)
    assert (spent, estimate) == (0.4, 0.4)
    assert not runner.would_exceed(spent, estimate, 1.0)
    spent, estimate = runner.next_budget(spent, estimate, 0.3)
    assert (spent, estimate) == pytest.approx((0.7, 0.4))
    assert runner.would_exceed(spent, estimate, 1.0)
    assert not runner.would_exceed(spent, estimate, 1.2)
    assert not runner.would_exceed(100.0, 100.0, None)


def test_unknown_cost_blocks_the_next_run(monkeypatch):
    spent, estimate = runner.next_budget(0.0, 0.0, None)
    assert spent == 0.0
    assert math.isinf(estimate)
    assert runner.would_exceed(spent, estimate, 50.0)


def test_extract_usage_reports_failed_requests_and_first_request(tmp_path):
    db_path = tmp_path / "nexus.db"
    db = sqlite3.connect(db_path)
    db.execute(
        "create table turn_request (id text, session_id text, model text, status text, error text,"
        " started real, input_tokens integer, cached_input_tokens integer, output_tokens integer,"
        " reasoning_tokens integer)"
    )
    db.execute(
        "insert into turn_request values ('r1', 's1', 'opencode/m', 'failed', ?, 1.0, null, null, null, null)",
        ('{"kind": "auth", "message": "home must be private"}',),
    )
    db.execute(
        "insert into turn_request values ('r2', 's1', 'opencode/m', 'completed', null, 2.0, 100, 40, 10, 0)"
    )
    db.commit()
    db.close()
    usage = runner.extract_usage(db_path)
    assert usage["requests"] == 2
    assert usage["first_request_failed"] is True
    assert usage["request_errors"][0]["message"] == "auth: home must be private"
    assert usage["input"] == 100 and usage["cached"] == 40 and usage["output"] == 10


def test_private_mkdir_sets_mode_700(tmp_path):
    directory = tmp_path / "private-home"
    directory.mkdir(mode=0o755)
    runner.private_mkdir(directory)
    assert directory.stat().st_mode & 0o777 == 0o700
