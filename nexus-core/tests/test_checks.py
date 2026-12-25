import asyncio
import json
import subprocess

import pytest
from conftest import remembering
from test_children import Scripted
from waiting import until

from nexus import checks
from nexus import runtime as runtime_module
from nexus.bus import Bus
from nexus.llmhub.types import Text, ToolCall
from nexus.runtime import Runtime
from nexus.store import Store

P, F, U = "passed", "failed", "unclear"

# command, exit code, pipeline note, recognised name (None: not a check), result
SHAPES = [
    ("pytest", 0, "", "pytest", P),
    ("pytest -q tests/test_a.py", 1, "", "pytest", F),
    ("uv run pytest", 0, "", "pytest", P),
    ("uv run --no-sync pytest -q", 0, "", "pytest", P),
    ("uv run --extra voice pytest", 0, "", "pytest", P),
    ("unset VIRTUAL_ENV; uv run pytest", 0, "", "pytest", P),
    ("FOO=1 BAR='a b' pytest", 0, "", "pytest", P),
    (".venv/bin/pytest -x", 2, "", "pytest", F),
    ("python -m pytest", 0, "", "pytest", P),
    ("python3.12 -m unittest", 1, "", "unittest", F),
    ("time pytest", 0, "", "pytest", P),
    ("PYTHONPATH=. .venv/bin/python -u -m pytest", 0, "", "pytest", P),
    ("rustup run stable cargo check", 0, "", "cargo check", P),
    ("timeout 60 pytest", 0, "", "pytest", P),
    ("timeout 60 pytest", 124, "", "pytest", U),
    ("cd a && pytest", 0, "", "pytest", P),
    ("cd a && pytest", 1, "", "pytest", F),
    ("cd nowhere && pytest", 1, "", "pytest", U),
    ("cd a && npm test && cd ../b && npm run lint", 0, "", "npm test", P),
    ("cd a && npm test && cd ../b && npm run lint", 1, "", "npm test", F),
    ("pytest 2>&1 | tail -5", 0, "", "pytest", P),
    ("pytest 2>&1 | tail -5", 0, " · pipeline exit codes 1 0", "pytest", U),
    ("set -o pipefail; pytest | tail", 1, "", "pytest", F),
    ("pytest | head -20", 0, "", "pytest", U),
    ("pytest | grep -q passed", 0, "", "pytest", U),
    ("pytest | grep passed", 1, "", "pytest", U),
    ("pytest | tail && echo done", 0, "", "pytest", U),
    ("cargo test; echo ok", 0, "", "cargo test", U),
    ("cargo test\necho ok", 0, "", "cargo test", U),
    ("cargo test && echo ok", 0, "", "cargo test", P),
    ("cargo test || true", 0, "", "cargo test", U),
    ("cargo test || echo failed", 0, "", "cargo test", U),
    ("true || pytest", 0, "", "pytest", U),
    ("(cargo test) || true", 0, "", "cargo test", U),
    ("pytest &", 0, "", "pytest", U),
    ("pytest & wait", 0, "", "pytest", U),
    ("! pytest", 0, "", "pytest", U),
    ("if true; then pytest; fi", 0, "", "pytest", U),
    ("for i in 1 2; do pytest; done", 0, "", "pytest", U),
    ("pytest; exit 0", 0, "", "pytest", U),
    ("case $x in a) pytest ;; esac", 0, "", "pytest", U),
    ("ruff check .", 0, "", "ruff", P),
    ("ruff format --check .", 1, "", "ruff format", F),
    ("uv run ruff check && uv run pytest", 1, "", "ruff", F),
    ("pytest && git commit -m x", 1, "", "pytest", U),
    ("git pull && pytest", 1, "", "pytest", U),
    ("git add -A; pytest", 0, "", "pytest", P),
    ("pytest", 127, "", "pytest", U),
    ("pytest", 137, "", "pytest", U),
    ("pytest", -9, "", "pytest", U),
    ("mypy nexus", 0, "", "mypy", P),
    ("uvx ty", 0, "", None, None),
    ("ty check", 0, "", "ty", P),
    ("npx tsc --noEmit -p .", 2, "", "tsc", F),
    ("cargo check --all-targets", 0, "", "cargo check", P),
    ("cargo +nightly clippy -- -D warnings", 0, "", "cargo clippy", P),
    ("cargo build --release", 0, "", "cargo build", P),
    ("cargo nextest run", 0, "", "cargo test", P),
    ("cargo test --no-run", 0, "", "cargo build", P),
    ("cargo fmt --check", 0, "", "cargo fmt", P),
    ("pnpm --filter web lint", 0, "", "pnpm lint", P),
    ("yarn build", 0, "", "yarn build", P),
    ("npm run test:unit", 0, "", "npm test:unit", P),
    ("npx vitest run", 0, "", "vitest", P),
    ("go test ./...", 0, "", "go test", P),
    ("go vet ./...", 0, "", "go vet", P),
    ("swift test", 0, "", "swift test", P),
    ("make -C sub test", 0, "", "make test", P),
    ("just lint", 0, "", "just lint", P),
    ("scripts/nexus check", 0, "", "nexus check", P),
    ("node --test scripts/", 0, "", "node --test", P),
    ("out=$(pytest)", 0, "", None, None),
    ("grep pytest log", 0, "", None, None),
    ("cat pytest.log | grep 'cargo test'", 0, "", None, None),
    ("rg -n \"npm test|cargo test\" .", 0, "", None, None),
    ("echo 'pytest; cargo test'", 0, "", None, None),
    ("ls # then pytest", 0, "", None, None),
    ("cat > a.sh <<'EOF'\npytest\ncargo test\nEOF", 0, "", None, None),
    ("git commit -m \"run\npytest\"", 0, "", None, None),
    ("pytest --version", 0, "", None, None),
    ("pytest --collect-only", 0, "", None, None),
    ("command -v pytest", 0, "", None, None),
    ("pip install pytest", 0, "", None, None),
    ("npm install", 0, "", None, None),
    ("cargo run", 0, "", None, None),
    ("make", 0, "", None, None),
    ("ruff format .", 0, "", None, None),
]


