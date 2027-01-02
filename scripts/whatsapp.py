#!/usr/bin/env python3
"""Run the WhatsApp bridge (github.com/nottherealsanta/nexus-whatsapp) for this Nexus home, from launchd.

  nexus whatsapp link      show a QR code to link a phone, then start the bridge
  nexus whatsapp start     build and install the bridge, and keep it running: at login and after a crash
  nexus whatsapp stop      stop it until the next start
  nexus whatsapp status    whether it runs, is linked and reaches Core
  nexus whatsapp logs      follow its log
  nexus whatsapp unlink    stop it, remove this linked device from the account and delete its keys

The bridge's source is a checkout at nexus-whatsapp in this repository or next to it ($NEXUS_WHATSAPP_SRC to name
another). The running copy is $NEXUS10_HOME/bin/nexus-whatsapp, so a build never changes a running bridge. The WhatsApp
keys are in $NEXUS10_HOME/whatsapp.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import plistlib
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_HOME = Path.home() / ".nexus"
HOME = Path(os.environ.get("NEXUS10_HOME") or DEFAULT_HOME).expanduser().resolve()
BINARY = HOME / "bin" / "nexus-whatsapp"
LOG = HOME / "logs" / "whatsapp.log"
LOG_LIMIT = 5 << 20
# Each home has its own service, so a scratch home never replaces the real one.
LABEL = "build.nexus.whatsapp"
if HOME != DEFAULT_HOME.resolve():
    LABEL += "." + hashlib.sha256(str(HOME).encode()).hexdigest()[:8]
DOMAIN = f"gui/{os.getuid()}"
SERVICE = f"{DOMAIN}/{LABEL}"


def plist_path() -> Path:
    return Path.home() / "Library" / "LaunchAgents" / f"{LABEL}.plist"


def environment() -> dict[str, str]:
    """What the bridge needs to find this home; a state folder from the caller's shell must not leak in."""
    env = {key: value for key, value in os.environ.items() if key != "NEXUS_WHATSAPP_DIR"}
    return {**env, "NEXUS10_HOME": str(HOME)}


def source() -> Path | None:
    named = os.environ.get("NEXUS_WHATSAPP_SRC")
    places = [Path(named).expanduser()] if named else [ROOT / "nexus-whatsapp", ROOT.parent / "nexus-whatsapp"]
    return next((place for place in places if (place / "Cargo.toml").is_file()), None)


def install_binary() -> None:
    checkout = source()
    if checkout is None:
        if BINARY.is_file():
            return
        sys.exit("the bridge's source was not found; clone github.com/nottherealsanta/nexus-whatsapp next to this "
                 "checkout, or set NEXUS_WHATSAPP_SRC")
    print(f"› Building the bridge in {checkout}")
    target = checkout / "target"
    env = {key: value for key, value in os.environ.items() if key not in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET")}
    build = ["cargo", "build", "--release", "--quiet", "--locked", "--target-dir", str(target)]
    if subprocess.run(build, cwd=checkout, env=env).returncode:
        sys.exit("the bridge did not build")
    BINARY.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fresh = BINARY.with_suffix(".new")
    shutil.copy2(target / "release" / "nexus-whatsapp", fresh)
    fresh.replace(BINARY)  # a new file: macOS can kill a signed binary that was overwritten


def service_pid() -> int | None:
    """The running bridge's pid, 0 when launchd knows the service but it does not run, None when it does not."""
    found = subprocess.run(["launchctl", "print", SERVICE], capture_output=True, text=True)
    if found.returncode:
        return None
    pid = re.search(r"^\s*pid = (\d+)", found.stdout, re.MULTILINE)
    return int(pid.group(1)) if pid else 0


def stop(quiet: bool = False) -> None:
    subprocess.run(["launchctl", "bootout", SERVICE], capture_output=True)
    deadline = time.monotonic() + 40
    while service_pid() is not None:  # bootout returns before the bridge has saved its state
        if time.monotonic() > deadline:
            sys.exit("the bridge did not stop")
        time.sleep(0.2)
    plist_path().unlink(missing_ok=True)
    if not quiet:
        print("› WhatsApp is stopped; start it again with: nexus whatsapp start")


def start() -> None:
    install_binary()
    stop(quiet=True)
    LOG.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if LOG.exists() and LOG.stat().st_size > LOG_LIMIT:
        LOG.replace(LOG.with_suffix(".log.1"))
    plist = {
        "Label": LABEL,
        "ProgramArguments": [str(BINARY), "run"],
        "EnvironmentVariables": {"NEXUS10_HOME": str(HOME)},
        "WorkingDirectory": str(HOME),
        "RunAtLoad": True,
        # It exits 0 when it is not linked or was logged out on the phone; starting again would not help then.
        "KeepAlive": {"SuccessfulExit": False},
        "ThrottleInterval": 10,
        "ExitTimeOut": 30,
        "StandardOutPath": str(LOG),
        "StandardErrorPath": str(LOG),
    }
    path = plist_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(plistlib.dumps(plist))
    result = subprocess.run(["launchctl", "bootstrap", DOMAIN, str(path)], capture_output=True, text=True)
    if result.returncode:
        path.unlink(missing_ok=True)
        sys.exit(f"launchd did not take the bridge: {result.stderr.strip()}")
    time.sleep(2)
    if service_pid():
        print(f"› WhatsApp is running and starts with the Mac; log {LOG}")
    else:
        sys.exit(f"the bridge stopped right away; see {LOG} (not linked? run: nexus whatsapp link)")


def status() -> None:
    pid = service_pid()
    running = "not started" if pid is None else f"running (pid {pid})" if pid else "stopped"
    print(f"service: {running}")
    if BINARY.is_file():
        subprocess.run([str(BINARY), "status"], env=environment())
    else:
        print("the bridge is not installed; run: nexus whatsapp link")


def link() -> None:
    install_binary()
    stop(quiet=True)
    if subprocess.run([str(BINARY), "link"], env=environment()).returncode:
        sys.exit("linking did not finish")
    start()


def unlink() -> None:
    install_binary()
    stop(quiet=True)
    sys.exit(subprocess.run([str(BINARY), "unlink"], env=environment()).returncode)


def logs() -> None:
    if not LOG.exists():
        sys.exit(f"no log yet at {LOG}")
    os.execvp("tail", ["tail", "-n", "50", "-f", str(LOG)])


def main() -> None:
    parser = argparse.ArgumentParser(prog="nexus whatsapp", description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = {"link": link, "start": start, "stop": stop, "status": status, "logs": logs, "unlink": unlink}
    parser.add_argument("command", nargs="?", choices=list(commands), default="status")
    command = parser.parse_args().command
    if sys.platform != "darwin":
        sys.exit("nexus whatsapp uses launchd and works on macOS only")
    if not HOME.is_dir():
        sys.exit(f"{HOME} does not exist; start Nexus first")
    commands[command]()


if __name__ == "__main__":
    main()
