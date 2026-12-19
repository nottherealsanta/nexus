#!/usr/bin/env python3
"""Paired outcomes-trial runner for Nexus plan 89 W5 (see eval/README.md).

Compares two Prime checkouts (before/after) by spawning each checkout's Core
with a fresh scratch home and HOME, driving one HTTP session per trial, and
grading the resulting workspace. Usage is read from the scratch nexus.db
(`turn_request`) and costed with models.dev prices already in Core.
"""

from __future__ import annotations

import argparse
import asyncio
import datetime
import fnmatch
import json
import math
import os
import shlex
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

EVAL_DIR = Path(__file__).resolve().parent
REPO_ROOT = EVAL_DIR.parent
CASES_DIR = EVAL_DIR / "cases"
RUNS_DIR = EVAL_DIR / "runs"
SHIM_DIR = EVAL_DIR / "scenarios_shim"
SCENARIOS_DIR = REPO_ROOT / "nexus-core" / "nexus" / "mock" / "scenarios"
DEFAULT_BEFORE = Path("/Users/santa/repos/nexus-p89-baseline")


# --- case parsing ----------------------------------------------------------


def parse_case(case_dir: Path) -> dict[str, Any]:
    """Read and validate `<case>/case.toml`."""
    path = case_dir / "case.toml"
    if not path.is_file():
        raise ValueError(f"{case_dir} has no case.toml")
    try:
        raw = tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        raise ValueError(f"{path}: invalid TOML: {exc}") from exc
    for key in ("prompt", "model", "grader"):
        value = raw.get(key)
        if not isinstance(value, str) or not value.strip():
            raise ValueError(f"{path}: missing or empty {key!r}")
    fixture = raw.get("fixture_dir", "fixture")
    if not isinstance(fixture, str) or not fixture.strip():
        raise ValueError(f"{path}: fixture_dir must be a non-empty string")
    fixture_dir = case_dir / fixture
    if not fixture_dir.is_dir():
        raise ValueError(f"{path}: fixture directory {fixture_dir} does not exist")
    wall = raw.get("wall_seconds", 300)
    requests = raw.get("max_requests", 40)
    if isinstance(wall, bool) or not isinstance(wall, (int, float)) or wall <= 0:
        raise ValueError(f"{path}: wall_seconds must be a positive number")
    if isinstance(requests, bool) or not isinstance(requests, int) or requests < 1:
        raise ValueError(f"{path}: max_requests must be a positive integer")
    agent = raw.get("agent", "build")
    permission = raw.get("permission", "allow")
    if not isinstance(agent, str) or not agent.strip():
        raise ValueError(f"{path}: agent must be a non-empty string")
    if permission not in ("ask", "allow"):
        raise ValueError(f"{path}: permission must be 'ask' or 'allow'")
    return {
        "name": case_dir.name,
        "path": case_dir,
        "prompt": raw["prompt"],
        "model": raw["model"],
        "grader": raw["grader"],
        "fixture_dir": fixture_dir,
        "wall_seconds": float(wall),
        "max_requests": requests,
        "agent": agent,
        "permission": permission,
    }


def select_cases(spec: str | None) -> list[dict[str, Any]]:
    available = sorted(p for p in CASES_DIR.iterdir() if p.is_dir() and (p / "case.toml").is_file())
    patterns = [part.strip() for part in (spec or "*").split(",") if part.strip()]
    chosen = []
    for directory in available:
        if any(fnmatch.fnmatch(directory.name, pattern) for pattern in patterns):
            chosen.append(parse_case(directory))
    if not chosen:
        names = ", ".join(p.name for p in available)
        raise ValueError(f"no cases match {spec!r}; available: {names}")
    return chosen


# --- usage and cost --------------------------------------------------------


