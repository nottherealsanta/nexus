#!/usr/bin/env python3
"""Authors the whole film timeline.json from the script, voice slots and beat grid.

Everything that changes when the voice/mix changes is read from files named by one config:

    python3 scripts/author.py [config.json]        (default: scripts/profile.json)
    python3 scripts/author.py --profile v23        (scripts/profiles/v23.json)

Config keys (paths relative to homepage/video/film/):
    script      SCRIPT.md (VO ids, pauses and text)
    slots       audio/vo/<profile>/slots.json      scene start/duration
    durations   audio/vo/<profile>/durations.json  per-line durations
    beats       audio/mix/beats*.json              beat/bar grid (bpm, beat_seconds, beats[])
"""
import argparse, json, math, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
FILM = os.path.abspath(os.path.join(HERE, ".."))
os.chdir(FILM)

ap = argparse.ArgumentParser()
ap.add_argument("config", nargs="?", help="config JSON (default scripts/profile.json)")
ap.add_argument("--profile", help="profile name in scripts/profiles/<name>.json or audio/vo/<name>")
args = ap.parse_args()

if args.profile:
    pp = os.path.join(HERE, "profiles", args.profile + ".json")
    if os.path.exists(pp):
        cfg_path = pp
    else:
        vo = os.path.join("..", "audio", "vo", args.profile)
        cfg = {"slots": os.path.join(vo, "slots.json"),
               "durations": os.path.join(vo, "durations.json"),
               "beats": os.path.join("..", "audio", "mix", "beats.json"),
               "script": os.path.join("..", "SCRIPT.md")}
        cfg_path = None
elif args.config:
    cfg_path = args.config
else:
    cfg_path = os.path.join(HERE, "profile.json")

if cfg_path:
    cfg = json.load(open(cfg_path))

SCRIPT_PATH = cfg.get("script", "../SCRIPT.md")
SPLASH = cfg.get("splash")
CAPTION_STYLE = cfg.get("captionStyle", "kinetic")
SLOTS_PATH = cfg["slots"]
DURATIONS_PATH = cfg["durations"]
BEATS_PATH = cfg["beats"]

# ---------------------------------------------------------------- inputs
slots_raw = json.load(open(SLOTS_PATH))
slots = {}
music_windows = {}
for k, v in slots_raw.items():
    if k == "music_windows":
        for w in v:
            music_windows[int(w["scene"])] = (float(w["start"]), float(w["duration"]))
    elif k.isdigit():
        slots[int(k)] = (float(v["start"]), float(v["duration"]))

def win_at_start(sc):
    w = music_windows.get(sc)
    if not w:
        return 0.0
    ws, wd = w
    return wd if abs(ws - slots[sc][0]) < 0.05 else 0.0

def win_at_end(sc):
    w = music_windows.get(sc)
    if not w:
        return (0.0, 0.0)
    ws, wd = w
    if abs(ws - slots[sc][0]) >= 0.05:
        return (ws - slots[sc][0], ws - slots[sc][0] + wd)
    return (0.0, 0.0)

durations = json.load(open(DURATIONS_PATH))

script_text = open(SCRIPT_PATH).read()
scene_lines = {}
line_info = {}
cur_scene = None
for ln in script_text.splitlines():
    m = re.match(r"^###\s+(\d+)\b", ln)
    if m:
        cur_scene = int(m.group(1))
        scene_lines.setdefault(cur_scene, [])
        continue
    m = re.match(r"^-\s+(\w+)\s*\|\s*([0-9.]+)\s*\|\s*(.+)$", ln.strip())
    if m and cur_scene is not None:
        lid, pause, text = m.group(1), float(m.group(2)), m.group(3).strip()
        line_info[lid] = {"scene": cur_scene, "pause": pause, "text": text}
        scene_lines[cur_scene].append(lid)

# Global line times: scene start + music-only window (if any) + cumulative pauses + previous durations.
line_times = {}
for sc, lids in scene_lines.items():
    st, dur = slots[sc]
    t = st + win_at_start(sc)
    for lid in lids:
        if lid not in durations:
            raise SystemExit(f"duration missing for VO line {lid} in {DURATIONS_PATH}")
        t += line_info[lid]["pause"]
        line_times[lid] = (t, t + float(durations[lid]))
        t = line_times[lid][1]

# Beat grid (one input file).
beats_raw = json.load(open(BEATS_PATH))
if isinstance(beats_raw, dict):
    BEATS = [float(x) for x in beats_raw.get("beats", [])]
    BARS = [float(x) for x in beats_raw.get("bars", [])]
    BPM = float(beats_raw.get("bpm", 125.512))
    BEAT = float(beats_raw.get("beat_seconds", 60.0 / BPM))
else:
    BEATS = [float(x) for x in beats_raw]
    BARS = []
    BPM = 125.512
    BEAT = 60.0 / BPM
if not BEATS:
    BEATS = [0.478 * i for i in range(320)]
if not BARS:
    BARS = BEATS[::4]

TOTAL_DURATION = max(st + dur for st, dur in slots.values())


def has_lid(lid):
    return lid in line_times


def lt(lid, edge=0):
    """Global line time (0 start, 1 end)."""
    return line_times[lid][edge]


def loc_line(lid, edge=0, scene=None):
    if scene is None:
        scene = line_info[lid]["scene"]
    return lt(lid, edge) - slots[scene][0]


def local_beats(sc, margin=0.0):
    st, dur = slots[sc]
    return [b - st for b in BEATS if st - 1e-6 <= b <= st + dur + margin]


def nearest_beat(t, beats):
    return min(beats, key=lambda b: abs(b - t))


def floor_beat(t, beats):
    c = [b for b in beats if b <= t + 1e-6]
    return c[-1] if c else beats[0]


