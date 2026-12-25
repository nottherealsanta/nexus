"""The step 16.5 trial harness (`tools/lsp_trial.py`): ground truth, graders, resume, and mock sessions."""
import ast
import importlib.util
import json
import re
import subprocess
import time
from pathlib import Path

import pytest

SPEC = importlib.util.spec_from_file_location("lsp_trial", Path(__file__).parents[1] / "tools" / "lsp_trial.py")
trial = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(trial)

TASKS, DATA = trial.TASKS, trial.DATA
try:
    TUI = trial.tui_source(None)
    trial.git(TUI, "cat-file", "-e", DATA["tui_pin"])
    trial.git(trial.REPO, "cat-file", "-e", DATA["pin"])
except trial.Infra:
    TUI = None
needs_pins = pytest.mark.skipif(TUI is None, reason="the pinned commits are not available locally")


def pinned(repo, sha, path):
    return subprocess.run(["git", "-C", str(repo), "show", f"{sha}:{path}"], capture_output=True, text=True,
                          check=True).stdout


def files(repo, sha, *under):
    return trial.git(repo, "ls-tree", "-r", "--name-only", sha, "--", *under).splitlines()


# --- ground truth, re-derived from the pinned commits without any language server -------------------------------

@needs_pins
def test_callers_truth():
    found = set()
    for path in files(trial.REPO, DATA["pin"], "nexus-core/nexus"):
        if not path.endswith(".py"):
            continue
        for node in ast.walk(ast.parse(pinned(trial.REPO, DATA["pin"], path))):
            # Every receiver of a `.write` named `...store` in production code is a CredentialStore (read by hand).
            if isinstance(node, ast.Attribute) and node.attr == "write" and ast.unparse(node.value).endswith("store"):
                found.add(f"{path}:{node.end_lineno}")
    assert found == set(TASKS["callers"]["truth"]["sites"])


@needs_pins
def test_type_trace_truth():
    found = {"definition": set(), "constructed": set(), "typed": set()}
    for path in files(TUI, DATA["tui_pin"], "src", "tests", "examples"):
        if not path.endswith(".rs"):
            continue
        for number, line in enumerate(pinned(TUI, DATA["tui_pin"], path).splitlines(), 1):
            code = line.split("//")[0]
            if not re.search(r"\bMcpKey\b", code) or code.lstrip().startswith(("use ", "pub use ")):
                continue
            kind = ("definition" if "struct McpKey" in code else
                    "constructed" if re.search(r"\bMcpKey \{", code) and "->" not in code else "typed")
            found[kind].add(f"nexus-tui/{path}:{number}")
    assert found == {k: set(v) for k, v in TASKS["type_trace"]["truth"].items()}


@needs_pins
def test_signature_truth():
    truth, calls = TASKS["signature"]["truth"], {}
    for path in files(trial.REPO, DATA["pin"], "nexus-core"):
        if path.endswith(".py"):
            count = len(re.findall(r"(?<!def )\bredact_headers\(", pinned(trial.REPO, DATA["pin"], path)))
            if count:
                calls[path] = count
    assert calls == truth["calls"]


@needs_pins
def test_control_truth():
    lines = trial.git(trial.REPO, "grep", "-nF", "auth.json", DATA["pin"], "--", "docs/*.md").splitlines()
    assert {":".join(line.split(":")[1:3]) for line in lines} == set(TASKS["control"]["truth"]["matches"])


def test_prompts_do_not_hint_at_the_tool_or_the_search_method():
    for task in TASKS.values():
        hint = re.search(r"\blsp\b|language server|grep|search|ripgrep", task["prompt"], re.IGNORECASE)
        assert not hint, task["prompt"]


# --- graders ----------------------------------------------------------------------------------------------------

def answer(value):
    return "Here it is {not json}.\n```json\n" + json.dumps(value) + "\n```"


@pytest.mark.parametrize("name", ["callers", "type_trace", "control"])
def test_location_grader(name):
    truth = TASKS[name]["truth"]
    good = trial.grade_locations(truth, answer(truth))
    assert good["correct"] and good["precision"] == good["recall"] == 1
    key = list(truth)[-1]
    first = truth[key][0]
    path, line = first.rsplit(":", 1)
    wrong = {
        "missing one": {**truth, key: truth[key][1:]},
        "one false hit": {**truth, key: [*truth[key], "nexus-core/nexus/files.py:1"]},
        "wrong line": {**truth, key: [f"{path}:{int(line) + 1}", *truth[key][1:]]},
    }
    for label, value in wrong.items():
        grade = trial.grade_locations(truth, answer(value))
        assert not grade["correct"] and min(grade["precision"], grade["recall"]) < 1, label
    assert not trial.grade_locations(truth, "no json here")["correct"]
    prefixed = {k: [f"/tmp/co/{v}" for v in values] for k, values in truth.items()}
    assert trial.grade_locations(truth, answer(prefixed), "/tmp/co")["correct"]