def cost_usd(usage_by_model: dict[str, dict[str, int]], prices: dict[str, dict[str, float | None] | None]) -> float | None:
    """USD cost from token totals and models.dev prices (per million tokens)."""
    total = 0.0
    for ref, row in usage_by_model.items():
        price = prices.get(ref)
        if price is None or price.get("input") is None or price.get("output") is None:
            return None
        inp = int(row.get("input") or 0)
        cached = int(row.get("cached") or 0)
        out = int(row.get("output") or 0)
        cache_price = price.get("cache_read")
        if cache_price is None:
            cache_price = price["input"]
        total += max(0, inp - cached) * float(price["input"]) / 1e6
        total += max(0, cached) * float(cache_price) / 1e6
        total += out * float(price["output"]) / 1e6
    return total


def would_exceed(spent: float, estimate: float, max_usd: float | None) -> bool:
    """Whether starting another run could cross the ceiling."""
    if max_usd is None:
        return False
    return spent + estimate > max_usd + 1e-12


def next_budget(spent: float, estimate: float, cost: float | None) -> tuple[float, float]:
    """Update spent and the one-run estimate after a run; unknown cost blocks the next run."""
    if cost is None:
        return spent, math.inf
    return spent + cost, max(estimate, cost)


def extract_usage(db_path: Path) -> dict[str, Any]:
    """Read turn_request usage from a scratch Nexus database."""
    result: dict[str, Any] = {
        "requests": 0, "input": 0, "cached": 0, "output": 0, "reasoning": 0,
        "missing_usage": 0, "has_cached_usage": False, "by_model": {}, "per_session": {},
        "request_errors": [], "first_request_failed": False,
    }
    if not db_path.exists():
        return result
    try:
        db = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2.0)
    except sqlite3.Error:
        return result
    try:
        rows = db.execute(
            "select session_id, model, status, error, input_tokens, cached_input_tokens, output_tokens, reasoning_tokens"
            " from turn_request order by started, id"
        ).fetchall()
    except sqlite3.Error:
        rows = []
    finally:
        db.close()
    for index, (session_id, model, status, error_raw, inp, cached, out, reasoning) in enumerate(rows):
        parsed_error: Any = None
        if error_raw:
            try:
                parsed_error = json.loads(error_raw)
            except (TypeError, ValueError):
                parsed_error = error_raw
        if status == "failed" or error_raw:
            message = _request_error_message(parsed_error if parsed_error is not None else error_raw)
            result["request_errors"].append({
                "index": index, "session_id": session_id, "status": status,
                "error": parsed_error if parsed_error is not None else error_raw, "message": message,
            })
            if index == 0:
                result["first_request_failed"] = True
        result["requests"] += 1
        ref = model or "unknown"
        if inp is None or out is None:
            result["missing_usage"] += 1
        if cached is not None:
            result["has_cached_usage"] = True
        inp_n = int(inp or 0)
        cached_n = int(cached or 0)
        out_n = int(out or 0)
        reasoning_n = int(reasoning or 0)
        result["input"] += inp_n
        result["cached"] += cached_n
        result["output"] += out_n
        result["reasoning"] += reasoning_n
        model_row = result["by_model"].setdefault(
            ref, {"requests": 0, "input": 0, "cached": 0, "output": 0}
        )
        model_row["requests"] += 1
        model_row["input"] += inp_n
        model_row["cached"] += cached_n
        model_row["output"] += out_n
        session_row = result["per_session"].setdefault(
            session_id, {"session_id": session_id, "requests": 0, "input": 0, "cached": 0, "output": 0}
        )
        session_row["requests"] += 1
        session_row["input"] += inp_n
        session_row["cached"] += cached_n
        session_row["output"] += out_n
    return result


def _request_error_message(error: Any) -> str:
    if isinstance(error, dict):
        kind = error.get("kind")
        message = error.get("message") or error
        return f"{kind}: {message}" if kind and not str(message).startswith(f"{kind}:") else str(message)
    return str(error)


def private_mkdir(path: Path) -> None:
    """Create a scratch directory owner-only (0700), even if it already existed."""
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(path, 0o700)


