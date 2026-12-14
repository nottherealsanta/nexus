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
import threading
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
from drive import api as drive_api  # noqa: E402

MAIN = Path(os.environ.get("NEXUS_MAIN", "/Users/santa/repos/nexus"))  # worktrees have no built binaries: use the main checkout
RUNE = MAIN / "nexus-rune/target/debug/nexus-rune"
CORE = MAIN / "nexus-core"

# tui_steps: timed TUI actions (see webterm/tui_record.mjs); rune_script: timed Rune input events (nexus-rune --script
# format: {"t", "type": "tap"|"type"|"key", "key"|"text"}), replayed by the headless client against the live Core.
# Optional per-scene keys: core_env (env for demo_core), setup ("setups.py" function, runs before recording),
# warm (play the scene's first turn to idle BEFORE recording, then record only UI interaction),
# actions [{"t", "do": setups function, "args": [...]}] run in-process at t seconds after recording starts,
# start (False: do not send the scene prompt), prompt (override the first prompt), agent.
CAPTURES = {
    "skills": {"warm": True, "setup": "home_skill_source", "core_env": {"HOME": "/private/tmp/nxs"},
               "tui_steps": [
                   {"t": 0.4, "keys": ["type:/learn"]},
                   {"t": 2.2, "keys": ["Enter"]},
                   {"t": 2.4, "keys": ["type:~/team-skills"]},
                   {"t": 3.6, "keys": ["Enter"]},
                   {"t": 4.7, "keys": ["Enter"]},
                   {"t": 6.2, "keys": ["Enter"]}],
               "rune_script": [
                   {"t": 0.5, "type": "tap", "key": "composer"},
                   {"t": 0.7, "type": "type", "text": "/learn", "every": 0.08},
                   {"t": 2.5, "type": "key", "name": "Tab"},
                   {"t": 2.7, "type": "type", "text": "~/team-skills", "every": 0.05},
                   {"t": 3.7, "type": "key", "name": "Enter"},
                   {"t": 4.8, "type": "tap", "key": "learn-scope-project"},
                   {"t": 6.3, "type": "tap", "key": "learn-install"}]},
    "mcp": {"start": False, "setup": "setup_mcp",
            "actions": [{"t": 2.0, "do": "restart_mcp"}, {"t": 5.0, "do": "send_start"}],
            "tui_steps": [{"t": 0.6, "keys": ["Control+p", "type:settings", "Enter"]},
                          {"t": 1.2, "keys": ["ArrowDown"] * 9 + ["Enter"]}, {"t": 4.4, "keys": ["Escape", "Escape"]}],
            "rune_script": [{"t": 0.6, "type": "tap", "key": "Settings"}, {"t": 1.2, "type": "tap", "key": "mcp"},
                            {"t": 4.4, "type": "key", "name": "Escape"}]},
    "fork": {"tui_steps": [{"t": 9.0, "keys": ["Control+p", "type:Subagents", "Enter"]}],
             "rune_script": [{"t": 9.0, "type": "tap", "key": "location-subagents"}]},
    "providers": {
        "core_env": {"NEXUS_DEMO_PROVIDERS": "1"}, "warm": True,
        "tui_steps": [
            {"t": 0.6, "keys": ["Control+p", "type:settings", "Enter"]},
            {"t": 1.6, "keys": ["ArrowDown", "ArrowDown", "ArrowDown", "Enter"]},
            {"t": 3.0, "keys": ["ArrowDown", "ArrowDown", "ArrowDown", "ArrowDown", "ArrowDown"]},
            {"t": 4.4, "keys": ["Escape", "Escape"]},
            {"t": 4.9, "keys": ["Control+p", "type:model", "Enter"]},
            {"t": 6.0, "keys": ["type:gemini"]},
            {"t": 7.2, "keys": ["Enter"]},
            {"t": 8.2, "keys": ["ArrowRight", "Enter"]},
            {"t": 9.0, "keys": ["type:Same question, one line please", "Enter"]},
        ],
        "rune_script": [
            {"t": 0.6, "type": "tap", "key": "Settings"}, {"t": 1.2, "type": "tap", "key": "providers"},
            {"t": 2.4, "type": "scroll", "x": 960, "y": 600, "dy": 500, "dur": 1.0},
            {"t": 4.0, "type": "key", "name": "Escape"},
            {"t": 4.6, "type": "tap", "key": "model"}, {"t": 5.4, "type": "type", "text": "gemini"},
            {"t": 7.0, "type": "key", "name": "Enter"}, {"t": 8.2, "type": "key", "name": "Enter"},
            {"t": 8.8, "type": "tap", "key": "composer"}, {"t": 9.1, "type": "type", "text": "Same question, one line please"},
            {"t": 10.4, "type": "tap", "key": "send"},
        ]},
    "sync": {"tui_steps": [{"t": 9.0, "keys": ["type:Also add a jitter option with a test", "Enter"]}], "rune_script": []},
    "subagents": {"tui_steps": [{"t": 15.0, "keys": ["click:620,600"]}],
                  "rune_script": [{"t": 15.0, "type": "tap", "key": "child:demo_subagents_5_0:open"}]},
    "code": {"tui_steps": [], "rune_script": []},
    "firecrawl": {"tui_steps": [{"t": 7.0, "keys": ["Alt+d"]}],
                  "rune_script": [{"t": 7.0, "type": "tap", "x": 385, "y": 434}]},
}
# scene 9 montage entries (self-contained; see scenes.py "scene 9 montage")
CAPTURES.update({
    "m_ask": {"tui_steps": [], "rune_script": [
        {"t": 4.0, "type": "tap", "x": 747, "y": 757}, {"t": 5.0, "type": "tap", "x": 686, "y": 908}]},
    "m_automation": {"tui_steps": [], "rune_script": [{"t": 5.0, "type": "tap", "x": 680, "y": 908}]},
    "m_worktree": {"setup": "git_init", "tmp_home": True, "tui_steps": [], "rune_script": []},
    "m_mermaid": {"tui_steps": [], "rune_script": []},
    "m_manager": {"setup": "manager_consent", "config": "\n[manager]\nenabled = true\n", "tui_steps": [{"t": 1.5, "keys": ["Control+p", "type:manager", "Enter"]}],
                  "rune_script": [{"t": 4.5, "type": "tap", "key": "manager"}]},
    "m_inspector": {"warm": True, "tui_steps": [{"t": 1.0, "keys": ["Control+p", "type:Open inspector", "Enter"]}],
                    "rune_script": [{"t": 1.0, "type": "key", "name": "p", "cmd": True}, {"t": 1.8, "type": "type", "text": "Open inspector"},
                                    {"t": 2.8, "type": "key", "name": "Enter"}]},
    "m_terminal": {"warm": True, "tui_steps": [],
                   "rune_script": [{"t": 1.0, "type": "key", "name": "`", "ctrl": True},
                                   {"t": 2.5, "type": "type", "text": "for i in 1 2 3 4 5; do echo compiling module $i; sleep 1; done", "every": 0.03},
                                   {"t": 4.8, "type": "key", "name": "Enter"}]},
    "m_code": {"warm": True, "tui_steps": [{"t": 1.5, "keys": ["Alt+d"]}],
               "rune_script": [{"t": 1.5, "type": "tap", "key": "group:tool:demo_m_code_1_0:toggle"}, {"t": 2.8, "type": "tap", "key": "tool:demo_m_code_1_0:toggle"}],
               "hold": True},
})

