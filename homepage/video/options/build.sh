#!/bin/sh
set -eu

OPTIONS_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$OPTIONS_DIR"

python3 -c '
import json
from pathlib import Path

root = Path("..")
audio_dir = root / "audio"
with (audio_dir / "options.json").open(encoding="utf-8") as source:
    options = json.load(source)
options["styles"] = [
    "../renders/" + path.name
    for path in sorted((root / "renders").glob("style_*.mp4"))
    if path.is_file()
]
options["films"] = [
    "../renders/final/" + path.name
    for path in sorted((root / "renders" / "final").glob("*.mp4"))
    if path.is_file()
]
options["audio_files"] = [
    "../audio/" + path.relative_to(audio_dir).as_posix()
    for path in sorted(audio_dir.rglob("*.wav"))
    if path.is_file()
]
Path("data.js").write_text(
    "window.OPTIONS = " + json.dumps(options, ensure_ascii=False, indent=2) + ";\n",
    encoding="utf-8",
)
print("Wrote data.js ({} styles, {} audio files)".format(len(options["styles"]), len(options["audio_files"])))
' 