def load_catalog_data(scratch_home: Path) -> dict[str, Any]:
    """Load models.dev catalog data through Core's catalog for the scratch home."""
    try:
        from nexus.llmhub import catalog
    except Exception:
        return {}
    old = os.environ.get("NEXUS10_HOME")
    os.environ["NEXUS10_HOME"] = str(scratch_home)
    try:
        data, _ = asyncio.run(catalog.load())
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}
    finally:
        if old is None:
            os.environ.pop("NEXUS10_HOME", None)
        else:
            os.environ["NEXUS10_HOME"] = old


def prices_for_refs(refs: set[str], scratch_home: Path) -> dict[str, dict[str, float | None] | None]:
    """models.dev prices for each provider/model ref; None when unknown."""
    prices: dict[str, dict[str, float | None] | None] = {}
    needs_catalog = [ref for ref in refs if ref and not ref.startswith("mock/")]
    data: dict[str, Any] = {}
    catalog = None
    if needs_catalog:
        data = load_catalog_data(scratch_home)
        try:
            from nexus.llmhub import catalog as catalog_module
            catalog = catalog_module
        except Exception:
            catalog = None
    for ref in refs:
        if ref.startswith("mock/"):
            prices[ref] = {"input": 0.0, "output": 0.0, "cache_read": 0.0}
            continue
        if catalog is None or "/" not in ref:
            prices[ref] = None
            continue
        provider, _, model_id = ref.partition("/")
        try:
            info = next((m for m in catalog.models_for(data, provider) if m.id == model_id), None)
        except Exception:
            info = None
        if info is None or info.input_cost is None or info.output_cost is None:
            prices[ref] = None
        else:
            prices[ref] = {
                "input": info.input_cost,
                "output": info.output_cost,
                "cache_read": info.cache_read_cost,
            }
    return prices


# --- HTTP and Core process -------------------------------------------------


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def tool_environment(real_home: Path, env: dict[str, str]) -> tuple[str, dict[str, str | None]]:
    """PATH and resolved tools for the spawned Core, using the user's own environment.

    The real HOME keeps `rg`, cargo and rustup visible even though the Core runs
    with a scratch HOME; both revisions receive the identical PATH and tools.
    """
    if not env.get("CARGO_HOME"):
        env["CARGO_HOME"] = str(real_home / ".cargo")
    if not env.get("RUSTUP_HOME"):
        env["RUSTUP_HOME"] = str(real_home / ".rustup")
    original = env.get("PATH", "")
    dirs = [part for part in original.split(os.pathsep) if part]
    candidates = [
        str(real_home / ".local" / "bin"),
        str(Path(env["CARGO_HOME"]) / "bin"),
        "/opt/homebrew/bin",
        "/usr/local/bin",
    ]
    for directory in candidates:
        if directory not in dirs and Path(directory).is_dir():
            dirs.append(directory)
    path = os.pathsep.join(dirs)
    tools = {name: shutil.which(name, path=path) for name in ("rg", "cargo", "rustc", "uv")}
    return path, tools


def core_environment(nexus_home: Path, user_home: Path, port: int, model: str) -> tuple[dict[str, str], dict[str, str | None]]:
    """Environment for a spawned Core: scratch HOME, real tools/providers preserved."""
    env = os.environ.copy()
    env.pop("VIRTUAL_ENV", None)
    real_home = Path(os.environ.get("HOME") or str(Path.home()))
    core_path, core_tools = tool_environment(real_home, env)
    # Isolate Rust build artifacts per run, even when the workspace inherits a
    # repository .cargo/config.toml with a shared build-dir (plan 36).
    env["CARGO_BUILD_BUILD_DIR"] = str(nexus_home.parent / "cargo-build")
    env["HOME"] = str(user_home)
    env["NEXUS10_HOME"] = str(nexus_home)
    env["XDG_CONFIG_HOME"] = str(user_home / ".config")
    env["XDG_CACHE_HOME"] = str(user_home / ".cache")
    env["NEXUS_PORT"] = str(port)
    env["PATH"] = core_path
    pythonpath = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = str(SHIM_DIR) + (os.pathsep + pythonpath if pythonpath else "")
    env["NEXUS_EVAL_SCENARIOS"] = str(SCENARIOS_DIR)
    if model.startswith("mock/"):
        env["NEXUS10_DEV"] = "1"
    else:
        env.pop("NEXUS10_DEV", None)
    return env, core_tools


