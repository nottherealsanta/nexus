"""Regenerate the Python-made parts of nx-browser. Run from `nexus-core`: `uv run python <this file>`."""
import json
from pathlib import Path

from nexus import browser, browser_ext

HERE = Path(__file__).resolve().parent
SNIPPETS = HERE.parents[1] / "src" / "snippets"

TEMPLATES = ("LIST_TABS", "GUARD", "POINTER", "PINS", "ACTIVITY", "TRACKED_EMULATION", "STOP_PHONE_DAEMON",
             "PHONE_HELPERS", "PHONE_CONFIG", "RESET_EMULATION", "CLOSE_TABS", "ENSURE_PAGE", "FRONT_TAB",
             "SHOT_TAB", "OVERLAY_EVENT")
for name in TEMPLATES:
    (SNIPPETS / name.lower()).write_text(getattr(browser, name), encoding="utf-8")
(HERE.parents[1] / "src" / "definitions.json").write_text(
    json.dumps([browser.definition(n) for n in browser.BROWSER_TOOLS], ensure_ascii=False), encoding="utf-8")

config = {"session": "s'1", "daemon": "np\"x", "url": "", "visible": "nx\\1é\n"}
rendered = {
    "guard": browser.GUARD.format(blocked=["a", "b'c"], setters=browser.EMULATION_SETTERS, nexus=True,
                                  headless=False, app="Google Chrome"),
    "guard_empty": browser.GUARD.format(blocked=[], setters=browser.EMULATION_SETTERS, nexus=False,
                                        headless=True, app=""),
    "close_tabs": browser.CLOSE_TABS.format(ids=["T1", "T'2"]),
    "front_tab": browser.FRONT_TAB.format(id="T1"),
    "shot_tab": browser.SHOT_TAB.format(id="T1", width=browser.SHOT_WIDTH),
    "stop_phone": browser.STOP_PHONE_DAEMON % "npx",
    "phone_config": browser.PHONE_CONFIG % (config, "s'1"),
    "reset_emulation": browser.RESET_EMULATION % "T1",
    "overlay": browser.OVERLAY_EVENT % "hide",
}
pins = [
    {"x": 1.5, "y": 2.5, "w": 10, "h": 20, "comment": "  fix \"this\"\n please ", "selector": "#a", "role": "button",
     "name": "Go", "html": "<a  href=\"x\">\x01Go</a>", "text": "Go"},
    {"x": 0, "y": 0, "w": 3, "h": 4, "kind": "region", "comment": "c" * 2100},
    {"x": 0, "y": 0, "w": 3, "h": 4, "kind": "text", "text": "word " * 30, "selector": "p", "role": "r", "name": "n"},
    {"x": 0, "y": 0, "w": 3, "h": 4, "kind": "group",
     "elements": [{"selector": "a.b", "role": "link", "name": "x", "x": 1, "y": 2, "w": 3, "h": 4},
                  {"x": 0.5, "y": 1.5, "w": 2, "h": 2}]},
]
body = {"target": "T1", "url": "http://x/ y", "title": 'A "b"', "pins": pins,
        "image": {"mime": "image/jpeg", "data": "QUJD"}}
target, parts, images = browser_ext.comment_message(body, owner_title="Root")
rendered["comment"] = {"body": body, "owner": "Root", "target": target, "images": images,
                       "parts": [{"text": p.text, "label": getattr(p, "label", None),
                                  "collapsed": getattr(p, "collapsed", None), "origin": getattr(p, "origin", None)}
                                 for p in parts]}
(HERE / "python.json").write_text(json.dumps(rendered, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
