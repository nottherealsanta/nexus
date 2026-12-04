"""Locate and run the installed NSH web host."""
from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import webbrowser
from pathlib import Path


def bundle_path() -> Path:
    override = os.environ.get("NEXUS_WEB_DIR")
    if override:
        candidates = [Path(override).expanduser()]
    else:
        prefix = os.environ.get("PREFIX")
        candidates = ([Path(prefix)] if prefix else [Path(sys.argv[0]).absolute().parent.parent, Path.home() / ".local"])
        candidates = [p / "share/nexus/web" for p in candidates]
    for path in candidates:
        if (path / "serve.mjs").is_file() and (path / "Nexus/index.html").is_file():
            return path.resolve()
    raise ValueError("NSH web bundle not found. Install a release that includes the web client, "
                     "or set NEXUS_WEB_DIR to the bundle directory (or PREFIX to its install prefix).")


def node_path() -> str | None:
    home = Path.home()
    candidates = [shutil.which("node")]
    nvm = Path(os.environ.get("NVM_DIR", home / ".nvm")) / "versions/node"
    versions = sorted(nvm.glob("v*/bin/node"),
                      key=lambda p: tuple(int(x) for x in re.findall(r"\d+", p.parent.parent.name)), reverse=True)
    candidates.extend(str(p) for p in versions)
    candidates.extend(str(p) for p in [home / ".volta/bin/node", home / ".local/share/fnm/aliases/default/bin/node",
                                       Path("/opt/homebrew/bin/node"), Path("/usr/local/bin/node")])
    for candidate in candidates:
        if not candidate:
            continue
        try:
            result = subprocess.run([candidate, "--version"], capture_output=True, text=True, timeout=5, check=True)
            match = re.match(r"v?(\d+)\.", result.stdout.strip())
            if match and int(match.group(1)) >= 22:
                return candidate
        except (OSError, subprocess.SubprocessError):
            continue
    return None


def run(port: int | None, allow_hosts: list[str], open_browser: bool) -> int:
    bundle = bundle_path()
    node = node_path()
    if not node:
        raise ValueError("Node.js 22 or newer is required for nexus web; install it from https://nodejs.org/ or with nvm.")
    from . import daemon

    daemon.ensure()
    command = [node, str(bundle / "serve.mjs"), "--static", str(bundle / "Nexus")]
    if port is not None:
        command += ["--port", str(port)]
    for host in allow_hosts:
        command += ["--allow-host", host]
    url = f"http://127.0.0.1:{port if port is not None else os.environ.get('NEXUS_NSH_PORT', '4820')}"
    print(f"NSH web: {url}", flush=True)
    if open_browser:
        webbrowser.open(url)
    try:
        return subprocess.call(command)
    except KeyboardInterrupt:
        return 130