def ceil_beat(t, beats):
    c = [b for b in beats if b >= t - 1e-6]
    return c[0] if c else beats[-1]


B = BEAT
SIZE = [3.4, 1.9125]


def K(t, v, e=None):
    d = {"t": round(t, 5), "v": v}
    if e:
        d["e"] = e
    return d


def T(*k):
    return {"keys": list(k)}


def W(t, x=0.0, e=None, eye_y=1.4, look_y=1.45, width=7.8, eye_z=10.4):
    d = {"t": round(t, 5), "eye": [x, eye_y, eye_z], "look": [x, look_y, 0], "width": width}
    if e:
        d["e"] = e
    return d


def F(t, uv, srcw=3300, yaw=None, pitch=None, obj="main", e=None, dist=None, orbit_yaw=None, orbit_pitch=None,
      safeBottom=0.85, frame=None):
    if yaw is None: yaw = CAM_DEFAULT["yaw"]
    if pitch is None: pitch = CAM_DEFAULT["pitch"]
    if dist is None: dist = CAM_DEFAULT["dist"]
    oy = CAM_DEFAULT["orbit_yaw"] if orbit_yaw is None else orbit_yaw
    op = CAM_DEFAULT["orbit_pitch"] if orbit_pitch is None else orbit_pitch
    yaw = yaw + oy * math.sin(t * 0.85 + 0.4)
    pitch = pitch + op * math.sin(t * 0.65 + 1.1)
    d = {"t": round(t, 5), "focus": obj, "uv": [round(uv[0], 5), round(uv[1], 5)], "srcw": round(srcw, 3),
         "yaw": round(yaw, 3), "pitch": round(pitch, 3), "dist": round(dist, 3)}
    if safeBottom is not None:
        d["safeBottom"] = round(safeBottom, 4)
    if frame is not None:
        d["frame"] = [round(frame[0], 4), round(frame[1], 4)]
    if e:
        d["e"] = e
    return d


def title(text, out_t=1.8, color="ink"):
    return {"type": "text", "id": "title", "text": text, "font": "OpenMono-Bold", "em": 1.0, "color": color,
            "p": T(K(0.0, [0, 1.5, 2.2]), K(min(0.47, out_t * .35), [0, 1.5, 0.8], "back"),
                  K(max(0.6, out_t - .45), [0, 1.5, 0.8]), K(max(0.7, out_t - .05), [0, 2.0, 2.5], "in")),
            "a": T(K(0, 0), K(min(0.25, out_t * .2), 1, "out"), K(max(0.5, out_t - .45), 1),
                  K(max(0.6, out_t - .05), 0, "in"))}


def clip(name, at, dur, inn):
    return {"clip": name, "at": round(at, 5), "dur": round(max(0.01, dur), 5), "in": round(inn, 5)}


def screen(clips, id="main", pos=(0, 1.1, 0), size=None):
    return {"type": "screen", "id": id, "size": size or SIZE, "clips": clips, "p": list(pos), "a": 1}


def add_scene(sc, objects, camera, footage=None, fx=None, duckDb=None):
    st, dur = slots[sc]
    d = {"id": f"s{sc:02d}", "start": st, "duration": dur, "vo": f"{sc:02d}"}
    lids = scene_lines.get(sc, [])
    if lids:
        d["voOffset"] = round(lt(lids[0]) - st, 5)
    if duckDb is not None:
        d["duckDb"] = duckDb
    if footage is not None:
        d["footage"] = footage
    d["objects"] = objects
    d["camera"] = camera
    if fx is None:
        fx = {"aperture": 0, "bloom": 0, "grain": 0, "halo": 0}
    d.update(fx)
    return d


def clamp(v, a, b):
    return max(a, min(b, v))


# Camera language v7: farther, angled 3D screens with gentle orbital parallax.
# Per-shot CAM entries can be [uv, srcw] or [uv, srcw, yaw, pitch] or a dict with
# uv, srcw, yaw, pitch, dist, orbit_yaw, orbit_pitch. Missing fields use CAM_DEFAULT.
CAM_DEFAULT = {"yaw": -14.0, "pitch": 8.5, "dist": 2.0, "orbit_yaw": 1.5, "orbit_pitch": 0.6}
CAM = {
    "s01_final": ([.52, .52], 3400, -15, 9),
    "s03_providers": ([.60, .26], 2100, -14, 8),
    "s03_picker": ([.54, .45], 3200, -15, 8),
    "s03_gemini": ([.54, .52], 3000, -15, 9),
    "s03_confirm": ([.51, .50], 3000, -13, 8),
    "s04_parent": ([.47, .58], 2800, -15, 8),
    "s04_child": ([.50, .58], 2800, 14, 8),
    "s04_result": ([.48, .67], 2600, -13, 8),
    "s04_chat": ([.47, .58], 2800, -15, 8),
    "s04_sidebar": ([.50, .58], 2800, 14, 8),
    "s04_wide": ([.50, .58], 2800, -14, 8),
    "s04_scout": ([.50, .58], 2800, 14, 8),
    "s05_chat": ([.52, .55], 2900, -15, 9),
    "s05_sidebar": ([.52, .55], 2900, 14, 8),
    "s06_browser": ([.54, .48], 4000, -15, 9),
    "s06_comment": ([.54, .62], 3700, 15, 9),
    "s06_fix": ([.52, .52], 2800, -15, 9),
    "s06_page": ([.54, .53], 4000, 14, 8),
    "s07_settings": ([.577, .173], 1600, 15, 9),
    "s07_chat": ([.52, .50], 3000, -15, 9),
    "s08_chat": ([.54, .75], 3200, -14, 8),
    "s08_loading": ([.52, .53], 3100, 14, 8),
    "s09_code": ([.53, .55], 2900, -15, 9),
    "s09_firecrawl": ([.52, .50], 3000, -15, 8),
    "s09_browser": ([.54, .50], 3300, -15, 9),
    "s09_ask": ([.53, .58], 2600, 14, 8),
    "s09_automation": ([.54, .58], 2700, -14, 8),
    "s09_worktree": ([.52, .56], 2800, 14, 8),
    "s09_manager": ([.65, .36], 3800, 15, 8),
    "s09_inspector": ([.53, .48], 3400, -15, 9),
    "s09_mermaid": ([.53, .52], 3000, -14, 8),
    "s09_terminal": ([.47, .53], 3200, -15, 9),
    "s02_tui": ([.52, .55], 2900, -15, 9),
    "s02_desktop": ([.52, .55], 2900, 14, 9),
    "s02_phone": ([.50, .30], 1900, -13, 8),
}

