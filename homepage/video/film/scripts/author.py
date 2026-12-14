#!/usr/bin/env python3
"""Authors objects + camera for scenes 1, 3-10 into timeline.json (scene 2 is hand-authored and left alone).
Run: python3 scripts/author.py   (idempotent)"""
import json, os
os.chdir(os.path.join(os.path.dirname(__file__), ".."))
tl = json.load(open("timeline.json"))
B = 0.46875
SIZE = [3.4, 1.9125]
def K(t, v, e=None):
    d = {"t": t, "v": v}
    if e: d["e"] = e
    return d
def T(*k): return {"keys": list(k)}
def W(t, x=0.0, e=None):
    d = {"t": t, "eye": [x, 1.4, 10.4], "look": [x, 1.45, 0], "width": 7.8}
    if e: d["e"] = e
    return d
def F(t, uv, srcw=1250, yaw=0, pitch=1, obj="main", e=None):
    d = {"t": t, "focus": obj, "uv": uv, "srcw": srcw, "yaw": yaw, "pitch": pitch}
    if e: d["e"] = e
    return d
def title(text, color="accent"):
    return {"type": "text", "id": "title", "text": text, "font": "Allo-Bold", "em": 1.0, "color": color,
            "p": T(K(0.0, [0, 1.5, -1.6]), K(B, [0, 1.5, 0], "back"), K(1.6, [0, 1.5, 0]), K(2.1, [0, 2.0, 1.5], "in")),
            "a": T(K(0, 0), K(0.25, 1, "out"), K(1.6, 1), K(2.0, 0, "in"))}
def screen(clips, id="main", pos=(0, 1.1, 0)):
    return {"type": "screen", "id": id, "size": SIZE, "clips": clips,
            "p": T(K(2.1, [pos[0], pos[1], -1.2]), K(2.9, list(pos), "out")), "a": T(K(2.1, 0), K(2.4, 1, "out"))}
def clip(name, at, dur, inn): return {"clip": name, "at": at, "dur": dur, "in": inn}
def cam(shots, dur):
    """shots: [(t, uv, srcw, yaw)] close-ups; wide at 0..2.34 and a pull-back to wide over the last 0.7 s."""
    keys = [W(0), W(2.34375)]
    for t, uv, srcw, yaw in shots: keys.append(F(t, uv, srcw, yaw))
    keys.append(F(dur - 0.8, shots[-1][1], shots[-1][2], shots[-1][3], e="lin"))
    keys.append(W(dur))
    return keys
def scene(i): return next(s for s in tl["scenes"] if s["id"] == i)
S = {}
# 3 providers: provider list, model picker list, typing "gemini", result
S["s03"] = ([title("Any model"), screen([clip("03_providers_rune", 2.34375, 9.84375, 1.5)])],
            cam([(3.28, [.6, .40], 1250, 8), (5.3, [.6, .55], 1250, 8), (6.0, [.62, .56], 1200, -8), (7.5, [.6, .66], 1100, -8), (9.5, [.65, .76], 1250, 6)], 12.1875))
# 4 sub agents: chat, Subagents sidebar rows, then the terminal client (steer)
S["s04"] = ([title("Delegate it"), screen([clip("04_rune", 2.34375, 10.15625, 1.5), clip("04_tui", 12.5, 8.59375, 2.0)])],
            cam([(3.28, [.45, .45], 1300, 8), (5.0, [.86, .30], 950, -10), (7.5, [.86, .38], 950, -10), (10.0, [.45, .55], 1200, 6),
                 (13.4, [.45, .55], 1250, 10), (16.5, [.45, .65], 1250, -8), (19.2, [.4, .75], 1200, 6)], 21.09375))
# 5 forks: fork rows, then Subagents panel with cached-token numbers
S["s05"] = ([title("Fork it"), screen([clip("05_fork_rune", 2.34375, 10.78125, 1.0)])],
            cam([(3.28, [.45, .50], 1250, 8), (5.2, [.45, .62], 1200, -6), (7.0, [.87, .28], 950, -10), (9.6, [.87, .55], 950, -10), (11.4, [.87, .5], 1000, -10)], 13.125))
# 6 browser: chat, pricing page, pin + typed comment, then the bigger buttons
S["s06"] = ([title("Real browser"), screen([clip("06_page_comment", 2.34375, 13.59375, 0.2)])],
            cam([(3.28, [.45, .45], 1250, 8), (5.0, [.55, .38], 1250, -8), (7.4, [.62, .65], 900, 8), (9.6, [.64, .66], 900, -6), (12.8, [.5, .83], 1400, 6), (14.6, [.5, .78], 1300, -6)], 15.9375))
# 7 MCP: server row connecting, tools list with mcp_call, result row
S["s07"] = ([title("Plug in"), screen([clip("07_mcp_rune", 2.34375, 6.5625, 1.0)])],
            cam([(3.28, [.55, .28], 1000, 8), (4.4, [.55, .30], 950, -8), (5.6, [.66, .35], 1100, 6), (7.0, [.45, .72], 1200, -6)], 8.90625))
# 8 skills: message, "Write release notes", thought, skill load row, writing
S["s08"] = ([title("Teach it"), screen([clip("08_skills_rune", 2.34375, 9.84375, 1.5)])],
            cam([(3.28, [.5, .5], 1250, 8), (6.0, [.55, .70], 1250, -8), (8.0, [.45, .55], 1150, 8), (9.6, [.5, .55], 1100, -8), (11.0, [.55, .70], 1250, 6)], 12.1875))
