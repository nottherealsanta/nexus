"""Run Rune's pinned local watcher with Nexus's shared build inputs in its mirror."""

import importlib.machinery
import importlib.util
import signal
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "references/rune/scripts/rune-dev"
loader = importlib.machinery.SourceFileLoader("nexus_rune_dev", str(SCRIPT))
spec = importlib.util.spec_from_loader(loader.name, loader)
module = importlib.util.module_from_spec(spec)
sys.modules[loader.name] = module
loader.exec_module(module)

external_layout = module.external_layout


def nexus_layout(manifest):
    layout = external_layout(manifest)
    layout.dirs.append((ROOT / "interface").relative_to(layout.base).as_posix())
    layout.tops.append((ROOT / "nexus-nsh/fixtures/clipboard.png").relative_to(layout.base).as_posix())
    return layout


module.external_layout = nexus_layout
files = module.files


def app_files():
    return [path for path in files() if not path.startswith("external/nexus-rune/tests/")]


module.files = app_files


def interrupted(_signum, _frame):
    raise KeyboardInterrupt


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)
    try:
        sys.exit(module.local(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