def cam_params(key):
    v = CAM[key]
    if isinstance(v, dict):
        p = dict(CAM_DEFAULT); p.update(v); return p
    p = dict(CAM_DEFAULT)
    p["uv"] = v[0]; p["srcw"] = v[1]
    if len(v) > 2: p["yaw"] = v[2]
    if len(v) > 3: p["pitch"] = v[3]
    return p


def camf(t, key, e=None, ph=0.0, pw=0.0, ps=0.0, obj="main", safeBottom=0.85, frame=None):
    p = cam_params(key)
    return F(t, [p["uv"][0] + ph, p["uv"][1] + pw], p["srcw"] + ps, yaw=p["yaw"], pitch=p["pitch"],
             obj=obj, e=e, dist=p["dist"], orbit_yaw=p["orbit_yaw"], orbit_pitch=p["orbit_pitch"],
             safeBottom=safeBottom, frame=frame)


# ---------------------------------------------------------------- captions
captions = []


def add_cap(t, dur, text, style=None, typeDur=None):
    t = round(t, 3)
    dur = round(max(0.6, dur), 3)
    d = {"t": t, "dur": dur, "text": text}
    if style:
        d["style"] = style
    if typeDur is not None:
        d["typeDur"] = round(typeDur, 4)
    captions.append(d)


def line_caption(lid, text, start_lead=0.0, tail=0.35):
    if not has_lid(lid):
        return False
    scene = line_info[lid]["scene"]
    sst, sdur = slots[scene]
    a = lt(lid, 0) + start_lead
    b = min(lt(lid, 1) + tail, sst + sdur - 0.06)
    add_cap(a, max(0.65, b - a), text)
    return True


# ---------------------------------------------------------------- scene 0: launch splash (flat screen recording)
def build_s00():
    sc = 0
    st, dur = slots[sc]
    objs = []
    if SPLASH:
        sp_clip = SPLASH.get("clip", "01_splash")
        sp_in = float(SPLASH.get("in", 0.0))
        sp_fade = min(float(SPLASH.get("fade", 0.35)), max(0.0, dur - 0.05))
        keys = [K(0.0, 1)]
        if sp_fade > 0.001:
            keys += [K(dur - sp_fade, 1), K(dur, 0, "out")]
        else:
            keys += [K(dur - .001, 1), K(dur, 0, "lin")]
        objs.append({"type": "flat", "id": "splash", "clips": [clip(sp_clip, 0.0, dur, sp_in)], "a": T(*keys)})
    cam = [W(0, eye_y=1.65, look_y=1.55), W(dur, eye_y=1.65, look_y=1.55)]
    return add_scene(sc, objs, cam, fx={"aperture": 0, "bloom": 0, "grain": 0, "halo": 0})


# ---------------------------------------------------------------- scene 1: cold open
def build_s01():
    sc = 1
    st, dur = slots[sc]
    win = win_at_start(sc)
    objs = []
    clips = []
    cam = []
    logo_t0 = 0.28
    logo_end = min(2.05, max(1.35, dur * 0.38))
    if win >= 1.0:
        logo_t0 = 0.12
        logo_end = min(win, dur * 0.42)
    logo = logo_beat_objs(logo_t0, logo_end)
    objs.append(logo)
    cam += logo_cam(logo_t0, logo_end)
    # One clean screen shot after the mark beat (no rapid flash montage).
    show_t = min(dur - 0.6, logo_end + 0.08)
    clips.append(clip("02_rune", show_t, dur - show_t, 5.4))
    scr = screen(clips)
    scr["p"] = [0, 1.55, 0]
    scr["a"] = T(K(0, 0), K(show_t - .06, 0), K(show_t + .06, 1, "out"), K(dur, 1))
    objs.append(scr)
    cam.append(camf(show_t, "s01_final", e="inout"))
    cam.append(camf(dur - .05, "s01_final", e="lin", ph=.01, pw=.008, ps=-15))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            continue
        fixed.append(k)
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips],
                     fx={"aperture": 0, "bloom": .35, "grain": 0, "halo": 0}, duckDb=-10)


def logo_beat_objs(t0, hold_end):
    span = max(0.9, min(2.2, hold_end - t0))
    logo = {"type": "logo", "id": "logo", "em": 1.45, "color": "ink", "glow": .4,
            "anim": {"t0": round(t0, 5), "assemble": min(.40, span * .25), "sweep": min(.50, span * .34),
                     "sweepDur": min(.75, span * .46), "flash": min(1.20, span * .60), "flashDur": .16},
            "p": T(K(t0, [0, 1.92, 0.0]), K(t0 + .42, [0, 1.92, 0.9], "out")),
            "s": T(K(t0, .12), K(t0 + .44, 1.06, "back"), K(t0 + .78, 1.0, "inout"), K(max(t0 + 1.5, hold_end), 1.0)),
            "r": T(K(t0, [-16, 15, -12]), K(t0 + .56, [0, 0, 0], "back"), K(max(t0 + 1.2, hold_end), [0, 0, 0])),
            "a": T(K(t0, 0), K(t0 + .17, 1, "out"), K(max(t0 + 1.0, hold_end - .30), 1), K(hold_end, 0, "out"))}
    return logo