BROWSER_ENV = {"SSH_CONNECTION": "demo 0 demo 22", "HOME": "/private/tmp/nxbh"}  # short: browser-use's unix socket path under HOME must stay under 103 bytes
BROWSER_ENV["NEXUS_BROWSER_ENGINE"] = str(Path.home() / ".local/lib/nexus/browser-engine/0.1.3/Nexus Browser Engine.app")  # the installed CEF engine (HOME is scratch)  # Core treats the host as displayless: headless browser, no window on the user's screen
CAPTURES["browser"] = {"core_env": BROWSER_ENV, "short_home": True, "setup": "serve_page", "tui_steps": [],
                       "rune_script": [{"t": 2.0, "type": "tap", "key": "browser-chip-open", "wait_s": 25},
                                       {"t": 9.0, "type": "tap", "x": 417, "y": 64},
                                       {"t": 10.0, "type": "tap", "key": "group:tool:demo_browser_3_0:toggle", "wait_s": 10},
                                       {"t": 10.8, "type": "tap", "key": "tool:demo_browser_5_0:toggle", "wait_s": 5}]}
_COMMENT_UI = [  # the real Rune page-comment flow: open the page tab, switch comments on, click the button, type, Enter
    {"t": 0.8, "type": "tap", "key": "browser-chip-open"},
    {"t": 1.8, "type": "tap", "x": 1618, "y": 99},
    {"t": 2.8, "type": "tap", "x": 1033, "y": 620},
    {"t": 3.8, "type": "type", "text": "make this button bigger", "every": 0.05},
    {"t": 5.4, "type": "key", "name": "Enter"}]