@pytest.mark.parametrize(("command", "code", "hidden", "name", "result"), SHAPES)
def test_command_shapes(tmp_path, command, code, hidden, name, result):
    (tmp_path / "a").mkdir()
    (tmp_path / "b").mkdir()
    found = checks.find(command, str(tmp_path))
    assert (found.checks[0].name if found.checks else None) == name
    if name:
        assert checks.judge(found, code, hidden=hidden)[0] == result


def test_directories_kills_and_project_commands(tmp_path):
    for name in ("a", "b", ".nexus"):
        (tmp_path / name).mkdir()
    found = checks.find("cd a && npm test && cd ../b && npm run lint", str(tmp_path))
    assert [(c.name, c.directory) for c in found.checks] == [
        ("npm test", str(tmp_path / "a")), ("npm lint", str(tmp_path / "b"))]
    assert checks.find("(cd a && true); pytest", str(tmp_path)).checks[0].directory == str(tmp_path)
    assert checks.find("cd $X && pytest", str(tmp_path)).checks[0].directory is None
    assert checks.judge(found, -9, timed_out=True) == (U, "timed out")
    assert checks.judge(found, -9, killed=True) == (U, "killed")
    (tmp_path / ".nexus" / "config.toml").write_text('[checks]\nsmoke = "./smoke.sh --fast"\nbad = 3\n')
    listed = checks.project_checks(str(tmp_path))
    assert listed == {"smoke": "./smoke.sh --fast"}
    check = checks.find("cd a && ./smoke.sh --fast -v", str(tmp_path), listed).checks[0]
    assert (check.kind, check.name) == ("custom", "smoke")


# command, exit code, the last pipeline's codes, result
PIPES = [
    ("pytest | tail -3", 0, "0 0", P),
    ("pytest | tail -3", 0, "1 0", F),
    ("pytest | grep passed", 1, "0 1", P),
    ("pytest | grep FAILED", 0, "1 0", F),
    ("pytest | head -3", 0, "0 0", P),
    ("pytest | head -3", 0, "141 0", U),
    ("cd a && pytest 2>&1 | tail", 0, "0 0", P),
    ("mkdir new && cd new && pytest | tail", 0, "0 0", P),
    ("ruff check && pytest | tail", 0, "0 0", P),
    ("ruff check; pytest | tail", 0, "0 0", U),
    ("pytest | tail && echo ok", 0, "0", U),
    ("git log | grep x && pytest | tail", 1, "0 1", U),
    ("cd a && pytest | grep x", 1, "1", U),
]


@pytest.mark.parametrize(("command", "code", "codes", "result"), PIPES)
def test_recorded_pipeline_codes(tmp_path, command, code, codes, result):
    (tmp_path / "a").mkdir()
    assert checks.judge(checks.find(command, str(tmp_path)), code, pipestatus=codes)[0] == result