def test_location_grader_keeps_categories_apart():
    truth = TASKS["type_trace"]["truth"]
    swapped = {**truth, "typed": truth["constructed"], "constructed": truth["typed"]}
    assert not trial.grade_locations(truth, answer(swapped))["correct"]


@pytest.fixture
def changed(tmp_path):
    """The pinned files of the signature task with the right change applied."""
    if TUI is None:
        pytest.skip("the pinned commits are not available locally")
    truth = TASKS["signature"]["truth"]
    for rel in truth["calls"]:
        text = pinned(trial.REPO, DATA["pin"], rel)
        text = text.replace("redact_headers(headers: Mapping[str, str])",
                            "redact_headers(headers: Mapping[str, str], mask: str)")
        for old in ("redact_headers(headers)", "redact_headers(dict(response.headers))"):
            text = text.replace(old, old[:-1] + ', "***")')
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / rel).write_text(text)
    return tmp_path


def test_signature_check_accepts_the_change(changed):
    assert trial.check_signature(TASKS["signature"]["truth"], changed) == []


@pytest.mark.parametrize(("rel", "old", "new"), [
    ("nexus-core/nexus/export.py", 'redact_headers(headers, "***")', "redact_headers(headers)"),
    ("nexus-core/nexus/llmhub/chat.py", 'redact_headers(headers, "***")', 'redact_headers(headers, "###")'),
    ("nexus-core/nexus/llmhub/chat.py", 'redact_headers(headers, "***")', "headers"),
    ("nexus-core/nexus/llmhub/responses.py", "mask: str)", 'mask: str = "***")'),
])
def test_signature_check_rejects(changed, rel, old, new):
    path = changed / rel
    assert old in path.read_text()
    path.write_text(path.read_text().replace(old, new, 1))
    assert trial.check_signature(TASKS["signature"]["truth"], changed)


# --- plan, resume, report ---------------------------------------------------------------------------------------

def test_plan_is_48_interleaved_sessions():
    plan = trial.build_plan("mock")
    assert len(plan) == len({p["key"] for p in plan}) == 48
    for first, second in zip(plan[::2], plan[1::2], strict=True):
        assert {first["arm"], second["arm"]} == {"on", "off"}
        assert (first["task"], first["model"], first["run"]) == (second["task"], second["model"], second["run"])
    assert {p["arm"] for p in plan[::2]} == {"on", "off"}


def test_model_filter_covers_plan_credentials_projection_and_report(tmp_path, monkeypatch, capsys):
    sonnet = ["--model", trial.MODELS[0]]
    out = tmp_path / "r.jsonl"
    assert trial.main(["run", "--dry-run", "--live", "--out", str(out), *sonnet]) == 0
    printed = capsys.readouterr().out
    assert "24 sessions planned (live), 24 to run" in printed and "deepseek" not in printed
    with pytest.raises(SystemExit):
        trial.main(["run", "--dry-run", "--model", "other/model", "--out", str(out)])
    options = trial.parser().parse_args(["run", "--live"])
    options.fake_lsp = False
    monkeypatch.setattr(trial.shutil, "which", lambda name: "/bin/true" if name != "rustup" else None)
    todo = trial.selected_plan("live", trial.MODELS[:1])
    assert trial.preflight(options, todo, {"CLAUDE_CODE_OAUTH_TOKEN": "fake"}) is None

    fake_live(monkeypatch, ["ok"] * 24)
    assert trial.main(["run", "--live", "--limit", "2", "--out", str(out), *sonnet]) == 0
    printed = capsys.readouterr().out
    assert "Projection for the 22 remaining sessions" in printed and "deepseek" not in printed
    assert trial.main(["run", "--live", "--out", str(out), *sonnet]) == 0
    records = trial.read_records(out)
    assert len(trial.latest(records)) == 24
    assert "## Decision: incomplete" not in trial.report(records, trial.MODELS[:1])
    assert "24 of 48 sessions" in trial.report(records)
    capsys.readouterr()
    assert trial.main(["report", "--out", str(out), *sonnet]) == 0
    assert "## Decision: keep it off" in capsys.readouterr().out


def test_resume_skips_finished_and_repeats_infra_only_with_the_flag(tmp_path):
    plan = trial.build_plan("mock")[:3]
    path = tmp_path / "r.jsonl"
    trial.append(path, {**plan[0], "status": "ok"})
    trial.append(path, {**plan[1], "status": "started"})
    path.write_bytes(path.read_bytes() + b'{"cut off')
    trial.append(path, {**plan[2], "status": "infra_error"})
    records = trial.read_records(path)
    assert len(records) == 3
    assert trial.pending(plan, records, False) == []
    assert trial.pending(plan, records, True) == plan[1:]


