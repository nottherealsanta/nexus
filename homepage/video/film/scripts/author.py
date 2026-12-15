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
    if sc not in slots:
        continue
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
# Shared scene-2 / 10a diagram layout: screens centred with even margins, a compact node,
# and bracket verticals ending on the screens' outer top edges.
DIAG_SCREEN_X = 1.85
DIAG_SCREEN_Y = 1.1
DIAG_BEZ = .035
DIAG_SCREEN_TOP = DIAG_SCREEN_Y + SIZE[1] * .5 + DIAG_BEZ
DIAG_NODE_SIZE = [2.35, .41]
DIAG_NODE_Y = 2.74
DIAG_NODE_TRACKING = .02
DIAG_BRACKET_Y = DIAG_NODE_Y - DIAG_NODE_SIZE[1] * .5 - .12
DIAG_LOOK_Y = 1.18
DIAG_CAM_W = 8.2


def diagram_branch_points(side):
    return [0, round(DIAG_NODE_Y - DIAG_NODE_SIZE[1] * .5 + .025, 5), 0,
            0, round(DIAG_BRACKET_Y, 5), 0,
            side * DIAG_SCREEN_X, round(DIAG_BRACKET_Y, 5), 0,
            side * DIAG_SCREEN_X, round(DIAG_SCREEN_TOP, 5), 0]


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


def add_scene(sc, objects, camera, footage=None, fx=None, duckDb=None, fadeOut=None):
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
    if fadeOut is not None:
        d["fadeOut"] = round(float(fadeOut), 5)
    return d


def clamp(v, a, b):
    return max(a, min(b, v))


