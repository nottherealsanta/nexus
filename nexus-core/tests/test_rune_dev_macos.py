"""The native watcher mirrors Nexus's shared interface alongside the app."""

import shutil
import subprocess
import sys
from pathlib import Path

WRAPPER = Path(__file__).resolve().parents[2] / "scripts" / "rune-dev-macos.py"


def test_macos_watcher_includes_shared_interface(tmp_path):
    root = tmp_path / "repo"
    (root / "scripts").mkdir(parents=True)
    shutil.copy(WRAPPER, root / "scripts" / "rune-dev-macos.py")
    watcher = root / "references" / "rune" / "scripts" / "rune-dev"
    watcher.parent.mkdir(parents=True)
    watcher.write_text('''
from pathlib import Path
from types import SimpleNamespace

def external_layout(manifest):
    return SimpleNamespace(base=Path(manifest).resolve().parent.parent, dirs=["nexus-rune"], tops=[])

def files():
    return ["external/nexus-rune/src/ui.rs", "external/nexus-rune/tests/smoke.rs"]

def local(args):
    result = external_layout(args[1])
    print(",".join(result.dirs))
    print(",".join(result.tops))
    print(",".join(files()))
    return 0
''')
    result = subprocess.run([sys.executable, str(root / "scripts" / "rune-dev-macos.py"),
                             "--manifest-path", str(root / "nexus-rune" / "Cargo.toml")],
                            capture_output=True, text=True, check=True)
    assert result.stdout.splitlines() == ["nexus-rune,interface", "nexus-nsh/fixtures/clipboard.png",
                                          "external/nexus-rune/src/ui.rs"]
