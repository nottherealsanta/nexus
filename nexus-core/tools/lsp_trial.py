"""The step 16.5 trial: agents with and without the `lsp` kernel function (plans/complete/25-release/16-lsp-kernel.md).

    uv run python tools/lsp_trial.py run --dry-run
    uv run python tools/lsp_trial.py run --mock              # offline; the whole matrix
    uv run python tools/lsp_trial.py run --live --limit 2    # real, billed model calls
    uv run python tools/lsp_trial.py report --out FILE

`--model REF` (repeatable, both commands) limits the trial to those models; the default is all of MODELS.

Each session is one child process with its own scratch NEXUS10_HOME, an in-process Core (no server, so no
automations, Manager, PWA or push), and a fresh checkout of the pinned commit in `lsp_trial_data/tasks.json`.

Arms: `on` sets `[lsp] enabled = true` and ships the `code` description unchanged. `off` sets it false and drops the
lsp paragraph from that description, in the child process only (what agents had before 16.3).

Credentials for `--live` (nothing is read from `~/.nexus`; see CREDENTIALS_HELP):
  OPENDESIGN_API_KEY, and CLAUDE_CODE_OAUTH_TOKEN (`--claude-auth env`) or `--claude-auth cli-profile`.
"""
from __future__ import annotations

import argparse
import ast
import asyncio
import dataclasses
import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

CORE = Path(__file__).resolve().parents[1]
REPO = CORE.parent
DATA = json.loads((Path(__file__).parent / "lsp_trial_data" / "tasks.json").read_text())
TASKS: dict[str, dict[str, Any]] = DATA["tasks"]
MODELS = ("claude/claude-sonnet-5-6", "opendesign/deepseek-v4.1-flash-eco")
ARMS = ("on", "off")
RUNS = 3
MAX_STEPS = 40
TIMEOUT_S = 600.0
RETRY_LIMIT_S = 60.0
MAX_CONSECUTIVE_INFRA = 2
SECRETS = ("CLAUDE_CODE_OAUTH_TOKEN", "OPENDESIGN_API_KEY")

CREDENTIALS_HELP = """--live needs, for the models being run:
  opendesign: export OPENDESIGN_API_KEY=<a Cloud Key made for this trial> (a static key; nothing rotates)
  claude:     export CLAUDE_CODE_OAUTH_TOKEN=<from `claude setup-token`> (used as is, never refreshed)
              or pass --claude-auth cli-profile to read Claude Code's own sign-in, read-only and never refreshed
              or pass --claude-auth nexus to use the access token of Nexus's own sign-in, in memory and never refreshed
Do not copy auth.json into a scratch home: a refresh there can rotate the token and sign the real Nexus out."""


class Infra(Exception):
    pass


# --- plan and results -------------------------------------------------------------------------------------------

def build_plan(mode: str) -> list[dict[str, Any]]:
    """48 sessions; the two arms of a cell are adjacent and take turns going first."""
    plan = []
    for run in range(1, RUNS + 1):
        for t, task in enumerate(TASKS):
            for m, model in enumerate(MODELS):
                for arm in ARMS if (run + t + m) % 2 else ARMS[::-1]:
                    plan.append({"key": f"{mode}:{model}:{task}:{arm}:{run}", "mode": mode, "model": model,
                                 "task": task, "arm": arm, "run": run})
    return plan


def selected_plan(mode: str, models: tuple[str, ...], tasks: tuple[str, ...] = tuple(TASKS),
                  runs: int = RUNS) -> list[dict[str, Any]]:
    return [item for item in build_plan(mode)
            if item["model"] in models and item["task"] in tasks and item["run"] <= runs]


