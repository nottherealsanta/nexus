"""The `nexus` console script. Plain `nexus` (or `nexus tui [flags]`) execs the terminal client before the
Core CLI and its dependencies are imported, so the TUI launch pays only for the interpreter; every other
command goes to `nexus.cli`."""
from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path


def tui_path() -> str | None:
    """The terminal client: `nexus-tui` on PATH, else where `install.sh` puts it ($PREFIX/bin, default ~/.local/bin)."""
    found = shutil.which("nexus-tui")
    if found:
        return found
    candidate = Path(os.environ.get("PREFIX") or Path.home() / ".local") / "bin" / "nexus-tui"
    return str(candidate) if candidate.is_file() and os.access(candidate, os.X_OK) else None


def launch_tui(flags: list[str]) -> int:
    """Replace this process with the TUI, which starts Core itself (`nexus daemon start`) when it is not running."""
    tui = tui_path()
    if tui is None:
        print("nexus: the terminal client (nexus-tui) is not installed. Install a release with install.sh, "
              "or build it with `cargo build --release` in nexus-tui/.", file=sys.stderr)
        return 1
    os.environ.setdefault("NEXUS_TUI_LAUNCH_DIR", os.getcwd())  # the TUI opens the directory you launched from
    me = shutil.which("nexus")
    if me and " " not in me:
        os.environ.setdefault("NEXUS_TUI_CORE_CMD", me)  # the TUI's command is split on spaces
    sys.stdout.flush()
    os.execv(tui, [tui, *flags])
    return 0  # not reached


def main(argv: list[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv)
    if not raw or raw[0] == "tui":  # plain `nexus` opens the terminal client
        return launch_tui(raw[1:])
    from .cli import main as cli_main

    return cli_main(raw)