class Client:
    def __init__(self, base_url: str, token: str):
        self.base_url = base_url.rstrip("/")
        self.token = token

    def request(self, method: str, path: str, body: dict[str, Any] | None = None, timeout: float = 30.0) -> Any:
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.base_url + path, data=data, method=method)
        if data is not None:
            req.add_header("content-type", "application/json")
        if self.token:
            req.add_header("authorization", f"Bearer {self.token}")
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                raw = response.read()
                if not raw:
                    return None
                return json.loads(raw)
        except urllib.error.HTTPError as exc:
            detail = exc.read().decode("utf-8", "replace")
            raise RuntimeError(f"{method} {path}: HTTP {exc.code}: {detail}") from None


def wait_for_core(proc: subprocess.Popen[Any], home: Path, port: int, log_path: Path, timeout: float = 90.0) -> Client:
    info_path = home / "daemon.json"
    deadline = time.monotonic() + timeout
    last_error = "daemon.json not written"
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            tail = ""
            if log_path.exists():
                tail = log_path.read_text(encoding="utf-8", errors="replace")[-3000:]
            raise RuntimeError(f"Core exited during startup (status {proc.returncode}):\n{tail}")
        if info_path.exists():
            try:
                info = json.loads(info_path.read_text(encoding="utf-8"))
                client = Client(info["url"], info.get("token") or "")
                client.request("GET", "/api/info", timeout=2.0)
                return client
            except Exception as exc:  # noqa: BLE001 - keep polling while it starts
                last_error = str(exc)
        time.sleep(0.15)
    tail = log_path.read_text(encoding="utf-8", errors="replace")[-3000:] if log_path.exists() else ""
    raise RuntimeError(f"Core did not answer on port {port} within {timeout:.0f}s ({last_error}):\n{tail}")


def stop_process(proc: subprocess.Popen[Any]) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            pass


def tree_nodes(node: dict[str, Any]) -> list[dict[str, Any]]:
    out = [node]
    for child in node.get("children") or []:
        out.extend(tree_nodes(child))
    return out


def final_answer_from(client: Client, session_id: str) -> str:
    try:
        messages = client.request("GET", f"/api/session/{session_id}/message", timeout=10.0)
    except Exception:
        return ""
    answer = ""
    if isinstance(messages, list):
        for message in messages:
            if not isinstance(message, dict) or message.get("role") != "assistant":
                continue
            parts = message.get("parts") or []
            pieces = []
            for part in parts:
                if isinstance(part, dict) and part.get("type") in ("text", None) and isinstance(part.get("text"), str):
                    pieces.append(part["text"])
            if pieces:
                answer = "".join(pieces)
    return answer