def logo_cam(t0, hold_end):
    return [
        {"t": round(t0, 5), "eye": [0, 2.02, 5.9], "look": [0, 1.90, 0], "width": 5.45},
        {"t": round(t0 + .55, 5), "eye": [-0.8, 2.02, 5.7], "look": [0, 1.90, 0], "width": 5.32, "e": "inout"},
        {"t": round(t0 + 1.25, 5), "eye": [0.55, 1.96, 6.1], "look": [0, 1.88, 0], "width": 5.45, "e": "inout"},
        {"t": round(max(t0 + 1.3, hold_end), 5), "eye": [0.25, 1.93, 6.25], "look": [0, 1.88, 0], "width": 5.5, "e": "lin"},
    ]


# ---------------------------------------------------------------- scene 2: one server, every client
def build_s02():
    sc = 2
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    intro = 1.75
    ls_a = l("02a")
    ls_b = l("02b")
    ls_c = l("02c")
    ls_d = l("02d")
    ls_e = l("02e")
    ls_f = l("02f")
    close_start = max(ls_d + 0.05, intro + 1.0)
    close_end = close_start + 0.62

    t_tui_start = max(0.9, intro - 0.35)
    target_sync_tui = ls_c + 0.35
    in_tui = clamp(9.0 - (target_sync_tui - t_tui_start), 0.5, 13.0)
    tui_dur = max(0.5, close_end - t_tui_start)

    t_desk_start = max(t_tui_start + 0.25, ls_b - 0.15)
    target_sync_desk = ls_c + 0.65
    in_desk = clamp(9.4 - (target_sync_desk - t_desk_start), 0.5, 13.0)
    desk_dur = max(0.5, close_end - t_desk_start)

    t_phone_start = max(ls_f - 0.25, close_end + 0.25)
    target_phone = ls_f + 0.45
    in_phone = clamp(7.5 - (target_phone - t_phone_start), 0.5, 12.5)
    phone_dur = max(0.5, dur - t_phone_start)

    objs = []

    node_in = 0.15
    objs.append({"type": "node", "id": "core", "text": "NEXUS CORE · YOUR MACHINE", "size": [4.2, .5],
                 "glow": .6, "p": [0, 2.85, 0],
                 "s": T(K(node_in, .7), K(node_in + .45, 1, "back"),
                       K(max(node_in + .5, ls_e), 1), K(ls_e + .35, 1.05, "inout"), K(ls_e + .95, 1, "inout")),
                 "a": T(K(node_in, 0), K(node_in + .3, 1, "out"))})
    # Status line while clients are closed.
    objs.append({"type": "text", "id": "still", "text": "Agent still running", "font": "OpenMono-Medium",
                 "em": .30, "color": "ink", "p": [0, 3.50, 0],
                 "a": T(K(close_end - .10, 0), K(close_end + .15, 1, "out"))})

    line_in = 0.18
    line_a = dict(t_start=line_in, t_end=close_end + .35)
    objs.append({"type": "line", "id": "l_tui", "color": "line", "glow": .6,
                 "pts": T(K(line_in, [0, 2.69, 0, 0, 2.45, 0, -1.85, 2.45, 0, -1.85, 2.16, 0])),
                 "draw": T(K(line_in, 0), K(line_in + .4, 1, "out")),
                 "a": T(K(close_start, 1), K(close_end + .25, 0, "in"))})
    objs.append({"type": "line", "id": "l_desktop", "color": "line", "glow": .6,
                 "pts": T(K(line_in, [0, 2.69, 0, 0, 2.45, 0, 1.85, 2.45, 0, 1.85, 2.16, 0])),
                 "draw": T(K(line_in, 0), K(line_in + .4, 1, "out")),
                 "a": T(K(close_start, 1), K(close_end + .25, 0, "in"))})
    objs.append({"type": "line", "id": "l_phone", "color": "line", "glow": .6,
                 "pts": T(K(t_phone_start, [0, 2.69, 0, 0, 2.45, 0, 2.5, 2.45, 0, 2.5, 2.42, 0])),
                 "draw": T(K(t_phone_start, 0), K(t_phone_start + .45, 1, "out")),
                 "a": T(K(t_phone_start, 0), K(t_phone_start + .05, 1, "out"))})

    tui = screen([clip("02_tui", t_tui_start, tui_dur, in_tui)], id="tui", pos=(-1.85, 1.1, 0))
    tui["p"] = T(K(t_tui_start, [-1.85, 1.1, 0]), K(close_start, [-1.85, 1.1, 0]),
                 K(close_end, [-5.2, 1.1, -1.4], "in"))
    tui["a"] = T(K(0, 0), K(0.15, 1, "out"), K(close_start, 1), K(close_end, 0, "in"))
    desk = screen([clip("02_rune", t_desk_start, desk_dur, in_desk)], id="desktop", pos=(1.85, 1.1, 0))
    desk["p"] = T(K(0, [1.85, 1.1, 0]), K(close_start, [1.85, 1.1, 0]),
                  K(close_end, [4.9, 1.1, -1.4], "in"))
    desk["a"] = T(K(0, 0), K(0.18, 1, "out"), K(close_start, 1), K(close_end, 0, "in"))
    phone = screen([clip("02_phone", t_phone_start, phone_dur, in_phone)], id="phone", pos=(2.5, 1.25, .6), size=[1.06, 2.297])
    phone["rad"] = .12
    phone["bez"] = .03
    phone["p"] = T(K(0, [4.3, 1.25, .6]), K(t_phone_start, [4.3, 1.25, .6]), K(t_phone_start + .7, [2.5, 1.25, .6], "out"))
    phone["r"] = T(K(0, [0, -28, 0]), K(t_phone_start, [0, -28, 0]), K(t_phone_start + .7, [0, -6, 0], "out"))
    phone["a"] = T(K(0, 0), K(t_phone_start, 0), K(t_phone_start + .25, 1, "out"))
    objs += [tui, desk, phone]

    cam = [W(0), W(intro)]
    cam.append(camf(intro + .35, "s02_desktop", e="inout", obj="desktop"))
    cam.append(camf(min(ls_c - .05, intro + 1.4), "s02_desktop", e="lin", obj="desktop"))
    cam.append(camf(ls_c + .1, "s02_tui", e="inout", obj="tui"))
    cam.append(camf(ls_c + .95, "s02_tui", e="lin", obj="tui"))
    cam.append(camf(ls_c + 1.6, "s02_desktop", e="inout", obj="desktop"))
    cam.append(camf(max(ls_d - .25, ls_c + 1.75), "s02_desktop", e="lin", obj="desktop"))
    closed_cam = {"t": round(close_start + .12, 5), "eye": [0.75, 3.35, 8.0], "look": [0, 3.0, 0], "width": 4.8, "e": "inout"}
    cam.append(closed_cam)
    cam.append({"t": round(max(close_start + .3, min(dur - .8, max(ls_e + .35, t_phone_start - .30))), 5),
                "eye": [0.25, 3.20, 8.15], "look": [0, 2.98, 0], "width": 4.9, "e": "lin"})
    cam.append(camf(t_phone_start + .45, "s02_phone", e="hold", obj="phone", safeBottom=None))
    cam.append(camf(dur - .05, "s02_phone", e="lin", ph=-.015, pw=.02, ps=20, obj="phone", safeBottom=None))
    cam.sort(key=lambda k: k["t"])
    # Keep strictly increasing camera key times.
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)

    footage = [{"clip": "02_tui", "at": t_tui_start, "dur": tui_dur, "in": in_tui},
               {"clip": "02_rune", "at": t_desk_start, "dur": desk_dur, "in": in_desk},
               {"clip": "02_phone", "at": t_phone_start, "dur": phone_dur, "in": in_phone}]
    return add_scene(sc, objs, fixed, footage=footage)