def test_live_needs_the_flag_and_credentials(tmp_path, monkeypatch, capsys):
    for name in trial.SECRETS:
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(trial, "run_one", lambda *a: pytest.fail("a session ran"))
    out = str(tmp_path / "r.jsonl")
    assert trial.main(["run", "--out", out]) == 2
    assert trial.main(["run", "--live", "--out", out]) == 2
    assert "OPENDESIGN_API_KEY is not set" in capsys.readouterr().err
    assert trial.main(["run", "--dry-run", "--live", "--out", out]) == 0
    assert "48 sessions planned (live), 48 to run" in capsys.readouterr().out
    assert not Path(out).exists()


def rows(steps_on, steps_off, wrong=()):
    return [{**p, "status": "ok", "lsp_used": True, "steps": steps_on if p["arm"] == "on" else steps_off,
             "grade": {"correct": p["key"] not in wrong, "precision": 1, "recall": 1}}
            for p in trial.build_plan("mock")]


def test_decision_rule():
    assert trial.decide(rows(6, 8), 48)["verdict"] == "turn it on"
    assert trial.decide(rows(7, 8), 48)["verdict"] == "keep it off"
    wrong = next(p["key"] for p in trial.build_plan("mock") if p["arm"] == "on")
    assert trial.decide(rows(4, 8, {wrong}), 48)["verdict"] == "keep it off"
    slow_control = rows(4, 8)
    for row in slow_control:
        if row["task"] == "control" and row["arm"] == "on":
            row["steps"] = 9
    assert trial.decide(slow_control, 48)["verdict"] == "keep it off"
    assert trial.decide(rows(4, 8)[:47], 48)["verdict"] == "incomplete"
    assert "too few to tell" in trial.report(rows(4, 8))


# --- real child processes with the mock model and the fake language server --------------------------------------

def one_session(tmp_path, fault, timeout):
    options = trial.parser().parse_args(["run", "--mock", "--fake-lsp", "--scratch", str(tmp_path)])
    options.mock_fault, options.timeout = fault, timeout
    item = next(p for p in trial.build_plan("mock") if p["task"] == "control" and p["arm"] == "off")
    return trial.run_one(item, options, {}, TUI)


@needs_pins
def test_retries_then_time_cap_is_an_infra_error(tmp_path):
    record = one_session(tmp_path, "outage", 0.6)
    assert record["status"] == "infra_error" and "retrying the provider" in record["failure"], record
    assert record["capped"] == "time" and record["provider_retries"] >= 1 and record["retry_wait_s"] > 0
    assert "grade" not in record


@needs_pins
def test_model_busy_at_time_cap_is_graded_and_capped(tmp_path):
    record = one_session(tmp_path, "busy", 2)
    assert record["status"] == "ok" and record["capped"] == "time", record
    assert record["provider_retries"] == 0 and record["grade"]["correct"] is False


def test_retry_time_and_the_outage_rule():
    def row(attempt, status, started, finished=None):
        return {"turn_id": "t", "request_id": "r", "attempt": attempt, "status": status, "started": started,
                "finished": finished}

    assert trial.retry_totals([row(1, "failed", 0, 5), row(2, "completed", 70, 200)], 999) == (1, 70)
    assert trial.retry_totals([row(1, "failed", 0, 5), row(2, "scheduled", 6)], 90) == (1, 90)
    assert trial.retry_totals([row(1, "completed", 0, 500)], 999) == (0, 0)
    assert "61 s" in trial.outage_reason("time", 61, False)
    assert trial.outage_reason("time", 3, True)
    assert trial.outage_reason("time", 60, False) is None
    assert trial.outage_reason("steps", 100, True) is None


def fake_live(monkeypatch, statuses):
    for name in trial.SECRETS:
        monkeypatch.setenv(name, "fake")
    monkeypatch.setattr(trial, "preflight", lambda *a: None)
    monkeypatch.setattr(trial, "tui_source", lambda given: None)
    queue = list(statuses)

    def run_one(item, *a):
        status = queue.pop(0)
        return {**item, "status": status, "input_tokens": 1000, "cached_tokens": 800, "output_tokens": 50,
                "cost_usd": 0.25, "steps": 3, "lsp_used": False,
                "grade": {"correct": True, "precision": 1, "recall": 1},
                **({"failure": "claude: OAuth HTTP 401"} if status != "ok" else {})}

    monkeypatch.setattr(trial, "run_one", run_one)
    return queue