# 9 montage: one tight detail per slot (9 x 1.640625 s from 0.46875)
slots = [("09_code_rune", 1.2, [.5, .55], 1000, 8), ("06_browser_rune", .8, [.55, .35], 1250, -8), ("09_terminal_rune", 1, [.5, .62], 1000, 8),
         ("09_ask_rune", 1.4, [.5, .73], 1000, -8), ("09_automation_rune", 1, [.5, .65], 1000, 8), ("09_worktree_rune", 1, [.5, .6], 1000, -8),
         ("09_manager_rune", 1, [.78, .4], 950, 10), ("09_mermaid_rune", 1, [.5, .52], 1100, -8), ("09_inspector_rune", .8, [.5, .35], 1000, 8)]
ck = [clip(n, B + i * 1.640625, 1.640625, inn) for i, (n, inn, *_r) in enumerate(slots)]
keys = [W(0), W(B)]
for i, (n, inn, uv, sw, yaw) in enumerate(slots):
    keys.append(F(B + i * 1.640625 + 0.3, uv, sw, yaw, e="out"))
    keys.append(F(B + i * 1.640625 + 1.5, [uv[0] + .02, uv[1] + .02], sw - 80, yaw * .6, e="lin"))
keys.append(W(20.15625))
m = screen(ck); m["p"] = [0, 1.1, 0]; m["a"] = 1
S["s09"] = ([m], keys)
# 1 cold open: mark, then 4 rapid flashes cut on the beat, then pull back
flash = [("02_rune", 5, [.62, .62], 1150, -10), ("02_tui", 2, [.4, .62], 1150, 10), ("04_rune", 7, [.86, .3], 950, -10), ("04_tui", 3, [.5, .5], 1150, 10)]
fk = [clip(n, 2.34375 + i * .9375, .9375, inn) for i, (n, inn, *_r) in enumerate(flash)]
mk = {"type": "text", "id": "mark", "text": "Nexus", "font": "Allo-Bold", "em": 1.5, "color": "ink", "glow": .3,
      "p": T(K(0.0, [0, 1.5, -2.0]), K(1.4, [0, 1.5, 0], "out")), "a": T(K(0.0, 0), K(.5, 1, "out"), K(2.0, 1), K(2.3, 0, "in"))}
scr = screen(fk); scr["a"] = T(K(2.2, 0), K(2.34375, 1))
k1 = [{"t": 0, "eye": [0, 1.5, 6.5], "look": [0, 1.5, 0], "width": 5.0}, {"t": 2.2, "eye": [0, 1.5, 4.0], "look": [0, 1.5, 0], "width": 3.2, "e": "inout"}, W(2.34375)]
for i, (n, inn, uv, sw, yaw) in enumerate(flash): k1.append(F(2.34375 + i * .9375, uv, sw, yaw, e="hold"))
k1.append(F(6.1, [.5, .5], 1300, 6, e="hold")); k1.append(W(7.6, e="inout")); k1.append(W(9.84375))
S["s01"] = ([mk, scr], k1)
# 10 outro: mark, domain, install line typed
def tx(id, text, font, em, y, color, a0, typ=None, x=0, align="c"):
    d = {"type": "text", "id": id, "text": text, "font": font, "em": em, "color": color, "align": align,
         "p": T(K(a0, [x, y, -1.0]), K(a0 + .6, [x, y, 0], "out")), "a": T(K(a0, 0), K(a0 + .3, 1, "out"))}
    if typ: d.update(typeAt=typ, cps=26)
    return d
install = "curl -LsSf https://github.com/nottherealsanta/nexus/releases/latest/download/install.sh | sh"
S["s10"] = ([tx("mark", "Nexus", "Allo-Bold", 1.4, 2.0, "ink", .3), tx("dom", "nexus.santa.build", "OpenMono-Medium", .3, 1.15, "accent", 2.4),
             tx("inst", install, "OpenMono-Regular", .12, .55, "muted", 4.6, typ=4.8, x=-3.3, align="l")],
            [{"t": 0, "eye": [0, 1.6, 8.0], "look": [0, 1.6, 0], "width": 6.0}, {"t": 2.0, "eye": [0, 1.6, 7.0], "look": [0, 1.6, 0], "width": 4.8, "e": "inout"},
             {"t": 3.6, "eye": [0, 1.0, 8.0], "look": [0, 1.0, 0], "width": 5.8, "e": "inout"}, {"t": 5.2, "eye": [0, 1.0, 9.0], "look": [0, 1.0, 0], "width": 7.4, "e": "inout"},
             {"t": 8.8, "eye": [0.2, 1.0, 8.6], "look": [0.2, 1.0, 0], "width": 7.0, "e": "inout"}, {"t": 10.6, "eye": [0, 1.4, 10.4], "look": [0, 1.4, 0], "width": 7.8, "e": "inout"}])
for k, (objs, camk) in S.items():
    sc = scene(k); sc["objects"] = objs; sc["camera"] = camk
json.dump(tl, open("timeline.json", "w"), indent=1, ensure_ascii=False)
print("authored", sorted(S))