def read_records(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    records = []
    for line in path.read_text().splitlines():
        try:
            records.append(json.loads(line))
        except ValueError:
            continue  # a line cut off by a killed run
    return records


def latest(records: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    return {r["key"]: r for r in records}


def append(path: Path, record: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a+b") as handle:
        if handle.seek(0, 2):
            handle.seek(-1, 2)
            if handle.read(1) != b"\n":
                handle.write(b"\n")
        handle.write(json.dumps(record, ensure_ascii=False).encode() + b"\n")


def pending(plan: list[dict[str, Any]], records: list[dict[str, Any]], retry_infra: bool) -> list[dict[str, Any]]:
    """A session that only has its `started` marker was cut off after it may have spent tokens: an infra failure."""
    done = latest(records)

    def wanted(key: str) -> bool:
        record = done.get(key)
        return record is None or (retry_infra and record.get("status") in ("infra_error", "started"))

    return [item for item in plan if wanted(item["key"])]


# --- grading ----------------------------------------------------------------------------------------------------

def parse_answer(text: str) -> dict[str, Any] | None:
    """The last JSON object in the answer."""
    decoder, found, end = json.JSONDecoder(), None, 0
    for match in re.finditer(r"\{", text):
        if match.start() < end:
            continue
        try:
            value, end = decoder.raw_decode(text, match.start())
        except ValueError:
            continue
        if isinstance(value, dict):
            found = value
    return found


def grade_locations(truth: dict[str, list[str]], text: str, root: str = "") -> dict[str, Any]:
    answer = parse_answer(text) or {}

    def clean(value: str) -> str:
        value = value.strip()
        if root:
            value = value.removeprefix(os.path.realpath(root) + "/").removeprefix(root + "/")
        return value.removeprefix("./")

    want = {(k, v) for k, values in truth.items() for v in values}
    got = {(k, clean(v)) for k in truth if isinstance(answer.get(k), list) for v in answer[k] if isinstance(v, str)}
    hit = len(want & got)
    return {"precision": hit / len(got) if got else 0.0, "recall": hit / len(want), "correct": want == got,
            "missing": sorted(f"{k} {v}" for k, v in want - got), "extra": sorted(f"{k} {v}" for k, v in got - want)}


def check_signature(truth: dict[str, Any], checkout: Path) -> list[str]:
    """The hidden static check: the parameter is required, and every caller passes the current text."""
    name, problems = truth["function"], []
    trees = {}
    for path in (checkout / "nexus-core" / "nexus").rglob("*.py"):
        try:
            trees[path.relative_to(checkout).as_posix()] = ast.parse(path.read_text())
        except (SyntaxError, UnicodeDecodeError) as error:
            problems.append(f"{path.name} does not parse: {error}")
    defs = [n for n in ast.walk(trees.get(truth["definition"], ast.Module([], [])))
            if isinstance(n, ast.FunctionDef) and n.name == name]
    if len(defs) != 1:
        return [*problems, f"{name} is not defined once"]
    args = defs[0].args
    positional = [a.arg for a in [*args.posonlyargs, *args.args]]
    keyword = [a.arg for a in args.kwonlyargs]
    if "mask" in positional:
        if positional.index("mask") != 1 or len(positional) - len(args.defaults) <= 1:
            problems.append("mask is not a required second parameter")
    elif "mask" not in keyword or args.kw_defaults[keyword.index("mask")] is not None:
        problems.append("mask is missing or has a default")

    counts: dict[str, int] = {}
    for rel, tree in trees.items():
        constants = {t.id: n.value.value for n in tree.body if isinstance(n, ast.Assign)
                     and isinstance(n.value, ast.Constant) for t in n.targets if isinstance(t, ast.Name)}
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            func = node.func
            if (func.id if isinstance(func, ast.Name) else getattr(func, "attr", None)) != name:
                continue
            counts[rel] = counts.get(rel, 0) + 1
            value = node.args[1] if len(node.args) == 2 else next(
                (k.value for k in node.keywords if k.arg == "mask"), None)
            passed = (value.value if isinstance(value, ast.Constant)
                      else constants.get(value.id, value.id) if isinstance(value, ast.Name) else None)
            if value is None:
                problems.append(f"{rel}:{node.lineno} does not pass mask")
            # An imported constant cannot be resolved statically; the probe and focused tests cover it.
            elif passed != truth["mask"] and not (isinstance(value, ast.Name) and passed == value.id):
                problems.append(f"{rel}:{node.lineno} changes the mask")
    for rel, expected in truth["calls"].items():
        if counts.get(rel, 0) < expected:
            problems.append(f"{rel} lost a call to {name}")
    return problems


def clean_env(home: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in SECRETS and not k.startswith(("NEXUS10_", "NEXUS_"))}
    env["NEXUS10_HOME"] = str(home)
    return env


def grade_signature(truth: dict[str, Any], checkout: Path, scratch: Path) -> dict[str, Any]:
    problems = check_signature(truth, checkout)
    if not problems:
        core = checkout / "nexus-core"
        # The agent's own test edits do not grade it.
        git(checkout, "checkout", "-q", "HEAD", "--", "nexus-core/tests")
        git(checkout, "clean", "-qfd", "--", "nexus-core/tests")
        env = {**clean_env(scratch / "grade-home"), "PYTHONPATH": str(core), "PYTHONDONTWRITEBYTECODE": "1"}
        probe = ("from nexus.llmhub.responses import redact_headers as f\n"
                 "assert f({'authorization':'x','a':'b'}, mask='#') == {'authorization':'#','a':'b'}")
        for label, command in (("mask is ignored", [sys.executable, "-c", probe]),
                               ("focused tests fail", [sys.executable, "-m", "pytest", "-q", "-p",
                                                       "no:cacheprovider", *truth["focused_tests"]])):
            try:
                ran = subprocess.run(command, cwd=core, env=env, capture_output=True, text=True, timeout=300,
                                     check=False)
            except subprocess.TimeoutExpired:
                problems.append(f"{label}: timed out")
                continue
            if ran.returncode:
                problems.append(f"{label}: {(ran.stdout + ran.stderr).strip()[-600:]}")
    return {"correct": not problems, "precision": None, "recall": None, "problems": problems}


# --- checkouts --------------------------------------------------------------------------------------------------

def git(cwd: Path, *args: str) -> str:
    ran = subprocess.run(["git", "-C", str(cwd), *args], capture_output=True, text=True, timeout=300, check=False)
    if ran.returncode:
        raise Infra(f"git {args[0]} failed: {ran.stderr.strip()[-400:]}")
    return ran.stdout.strip()


def tui_source(given: str | None) -> Path:
    main = Path(git(REPO, "rev-parse", "--path-format=absolute", "--git-common-dir")).parent
    for path in ([Path(given)] if given else [REPO / "nexus-tui", main / "nexus-tui"]):
        if (path / ".git").exists():
            return path.resolve()
    raise Infra("no local nexus-tui repository to clone; pass --tui-source")


def make_checkout(target: Path, tui: Path) -> None:
    """Only the pinned commits: no branches, remotes or later history (which holds this harness and its answers)."""
    for dest, source, sha in ((target, REPO, DATA["pin"]), (target / "nexus-tui", tui, DATA["tui_pin"])):
        dest.mkdir(parents=True, exist_ok=True)
        git(dest, "init", "-q")
        git(dest, "fetch", "-q", "--depth", "1", source.resolve().as_uri(), sha)
        git(dest, "checkout", "-q", "--detach", sha)
        (dest / ".git" / "FETCH_HEAD").unlink(missing_ok=True)  # names the source path


# --- the child: one session in a scratch Core -------------------------------------------------------------------

def mock_turns(spec: dict[str, Any]) -> list[Any]:
    from nexus.mock.dsl import call, calls, fail, hang, say

    if fault := spec.get("mock_fault"):  # tests only: a provider that keeps failing, or a model that keeps working
        return [fail("mock outage") if fault == "outage" else hang("still working")]
    task = TASKS[spec["task"]]
    path = {"type_trace": "nexus-tui/src/app/mcp.rs"}.get(spec["task"], "nexus-core/nexus/llmhub/auth/store.py")
    cell = (f"r = await lsp(action='symbols', path='{path}')\nprint(r['status'])\n"
            "print(len(await grep(pattern='auth', path='docs')))")
    turns: list[Any] = [calls(call("code", code=cell))]
    if task["kind"] == "signature":
        truth = task["truth"]
        edits = [call("edit", path=truth["definition"],
                      old_string='def redact_headers(headers: Mapping[str, str]) -> dict[str, str]:\n    return {k: ("***"',
                      new_string='def redact_headers(headers: Mapping[str, str], mask: str) -> dict[str, str]:\n'
                                 '    return {k: (mask')]
        for rel in truth["calls"]:
            text = (Path(spec["checkout"]) / rel).read_text()
            for old in ("redact_headers(headers)", "redact_headers(dict(response.headers))"):
                if old in text:
                    edits.append(call("edit", path=rel, old_string=old, new_string=old[:-1] + ', "***")',
                                      replace_all=True))
        return [*turns, calls(*edits), say("Done.")]
    return [*turns, say("```json\n" + json.dumps(task["truth"]) + "\n```")]


def sign_in_for_live(secrets: dict[str, str], claude_auth: str) -> None:
    """Hand the secrets to the sign-ins in memory: not in the environment the agent's shell inherits, not on disk."""
    from nexus.llmhub import auth

    if key := secrets.get("OPENDESIGN_API_KEY"):
        class TrialOpenDesign(auth.OpenDesignAuth):
            def _key(self) -> str | None:
                return key

        auth.SIGN_INS["opendesign"] = TrialOpenDesign
    if token := secrets.get("CLAUDE_CODE_OAUTH_TOKEN"):
        class TrialClaude(auth.ClaudeDirectAuth):
            def _token(self) -> str | None:
                return token

            def logged_in(self) -> bool:
                return True

        auth.SIGN_INS["claude"] = TrialClaude  # with no stored entry, headers() never refreshes
    elif claude_auth == "cli-profile":
        from nexus.llmhub.auth.claude import child_env
        from nexus.llmhub.auth.claude_direct import ENTRY
        from nexus.llmhub.auth.claude_direct_store import DirectStore

        env = child_env()
        store = DirectStore()
        with store.locked():
            store.write(ENTRY, {"source": "cli-profile", "profile": {
                k: env.get(k) for k in ("CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR")}})


def configure_core(spec: dict[str, Any]) -> None:
    """Scratch config and process-local patches; NEXUS10_HOME is already set."""
    from nexus import runtime, searchservice
    from nexus.config import ConfigFile
    from nexus.llmhub import catalog
    from nexus.provider_usage import UsageCache
    from nexus.push import PushService

    async def idle(self: Any) -> None:
        await asyncio.Event().wait()

    async def offline() -> dict[str, Any]:
        raise OSError("lsp_trial: catalog download disabled in mock mode")

    UsageCache.run = idle
    PushService._submit = lambda self, notification: None
    searchservice.startup = lambda: None
    runtime.MAX_STEPS = spec["max_steps"]
    if spec["mode"] == "mock":
        catalog._download = offline
    on = spec["arm"] == "on"
    if not on:
        def strip(tool: Any) -> Any:
            if tool.spec.name != "code":
                return tool
            text = "\n\n".join(p for p in tool.spec.description.split("\n\n") if not p.startswith("await lsp("))
            return dataclasses.replace(tool, spec=dataclasses.replace(tool.spec, description=text))

        runtime.DEFAULT_TOOLS = tuple(strip(tool) for tool in runtime.DEFAULT_TOOLS)

    text = (f"[lsp]\nenabled = {'true' if on else 'false'}\nmax_memory_mb = 8192\n")
    if spec.get("fake_lsp"):
        command = json.dumps([sys.executable, str(CORE / "tests" / "lsp_fake_server.py")])
        for language in ("python", "rust"):
            text += (f"[lsp.servers.{language}]\ncommand = {command}\nready = \"immediate\"\n"
                     "env = { FAKE_LOOKUP = \"1\" }\n")
    text += '[tools.permission]\n"read(*auth.json)" = "deny"\n'
    path = ConfigFile().path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def retry_totals(attempts: list[dict[str, Any]], now: float) -> tuple[int, float]:
    """Retries, and the seconds from each retried request's first attempt to the start of its last one (failed
    attempts and backoff). A retry still waiting, or one that failed too, counts up to now or its failure."""
    requests: dict[tuple[str, str], list[dict[str, Any]]] = {}
    for row in attempts:
        requests.setdefault((row["turn_id"], row["request_id"]), []).append(row)
    count, seconds = 0, 0.0
    for rows in requests.values():
        rows.sort(key=lambda row: row["attempt"])
        if len(rows) == 1:
            continue
        last = rows[-1]
        end = (now if last["status"] == "scheduled" else
               last["finished"] if last["status"] == "failed" and last["finished"] else last["started"])
        count += len(rows) - 1
        seconds += max(0.0, end - rows[0]["started"])
    return count, seconds


def outage_reason(capped: str | None, retry_s: float, last_was_retry: bool) -> str | None:
    """Why a capped session is the provider's failure rather than a wrong answer."""
    if capped != "time":
        return None
    if retry_s > RETRY_LIMIT_S:
        return f"hit the time cap after {retry_s:.0f} s of provider retries"
    return "hit the time cap while retrying the provider" if last_was_retry else None


async def run_session(spec: dict[str, Any], result: dict[str, Any]) -> None:
    import httpx

    from nexus.llmhub import catalog
    from nexus.server import build_app, make_runtime
    from nexus.store import Store

    ref = spec["model"]
    if spec["mode"] == "mock":
        from nexus.mock.dsl import Scenario
        from nexus.mock.scenarios import CATALOG

        CATALOG["lsp-trial"] = Scenario("lsp-trial", "trial", {"main": mock_turns(spec)})
        ref = "mock/lsp-trial"
    rt = make_runtime(Store())
    rt.background_requests = False  # no titles or other model calls outside the measured session
    nested: list[dict[str, Any]] = []
    publish, apublish = rt.bus.publish, rt.bus.apublish
    last_was_retry = False

    def seen(kind: str) -> None:
        nonlocal last_was_retry
        if kind in ("retry_scheduled", "retry_started", "retry_exhausted"):
            last_was_retry = True
        elif "delta" in kind or kind.startswith(("tool", "code.")):
            last_was_retry = False  # output from the model, or a tool running

    def record(kind: str, data: Any = None, **kwargs: Any) -> Any:
        seen(kind)
        if kind == "code.call":
            nested.append(data)
        return publish(kind, data, **kwargs)

    async def arecord(kind: str, data: Any = None, **kwargs: Any) -> Any:
        seen(kind)
        return await apublish(kind, data, **kwargs)

    rt.bus.publish = record  # type: ignore[method-assign]
    rt.bus.apublish = arecord  # type: ignore[method-assign]
    db = rt.store.db
    pids: set[int] = set()

    def note_servers() -> None:
        manager = rt._lsp_manager
        for entry in list(manager.entries.values()) if manager is not None else []:
            if entry.client is not None and entry.client.pid:
                pids.add(entry.client.pid)
        Path(spec["pidfile"]).write_text(json.dumps(sorted(pids)))

    def retries() -> tuple[int, float]:
        rows = db.execute("select turn_id, request_id, attempt, status, started, finished from turn_attempt")
        return retry_totals([dict(row) for row in rows.fetchall()], time.time())

    def steps() -> int:
        return db.execute("select count(*) from (select distinct turn_id, step from turn_request)").fetchone()[0]

    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=build_app(rt, token="trial", url="http://trial")),
                               base_url="http://trial", headers={"authorization": "Bearer trial"}, timeout=60)
    try:
        created = await client.post("/api/session", json={"directory": spec["checkout"], "permission": "allow",
                                                          "model": ref, "agent": "build"})
        if created.is_error:
            raise Infra(f"session: {created.status_code} {created.text[:400]}")
        root = created.json()["id"]
        snapshot = rt.snapshot_for(rt.session(root))
        definition = snapshot["tool_definitions"]
        result["code_description"] = definition["code"]["description"]
        result["prefix_chars"] = len(json.dumps(definition)) + len(str(snapshot.get("prompt", "")))
        started = time.monotonic()
        sent = await client.post(f"/api/session/{root}/prompt", json={"text": TASKS[spec["task"]]["prompt"]})
        if sent.is_error:
            raise Infra(f"prompt: {sent.status_code} {sent.text[:400]}")
        quiet, capped, retried = 0, None, None
        while quiet < 10:
            await asyncio.sleep(0.1)
            note_servers()
            for sid in list(rt.turns):
                rt.close_questions(sid, "no user is available in this run")
            over = ("steps" if steps() > spec["max_steps"] else
                    "time" if time.monotonic() - started > spec["timeout"] else None)
            if over:
                capped = over
                retried = retries()  # before the interrupt closes the attempts
                if reason := outage_reason(over, retried[1], last_was_retry):
                    result.update(status="infra_error", failure=reason)
                for sid in list(rt.turns):
                    await rt.interrupt(sid, reason=f"trial {over} cap")
                break
            quiet = 0 if rt.turns else quiet + 1
        result["wall_s"] = round(time.monotonic() - started - quiet * 0.1, 2)
        count, seconds = retried or retries()
        result.update(capped=capped, provider_retries=count, retry_wait_s=round(seconds, 2))

        errors, tools, models = [], {}, {}
        for (sid,) in db.execute("select id from session").fetchall():
            for turn in rt.store.turns_for_session(sid):
                if turn.get("error"):
                    errors.append({"turn": turn["status"], "error": turn["error"]})
                if turn["status"] == "failed" and not capped:
                    result["status"] = "infra_error"
            for model, row in rt.store.session_usage(sid)["models"].items():
                total = models.setdefault(model, dict.fromkeys(row, 0))
                for key, value in row.items():
                    total[key] += value or 0
            for message in (await client.get(f"/api/session/{sid}/message")).json():
                for part in message["parts"]:
                    if part["type"] == "tool_call":
                        tools[part["name"]] = tools.get(part["name"], 0) + 1
                    if part["type"] == "tool_result" and part.get("is_error"):
                        errors.append({"tool_result": str(part.get("output"))[:300]})
        statuses, lsp_calls = [], 0
        for item in nested:
            name = f"code.{item['tool']}"
            tools[name] = tools.get(name, 0) + 1
            if item.get("error"):
                errors.append({"nested": item["tool"], "error": str(item["error"])[:300]})
            if item["tool"] == "lsp":
                lsp_calls += 1
                try:
                    statuses.append(json.loads(item["output"])["status"])
                except (ValueError, KeyError, TypeError):
                    statuses.append("error")
        messages = (await client.get(f"/api/session/{root}/message")).json()
        answer = next((text for m in reversed(messages) if m.get("role") == "assistant"
                       if (text := "".join(p.get("text", "") for p in m["parts"] if p["type"] == "text"))), "")
        cost = None
        if spec["mode"] == "live":
            try:
                data, _ = await catalog.load()
                found = catalog.ledger_totals(data, models)["cost"]
                cost = found["total"] if found else None
            except Exception:  # noqa: BLE001 - an unknown price is not a failed run
                cost = None
        result.update({
            "steps": steps(), "answer": answer, "errors": errors[:40], "tool_calls": tools,
            "lsp_used": lsp_calls > 0, "lsp_statuses": statuses, "cost_usd": cost,
            **{f"{key}_tokens": sum(row.get(key, 0) for row in models.values())
               for key in ("input", "cached", "output")},
        })
        note_servers()
    finally:
        await client.aclose()
        await rt.shutdown()


def child() -> int:
    message = json.load(sys.stdin)
    spec, secrets = message["spec"], message["secrets"]
    sys.path.insert(0, str(CORE))
    result: dict[str, Any] = {"status": "ok"}
    try:
        configure_core(spec)
        if spec["mode"] == "live":
            sign_in_for_live(secrets, spec["claude_auth"])
        asyncio.run(run_session(spec, result))
    except Exception as error:  # noqa: BLE001 - every failure becomes a recorded infra error
        result["status"] = "infra_error"
        result["failure"] = f"{type(error).__name__}: {error}"[:1000]
    Path(spec["result"]).write_text(json.dumps(result))
    return 0


# --- the parent -------------------------------------------------------------------------------------------------

def alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def stop_group(pid: int) -> None:
    """Each pid given here leads its own process group and was started by this harness."""
    try:
        os.killpg(pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def run_one(item: dict[str, Any], options: argparse.Namespace, secrets: dict[str, str], tui: Path) -> dict[str, Any]:
    scratch = Path(tempfile.mkdtemp(prefix="lsp-trial-", dir=options.scratch)).resolve()
    record: dict[str, Any] = dict(item)
    leftovers: list[int] = []
    try:
        checkout = scratch / "repo"
        make_checkout(checkout, tui)
        spec = {**item, "checkout": str(checkout), "result": str(scratch / "result.json"),
                "pidfile": str(scratch / "pids.json"), "max_steps": options.max_steps, "timeout": options.timeout,
                "fake_lsp": options.fake_lsp, "claude_auth": options.claude_auth}
        if item["mode"] == "mock":
            spec["mock_fault"] = options.mock_fault
        env = clean_env(scratch / "home")
        if item["mode"] == "mock":
            env["NEXUS10_DEV"] = "1"
        with (scratch / "child.log").open("w") as log:
            process = subprocess.Popen([sys.executable, str(Path(__file__).resolve()), "_child"], cwd=CORE, env=env,
                                       stdin=subprocess.PIPE, stdout=log, stderr=log, text=True,
                                       start_new_session=True)
            try:
                process.communicate(json.dumps({"spec": spec, "secrets": secrets}), timeout=options.timeout + 180)
            except subprocess.TimeoutExpired:
                record["failure"] = "the child process hung and was killed"
            finally:
                if process.poll() is None:
                    stop_group(process.pid)
                    process.wait()
                pidfile = scratch / "pids.json"
                pids = json.loads(pidfile.read_text() or "[]") if pidfile.exists() else []
                leftovers = [pid for pid in pids if alive(pid)]
                for pid in leftovers:
                    stop_group(pid)
                record["lsp_server_pids"] = pids
        result = scratch / "result.json"
        if result.exists():
            record.update(json.loads(result.read_text()))
        else:
            record["status"] = "infra_error"
            record.setdefault("failure", (scratch / "child.log").read_text()[-1000:])
        record["leftover_servers"] = leftovers
        if record["status"] == "ok":
            task = TASKS[item["task"]]
            record["grade"] = (grade_signature(task["truth"], checkout, scratch) if task["kind"] == "signature" else
                               grade_locations(task["truth"], record.get("answer", ""), str(checkout)))
            if record.get("capped"):
                record["grade"]["correct"] = False
    except Exception as error:  # noqa: BLE001
        record["status"] = "infra_error"
        record["failure"] = f"{type(error).__name__}: {error}"[:1000]
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    return record


def nexus_token() -> str | None:
    """The access token of the real Nexus sign-in, read once. The refresh token stays where it is and is never used."""
    path = Path.home() / ".nexus" / "claude-direct" / "auth.json"
    try:
        entry = json.loads(path.read_text())["claude-direct"]
        return entry["access_token"] if entry["expires_at"] > time.time() + 6 * 3600 else None
    except (OSError, ValueError, KeyError, TypeError):
        return None


def preflight(options: argparse.Namespace, todo: list[dict[str, Any]], secrets: dict[str, str]) -> str | None:
    if options.live:
        models = {item["model"].split("/")[0] for item in todo}
        missing = []
        if "opendesign" in models and not secrets.get("OPENDESIGN_API_KEY"):
            missing.append("OPENDESIGN_API_KEY is not set")
        if "claude" in models and options.claude_auth != "cli-profile" and not secrets.get("CLAUDE_CODE_OAUTH_TOKEN"):
            missing.append("CLAUDE_CODE_OAUTH_TOKEN is not set" if options.claude_auth == "env" else
                           "Nexus has no Claude access token that is valid for the next 6 hours")
        if missing:
            return "; ".join(missing) + "\n" + CREDENTIALS_HELP
        if options.fake_lsp:
            return "--fake-lsp is for --mock only"
    if not options.fake_lsp and any(item["arm"] == "on" for item in todo):
        if shutil.which("ty") is None:
            return "ty is not installed; the `on` arm would measure nothing"
        rustup = shutil.which("rustup")
        found = shutil.which("rust-analyzer") if rustup is None else subprocess.run(
            [rustup, "which", "rust-analyzer"], capture_output=True, timeout=30, check=False).returncode == 0
        if not found:
            return "rust-analyzer is not installed; the `on` arm would measure nothing"
    return None


def command_run(options: argparse.Namespace) -> int:
    mode = "live" if options.live else "mock"
    selected = selected_plan(mode, options.models, options.tasks, options.runs)
    plan = selected[: options.limit]
    out = Path(options.out or Path.home() / "nexus-lsp-trial" / f"{mode}.jsonl").expanduser().resolve()
    records = read_records(out)
    if any(r.get("mode") != mode for r in records):
        print(f"{out} holds results of another mode; use another --out", file=sys.stderr)
        return 2
    todo = pending(plan, records, options.retry_infra)
    if options.dry_run:
        print(f"{len(plan)} sessions planned ({mode}), {len(todo)} to run, results in {out}")
        for item in plan:
            print(("run   " if item in todo else "done  ") + item["key"])
        return 0
    if not (options.live or options.mock):
        print("choose --mock (offline) or --live (real, billed model calls)", file=sys.stderr)
        return 2
    secrets = {name: os.environ.pop(name) for name in SECRETS if name in os.environ}
    if options.live and options.claude_auth == "nexus":
        secrets.pop("CLAUDE_CODE_OAUTH_TOKEN", None)
        if token := nexus_token():
            secrets["CLAUDE_CODE_OAUTH_TOKEN"] = token
    if problem := preflight(options, todo, secrets):
        print(problem, file=sys.stderr)
        return 2
    tui = tui_source(options.tui_source)
    infra_in_a_row, ran = 0, []
    for number, item in enumerate(todo, 1):
        append(out, {**item, "status": "started"})
        record = run_one(item, options, secrets, tui)
        append(out, record)
        ran.append(record)
        grade = record.get("grade", {})
        print(f"[{number}/{len(todo)}] {item['key']} {record['status']} correct={grade.get('correct')} "
              f"steps={record.get('steps')} {record.get('failure', '')[:200]}", flush=True)
        infra_in_a_row = infra_in_a_row + 1 if record["status"] == "infra_error" else 0
        if options.live and infra_in_a_row >= MAX_CONSECUTIVE_INFRA:
            reason = record.get("failure") or json.dumps(record.get("errors", []))[:600]
            print(f"STOPPED after {infra_in_a_row} consecutive infrastructure errors, {len(todo) - number} "
                  f"sessions not run. Last reason: {reason}", flush=True)
            break
    if ran:
        print(projection(ran, selected, latest(read_records(out))))
    failed = [r for r in latest(read_records(out)).values()
              if r["model"] in options.models and r.get("status") != "ok"]
    if failed:
        print(f"{len(failed)} infrastructure failures; repeat them only with --retry-infra")
    print(f"results: {out}")
    return 1 if failed else 0


# --- report -----------------------------------------------------------------------------------------------------

def projection(ran: list[dict[str, Any]], plan: list[dict[str, Any]], done: dict[str, dict[str, Any]]) -> str:
    """What this run's sessions used, and the same averages applied to the sessions with no record yet."""
    lines = ["", "Sessions run now (tokens include cached input in `input`):"]
    for record in ran:
        cost = record.get("cost_usd")
        lines.append(f"  {record['key']}: input={record.get('input_tokens', 0):,} "
                     f"cached={record.get('cached_tokens', 0):,} output={record.get('output_tokens', 0):,} "
                     f"cost={'unknown' if cost is None else f'${cost:.3f}'} {record['status']}")
    remaining = [item for item in plan if item["key"] not in done]
    models = tuple(dict.fromkeys(item["model"] for item in plan))
    measured = [r for r in done.values() if r["model"] in models and r.get("status") == "ok"]
    if not remaining or not measured:
        lines.append(f"{len(remaining)} sessions remain" + ("; no good session to project from" if remaining else ""))
        return "\n".join(lines)
    lines.append(f"Projection for the {len(remaining)} remaining sessions "
                 f"(rough: averages of {len(measured)} finished ones, tasks differ in size):")
    for model in models:
        left = sum(item["model"] == model for item in remaining)
        own = [r for r in measured if r["model"] == model]
        basis = own or measured
        tokens = " ".join(f"{k}={left * sum(r.get(f'{k}_tokens', 0) for r in basis) / len(basis):,.0f}"
                          for k in ("input", "cached", "output"))
        costs = [r["cost_usd"] for r in own if r.get("cost_usd") is not None]
        cost = f"${left * sum(costs) / len(costs):.2f}" if costs else "unknown"
        note = "" if own else " (not measured yet: tokens borrowed from the other model)"
        lines.append(f"  {model}: {left} sessions, {tokens} cost={cost}{note}")
    return "\n".join(lines)


def median(rows: list[dict[str, Any]], key: str) -> float | None:
    values = [r[key] for r in rows if r.get(key) is not None]
    return statistics.median(values) if values else None


def show(value: float | None, digits: int = 0) -> str:
    return "-" if value is None else f"{value:,.{digits}f}"


def decide(rows: list[dict[str, Any]], expected: int) -> dict[str, Any]:
    """Plan 16.5: no less correct, median steps on lookup tasks down >= 25%, control not worse."""
    def arm(name: str, lookup: bool | None = None) -> list[dict[str, Any]]:
        return [r for r in rows if r["arm"] == name and (lookup is None or TASKS[r["task"]]["lookup"] == lookup)]

    if len(rows) < expected:
        return {"verdict": "incomplete", "reason": f"{len(rows)} of {expected} sessions have results"}
    correct = {name: sum(r["grade"]["correct"] for r in arm(name)) for name in ARMS}
    worse = [task for task in TASKS
             if sum(r["grade"]["correct"] for r in arm("on") if r["task"] == task)
             < sum(r["grade"]["correct"] for r in arm("off") if r["task"] == task)]
    on, off = median(arm("on", True), "steps"), median(arm("off", True), "steps")
    drop = (off - on) / off if off else 0.0
    control = {name: (sum(r["grade"]["correct"] for r in arm(name, False)), median(arm(name, False), "steps"))
               for name in ARMS}
    checks = {
        "answers no less correct": not worse and correct["on"] >= correct["off"],
        "median lookup steps down >= 25%": drop >= 0.25,
        "control not worse": control["on"][0] >= control["off"][0] and control["on"][1] <= control["off"][1],
    }
    return {"verdict": "turn it on" if all(checks.values()) else "keep it off", "checks": checks,
            "correct": correct, "steps_on": on, "steps_off": off, "drop": drop, "worse_tasks": worse}


def report(records: list[dict[str, Any]], models: tuple[str, ...] = MODELS, tasks: tuple[str, ...] = tuple(TASKS),
           runs: int = RUNS) -> str:
    records = [r for r in records if r["model"] in models and r["task"] in tasks and r["run"] <= runs]
    if not records:
        return "No results."
    mode = records[0]["mode"]
    final = latest(records)
    rows = [r for r in final.values() if r.get("status") == "ok"]
    lines = []
    if mode == "mock":
        lines += ["**MOCK DATA: scripted model, not evidence about LSP.**", ""]
    header = ("| Task | Model | Arm | n | Correct | Precision | Recall | Steps (range) | Input | Cached | Output "
              "| Cost $ | Wall s | Used lsp |")
    lines += [header, "|" + "---|" * 14]
    unclear = []
    for task in TASKS:
        for model in models:
            cells = {arm: [r for r in rows if (r["task"], r["model"], r["arm"]) == (task, model, arm)]
                     for arm in ARMS}
            for arm, group in cells.items():
                if not group:
                    continue
                grades = [r["grade"] for r in group]
                spread = [r["steps"] for r in group]
                lines.append(
                    f"| {task} | {model.split('/')[1]} | {arm} | {len(group)} | "
                    f"{sum(g['correct'] for g in grades)}/{len(group)} | {show(median(grades, 'precision'), 2)} | "
                    f"{show(median(grades, 'recall'), 2)} | {show(median(group, 'steps'))} "
                    f"({min(spread)}-{max(spread)}) | " + " | ".join(
                        show(median(group, k)) for k in ("input_tokens", "cached_tokens", "output_tokens"))
                    + f" | {show(median(group, 'cost_usd'), 3)} | {show(median(group, 'wall_s'), 1)} | "
                    f"{sum(r['lsp_used'] for r in group)}/{len(group)} |")
            on, off = cells["on"], cells["off"]
            if on and off:
                overlap = (min(r["steps"] for r in off) <= max(r["steps"] for r in on)
                           and min(r["steps"] for r in on) <= max(r["steps"] for r in off))
                gap = abs(sum(r["grade"]["correct"] for r in on) - sum(r["grade"]["correct"] for r in off))
                if overlap or gap == 1:
                    unclear.append(f"{task}/{model.split('/')[1]}")
    result = decide(rows, len(selected_plan(mode, models, tasks, runs)))
    lines += ["", f"## Decision: {result['verdict']}"]
    if "reason" in result:
        lines.append(result["reason"])
    else:
        lines += [f"- {name}: {'yes' if ok else 'no'}" for name, ok in result["checks"].items()]
        lines.append(f"- correct on/off: {result['correct']['on']}/{result['correct']['off']}; lookup median steps "
                     f"on/off: {result['steps_on']}/{result['steps_off']} (drop {result['drop']:.0%})")
        if result["worse_tasks"]:
            lines.append(f"- less correct with lsp on: {', '.join(result['worse_tasks'])}")
    lines += ["", f"**{runs} runs per cell are too few to tell small differences.** "
              + (f"Too close to tell (step ranges overlap, or one run decides correctness): {', '.join(unclear)}."
                 if unclear else "No cell has overlapping step ranges or a one-run correctness gap.")]
    counts = {arm: (sum(bool(r.get("capped")) for r in rows if r["arm"] == arm),
                    sum(r["arm"] == arm and r.get("status") != "ok" for r in final.values())) for arm in ARMS}
    lines += ["", "Capped (graded as wrong) and infrastructure-error (excluded) sessions: " + "; ".join(
        f"{arm}: {capped} capped, {infra} infra" for arm, (capped, infra) in counts.items())]
    failed = sorted(r["key"] for r in final.values() if r.get("status") != "ok")
    if failed:
        lines += ["", "Infrastructure failures (excluded): " + ", ".join(failed)]
    return "\n".join(lines)


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = top.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run")
    mode = run.add_mutually_exclusive_group()
    mode.add_argument("--live", action="store_true", help="real, billed model calls")
    mode.add_argument("--mock", action="store_true", help="offline scripted model")
    run.add_argument("--dry-run", action="store_true", help="print the plan and run nothing")
    run.add_argument("--limit", type=int, help="only the first N sessions of the plan")
    run.add_argument("--retry-infra", action="store_true", help="repeat sessions that failed for infrastructure reasons")
    run.add_argument("--out", help="JSONL results (default ~/nexus-lsp-trial/<mode>.jsonl)")
    run.add_argument("--claude-auth", choices=("env", "cli-profile", "nexus"), default="env")
    run.add_argument("--tui-source", help="local nexus-tui repository to fetch the pinned commit from")
    run.add_argument("--fake-lsp", action="store_true", help="mock only: the test suite's fake language server")
    run.add_argument("--scratch", help="parent directory for scratch homes and checkouts")
    run.set_defaults(max_steps=MAX_STEPS, timeout=TIMEOUT_S, mock_fault=None)
    report_command = commands.add_parser("report")
    report_command.add_argument("--out", required=True)
    for command in (run, report_command):
        command.add_argument("--model", action="append", choices=MODELS, dest="models",
                             help="only this model (repeatable; default all)")
        command.add_argument("--task", action="append", choices=tuple(TASKS), dest="tasks",
                             help="only this task (repeatable; default all)")
        command.add_argument("--runs", type=int, choices=range(1, RUNS + 1), default=RUNS,
                             help=f"runs per task, model and arm (default {RUNS})")
    return top


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv == ["_child"]:
        return child()
    options = parser().parse_args(argv)
    options.models = tuple(m for m in MODELS if m in (options.models or MODELS))
    options.tasks = tuple(t for t in TASKS if t in (options.tasks or TASKS))
    if options.command == "report":
        print(report(read_records(Path(options.out).expanduser()), options.models, options.tasks, options.runs))
        return 0
    return command_run(options)


if __name__ == "__main__":
    raise SystemExit(main())