CAPTURES["browser_comment"] = {"core_env": BROWSER_ENV, "short_home": True, "setup": "serve_page", "warm": True, "tui_steps": [],
                               "rune_script": _COMMENT_UI + [
                                   {"t": 6.6, "type": "tap", "x": 417, "y": 64},
                                   {"t": 14.8, "type": "tap", "x": 605, "y": 64}]}
CAPTURES["browser_page"] = {"core_env": BROWSER_ENV, "short_home": True, "setup": "serve_page", "warm": True, "tui_steps": [],
                            "rune_script": _COMMENT_UI}
CAPTURES["browser_comment_tui"] = {"core_env": BROWSER_ENV, "short_home": True, "setup": "serve_page", "warm": True,
                                   "actions": [{"t": 2.5, "do": "browser_comment"}], "tui_steps": [], "rune_script": []}
import setups  # noqa: E402

PHONE = ("430x932", "3")
DESKTOP = ("1920x1080", "2")  # points x scale = 3840x2160 output: a real 1080p layout, 2x pixels so close zooms stay crisp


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
    ap.add_argument("--ui-speed", type=float, default=1.0, help="multiply the time of every scripted UI action (2 = twice as slow)")
    ap.add_argument("--explore", action="store_true", help="seed + setup + warm, print the Core's home/session, leave it running (use keys.py)")
    ap.add_argument("--keep", action="store_true", help="leave the Core running afterwards")
    a = ap.parse_args()
    cfg = CAPTURES[a.scene]
    if a.ui_speed != 1:  # slow the scripted UI actions too, so every readable state holds longer
        cfg = {**cfg}
        for k in ("tui_steps", "rune_script", "actions"):
            cfg[k] = [{**e, "t": e["t"] * a.ui_speed} for e in cfg.get(k, [])]
    name = a.name or a.scene
    clients = a.clients.split(",")
    work = FOOTAGE / "work" / f"{name}-{a.scene}"
    shutil.rmtree(work, ignore_errors=True)
    # the workspace lives under the scratch HOME so the clients abbreviate it to ~/code/shop-api in the footer
    uhome = Path(cfg.get("core_env", {}).get("HOME", work / "userhome"))
    if cfg.get("tmp_home"):  # a short real path: the worktree notice prints absolute paths
        uhome = Path("/private/tmp/h")
        cfg = {**cfg, "core_env": {**cfg.get("core_env", {}), "HOME": str(uhome)}}
        shutil.rmtree(uhome, ignore_errors=True)
    if cfg.get("core_env", {}).get("HOME"):
        shutil.rmtree(uhome, ignore_errors=True)
    home, ws = work / "home", uhome / "code" / "shop-api"
    home.mkdir(parents=True, mode=0o700)
    ws.mkdir(parents=True)
    (FOOTAGE / "clips").mkdir(exist_ok=True)
    if cfg.get("core_env", {}).get("HOME"):  # scratch homes outside the repo find no AGENTS.md up the tree: give the workspace one so the context card matches the other scenes
        shutil.copy(REPO / "AGENTS.md", ws / "AGENTS.md")
    (uhome / ".zshrc").write_text("PROMPT='%~ %# '\n")  # the terminal dock must not show the real user and host
    (home / "config.toml").write_text('[tools.permission]\nbash = "allow"\n\n[ui]\nonboarded = true\n' + cfg.get("config", ""))
    port = free_port()
    home_env = home
    if cfg.get("short_home"):  # the CEF engine's control socket lives in $NEXUS10_HOME/run: unix socket paths are short
        home_env = Path("/tmp") / f"nxb-{name}"
        home_env.unlink(missing_ok=True)
        home_env.symlink_to(home)
    env = {**os.environ, "NEXUS10_HOME": str(home_env), "NEXUS_PORT": str(port), "NEXUS_DEMO_SCENE": a.scene,
           "NEXUS_DEMO_SPEED": a.speed,
           # the Core runs with a scratch HOME so none of the user's skills, git config or agent files leak into clips
           "HOME": str(uhome), "UV_CACHE_DIR": os.environ.get("UV_CACHE_DIR", str(Path.home() / ".cache/uv")),
           "PREFIX": str(Path.home() / ".local"),  # where nexus-core/firecrawl.py finds firecrawl-local despite the scratch HOME
           "GIT_AUTHOR_NAME": "Demo Dev", "GIT_AUTHOR_EMAIL": "dev@example.com",
           "GIT_COMMITTER_NAME": "Demo Dev", "GIT_COMMITTER_EMAIL": "dev@example.com", **cfg.get("core_env", {})}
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
        ctx = setups.Ctx(home=home, ws=ws, sid=sid, scene=a.scene, drive=drive, api=lambda m, p, b=None: drive_api(home, m, p, b))
        print(f"core :{port} session {sid} workspace {ws}")
        if cfg.get("setup"):
            getattr(setups, cfg["setup"])(ctx)
        if cfg.get("warm"):  # play the first turn to idle before recording
            drive("start", sid, a.scene)
            setups.wait_idle(ctx)
        if a.explore:
            a.keep = True
            print(json.dumps({"home": str(home), "ws": str(ws), "sid": sid, "port": port}))
            return
        send_start = cfg.get("start", True) and not cfg.get("warm")
        rec_start = time.time()
        if "tui" in clients:
            steps = [{"t": a.trigger, "run": [sys.executable, str(HERE / "drive.py"), str(home), "start", sid, a.scene]}] if send_start else []
            steps += cfg["tui_steps"]
            (work / "steps.json").write_text(json.dumps(steps))
            tui = subprocess.Popen(
                ["node", str(HERE / "webterm/tui_record.mjs"), "--home", str(home), "--cwd", str(ws), "--open", title,
                 "--user-home", env["HOME"], "--bin", str(MAIN / "nexus-tui/target/debug/nexus-tui"), "--out", str(work / "raw_tui.mp4"), "--duration", str(a.duration),
                 "--steps", str(work / "steps.json")],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            procs.append(tui)
            for line in tui.stdout:  # wait until the TUI is open and recording
                print("tui:", line.rstrip())
                if line.startswith("REC_START"):
                    break
            rec_start = time.time()
        elif send_start:
            subprocess.Popen(["bash", "-c", f"sleep {a.trigger}; exec {sys.executable} {HERE/'drive.py'} {home} start {sid} {a.scene}"])
        for act in cfg.get("actions", []):  # in-process timed actions (files appear, prompts from "another client" ...)
            threading.Timer(max(0.0, rec_start + act["t"] - time.time()),
                            lambda act=act: getattr(setups, act["do"])(ctx, *act.get("args", []))).start()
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
                            "-t", str(length), "-c:v", "libx264", "-preset", "medium", "-crf", "16", "-pix_fmt", "yuv420p",
                            "-r", "60", "-movflags", "+faststart", str(final)], check=True)
            print("clip", final)
    finally:
        for p in procs:
            if p.poll() is None:
                p.kill()
        if not a.keep:
            try:
                os.killpg(core.pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass


main()