def test_short_trial_uses_only_the_access_token_of_the_nexus_sign_in(tmp_path, monkeypatch, capsys):
    preflight = trial.preflight
    fake_live(monkeypatch, ["ok"] * 12)
    monkeypatch.setattr(trial, "preflight", preflight)
    monkeypatch.setattr(trial.shutil, "which", lambda name: "/bin/true" if name != "rustup" else None)
    monkeypatch.setattr(trial.Path, "home", lambda: tmp_path)
    given, run_one = [], trial.run_one
    monkeypatch.setattr(trial, "run_one", lambda item, options, secrets, tui: (
        given.append(secrets), run_one(item))[1])
    out = tmp_path / "r.jsonl"
    short = ["--out", str(out), "--model", trial.MODELS[0], "--runs", "2",
             "--task", "callers", "--task", "type_trace", "--task", "control"]
    live = ["run", "--live", "--claude-auth", "nexus", *short]
    assert trial.main(live) == 2 and "Nexus has no Claude access token" in capsys.readouterr().err

    store = tmp_path / ".nexus" / "claude-direct" / "auth.json"
    store.parent.mkdir(parents=True)
    entry = {"access_token": "access", "refresh_token": "refresh", "expires_at": time.time() + 60}
    store.write_text(json.dumps({"claude-direct": entry}))
    monkeypatch.setenv("CLAUDE_CODE_OAUTH_TOKEN", "fake")
    assert trial.main(live) == 2  # about to expire, and the environment's token is not used instead
    store.write_text(saved := json.dumps({"claude-direct": {**entry, "expires_at": time.time() + 10 * 3600}}))
    assert trial.main(live) == 0
    assert len(given) == 12 and all(s["CLAUDE_CODE_OAUTH_TOKEN"] == "access" for s in given)
    assert "refresh" not in json.dumps(given) and store.read_text() == saved and "access" not in out.read_text()
    capsys.readouterr()
    assert trial.main(["report", *short]) == 0
    printed = capsys.readouterr().out
    assert "## Decision: keep it off" in printed and "**2 runs per cell" in printed


def test_live_stops_after_two_consecutive_infra_errors(tmp_path, monkeypatch, capsys):
    queue = fake_live(monkeypatch, ["infra_error", "ok", "infra_error", "infra_error", "ok"])
    out = tmp_path / "r.jsonl"
    assert trial.main(["run", "--live", "--out", str(out)]) == 1
    printed = capsys.readouterr().out
    assert "STOPPED after 2 consecutive infrastructure errors, 44 sessions not run" in printed
    assert "OAuth HTTP 401" in printed and queue == ["ok"] and len(trial.latest(trial.read_records(out))) == 4
    assert "on: 0 capped, " in trial.report(trial.read_records(out))


def test_limit_two_prints_usage_and_a_projection(tmp_path, monkeypatch, capsys):
    fake_live(monkeypatch, ["ok", "ok"])
    assert trial.main(["run", "--live", "--limit", "2", "--out", str(tmp_path / "r.jsonl")]) == 0
    printed = capsys.readouterr().out
    assert printed.count("input=1,000 cached=800 output=50 cost=$0.250 ok") == 2
    assert "Projection for the 46 remaining sessions" in printed
    assert "claude-sonnet-5-6: 22 sessions, input=22,000 cached=17,600 output=1,100 cost=$5.50" in printed
    assert "24 sessions, input=24,000 cached=19,200 output=1,200 cost=unknown (not measured yet" in printed

@needs_pins
def test_mock_sessions_end_to_end_and_resume(tmp_path, capsys, monkeypatch):
    out, scratch = tmp_path / "r.jsonl", tmp_path / "scratch"
    scratch.mkdir()
    plan = [p for p in trial.build_plan("mock") if p["run"] == 1 and p["model"] == trial.MODELS[0]
            and p["task"] in ("callers", "signature")]
    monkeypatch.setattr(trial, "build_plan", lambda mode: plan)
    command = ["run", "--mock", "--fake-lsp", "--out", str(out), "--scratch", str(scratch)]
    assert trial.main(command) == 0, capsys.readouterr().out
    records = trial.latest(trial.read_records(out))
    assert len(records) == 4
    for record in records.values():
        assert record["status"] == "ok" and record["grade"]["correct"], record
        on = record["arm"] == "on"
        assert ("await lsp(" in record["code_description"]) is on
        assert record["lsp_statuses"] == (["ok"] if on else ["unavailable"]), record
        assert record["tool_calls"]["code.lsp"] == 1 and record["steps"] >= 2
        assert bool(record["lsp_server_pids"]) is on and not record["leftover_servers"]
        assert not any(trial.alive(pid) for pid in record["lsp_server_pids"])
    assert not list(scratch.iterdir())
    size = out.stat().st_size
    assert trial.main(command) == 0 and out.stat().st_size == size
