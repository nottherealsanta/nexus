#!/usr/bin/env python3
"""Find Rune UI keys: keys.py <home> <ws> <sid> [script.json|-] [--at 3] [--size 1280x720] [--grep text] [--png out.png]
Runs nexus-rune headless against the live Core, replays the script, dumps the element tree (keys + labels + text)."""
import json, os, subprocess, sys, tempfile
from pathlib import Path
RUNE = Path(__file__).resolve().parents[4] / "nexus-rune/target/debug/nexus-rune"
home, ws, sid, script = sys.argv[1:5]
opt = sys.argv[5:]
get = lambda k, d: opt[opt.index(k) + 1] if k in opt else d
tree = tempfile.mktemp(suffix=".json")
cmd = [str(RUNE), "--realtime", "--at", get("--at", "3"), "--size", get("--size", "1280x720"), "--scale", get("--scale", "1.5"),
       "--theme", "dark", "--tree", tree, "--snap", get("--png", "/tmp/keys.png")]
if script != "-":
    cmd += ["--script", script]
subprocess.run(cmd, cwd=ws, env={**os.environ, "NEXUS10_HOME": home, "NEXUS_RUNE_SESSION": sid}, capture_output=True)
g = get("--grep", "").lower()
for e in json.load(open(tree))["elements"]:
    k, l, t = e.get("key") or "", e.get("label") or "", e.get("text") or ""
    if (k or l or t) and (not g or g in (k + l + t).lower()):
        print(f"{k:50.50} | {l:30.30} | {t[:60]}")