def run_trial(case: dict[str, Any], rev: str, core: Path, model: str, rep: int, out_root: Path) -> dict[str, Any]:
    label = rev if rep == 1 else f"{rev}-r{rep}"
    run_dir = out_root / case["name"] / label
    if run_dir.exists():
        shutil.rmtree(run_dir)
    workspace = run_dir / "workspace"
    nexus_home = run_dir / "nexus-home"
    user_home = run_dir / "user-home"
    run_dir.mkdir(parents=True, exist_ok=True)
    shutil.copytree(case["fixture_dir"], workspace, copy_function=shutil.copy)
    for sub in (nexus_home, user_home, user_home / ".config", user_home / ".cache"):
        private_mkdir(sub)
    (nexus_home / "config.toml").write_text("[tools]\nshared_rust_builds = false\n", encoding="utf-8")
    subprocess.run(["git", "init", "-q"], cwd=workspace, check=True, capture_output=True, text=True)
    subprocess.run(["git", "add", "-A"], cwd=workspace, check=True, capture_output=True, text=True)
    subprocess.run(
        ["git", "-c", "user.name=eval", "-c", "user.email=eval@example.invalid", "commit", "-q", "-m", "fixture"],
        cwd=workspace, check=True, capture_output=True, text=True,
    )
    log_path = run_dir / "core.log"
    port = free_port()
    env, core_tools = core_environment(nexus_home, user_home, port, model)
    core_project = core / "nexus-core"
    command = [
        "uv", "run", "--project", str(core_project), "python", "-m", "nexus", "serve",
        "--host", "127.0.0.1", "--port", str(port),
    ]
    started_at = datetime.datetime.now(datetime.timezone.utc).isoformat()
    wall_start = time.monotonic()
    proc = None
    final_answer = ""
    timed_out = False
    requests_capped = False
    session_id = ""
    error = ""
    result: dict[str, Any] = {}
    try:
        with open(log_path, "w", encoding="utf-8") as log_file:
            proc = subprocess.Popen(
                command, cwd=str(workspace), env=env, stdin=subprocess.DEVNULL,
                stdout=log_file, stderr=subprocess.STDOUT, start_new_session=True,
            )
        client = wait_for_core(proc, nexus_home, port, log_path)
        project = client.request("POST", "/api/project", {"path": str(workspace), "name": f"eval {case['name']}"})
        session = client.request("POST", "/api/session", {
            "project": project["id"], "model": model, "agent": case["agent"],
            "permission": case["permission"], "title": f"eval {case['name']}",
        })
        session_id = session["id"]
        client.request("POST", f"/api/session/{session_id}/prompt", {"text": case["prompt"], "mode": "send"})
        deadline = wall_start + case["wall_seconds"]
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                error = f"Core exited during run (status {proc.returncode})"
                break
            usage_now = extract_usage(nexus_home / "nexus.db")
            if usage_now["requests"] > case["max_requests"]:
                requests_capped = True
                try:
                    client.request("POST", f"/api/session/{session_id}/interrupt", timeout=5.0)
                except Exception:
                    pass
                break
            try:
                tree = client.request("GET", f"/api/session/{session_id}/tree", timeout=10.0)
                turns = client.request("GET", f"/api/session/{session_id}/turn", timeout=10.0)
            except Exception:
                time.sleep(0.25)
                continue
            nodes = tree_nodes(tree)
            all_idle = all(node.get("status") == "idle" for node in nodes)
            turn_list = turns.get("turns") if isinstance(turns, dict) else None
            turn_done = bool(turn_list) and all(t.get("status") != "running" for t in turn_list)
            if all_idle and turn_done:
                break
            time.sleep(0.2)
        else:
            timed_out = True
        if time.monotonic() >= deadline and not (timed_out or requests_capped or error):
            timed_out = True
        try:
            final_answer = final_answer_from(client, session_id) if session_id else ""
        except Exception:
            final_answer = ""
    except Exception as exc:  # noqa: BLE001 - recorded as a failed trial
        error = f"{type(exc).__name__}: {exc}"
    finally:
        if proc is not None:
            stop_process(proc)
    wall_seconds = time.monotonic() - wall_start
    answer_path = run_dir / "final_answer.txt"
    answer_path.write_text(final_answer, encoding="utf-8")
    grader_env = os.environ.copy()
    grader_env["EVAL_WORKSPACE"] = str(workspace)
    grader_env["EVAL_FINAL_ANSWER"] = str(answer_path)
    grader_env["PATH"] = os.path.dirname(sys.executable) + os.pathsep + grader_env.get("PATH", "")
    grader_env.pop("NEXUS10_HOME", None)
    for key in ("CARGO_HOME", "RUSTUP_HOME", "CARGO_BUILD_BUILD_DIR"):
        if key in env:
            grader_env[key] = env[key]
    grader_cmd = case["grader"].replace("{workspace}", shlex.quote(str(workspace)))
    try:
        graded = subprocess.run(
            grader_cmd, shell=True, cwd=str(case["path"]), env=grader_env,
            text=True, capture_output=True, timeout=max(300.0, case["wall_seconds"]),
        )
        grade = {
            "command": grader_cmd, "returncode": graded.returncode,
            "stdout": graded.stdout[-100000:], "stderr": graded.stderr[-100000:],
        }
    except Exception as exc:  # noqa: BLE001
        grade = {"command": grader_cmd, "returncode": 127, "stdout": "", "stderr": str(exc)}
    usage = extract_usage(nexus_home / "nexus.db")
    if usage["requests"] > case["max_requests"]:
        requests_capped = True
    request_errors = usage["request_errors"]
    first_request_failed = bool(usage["first_request_failed"])
    if request_errors:
        messages = "; ".join(item["message"] for item in request_errors)
        error = f"{error}; {messages}" if error else messages
    refs = set(usage["by_model"])
    prices = prices_for_refs(refs, nexus_home) if refs else {}
    cost = cost_usd(usage["by_model"], prices) if refs else 0.0
    graded_pass = grade["returncode"] == 0
    passed = graded_pass and not timed_out and not requests_capped and not error and not request_errors
    outcome = "error" if (error or request_errors) else ("pass" if passed else "fail")
    try:
        core_commit = subprocess.run(
            ["git", "-C", str(core), "rev-parse", "HEAD"], capture_output=True, text=True, check=False
        ).stdout.strip()
    except Exception:
        core_commit = ""
    result = {
        "case": case["name"],
        "rev": rev,
        "rep": rep,
        "core": str(core),
        "core_commit": core_commit,
        "model": model,
        "prompt": case["prompt"],
        "outcome": outcome,
        "graded_pass": graded_pass,
        "timed_out": timed_out,
        "requests_capped": requests_capped,
        "error": error,
        "request_errors": request_errors,
        "first_request_failed": first_request_failed,
        "core_tools": core_tools,
        "cargo_home": env.get("CARGO_HOME"),
        "rustup_home": env.get("RUSTUP_HOME"),
        "cargo_build_dir": env.get("CARGO_BUILD_BUILD_DIR"),
        "wall_seconds": round(wall_seconds, 3),
        "started_at": started_at,
        "requests": usage["requests"],
        "input_tokens": usage["input"],
        "cached_tokens": usage["cached"],
        "has_cached_usage": usage["has_cached_usage"],
        "output_tokens": usage["output"],
        "reasoning_tokens": usage["reasoning"],
        "missing_usage": usage["missing_usage"],
        "by_model": usage["by_model"],
        "sessions": list(usage["per_session"].values()),
        "cost_usd": cost,
        "prices": prices,
        "grade": grade,
        "final_answer": final_answer,
        "session_id": session_id,
        "scratch_home": str(nexus_home),
        "workspace": str(workspace),
        "core_log": str(log_path),
    }
    (run_dir / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    return result


def summary_table(results: list[dict[str, Any]]) -> str:
    lines = [
        "| case | rev | rep | pass | requests | input | cached | output | wall s |",
        "| --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |",
    ]
    for row in results:
        cached = f"{row['cached_tokens']:,}" if row.get("has_cached_usage") else "n/a"
        lines.append(
            f"| {row['case']} | {row['rev']} | {row['rep']} | {'yes' if row['outcome'] == 'pass' else 'no'} | "
            f"{row['requests']} | {row['input_tokens']:,} | {cached} | {row['output_tokens']:,} | "
            f"{row['wall_seconds']:.2f} |"
        )
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", default="*", help="comma-separated case names or glob patterns (default: all)")
    parser.add_argument("--core-before", type=Path, default=DEFAULT_BEFORE,
                        help=f"pre-change Prime checkout (default: {DEFAULT_BEFORE})")
    parser.add_argument("--core-after", type=Path, default=REPO_ROOT,
                        help="post-change Prime checkout (default: this checkout)")
    parser.add_argument("--reps", type=int, default=1, help="repetitions per case and revision (default: 1)")
    parser.add_argument("--provider-model", default=None, help="override the case model for every run")
    parser.add_argument("--max-usd", type=float, default=None,
                        help="hard ceiling across runs; stop before spent + one-run estimate exceeds it")
    args = parser.parse_args(argv)
    if args.reps < 1:
        parser.error("--reps must be at least 1")
    if args.max_usd is not None and args.max_usd < 0:
        parser.error("--max-usd must not be negative")
    if not (args.core_before / "nexus-core").is_dir():
        parser.error(f"--core-before is not a Prime checkout: {args.core_before}")
    if not (args.core_after / "nexus-core").is_dir():
        parser.error(f"--core-after is not a Prime checkout: {args.core_after}")
    try:
        cases = select_cases(args.cases)
    except ValueError as exc:
        parser.error(str(exc))
    timestamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_root = RUNS_DIR / timestamp
    suffix = 2
    while out_root.exists():
        out_root = RUNS_DIR / f"{timestamp}-{suffix}"
        suffix += 1
    out_root.mkdir(parents=True, exist_ok=True)
    results: list[dict[str, Any]] = []
    spent = 0.0
    estimate = 0.0
    stopped_for_budget = False
    first_request_aborted = False
    for case in cases:
        model = args.provider_model or case["model"]
        for rep in range(1, args.reps + 1):
            for rev, core in (("before", args.core_before), ("after", args.core_after)):
                if would_exceed(spent, estimate, args.max_usd):
                    print(
                        f"Budget stop before {case['name']} {rev} rep {rep}: "
                        f"spent ${spent:.4f} + estimate ${estimate:.4f} exceeds ${args.max_usd:.4f}"
                    )
                    stopped_for_budget = True
                    break
                print(f"Running {case['name']} {rev} rep {rep} ({model})...", flush=True)
                row = run_trial(case, rev, core, model, rep, out_root)
                results.append(row)
                cost = row["cost_usd"]
                spent, estimate = next_budget(spent, estimate, cost)
                cached = f"{row['cached_tokens']:,}" if row["has_cached_usage"] else "n/a"
                if row["outcome"] == "error":
                    print(
                        f"  ERROR  requests={row['requests']} input={row['input_tokens']:,} cached={cached} "
                        f"output={row['output_tokens']:,} wall={row['wall_seconds']:.2f}s cost={cost} "
                        f"error={row['error']}",
                        flush=True,
                    )
                else:
                    print(
                        f"  {'pass' if row['outcome'] == 'pass' else 'FAIL'}  "
                        f"requests={row['requests']} input={row['input_tokens']:,} cached={cached} "
                        f"output={row['output_tokens']:,} wall={row['wall_seconds']:.2f}s cost={cost}",
                        flush=True,
                    )
                if row["outcome"] == "error" and row.get("first_request_failed"):
                    print(
                        f"Aborting trial: first request failed for {case['name']} {rev} rep {rep}: {row['error']}",
                        flush=True,
                    )
                    first_request_aborted = True
                    break
            if stopped_for_budget or first_request_aborted:
                break
        if stopped_for_budget or first_request_aborted:
            break
    table = summary_table(results)
    note = ""
    if any(not row.get("has_cached_usage") for row in results):
        note = "\n\nCached tokens are `n/a` where the provider did not report cache reads (the mock provider omits them).\n"
    if results and all(str(row.get("model", "")).startswith("mock/") for row in results):
        note += (
            "\n\nMock provider note: its two-value `Usage` is stored positionally, so its heuristic output"
            " count appears in `cached_input_tokens` and `output_tokens` is 0. There are no real cache reads;\n"
            "compare `input` between revisions.\n"
        )
    (out_root / "summary.md").write_text(
        f"# Outcomes trial {timestamp}\n\nModel override: {args.provider_model or '(case models)'}\n\n{table}{note}",
        encoding="utf-8",
    )
    (out_root / "results.json").write_text(json.dumps(results, indent=2), encoding="utf-8")
    print(f"\nOutputs: {out_root}")
    print(table)
    if stopped_for_budget:
        return 2
    if first_request_aborted:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
