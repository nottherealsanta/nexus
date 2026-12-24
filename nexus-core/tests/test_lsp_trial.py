"""The step 16.5 trial harness (`tools/lsp_trial.py`): ground truth, graders, resume, and mock sessions."""
import ast
import importlib.util
import json
import re
import subprocess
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
