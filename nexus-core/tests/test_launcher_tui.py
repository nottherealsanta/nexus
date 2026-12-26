"""`scripts/nexus tui` execs a current release build directly and leaves anything stale to `cargo run`."""

import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest

LAUNCHER = Path(__file__).resolve().parents[2] / "scripts" / "nexus"

pytestmark = pytest.mark.skipif(sys.platform == "win32" or not LAUNCHER.is_file(),
                                reason="the launcher is a POSIX shell script")


def _stub(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / "repo"
    (root / "scripts").mkdir(parents=True)
    shutil.copy(LAUNCHER, root / "scripts" / "nexus")
    source = root / "nexus-tui" / "src" / "main.rs"
    source.parent.mkdir(parents=True)
    source.write_text("fn main() {}\n")
    old = time.time() - 60
    os.utime(source, (old, old))
    _stub(root / "nexus-tui" / "target" / "release" / "nexus-tui", 'printf "BINARY %s\\n" "$*"')
    bindir = tmp_path / "bin"
    _stub(bindir / "uv", "true")
    _stub(bindir / "cargo", 'printf "CARGO %s\\n" "$*"')
    (tmp_path / "home").mkdir()
    env = {**os.environ, "HOME": str(tmp_path), "NEXUS10_HOME": str(tmp_path / "home"),
           "PATH": f"{bindir}:{os.environ['PATH']}", "NEXUS_CORE": "python"}
    env.pop("CARGO_TARGET_DIR", None)
    env.pop("NEXUS_LAUNCHER_CARGO", None)
    return root, source, env


def _run(root: Path, env: dict, *args: str) -> str:
    return subprocess.run([str(root / "scripts" / "nexus"), "tui", *args], capture_output=True, text=True,
                          env=env, check=True).stdout


def test_a_current_build_runs_without_cargo(repo):
    root, _, env = repo
    assert _run(root, env, "--dark") == "BINARY --dark\n"


def test_a_newer_source_goes_through_cargo(repo):
    root, source, env = repo
    os.utime(source, None)
    assert _run(root, env, "--dark") == (
        "› Rebuilding the TUI (sources changed)...\n"
        "CARGO run --quiet --release -- --dark\n")


def test_the_tui_starts_the_rust_core_by_default(repo):
    root, _, env = repo
    env.pop("NEXUS_CORE")
    core = root / "nexus-core"
    _stub(core / "sidecar" / ".venv" / "bin" / "python", "true")
    for name in ("crates", "nexus/builtin_agents", "nexus/inspector"):
        (core / name).mkdir(parents=True)
    for name in ("Cargo.toml", "Cargo.lock", "sidecar/uv.lock"):
        (core / name).write_text("")
    _stub(core / "target" / "release" / "nexus", "true")
    _stub(root / "nexus-tui" / "target" / "release" / "nexus-tui", 'printf "%s\\n" "$NEXUS_TUI_CORE_CMD"')
    assert _run(root, env).strip().endswith("/nexus-core/target/release/nexus")


def test_cargo_can_be_forced(repo):
    root, _, env = repo
    assert _run(root, {**env, "NEXUS_LAUNCHER_CARGO": "1"}) == (
        "› Rebuilding the TUI (sources changed)...\n"
        "CARGO run --quiet --release --\n")
