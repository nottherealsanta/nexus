"""The repo development launcher serves Rune's watched bundle, separate from the release build."""

import os
import shutil
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

import pytest

LAUNCHER = Path(__file__).resolve().parents[2] / "scripts" / "nexus"
HOST = LAUNCHER.parents[1] / "nexus-nsh" / "scripts" / "serve.mjs"

pytestmark = pytest.mark.skipif(sys.platform == "win32" or not shutil.which("node"), reason="needs POSIX and node")


def stub(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)


def test_dev_web_starts_watch_build_and_serves_it(tmp_path):
    root = tmp_path / "repo"
    (root / "scripts").mkdir(parents=True)
    shutil.copy(LAUNCHER, root / "scripts" / "nexus")
    (root / "nexus-core").mkdir()
    (root / "nexus-rune").mkdir()
    (root / "nexus-rune" / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "test"\n')
    (root / "nexus-rune" / "Cargo.lock").write_text('[[package]]\nname = "wasm-bindgen"\nversion = "1.0"\n')
    revision = "0123456789abcdef0123456789abcdef01234567"
    (root / "nexus-rune" / "Cargo.toml").write_text(
        f'[dependencies]\nrune = {{ git = "https://github.com/anomalyco/rune", rev = "{revision}" }}\n')
    (root / "nexus-rune" / "dist-dev").mkdir()
    (root / "nexus-rune" / "dist-dev" / ".stamp").write_text("old")
    (root / "nexus-nsh" / "scripts").mkdir(parents=True)
    shutil.copy(HOST, root / "nexus-nsh" / "scripts" / "serve.mjs")
    stub(root / "references" / "rune" / "scripts" / "web-build.sh", '''
printf '%s\\n' "$*" > "$TEST_ARGS"
printf '%s\\n' "$$" > "$TEST_WATCH_PID"
mkdir -p dist-dev
printf 'watched Rune' > dist-dev/index.html
printf 'first' > dist-dev/.stamp
while :; do sleep 1; done''')
    bindir = tmp_path / "bin"
    stub(bindir / "git", 'printf "%s\\n" "$*" >> "$TEST_GIT"')
    stub(bindir / "rustup", 'case "$1" in which) echo /usr/bin/cargo ;; *) exit 0 ;; esac')
    stub(bindir / "wasm-bindgen", 'echo "wasm-bindgen 1.0"')
    stub(bindir / "uv", f'if [ "$1" = python ]; then echo "{sys.executable}"; fi')
    home = tmp_path / "home"
    env = {**os.environ, "HOME": str(tmp_path), "NEXUS10_HOME": str(home), "NEXUS_NSH_NO_START": "1",
           "NEXUS_CORE": "python",
           "TEST_ARGS": str(tmp_path / "args"), "TEST_WATCH_PID": str(tmp_path / "watch-pid"),
           "TEST_GIT": str(tmp_path / "git"),
           "PATH": f"{bindir}:{os.environ['PATH']}"}
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    proc = subprocess.Popen([str(root / "scripts" / "nexus"), "dev", "web", "--no-open", "--port", str(port)],
                            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    try:
        deadline = time.monotonic() + 60
        while True:
            assert proc.poll() is None, "development launcher stopped"
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=1) as response:
                    body = response.read()
                break
            except (OSError, urllib.error.URLError):
                if time.monotonic() >= deadline:
                    pytest.fail("development host did not start")
                time.sleep(0.1)
        assert body == b"watched Rune"
        assert (tmp_path / "args").read_text().strip() == "nexus-rune --out dist-dev --dev --watch"
        # The build script comes from the Rune revision the client uses, or late-loaded files go missing.
        assert f"checkout --quiet {revision}" in (tmp_path / "git").read_text()
    finally:
        proc.terminate()
        proc.wait(timeout=10)
    with pytest.raises(ProcessLookupError):
        os.kill(int((tmp_path / "watch-pid").read_text()), 0)