@pytest.mark.parametrize(("earlier", "later", "hidden"), [
    ("pytest", "pytest tests/a.py", False),
    ("pytest tests/a.py", "pytest tests/a.py -q", True),
    ("pytest tests/a.py", "pytest", True),
    ("pytest tests/a.py", "pytest tests/b.py", False),
    ("cargo clippy --all-targets -- -D warnings", "cargo clippy", False),
    ("cargo clippy", "cargo clippy --all-targets -- -D warnings", True),
    ("ruff check && pytest", "ruff check", False),
])
def test_only_the_same_or_a_broader_run_replaces_a_failure(tmp_path, earlier, later, hidden):
    def row(command, result):
        items = [[c.name, c.directory, c.targets, c.widen, c.scope] for c in checks.find(command, str(tmp_path)).checks]
        return {"items": json.dumps(items), "result": result}

    rows = [row(earlier, F), row(later, P)]
    assert checks._current(rows) == (rows[1:] if hidden else rows)
    assert checks._current([rows[0], row(later, "running")])[0] is rows[0]


def test_scope(tmp_path):
    def scope(command):
        return checks.find(command, str(tmp_path)).checks[0].scope

    assert [scope(c) for c in ("pytest -q", "cargo test --locked", "ruff check .")] == ["all"] * 3
    assert [scope(c) for c in ("pytest -k x", "cargo test -p core", "npm test -- a")] == ["part"] * 3
    assert scope("make test") is None and scope("npm test") is None


async def test_a_running_background_check_is_listed(tmp_path, workspace):
    (workspace / ".nexus" / "config.toml").write_text('[checks]\nslow = "sleep 2"\n')
    _provide(Scripted([[_bash("c1", "sleep 2", background=True)], [Text("done")], [Text("noted")]]))
    rt = Runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"), Bus())
    project, _ = rt.store.project_for_path(str(workspace))
    session = rt.store.create_session(project, title="t", agent="build", model="scripted/m", permission="allow")
    try:
        rt.prompt(session.id, "go")
        await until(lambda: not rt.turns)
        rollup = (await rt.checks.latest(session.id))["checks"]
        assert (rollup["status"], rollup["checks"][0]["result"]) == ("running", "running")
        await until(lambda: not rt.turns and all(j.finished for j in rt.jobs.items.values()))

        async def finished():
            return (await rt.checks.latest(session.id))["checks"]["status"] == "ran"

        await until(finished)
    finally:
        await rt.shutdown()


def _git(path, *args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-C", str(path), *args], check=True,
                   capture_output=True)


def test_fingerprint(tmp_path, monkeypatch):
    assert checks.fingerprint(str(tmp_path)) is None
    _git(tmp_path, "init")
    (tmp_path / "a.txt").write_text("1")
    _git(tmp_path, "add", "-A")
    _git(tmp_path, "commit", "-m", "a")
    clean = checks.fingerprint(str(tmp_path))
    assert clean and clean.commit and not clean.dirty
    assert checks.fingerprint(str(tmp_path)) == clean
    (tmp_path / "new").write_text("1")
    added = checks.fingerprint(str(tmp_path))
    assert added.dirty and added.full != clean.full and added.tracked == clean.tracked
    (tmp_path / "a.txt").write_text("22")
    assert checks.fingerprint(str(tmp_path)).tracked != clean.tracked
    monkeypatch.setattr(checks, "FINGERPRINT_S", 0.0)  # a huge repository: no claim rather than a slow one
    assert checks.fingerprint(str(tmp_path)) is None


def _provide(provider):
    # undone with the `workspace` fixture's monkeypatch
    runtime_module.provider_for = lambda ref: (provider, "m")


def _bash(call_id, command, **args):
    return ToolCall(call_id, "bash", json.dumps({"command": command, **args}))