# ---------------------------------------------------------------- scene 3: providers
def build_s03():
    sc = 3
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    intro = 0.35
    a_s, a_e = l("03a"), l("03a", 1)
    b_s, b_e = l("03b"), l("03b", 1)
    cutA = max(intro + 1.4, b_s - 0.25)
    cutC = min(dur - 0.75, max(cutA + 0.95, b_s + 0.75))
    targetA = (a_s + a_e) / 2
    inA = clamp(4.0 - (targetA - intro), 0.5, 6.0)
    durA = max(0.5, cutA - intro)
    # Full model picker (Claude, OpenAI, Copilot/Gemini, local Ollama).
    inB = clamp(8.6 - ((b_s + 0.5) - cutA), 0.5, 12.0)
    durB = max(0.4, cutC - cutA)
    # Gemini filter then the switch-model confirmation.
    inC = 11.0
    durC = max(0.5, dur - cutC)
    clips = [clip("03_providers_rune", intro, durA, inA),
             clip("03_providers_rune", cutA, durB, inB),
             clip("03_providers_rune", cutC, durC, inC)]
    scr = screen(clips)
    confirm_t = cutC + max(0.0, 12.0 - inC)
    cam = []
    cam.append(camf(intro + .3, "s03_providers", e="inout", safeBottom=None))
    cam.append(camf(min(cutA - .3, intro + 1.8), "s03_providers", e="lin", pw=.07, safeBottom=None))
    cam.append(camf(min(cutA - .15, intro + 3.1), "s03_providers", e="inout", pw=.15, safeBottom=None))
    cam.append(camf(cutA - .05, "s03_providers", e="lin", pw=.22, safeBottom=None))
    cam.append(camf(cutA + .22, "s03_picker", e="inout"))
    cam.append(camf(cutC - .05, "s03_picker", e="lin"))
    cam.append(camf(cutC + .05, "s03_gemini", e="inout"))
    if confirm_t < dur - 0.1:
        cam.append(camf(confirm_t, "s03_confirm", e="inout"))
        cam.append(camf(dur - .05, "s03_confirm", e="lin"))
    else:
        cam.append(camf(dur - .05, "s03_gemini", e="lin", pw=.01))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs = [scr]
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 4: sub agents
def build_s04():
    sc = 4
    st, dur = slots[sc]
    intro = 0.35
    parent_end = intro + 3.9
    clips = [clip("04_rune", intro, parent_end - intro, 1.8),
             clip("04_rune", parent_end, dur - parent_end, 7.8)]
    scr = screen(clips)
    cam = []
    cam.append(camf(intro + .25, "s04_parent", e="inout"))
    cam.append(camf(parent_end - .15, "s04_parent", e="lin", pw=.01))
    cam.append(camf(parent_end + .15, "s04_child", e="inout"))
    cam.append(camf(min(dur - 1.6, parent_end + 2.2), "s04_child", e="lin", pw=.01))
    cam.append(camf(dur - 1.25, "s04_result", e="inout"))
    cam.append(camf(dur - .06, "s04_result", e="lin", pw=.01))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs = [scr]
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 5: self-forking
def build_s05():
    sc = 5
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    intro = 0.35
    a_s, a_e = l("05a"), l("05a", 1)
    b_s, b_e = l("05b"), l("05b", 1)
    in5 = 3.5
    d5 = min(dur - intro, 15.0 - in5)
    clips = [clip("05_fork_rune", intro, d5, in5)]
    scr = screen(clips)
    cam = []
    cam.append(camf(intro + .3, "s05_chat", e="inout"))
    cam.append(camf(max(intro + .8, b_s - .15), "s05_chat", e="lin"))
    cam.append(camf(b_s + .1, "s05_sidebar", e="inout"))
    cam.append(camf(min(dur - .9, b_s + 1.4), "s05_sidebar", e="lin", pw=.012))
    if has_lid("05c"):
        cam.append(camf(min(dur - .8, l("05c") + .4), "s05_sidebar", e="lin"))
    cam.append(camf(dur - .08, "s05_sidebar", e="lin", pw=.012))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs = [scr]
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 6: browser + page comments
def build_s06():
    sc = 6
    st, dur = slots[sc]
    intro = 0.5
    t_browser_end = 2.3
    t_comment_end = 4.8
    t_fix_end = 6.4
    clips = [clip("06_browser_rune", intro, t_browser_end - intro, 8.0),
             clip("06_page_comment", t_browser_end, t_comment_end - t_browser_end, 2.8),
             clip("06_comment_rune", t_comment_end, t_fix_end - t_comment_end, 2.6),
             clip("06_page_comment", t_fix_end, max(.3, dur - t_fix_end), 10.0)]
    scr = screen(clips)
    cam = []
    cam.append(camf(intro + .22, "s06_browser", e="inout"))
    cam.append(camf(t_browser_end - .05, "s06_browser", e="lin", pw=.008))
    cam.append(camf(t_browser_end + .15, "s06_comment", e="inout"))
    cam.append(camf(t_comment_end - .06, "s06_comment", e="lin", pw=.01))
    cam.append(camf(t_comment_end + .15, "s06_fix", e="inout"))
    cam.append(camf(t_fix_end - .12, "s06_fix", e="lin", pw=.01))
    cam.append(camf(t_fix_end + .1, "s06_page", e="inout"))
    cam.append(camf(dur - .06, "s06_page", e="lin", pw=.01))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs = [scr]
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 7: MCP
def build_s07():
    sc = 7
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    intro = 0.35
    a_s, a_e = l("07a"), l("07a", 1)
    b_s, b_e = l("07b"), l("07b", 1)
    cutB = max(intro + 0.9, b_s - 0.1)
    inA = clamp(4.0 - (max(intro + .3, (a_s + a_e) / 2) - intro), 0.3, 6.0)
    durA = max(0.5, cutB - intro)
    inB = 9.0
    durB = min(max(0.8, dur - cutB), 15.0 - inB)
    clips = [clip("07_mcp_rune", intro, durA, inA),
             clip("07_mcp_rune", cutB, durB, inB)]
    scr = screen(clips)
    cam = []
    cam.append(camf(intro + .3, "s07_settings", e="inout", safeBottom=None))
    cam.append(camf(cutB - .05, "s07_settings", e="lin", safeBottom=None))
    cam.append(camf(cutB + .3, "s07_chat", e="inout"))
    cam.append(camf(min(dur - .5, cutB + 1.6), "s07_chat", e="lin", pw=.02))
    cam.append(camf(dur - .25, "s07_chat", e="lin", pw=.03))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs = [scr]
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 8: skills mid-session
def build_s08():
    sc = 8
    st, dur = slots[sc]
    intro = 0.5
    seg_end = min(2.8, dur - 1.2)
    clips = [clip("08_skills_rune", intro, max(.5, seg_end - intro), .6),
             clip("08_skills_rune", seg_end, max(.4, dur - seg_end), 10.2)]
    scr = screen(clips)
    cam = []
    cam.append(camf(intro + .22, "s08_chat", e="inout"))
    cam.append(camf(seg_end - .12, "s08_chat", e="lin", pw=.008))
    cam.append(camf(seg_end + .12, "s08_loading", e="inout"))
    cam.append(camf(dur - .08, "s08_loading", e="lin", pw=.012))
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs = [scr]
    return add_scene(sc, objs, fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 9: montage
def build_s09():
    sc = 9
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    lbs = [b for b in local_beats(sc) if b > -1e-4]
    if not lbs or lbs[0] > 0.05:
        lbs = [0.0] + lbs

    def snap_near(t):
        return nearest_beat(t, lbs)

    def snap_floor(t):
        return floor_beat(t, lbs)

    a_s, a_e = l("09a"), l("09a", 1)
    b_s, b_e = l("09b"), l("09b", 1)
    c_s, c_e = l("09c"), l("09c", 1)
    d_s, d_e = l("09d"), l("09d", 1)
    e_s, e_e = l("09e"), l("09e", 1)
    shots = [
        ("09_code_rune", 2.0, "s09_code", "Monty kernel"),
        ("09_firecrawl_rune", 4.6, "s09_firecrawl", "Firecrawl"),
        ("06_browser_rune", 4.5, "s09_browser", "Browser use"),
        ("09_ask_rune", 2.8, "s09_ask", "Ask"),
        ("09_automation_rune", 2.3, "s09_automation", "Automations"),
        ("09_worktree_rune", 2.5, "s09_worktree", "Worktrees"),
        ("09_manager_rune", 4.2, "s09_manager", "Manager"),
        ("09_inspector_rune", 2.5, "s09_inspector", "Inspector"),
    ]
    win = win_at_start(sc)
    feature_start = floor_beat(win - 0.05, lbs) if win >= 0.8 else 0.0
    feature_start = clamp(feature_start, 0.0, max(0.0, dur - B * 4))
    targets = [
        feature_start,
        max(feature_start + B, snap_floor(b_s)),
        snap_near((b_s + c_s) / 2),
        snap_floor(c_s),
        snap_floor(d_s),
        snap_near((d_s + d_e) / 2),
        ceil_beat(e_s, lbs),
        snap_near((e_s + e_e) / 2),
        dur,
    ]
    cuts = [targets[0]]
    for t in targets[1:-1]:
        prev = cuts[-1]
        t = max(t, prev + B)
        remain = len(targets) - len(cuts) - 1
        t = min(t, dur - B * remain)
        cuts.append(round(t, 5))
    cuts.append(dur)
    for i in range(len(cuts) - 2, 0, -1):
        if cuts[i] >= cuts[i + 1] - 0.05:
            cuts[i] = max(cuts[i - 1] + B, cuts[i + 1] - B)

    clips = []
    cam = []
    # Music-window drop: rapid flashes of the montage features on the beat.
    if feature_start > 0.08:
        intro_beats = [b for b in lbs if -1e-4 <= b < feature_start - 0.05]
        if not intro_beats or intro_beats[0] > 0.05:
            intro_beats = [0.0] + intro_beats
        intro_bounds = intro_beats + [feature_start]
        for i in range(len(intro_bounds) - 1):
            t0, t1 = intro_bounds[i], intro_bounds[i + 1]
            if t1 - t0 < 0.08:
                continue
            name, inn, key, _label = shots[(i * 3 + 3) % len(shots)]
            clips.append(clip(name, t0, t1 - t0, inn + 0.25))
            cp = cam_params(key)
            cam.append(F(t0, cp["uv"], cp["srcw"], yaw=cp["yaw"], pitch=cp["pitch"], dist=cp["dist"], e="hold"))
            cam.append(F(t1 - .015, [cp["uv"][0] + .02, cp["uv"][1] + .015], cp["srcw"] - 25,
                         yaw=cp["yaw"], pitch=cp["pitch"], dist=cp["dist"], e="lin"))
    n = min(len(shots), len(cuts) - 1)
    for i in range(n):
        t0, t1 = cuts[i], cuts[i + 1]
        name, inn, key, label = shots[i]
        d = max(0.12, t1 - t0)
        clips.append(clip(name, t0, d, inn))
        cp = cam_params(key)
        cam.append(F(t0, cp["uv"], cp["srcw"], yaw=cp["yaw"], pitch=cp["pitch"], dist=cp["dist"], e="hold"))
        cam.append(F(min(t1 - .02, t0 + min(.55, d * .55)), [cp["uv"][0] + .012, cp["uv"][1] + .01], cp["srcw"] - 15,
                     yaw=cp["yaw"], pitch=cp["pitch"], dist=cp["dist"], e="lin"))
        add_cap(st + t0 + 0.10, min(d - 0.16, 1.55), label)
    scr = screen(clips)
    scr["p"] = [0, 1.1, 0]
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            continue
        fixed.append(k)
    return add_scene(sc, [scr], fixed, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 10: outro
def build_s10():
    sc = 10
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    cut = l("10d", 1) if has_lid("10d") else dur - 0.80
    cut = max(dur - 1.10, min(dur - 0.72, cut))
    avail = max(0.55, dur - cut)
    t_word = cut + min(0.24, avail * 0.30)
    objs = [{"type": "ambient", "id": "ambient"}]
    logo = {"type": "logo", "id": "logo", "em": 1.45, "color": "ink", "glow": .42,
            "anim": {"t0": round(cut, 5), "assemble": min(.20, avail * .25),
                     "sweep": min(.20, avail * .25), "sweepDur": min(.34, avail * .44),
                     "flash": min(.56, avail * .68), "flashDur": .10},
            "p": T(K(cut, [0, 2.49, 0.2]), K(cut + .25, [0, 2.49, 0.95], "out")),
            "s": T(K(cut, .82), K(cut + .28, 1.0, "back"), K(dur, 1.0)),
            "r": T(K(cut, [-8, 10, -6]), K(cut + .24, [0, 0, 0], "back"), K(dur, [0, 0, 0])),
            "a": T(K(0, 0), K(cut - .001, 0, "hold"), K(cut, 1, "hold"))}
    word = {"type": "text", "id": "wordmark", "text": "nexus", "font": "OpenMono-Medium", "tracking": .025,
            "em": .72, "color": "ink",
            "p": T(K(t_word, [0, 1.08, -0.35]), K(t_word + .20, [0, 1.08, 0.85], "out")),
            "s": T(K(t_word, .94), K(t_word + .20, 1.0, "back")),
            "a": T(K(t_word, 0), K(t_word + .14, 1, "out"))}
    cam = [
        {"t": 0.0, "eye": [0, 1.95, 9.3], "look": [0, 1.95, 0], "width": 6.8},
        {"t": round(max(0.2, cut - .03), 5), "eye": [-0.4, 1.93, 9.0], "look": [0, 1.93, 0], "width": 6.6, "e": "inout"},
        {"t": round(cut, 5), "eye": [0, 2.0, 6.1], "look": [0, 1.90, 0], "width": 5.6, "e": "hold"},
        {"t": round(cut + max(.25, avail * .35), 5), "eye": [-0.35, 2.0, 5.95], "look": [0, 1.90, 0], "width": 5.55, "e": "inout"},
        {"t": round(cut + max(.5, avail * .7), 5), "eye": [0.3, 1.97, 6.15], "look": [0, 1.89, 0], "width": 5.65, "e": "inout"},
        {"t": round(dur, 5), "eye": [0, 1.96, 6.2], "look": [0, 1.89, 0], "width": 5.7, "e": "lin"},
    ]
    cam.sort(key=lambda k: k["t"])
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)
    objs += [logo, word]
    return add_scene(sc, objs, fixed, fx={"aperture": 0, "bloom": .35, "grain": 0, "halo": 0})


# ---------------------------------------------------------------- captions (v2.3)
def build_captions():
    if has_lid("01c"):
        line_caption("01c", "Nothing *personal.*", tail=0.45)
    else:
        line_caption("01b", "It works *without you.*", start_lead=0.05, tail=0.4)
    # Scene 2 diagram caption, plus the phone punchline when present.
    s2 = slots[2][0]
    b_s2 = loc_line("02b", 0, 2)
    add_cap(s2 + 0.55, min(3.4, max(1.8, b_s2 - 0.4)), "Runs on your machine. Clients are *windows* into it.")
    if has_lid("02e"):
        line_caption("02e", "The agent keeps going. It lives on the server, not in the *window.*", start_lead=0.05, tail=0.35)
    if has_lid("02g"):
        line_caption("02g", "Yes, from bed. *Nobody has to know.*", start_lead=-0.1, tail=0.4)
    # Scene 3
    if has_lid("03b") and has_lid("03c"):
        a = lt("03b", 0)
        b = min(slots[3][0] + slots[3][1] - .25, lt("03c", 1) + .35)
        add_cap(a, b - a, "Nexus has no favourites. *Publicly.*")
    elif has_lid("03b"):
        line_caption("03b", "Nexus has no favourites.", tail=0.4)
    # Scene 4
    if has_lid("04e"):
        line_caption("04e", "Finally, a colleague who reads the *whole thread.*", start_lead=0.05, tail=0.35)
    # Scene 5
    if has_lid("05c"):
        line_caption("05c", "Indecision has never been this *cheap.*", start_lead=-0.05, tail=0.4)
    else:
        line_caption("05b", "Forks share the prompt cache, so it's *cheap.*", start_lead=0.05, tail=0.45)
    # Scene 6
    if has_lid("06b"):
        line_caption("06b", "See something off? Comment right on the *page.*", start_lead=0.05, tail=0.08)
    if has_lid("06c"):
        line_caption("06c", "The agent gets the element and a *screenshot.*", start_lead=0.05, tail=0.28)
    # Scene 7
    line_caption("07b", "More tools. *Fewer tabs.*", start_lead=0.05, tail=0.4)
    # Scene 8
    if has_lid("08c"):
        a = lt("08b", 0)
        b = min(slots[8][0] + slots[8][1] - .25, lt("08c", 1) + .35)
        add_cap(a, b - a, "No restart. No retraining. *No team offsite.*")
    else:
        line_caption("08b", "*No restart.*", start_lead=0.05, tail=0.4)


    # Scene 10: normal captions for 10a-10c, then the typed composer punchline.
    if has_lid("10a"):
        line_caption("10a", "One server, on your machine. Every client. Every model.", start_lead=0.0, tail=0.05)
    if has_lid("10b"):
        line_caption("10b", "Nexus.", start_lead=0.0, tail=0.03)
    if has_lid("10c"):
        line_caption("10c", "Go build something.", start_lead=0.0, tail=0.08)
    if has_lid("10d"):
        d10 = lt("10d", 1) - lt("10d", 0)
        add_cap(lt("10d", 0), d10, "Or let it.", style="composer", typeDur=d10)


# ---------------------------------------------------------------- assemble
scenes = ([build_s00()] if 0 in slots else []) + [build_s01(), build_s02(), build_s03(), build_s04(), build_s05(),
          build_s06(), build_s07(), build_s08(), build_s09(), build_s10()]
build_captions()
captions.sort(key=lambda c: c["t"])

# SFX: sparse hits on the new slot/beat grid.
def beat_global(t):
    return min(BEATS, key=lambda b: abs(b - t))


sfx = []
sfx.append({"t": round(beat_global(min(0.5, slots[1][0] + 0.48)), 3), "file": "impact_2.wav", "gain": 0.42})
if len(scenes[0]["camera"]) > 2:
    fl = next((k["t"] for k in scenes[0]["camera"] if k.get("focus") == "main"), 1.9)
    sfx.append({"t": round(beat_global(slots[1][0] + fl), 3), "file": "whoosh_1.wav", "gain": 0.34})
for sc, fname, gain in ((2, "whoosh_1.wav", .30), (4, "whoosh_2.wav", .32), (6, "whoosh_1.wav", .32), (9, "impact_1.wav", .45)):
    sfx.append({"t": round(slots[sc][0], 3), "file": fname, "gain": gain})
sfx.append({"t": round(max(0.0, slots[10][0] - 1.8), 3), "file": "riser_1.wav", "gain": 0.42})
sfx.sort(key=lambda s: s["t"])

timeline = {
    "fps": 60,
    "width": 1920,
    "height": 1080,
    "bpm": round(BPM, 3),
    "beat": round(BEAT, 6),
    "duration": round(TOTAL_DURATION, 5),
    "fonts": "fonts",
    "captionStyle": CAPTION_STYLE,
    "aperture": 0.1,
    "scenes": scenes,
    "music": {"file": "../audio/music.wav", "duckDb": -20, "duckRamp": 0.25, "fadeOut": 2.0},
    "sfx": sfx,
    "captions": captions,
}
json.dump(timeline, open("timeline.json", "w"), indent=1, ensure_ascii=False)
print(f"authored {len(scenes)} scenes, {len(captions)} captions, {round(TOTAL_DURATION * 60)} frames, {TOTAL_DURATION:.3f}s from {cfg_path or 'config'}")