# Camera language v7: farther, angled 3D screens with gentle orbital parallax.
# Per-shot CAM entries can be [uv, srcw] or [uv, srcw, yaw, pitch] or a dict with
# uv, srcw, yaw, pitch, dist, orbit_yaw, orbit_pitch. Missing fields use CAM_DEFAULT.
CAM_DEFAULT = {"yaw": -14.0, "pitch": 8.5, "dist": 2.0, "orbit_yaw": 1.5, "orbit_pitch": 0.6}
CAM = {
    "s01_final": ([.52, .52], 3400, -15, 9),
    "s03_wide": ([.50, .50], 4850, -14, 8),
    "s03_providers": ([.60, .26], 2100, -14, 8),
    "s03_picker": ([.54, .45], 3200, -15, 8),
    "s03_gemini": ([.54, .52], 3000, -15, 9),
    "s03_confirm": ([.51, .50], 3000, -13, 8),
    "s04_wide": ([.50, .50], 4850, -15, 8),
    "s04_parent": ([.47, .58], 2800, -15, 8),
    "s04_child": ([.50, .58], 2800, 14, 8),
    "s04_result": ([.48, .67], 2600, -13, 8),
    "s04_chat": ([.47, .58], 2800, -15, 8),
    "s04_sidebar": ([.50, .58], 2800, 14, 8),
    "s04_scout": ([.50, .58], 2800, 14, 8),
    "s05_wide": ([.50, .50], 4850, -15, 9),
    "s05_chat": ([.52, .55], 2900, -15, 9),
    "s05_sidebar": ([.52, .55], 2900, 14, 8),
    "s06_wide": ([.50, .50], 4850, -15, 9),
    "s06_browser": ([.54, .48], 4000, -15, 9),
    "s06_comment": ([.54, .62], 3700, 15, 9),
    "s06_fix": ([.52, .52], 2800, -15, 9),
    "s06_page": ([.54, .53], 4000, 14, 8),
    "s07_wide": ([.50, .50], 4850, 15, 8),
    "s07_settings": ([.577, .173], 1600, 15, 9),
    "s07_chat": ([.52, .50], 3000, -15, 9),
    "s08_wide": ([.50, .50], 4850, -14, 8),
    "s08_chat": ([.54, .75], 3200, -14, 8),
    "s08_loading": ([.52, .53], 3100, 14, 8),
    "s09_code_wide": ([.50, .50], 4850, -14, 8),
    "s09_code": ([.53, .55], 2900, -15, 9),
    "s09_firecrawl": ([.52, .50], 3000, -15, 8),
    "s09_browser_wide": ([.50, .50], 4850, -14, 8),
    "s09_browser": ([.54, .50], 3300, -15, 9),
    "s09_ask": ([.53, .58], 2600, 14, 8),
    "s09_automation_wide": ([.50, .50], 4850, -14, 8),
    "s09_automation": ([.54, .58], 2700, -14, 8),
    "s09_worktree": ([.52, .56], 2800, 14, 8),
    "s09_manager_wide": ([.50, .50], 4850, 14, 8),
    "s09_manager": ([.65, .36], 3800, 15, 8),
    "s09_inspector": ([.53, .48], 3400, -15, 9),
    "s09_mermaid": ([.53, .52], 3000, -14, 8),
    "s09_terminal": ([.47, .53], 3200, -15, 9),
    "s02_tui": ([.57, .55], 2700, -15, 9),
    "s02_desktop": ([.52, .55], 2900, 14, 9),
    "s02_echo": ([.57, .58], 2350, 14, 8),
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


def add_cap(t, dur, text, style=None, typeDur=None, y=None):
    t = round(t, 3)
    dur = round(max(0.6, dur), 3)
    d = {"t": t, "dur": dur, "text": text}
    if style:
        d["style"] = style
    if typeDur is not None:
        d["typeDur"] = round(typeDur, 4)
    if y is not None:
        d["y"] = round(float(y), 4)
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


# ---------------------------------------------------------------- scene 1: cold open
def build_s01():
    sc = 1
    st, dur = slots[sc]
    objs = []
    clips = [clip("02_rune", 0.0, dur, 3.4)]
    scr = screen(clips)
    scr["p"] = [0, 1.55, 0]
    objs.append(scr)
    cam = []
    cam.append(F(0.0, [.5, .5], 3860, yaw=0, pitch=0, obj="main", safeBottom=None,
                 orbit_yaw=0, orbit_pitch=0))
    cam.append(camf(2.15, "s01_final", e="lin"))
    cam.append(camf(dur - .05, "s01_final", e="lin", ph=.01, pw=.008, ps=-15))
    cam.sort(key=lambda k: k["t"])
    return add_scene(sc, objs, cam, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips],
                     fx={"aperture": 0, "bloom": .35, "grain": 0, "halo": 0}, duckDb=-10)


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

    t_tui_start = max(0.9, intro - 0.35)
    t_type_start = ls_c + 0.16
    in_tui = clamp(9.167 - (t_type_start - t_tui_start), 0.5, 13.0)

    t_desk_start = max(t_tui_start + 0.25, ls_b - 0.15)
    target_sync_desk = ls_c + 0.65
    in_desk = clamp(9.4 - (target_sync_desk - t_desk_start), 0.5, 13.0)
    t_echo = t_desk_start + (11.583 - in_desk)
    t_cut_desktop = t_echo - 0.55
    close_start = max(ls_d + 0.35, t_echo + 1.30)
    close_end = close_start + 0.62
    tui_dur = max(0.5, close_end - t_tui_start)
    desk_dur = max(0.5, close_end - t_desk_start)

    t_trans = l("02e", 1) - 0.74
    t_phone_in = t_trans + 0.25
    t_line = t_trans + 0.42
    t_phone = t_trans + 0.47
    in_phone = 8.0
    phone_dur = max(0.5, dur - t_phone_in)
    comp_a = T(K(0, 0), K(t_phone_in, 0, "lin"), K(t_phone_in + .16, 1, "lin"))

    objs = []

    objs.append({"type": "node", "id": "core", "text": "NEXUS CORE · YOUR MACHINE", "size": DIAG_NODE_SIZE,
                 "tracking": DIAG_NODE_TRACKING, "glow": .6,
                 "p": T(K(0, [0, DIAG_NODE_Y, 0]), K(t_trans, [0, DIAG_NODE_Y, 0], "lin"),
                       K(t_phone, [-1.30, 2.85, 0], "inout")),
                 "s": T(K(0, .85), K(.45, 1, "back"),
                       K(max(.5, ls_e), 1), K(ls_e + .35, 1.05, "inout"), K(ls_e + .95, 1, "inout"),
                       K(t_trans, 1, "lin"), K(t_phone, .619, "inout")),
                 "a": T(K(0, 1))})
    # Status line while clients are closed.
    objs.append({"type": "text", "id": "still", "text": "Agent still running", "font": "OpenMono-Medium",
                 "em": .30, "color": "ink", "p": [0, 3.50, 0],
                 "a": T(K(close_end - .10, 0), K(close_end + .15, 1, "out"),
                        K(t_trans, 1, "lin"), K(t_trans + .15, 0, "lin"))})

    line_in = 0.0
    objs.append({"type": "line", "id": "l_tui", "color": "line", "glow": .6,
                 "pts": T(K(line_in, diagram_branch_points(-1))),
                 "draw": T(K(line_in, 0), K(line_in + .4, 1, "out")),
                 "a": T(K(close_start, 1), K(close_end + .25, 0, "in"))})
    objs.append({"type": "line", "id": "l_desktop", "color": "line", "glow": .6,
                 "pts": T(K(line_in, diagram_branch_points(1))),
                 "draw": T(K(line_in, 0), K(line_in + .4, 1, "out")),
                 "a": T(K(close_start, 1), K(close_end + .25, 0, "in"))})
    # Phone shot composition: the server node becomes the left label, connector, full portrait phone right.
    objs.append({"type": "line", "id": "l_phone", "color": "line", "glow": .6,
                 "width": .014,
                 "pts": [round(-1.30 + DIAG_NODE_SIZE[0] * .619 * .5, 4), 2.85, 0, 1.0, 2.85, 0],
                 "draw": T(K(t_line, 0), K(t_line + .15, 1, "out")),
                 "a": T(K(0, 0), K(t_line, 0, "lin"), K(t_line + .03, 1, "lin"))})

    tui = screen([clip("02_tui", t_tui_start, tui_dur, in_tui)], id="tui", pos=(-DIAG_SCREEN_X, DIAG_SCREEN_Y, 0))
    tui["p"] = T(K(t_tui_start, [-DIAG_SCREEN_X, DIAG_SCREEN_Y, 0]),
                 K(close_start, [-DIAG_SCREEN_X, DIAG_SCREEN_Y, 0]),
                 K(close_end, [-2.05, 1.1, -0.2], "in"))
    tui["a"] = T(K(0, 1), K(close_start, 1), K(close_end, 0, "in"))
    desk = screen([clip("02_rune", t_desk_start, desk_dur, in_desk)], id="desktop", pos=(DIAG_SCREEN_X, DIAG_SCREEN_Y, 0))
    desk["p"] = T(K(0, [DIAG_SCREEN_X, DIAG_SCREEN_Y, 0]),
                  K(close_start, [DIAG_SCREEN_X, DIAG_SCREEN_Y, 0]),
                  K(close_end, [2.05, 1.1, -0.2], "in"))
    desk["a"] = T(K(0, 1), K(close_start, 1), K(close_end, 0, "in"))
    phone = screen([clip("02_phone", t_phone_in, phone_dur, in_phone)], id="phone", pos=(1.55, 2.85, 0), size=[1.06, 2.297])
    phone["rad"] = .12
    phone["bez"] = .03
    phone["p"] = [1.55, 2.85, 0]
    phone["r"] = T(K(0, [4, 12, 0]), K(dur, [5, 14, 0], "lin"))
    phone["a"] = comp_a
    objs += [tui, desk, phone]

    cam = [W(0, eye_y=DIAG_LOOK_Y, look_y=DIAG_LOOK_Y, width=DIAG_CAM_W),
           W(intro, eye_y=DIAG_LOOK_Y, look_y=DIAG_LOOK_Y, width=DIAG_CAM_W)]
    cam.append(camf(intro + .35, "s02_desktop", e="hold", obj="desktop"))
    cam.append(camf(min(ls_c - .05, intro + 1.4), "s02_desktop", e="lin", obj="desktop"))
    cam.append(camf(ls_c + .1, "s02_tui", e="hold", obj="tui"))
    cam.append(camf(t_cut_desktop - .04, "s02_tui", e="lin", obj="tui", ph=.01))
    cam.append(camf(t_cut_desktop, "s02_desktop", e="hold", obj="desktop"))
    cam.append(camf(t_echo + .24, "s02_echo", e="inout", obj="desktop"))
    cam.append(camf(close_start - .06, "s02_echo", e="lin", obj="desktop", ps=-15))
    cam.append({"t": round(close_start, 5), "eye": [0.0, 1.82, 10.4], "look": [0, 1.75, 0], "width": 7.8, "e": "hold"})
    cam.append({"t": round(close_end, 5), "eye": [0.0, 1.82, 10.4], "look": [0, 1.75, 0], "width": 7.7, "e": "lin"})
    cam.append({"t": round(close_end + .45, 5), "eye": [0.55, 3.50, 8.0], "look": [0, 3.20, 0], "width": 5.4, "e": "inout"})
    cam.append({"t": round(t_trans, 5), "eye": [0.20, 3.48, 8.0], "look": [0, 3.27, 0], "width": 4.40, "e": "lin"})
    cam.append({"t": round(t_phone, 5), "eye": [0.0, 2.87, 8.0], "look": [0, 2.55, 0], "width": 5.62, "e": "inout"})
    cam.append({"t": round(dur, 5), "eye": [0.0, 2.877, 8.0], "look": [0, 2.557, 0], "width": 5.48, "e": "lin"})
    cam.sort(key=lambda k: k["t"])
    # Keep strictly increasing camera key times.
    fixed = []
    for k in cam:
        if fixed and k["t"] <= fixed[-1]["t"] + 1e-3:
            k["t"] = round(fixed[-1]["t"] + 0.02, 5)
        fixed.append(k)

    footage = [{"clip": "02_tui", "at": t_tui_start, "dur": tui_dur, "in": in_tui},
               {"clip": "02_rune", "at": t_desk_start, "dur": desk_dur, "in": in_desk},
               {"clip": "02_phone", "at": t_phone_in, "dur": phone_dur, "in": in_phone}]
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
    cam.append(camf(0.0, "s03_wide", safeBottom=0.825))
    cam.append(camf(intro + .95, "s03_providers", e="inout", safeBottom=None))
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
    cam.append(camf(0.0, "s04_wide", safeBottom=0.825))
    cam.append(camf(intro + .95, "s04_parent", e="inout"))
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
    cam.append(camf(0.0, "s05_wide", safeBottom=0.825))
    cam.append(camf(intro + .9, "s05_chat", e="inout"))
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
    cam.append(camf(0.0, "s06_wide", safeBottom=0.825))
    cam.append(camf(intro + .65, "s06_browser", e="inout"))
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
    # 07_mcp_rune was re-recorded in v7f: settings page moved from 2.0-6.2 to 1.9-4.35 s
    # and chat events moved ~3.0 s earlier. Retarget each old in-point accordingly.
    old_inA = clamp(4.0 - (max(intro + .3, (a_s + a_e) / 2) - intro), 0.3, 6.0)
    inA = 1.9 + (old_inA - 2.0) * (4.35 - 1.9) / (6.2 - 2.0)
    durA = max(0.5, cutB - intro)
    inB = 6.0
    durB = min(max(0.8, dur - cutB), 15.0 - inB)
    clips = [clip("07_mcp_rune", intro, durA, inA),
             clip("07_mcp_rune", cutB, durB, inB)]
    scr = screen(clips)
    cam = []
    cam.append(camf(0.0, "s07_wide", safeBottom=0.825))
    cam.append(camf(intro + .75, "s07_settings", e="inout", safeBottom=None))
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
    cam.append(camf(0.0, "s08_wide", safeBottom=0.825))
    cam.append(camf(intro + .7, "s08_chat", e="inout"))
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
        ("09_code_rune", 2.0, "s09_code", "s09_code_wide", "Monty kernel"),
        ("09_firecrawl_rune", 4.6, "s09_firecrawl", "s09_firecrawl", "Firecrawl"),
        ("06_browser_rune", 4.5, "s09_browser", "s09_browser_wide", "Browser use"),
        ("09_ask_rune", 2.8, "s09_ask", "s09_ask", "Ask"),
        ("09_automation_rune", 2.3, "s09_automation", "s09_automation_wide", "Automations"),
        ("09_worktree_rune", 2.5, "s09_worktree", "s09_worktree", "Worktrees"),
        ("09_manager_rune", 4.2, "s09_manager", "s09_manager_wide", "Manager"),
        ("09_inspector_rune", 2.5, "s09_inspector", "s09_inspector", "Inspector"),
    ]
    # Each montage shot is one continuous linear camera move (no hold, no settle at the cut).
    # Even shots are whole-screen framings, odd shots close readings; lateral drifts and
    # yaw/pitch orbit alternate direction between consecutive clips.
    moves = [
        ((.48, .50, 4800, -13.5, 8.2), (.52, .51, 5200, -15.5, 7.8)),   # code: wide, pull out, right
        ((.56, .50, 3250, -16.0, 8.2), (.50, .52, 2750, -13.5, 8.4)),   # firecrawl: close, push in, left
        ((.45, .49, 4850, -17.0, 9.0), (.55, .51, 4950, -11.5, 8.0)),   # browser: wide, drift right, orbit
        ((.58, .60, 2900, 16.0, 8.4), (.48, .55, 2500, 12.5, 7.8)),     # ask: close, push in, left
        ((.46, .56, 4800, -13.0, 8.2), (.56, .58, 5200, -16.0, 8.4)),   # automation: wide, pull out, right
        ((.57, .55, 3050, 16.0, 8.4), (.47, .57, 2650, 13.0, 8.0)),     # worktree: close, push in, left
        ((.45, .41, 4850, 17.0, 8.6), (.55, .37, 4980, 12.0, 7.8)),     # manager: wide, drift right, orbit
        ((.57, .47, 3550, -13.0, 9.4), (.47, .49, 3150, -16.5, 8.6)),   # inspector: close, push in, left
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
            name, inn, key, wide_key, _label = shots[(i * 3 + 3) % len(shots)]
            clips.append(clip(name, t0, t1 - t0, inn + 0.25))
            cp = cam_params(key if i % 2 else wide_key)
            cam.append(F(t0, cp["uv"], cp["srcw"], yaw=cp["yaw"], pitch=cp["pitch"], dist=cp["dist"], e="lin"))
            cam.append(F(t1 - .015, [cp["uv"][0] + .02, cp["uv"][1] + .015], cp["srcw"] - 25,
                         yaw=cp["yaw"], pitch=cp["pitch"], dist=cp["dist"], e="lin"))
    n = min(len(shots), len(cuts) - 1)
    for i in range(n):
        t0, t1 = cuts[i], cuts[i + 1]
        name, inn, key, wide_key, label = shots[i]
        d = max(0.12, t1 - t0)
        clips.append(clip(name, t0, d, inn))
        is_wide = i % 2 == 0
        cp = cam_params(wide_key if is_wide else key)
        start, end = moves[i % len(moves)]
        def pose(t, vals, e=None):
            u, v, srcw, yaw, pitch = vals
            return F(t, [u, v], srcw, yaw=yaw, pitch=pitch, dist=cp["dist"],
                     orbit_yaw=cp["orbit_yaw"], orbit_pitch=cp["orbit_pitch"],
                     safeBottom=0.825 if is_wide else 0.85, e=e)
        cam.append(pose(t0, start, e="lin"))
        cam.append(pose(t1, end, e="lin"))
        add_cap(st + t0 + 0.10, min(d - 0.16, 1.55), label)
    scr = screen(clips)
    scr["p"] = [0, 1.1, 0]
    cam.sort(key=lambda k: k["t"])
    return add_scene(sc, [scr], cam, footage=[{"clip": c["clip"], "at": c["at"], "dur": c["dur"], "in": c["in"]} for c in clips])


# ---------------------------------------------------------------- scene 10: outro
def build_s10():
    sc = 10
    st, dur = slots[sc]
    l = lambda lid, e=0: loc_line(lid, e, sc)
    t_10b = l("10b")
    logo_t0 = t_10b - 0.02
    # 10a: composed node + clients diagram (readable, not black).
    objs = []
    hide = T(K(0, 1), K(logo_t0, 0, "hold"))
    objs.append({"type": "node", "id": "core", "text": "NEXUS CORE · YOUR MACHINE", "size": DIAG_NODE_SIZE,
                 "tracking": DIAG_NODE_TRACKING, "glow": .6, "p": [0, DIAG_NODE_Y, 0], "s": 1, "a": hide})
    objs.append({"type": "line", "id": "l_tui", "color": "line", "glow": .6,
                 "pts": diagram_branch_points(-1),
                 "draw": 1, "a": hide})
    objs.append({"type": "line", "id": "l_desktop", "color": "line", "glow": .6,
                 "pts": diagram_branch_points(1),
                 "draw": 1, "a": hide})
    tui = screen([clip("02_tui", 0.0, logo_t0 + .03, 8.6)], id="tui", pos=(-DIAG_SCREEN_X, DIAG_SCREEN_Y, 0))
    tui["a"] = hide
    desk = screen([clip("02_rune", 0.0, logo_t0 + .03, 6.2)], id="desktop", pos=(DIAG_SCREEN_X, DIAG_SCREEN_Y, 0))
    desk["a"] = hide
    objs += [tui, desk]

    # Logo + wordmark section: ~1/9 frame width, pair re-centred.
    look_y = 1.85
    logo_y = 1.925
    word_y = 1.668
    flash2_local = dur - 1.12
    logo = {"type": "logo", "id": "logo", "em": 0.435, "color": "ink", "glow": .5,
            "anim": {"t0": round(logo_t0, 5), "assemble": .42, "sweep": .46, "sweepDur": .52,
                     "flash": -1, "flashDur": 0,
                     "flash2": round(flash2_local - logo_t0, 5), "flash2Dur": .24},
            "p": [0, logo_y, 0],
            "s": T(K(logo_t0, .90), K(logo_t0 + .48, 1.0, "back"), K(dur, 1.0)),
            "r": T(K(logo_t0, [-5, 7, -3]), K(logo_t0 + .45, [0, 0, 0], "back"), K(dur, [0, 0, 0])),
            "a": T(K(0, 0), K(logo_t0 - .001, 0, "hold"), K(logo_t0, 1, "hold"))}
    t_word = logo_t0 + .98
    word = {"type": "text", "id": "wordmark", "text": "nexus", "font": "OpenMono-Medium", "tracking": .025,
            "em": .153, "color": "ink",
            "p": [0, word_y, 0],
            "s": T(K(t_word, .95), K(t_word + .28, 1.0, "back")),
            "a": T(K(t_word, 0), K(t_word + .26, 1, "out"))}
    cam = [
        {"t": 0.0, "eye": [0.0, DIAG_LOOK_Y, 10.4], "look": [0.0, DIAG_LOOK_Y, 0], "width": 8.1},
        {"t": round(logo_t0 - .02, 5), "eye": [0.0, DIAG_LOOK_Y, 10.4], "look": [0.0, DIAG_LOOK_Y, 0],
         "width": 8.3, "e": "inout"},
        {"t": round(logo_t0, 5), "eye": [0, look_y, 7.0], "look": [0, look_y, 0], "width": 4.0, "e": "hold"},
        {"t": round(dur, 5), "eye": [0, look_y, 7.0], "look": [0, look_y, 0], "width": 4.0, "e": "lin"},
    ]
    objs += [logo, word]
    return add_scene(sc, objs, cam, fx={"aperture": 0, "bloom": .35, "grain": 0, "halo": 0}, fadeOut=.55)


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
        line_caption("02e", "The agent keeps going. It lives in the background, not in a *window.*",
                     start_lead=0.05, tail=0.08)
    if has_lid("02f"):
        line_caption("02f", "Check in from your phone.", start_lead=0.0, tail=0.10)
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
    if has_lid("04b"):
        a = lt("04b", 0)
        add_cap(a + 0.18, 1.18, "A scout reads the code.")
        b0 = a + 1.45
        b1 = min(lt("04b", 1) + 0.35, slots[4][0] + slots[4][1] - .06)
        add_cap(b0, max(0.65, b1 - b0),
                "Builder agents can work in parallel and can use *separate worktrees.*")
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


    # Scene 10: 10a over the diagram, no caption for 10b (the logo + wordmark are it),
    # 10c normal caption, then the typed composer line below the logo replacing 10c.
    if has_lid("10a"):
        line_caption("10a", "One server, on your machine. Every client. Every model.", start_lead=0.0, tail=0.06)
    if has_lid("10c"):
        c_end = min(lt("10c", 1) + 0.10, (lt("10d", 0) - 0.10) if has_lid("10d") else lt("10c", 1) + 0.30)
        add_cap(lt("10c", 0), max(0.65, c_end - lt("10c", 0)), "Go build something.")
    if has_lid("10d"):
        d10 = lt("10d", 1) - lt("10d", 0)
        tail = slots[10][0] + slots[10][1] - lt("10d", 0) - 0.02
        add_cap(lt("10d", 0), tail, "Or let it.", style="composer", typeDur=d10, y=.915)


# ---------------------------------------------------------------- assemble
scenes = [build_s01(), build_s02(), build_s03(), build_s04(), build_s05(),
          build_s06(), build_s07(), build_s08(), build_s09(), build_s10()]
build_captions()
captions.sort(key=lambda c: c["t"])

# SFX: sparse hits on the new slot/beat grid.
def beat_global(t):
    return min(BEATS, key=lambda b: abs(b - t))


sfx = []
sfx.append({"t": round(beat_global(min(0.5, slots[1][0] + 0.48)), 3), "file": "impact_2.wav", "gain": 0.42})
if 0 in slots and len(scenes[0]["camera"]) > 2:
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