@pytest.fixture
def workspace(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(checks, "CACHE_S", 0.0)
    monkeypatch.setattr(runtime_module, "provider_for", runtime_module.provider_for)
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    path = tmp_path / "proj"
    (path / ".nexus").mkdir(parents=True)
    (path / ".nexus" / "config.toml").write_text('[checks]\nunit = "true unit"\nbroken = "false"\n')
    (path / "a.txt").write_text("1")
    return path


def _repository(path):
    _git(path, "init")
    _git(path, "add", "-A")
    _git(path, "commit", "-m", "a")


async def _run(tmp_path, workspace, replies, agent="build"):
    rt = Runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"), Bus())
    _provide(Scripted(replies))
    project, _ = rt.store.project_for_path(str(workspace))
    session = rt.store.create_session(project, title="t", agent=agent, model="scripted/m", permission="allow")
    rt.prompt(session.id, "go")
    await until(lambda: not rt.turns and not any(j.finished is None for j in rt.jobs.items.values()))
    return rt, session


async def _turn(rt, session):
    return (await rt.turn_summaries_async(session.id))["turns"][0]["checks"]


async def test_foreground_nested_and_background_runs_are_recorded(tmp_path, workspace):
    await asyncio.to_thread(_repository, workspace)
    code = ToolCall("c2", "code", json.dumps({"code": "await bash(command='false')"}))
    rt, session = await _run(tmp_path, workspace, [
        [_bash("c1", "true unit")], [code], [_bash("c3", "true unit two && true", background=True)], [Text("done")], [Text("noted")], [Text("ok")]])
    try:
        await until(lambda: rt.store.db.execute("select count(*) from check_run").fetchone()[0] == 3)
        rollup = await _turn(rt, session)
        assert rollup["status"] == "ran"
        got = {c["name"]: c for c in rollup["checks"]}
        assert (got["unit"]["result"], got["broken"]["result"]) == (P, F)
        assert got["unit"]["command"] == "true unit two && true"  # the latest per name and directory
        assert got["unit"]["stale"] is False and got["unit"]["commit"] and got["unit"]["dirty"] is False
        # the job's notice starts a new turn: the same request, so it still shows the checks
        assert (await rt.checks.latest(session.id))["checks"] == rollup
        assert [c["result"] for c in rollup["checks"]] == [F, P]
        rt.prompt(session.id, "next")
        await until(lambda: not rt.turns)
        assert (await rt.checks.latest(session.id))["checks"] == {"status": "not_needed", "checks": []}
        rt.checks.watched.clear()
        (workspace / "a.txt").write_text("changed")
        assert all(c["stale"] for c in (await _turn(rt, session))["checks"])
    finally:
        await rt.shutdown()


@pytest.mark.parametrize(("repository", "command", "status"), [
    (True, "ls", "not_needed"), (True, "echo 2 > a.txt", "none"), (False, "ls", "unknown")])
async def test_status_without_checks(tmp_path, workspace, repository, command, status):
    if repository:
        await asyncio.to_thread(_repository, workspace)
    rt, session = await _run(tmp_path, workspace, [[_bash("c1", command)], [Text("done")]])
    try:
        assert await _turn(rt, session) == {"status": status, "checks": []}
    finally:
        await rt.shutdown()


async def test_an_edit_without_a_check_and_a_check_without_git(tmp_path, workspace):
    write = ToolCall("c1", "write", json.dumps({"path": "b.txt", "content": "x"}))
    rt, session = await _run(tmp_path, workspace, [[write], [Text("done")]])
    try:
        assert (await _turn(rt, session))["status"] == "none"
    finally:
        await rt.shutdown()
    rt, session = await _run(tmp_path, workspace, [[_bash("c1", "true unit")], [Text("done")]])
    try:
        check = (await _turn(rt, session))["checks"][0]
        assert (check["result"], check["stale"], check["commit"], check["dirty"]) == (P, None, None, None)
    finally:
        await rt.shutdown()


async def test_sub_agent_checks_reach_the_root_turn_and_events_report_staleness(tmp_path, workspace, monkeypatch):
    await asyncio.to_thread(_repository, workspace)
    monkeypatch.setattr(checks, "EVENT_S", 0.05)
    launch = ToolCall("p1", "session", json.dumps({"agent": "quick", "prompt": "test", "wait": True}))
    events = []
    rt = Runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"), Bus())
    _provide(Scripted([[launch], [_bash("c1", "true unit")], [Text("ok")], [Text("done")]]))
    project, _ = rt.store.project_for_path(str(workspace))
    session = rt.store.create_session(project, title="t", agent="orchestrate", model="scripted/m", permission="allow")

    async def listen():
        async for event in rt.bus.subscribe():
            events.append(event)

    listener = asyncio.create_task(listen())
    try:
        await until(lambda: rt.bus.subscriber_count)
        rt.prompt(session.id, "go")
        await until(lambda: not rt.turns and any(e["type"] == "turn.summary" and e["session_id"] == session.id for e in events))
        summary = next(e["data"] for e in events if e["type"] == "turn.summary" and e["session_id"] == session.id)
        (check,) = summary["checks"]["checks"]
        assert check["result"] == P and check["session_id"] != session.id and check["stale"] is False
        (workspace / "a.txt").write_text("changed")
        await until(lambda: any(e["type"] == "session.checks" for e in events))
        changed = next(e for e in events if e["type"] == "session.checks")
        assert changed["data"]["checks"]["checks"][0]["stale"] is True
    finally:
        listener.cancel()
        await rt.shutdown()
