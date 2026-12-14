#!/usr/bin/env python3
"""Capture one scene as clips from REAL clients attached to ONE scripted Core, all recording at the same time.

  scripts/capture.py <scene> [--clients tui,rune,phone] [--duration 12] [--name 02] [--trigger 1.0]

  scene     a key of scenes.ACTORS / CAPTURES below (sync, subagents, code, ...)
  clients   tui    -> clips/<name>_tui.mp4    real nexus-tui in a PTY, xterm.js in headless Chromium, 1920x1080@60
            rune   -> clips/<name>_rune.mp4   real nexus-rune, headless wall-clock render (--realtime --video), 1920x1080@60
            phone  -> clips/<name>_phone.mp4  real nexus-rune at a phone size (430x932 @3x = 1290x2796) @60

What it does: scratch NEXUS10_HOME + workspace under work/<name>-<scene>/, scripted Core on a free port (never
the real ~/.nexus), seeds the project and an idle session, starts the recorders, and at `--trigger` seconds after the
recording starts sends the scene's first prompt (like pressing enter). `CAPTURES[scene]["tui_steps"]` are extra timed
TUI actions (e.g. typing a follow-up that the other clients show live). Stops the Core at the end, even on failure.
"""
import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
FOOTAGE = HERE.parent
REPO = FOOTAGE.parents[2]
sys.path.insert(0, str(HERE))
import scenes  # noqa: E402

RUNE = REPO / "nexus-rune/target/debug/nexus-rune"
CORE = REPO / "nexus-core"

# tui_steps: timed TUI actions (see webterm/tui_record.mjs); rune_script: timed Rune input events (nexus-rune --script
# format: {"t", "type": "tap"|"type"|"key", "key"|"text"}), replayed by the headless client against the live Core.
CAPTURES = {
    "sync": {"tui_steps": [{"t": 9.0, "keys": ["type:Also add a jitter option with a test", "Enter"]}], "rune_script": []},
    "subagents": {"tui_steps": [{"t": 6.0, "keys": ["Control+p", "type:Subagents", "Enter"]}],
                  "rune_script": [{"t": 6.0, "type": "tap", "key": "location-subagents"}]},
    "code": {"tui_steps": [], "rune_script": []},
}
PHONE = ("430x932", "3")
DESKTOP = ("1280x720", "1.5")  # points x scale = 1920x1080 output, so the UI is large enough to read in a video


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("scene")
    ap.add_argument("--clients", default="tui,rune,phone")
    ap.add_argument("--duration", type=float, default=14.0)
    ap.add_argument("--name", default=None)
    ap.add_argument("--trigger", type=float, default=1.0)
    ap.add_argument("--clip-start", type=float, default=0.0, help="trim: seconds into the recording where the clip starts")
    ap.add_argument("--clip-len", type=float, default=None, help="trim: clip length (default: whole recording)")
    ap.add_argument("--speed", default="1", help="NEXUS_DEMO_SPEED: scales every scripted delay")
    ap.add_argument("--keep", action="store_true", help="leave the Core running afterwards")
    a = ap.parse_args()
    cfg = CAPTURES[a.scene]
    name = a.name or a.scene
    clients = a.clients.split(",")
    work = FOOTAGE / "work" / f"{name}-{a.scene}"
    shutil.rmtree(work, ignore_errors=True)
    home, ws = work / "home", work / "ws"
    home.mkdir(parents=True, mode=0o700)
    ws.mkdir()
    (FOOTAGE / "clips").mkdir(exist_ok=True)
    (home / "config.toml").write_text('[tools.permission]\nbash = "allow"\n\n[ui]\nonboarded = true\n')
    port = free_port()
    env = {**os.environ, "NEXUS10_HOME": str(home), "NEXUS_PORT": str(port), "NEXUS_DEMO_SCENE": a.scene,
           "NEXUS_DEMO_SPEED": a.speed}
    core = subprocess.Popen(["uv", "run", "python", str(HERE / "demo_core.py")], cwd=CORE, env=env,
                            stdout=(work / "core.log").open("w"), stderr=subprocess.STDOUT, start_new_session=True)
    procs = []
    try:
        for _ in range(120):
            if (home / "daemon.json").exists():
                break
            time.sleep(0.5)
        else:
            raise SystemExit(f"Core did not start; see {work}/core.log")
        drive = lambda *x: subprocess.run([sys.executable, str(HERE / "drive.py"), str(home), *x], check=True,
                                          capture_output=True, text=True).stdout
        ids = json.loads(drive("seed", a.scene, str(ws)))
        sid = ids["session"]
        title = scenes.TITLES[a.scene]
        print(f"core :{port} session {sid} workspace {ws}")
        rec_start = time.time()
        if "tui" in clients:
            steps = [{"t": a.trigger, "run": [sys.executable, str(HERE / "drive.py"), str(home), "start", sid, a.scene]}]
            steps += cfg["tui_steps"]
            (work / "steps.json").write_text(json.dumps(steps))
            tui = subprocess.Popen(
                ["node", str(HERE / "webterm/tui_record.mjs"), "--home", str(home), "--cwd", str(ws), "--open", title,
                 "--out", str(work / "raw_tui.mp4"), "--duration", str(a.duration),
                 "--steps", str(work / "steps.json")],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            procs.append(tui)
            for line in tui.stdout:  # wait until the TUI is open and recording
                print("tui:", line.rstrip())
                if line.startswith("REC_START"):
                    break
            rec_start = time.time()
        else:
            subprocess.Popen(["bash", "-c", f"sleep {a.trigger}; exec {sys.executable} {HERE/'drive.py'} {home} start {sid} {a.scene}"])
        for c, (size, scale) in (("rune", DESKTOP), ("phone", PHONE)):
            if c not in clients:
                continue
            out = work / f"raw_{c}.mp4"
            script = work / f"rune_{c}.json"
            script.write_text(json.dumps(cfg["rune_script"] if c == "rune" else []))
            p = subprocess.Popen(
                [str(RUNE), "--realtime", "--size", size, "--scale", scale, "--theme", "dark", "--fps", "60",
                 "--duration", str(a.duration), "--video", str(out), "--script", str(script)],
                env={**env, "NEXUS_RUNE_SESSION": sid}, cwd=ws, stdout=(work / f"{c}.log").open("w"), stderr=subprocess.STDOUT)
            procs.append(p)
        for p in procs:
            if p.stdout:
                for line in p.stdout:
                    print("tui:", line.rstrip())
            p.wait()
        length = a.clip_len or (a.duration - a.clip_start)
        for c in clients:
            final = FOOTAGE / "clips" / f"{name}_{c}.mp4"
            subprocess.run(["ffmpeg", "-v", "error", "-y", "-ss", str(a.clip_start), "-i", str(work / f"raw_{c}.mp4"),
                            "-t", str(length), "-c:v", "libx264", "-preset", "slow", "-crf", "14", "-pix_fmt", "yuv420p",
                            "-r", "60", "-movflags", "+faststart", str(final)], check=True)
            print("clip", final)
    finally:
        for p in procs:
            if p.poll() is None:
                p.kill()
        if not a.keep:
            try:
                os.killpg(core.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass


main()
