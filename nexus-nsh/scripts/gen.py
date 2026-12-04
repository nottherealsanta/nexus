#!/usr/bin/env python3
"""Generate NSH inputs from the shared interface files (no hand-copied values).

  ../interface/theme.toml    -> gen/theme.json   (nsh.json "theme": cssVars, light + dark)
                             -> src/gen/theme.ts (roles, status glyphs, structure glyphs)
  ../interface/manifest.toml -> src/gen/manifest.ts (commands, settings, navigation, keymap)
  theme-void.toml            -> merged over theme.toml first: NSH's palette overlay

Python 3.11+ and the npm-installed xterm assets. Run: npm run gen
"""
import json
import os
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
IFACE = ROOT.parent / "interface"


def merge(base: dict, over: dict) -> dict:
    """Merge `over` into `base`, table by table, so the overlay names only what changes."""
    for key, value in over.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            merge(base[key], value)
        else:
            base[key] = value
    return base


theme = tomllib.loads((IFACE / "theme.toml").read_text())
merge(theme, tomllib.loads((ROOT / "theme-void.toml").read_text()))
manifest = tomllib.loads((IFACE / "manifest.toml").read_text())


def flat(name: str) -> dict[str, str]:
    t = theme[name]
    return {f"{g}.{k}": v for g, d in t.items() for k, v in d.items()}


def css(mode: str) -> dict[str, str]:
    t = flat(mode)
    g = lambda k: t[k]
    return {
        # shadcn names NSH base components expect
        "background": g("surface.canvas"),
        "foreground": g("text.primary"),
        "card": g("surface.panel"),
        "card-foreground": g("text.primary"),
        "popover": g("surface.raised"),
        "popover-foreground": g("text.primary"),
        "primary": g("interactive.accent"),
        "primary-foreground": g("interactive.on_accent"),
        "secondary": g("surface.raised"),
        "secondary-foreground": g("text.secondary"),
        "muted": g("surface.panel"),
        "muted-foreground": g("text.muted"),
        "accent": g("interactive.hover"),
        "accent-foreground": g("text.primary"),
        "destructive": g("status.error"),
        "border": g("border.default"),
        "input": g("border.default"),
        "ring": g("border.focus"),
        "sidebar": g("surface.sidebar"),
        "sidebar-foreground": g("text.primary"),
        "sidebar-primary": g("interactive.accent"),
        "sidebar-primary-foreground": g("interactive.on_accent"),
        "sidebar-accent": g("interactive.selection"),
        "sidebar-accent-foreground": g("text.primary"),
        "sidebar-border": g("border.default"),
        "sidebar-ring": g("border.focus"),
        "chart-1": g("status.info"),
        "chart-2": g("status.success"),
        "chart-3": g("status.warning"),
        "chart-4": g("status.error"),
        "chart-5": g("interactive.accent"),
        # Nexus tokens beyond shadcn (names = token names, dots to dashes)
        "foreground-secondary": g("text.secondary"),
        "faint": g("text.faint"),
        "raised": g("surface.raised"),
        "band": g("surface.band"),
        "phone-card": g("surface.phone_card"),
        "phone-control": g("surface.phone_control"),
        "phone-user": g("surface.phone_user"),
        "selection": g("interactive.selection"),
        "row-selected": g("interactive.row_selected"),
        "scrollbar": g("interactive.scrollbar"),
        "highlight": g("text.highlight"),
        "active": g("interactive.active"),
        "hover": g("interactive.hover"),
        "on-accent": g("interactive.on_accent"),
        "multi": g("interactive.multi"),
        "success": g("status.success"),
        "warning": g("status.warning"),
        "error": g("status.error"),
        "info": g("status.info"),
        "border-strong": g("border.strong"),
        "diff-add": g("diff.add"),
        "diff-del": g("diff.del"),
        "diff-add-bg": g("diff.add_bg"),
        "diff-del-bg": g("diff.del_bg"),
        **{f"agent-{slot}": color for slot, color in theme[mode]["agent"].items()},
        # The Manager's orb states (docs/manager-design.md 10.2): manager-listening, -thinking, -speaking, -idle
        **{f"manager-{state}": color for state, color in theme[mode]["manager"].items()},
    }


def diagram(mode: str) -> dict[str, object]:
    """The Ondine raster palette: `[diagram.<mode>]` plus the agent series."""
    t = flat(mode)
    d = theme["diagram"][mode]
    return {
        "background": d["background"],
        "foreground": d["foreground"],
        "muted": d["muted"],
        "line": d["line"],
        "border": d["border"],
        "surface": d["surface"],
        "surface_alt": d["surface_alt"],
        "accent": d["accent"],
        "critical": d["critical"],
        "font": "Monaspace Argon",
        "stroke": "2",
        "radius": "0",
        "title_weight": "700",
        "series": [t[f"agent.{slot}"] for slot in ("amber", "blue", "violet", "green", "teal", "rose", "sky", "gold")],
    }


# Radius and fonts are NSH-medium choices (see README.md); colours are not. Controls, cards and
# surfaces take the 2026-11 redesign radii: 8 px controls and rows, 14 px cards and modals.
RADIUS = {"radius": "3px", "radius-card": "4px"}
FONTS = {
    "font-sans": '-apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif',
    "font-mono": "Monaspace Argon, ui-monospace, SFMono-Regular, Menlo, monospace",
    "font-code": "Monaspace Argon, ui-monospace, SFMono-Regular, Menlo, monospace",
    "font-ui": '-apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif',
}
cssvars = {
    "theme": {**FONTS, **RADIUS},
    "light": css("light"),
    "dark": css("dark"),
}
(ROOT / "gen").mkdir(exist_ok=True)
(ROOT / "gen" / "theme.json").write_text(json.dumps({"cssVars": cssvars}, indent=2) + "\n")

hdr = "// GENERATED by scripts/gen.py from ../interface/{}. Do not edit.\n"
out = hdr.format("theme.toml")
out += "export const agentPins = " + json.dumps(theme["agent_pins"], indent=2) + " as const;\n"
out += "export const agentSlots = " + json.dumps(list(theme["dark"]["agent"])) + " as const;\n"
out += "export const roles = " + json.dumps(theme["roles"], indent=2) + " as const;\n"
out += "export const statusGlyphs = " + json.dumps(theme["glyphs"]["status"], indent=2) + " as const;\n"
out += "export const structure = " + json.dumps(theme["glyphs"]["structure"], indent=2) + " as const;\n"
out += "export const attention = " + json.dumps(theme["glyphs"]["attention"], indent=2) + " as const;\n"
out += "export const fold = " + json.dumps(theme["glyphs"]["fold"], indent=2) + " as const;\n"
out += "export const sidebarGlyphs = " + json.dumps(theme["glyphs"]["sidebar"], indent=2) + " as const;\n"
out += "export const verbGlyphs = " + json.dumps(theme["glyphs"]["verb"], indent=2) + " as const;\n"
out += "export const controlGlyphs = " + json.dumps(theme["glyphs"]["control"], indent=2) + " as const;\n"
out += "export const usageGlyphs = " + json.dumps(theme["glyphs"]["usage"], indent=2) + " as const;\n"
out += "export const spinner = " + json.dumps(theme["glyphs"]["spinner"]) + " as const;\n"
out += "export const managerColors = " + json.dumps({"light": theme["light"]["manager"], "dark": theme["dark"]["manager"]}) + " as const;\n"
out += "export const shimmerMotion = " + json.dumps(theme["motion"]["shimmer"]) + " as const;\n"
out += "export const motionDurations = " + json.dumps(theme["motion"]["durations"]) + " as const;\n"
out += "export const shimmerColors = " + json.dumps({mode: {"base": theme[mode]["text"]["secondary"], "peak": theme[mode]["text"]["highlight"]} for mode in ["dark", "light"]}) + " as const;\n"
out += "export const annotationInks = " + json.dumps(theme["annotation"]["ink"]) + ";\n"
out += "export const diagramPalettes = " + json.dumps({"light": diagram("light"), "dark": diagram("dark")}) + ";\n"
(ROOT / "src" / "gen" / "theme.ts").write_text(out)

out = hdr.format("manifest.toml")
out += "export const manifest = " + json.dumps(manifest, indent=1) + " as const;\n"
out += """/** Shared UI text from `[strings]`; `{name}` placeholders are filled from `args`. */
export function uiText(key: keyof typeof manifest.strings, args: Record<string, string | number> = {}): string {
  let text: string = manifest.strings[key];
  for (const [name, value] of Object.entries(args)) text = text.split(`{${name}}`).join(String(value));
  return text;
}
"""
(ROOT / "src" / "gen" / "manifest.ts").write_text(out)
page = (ROOT / "src" / "terminal-page.html").read_text()
licenses = "\n".join((ROOT / "node_modules" / asset / "LICENSE").read_text() for asset in ("@xterm/xterm", "@xterm/addon-fit"))
page = page.replace("</head>", "<!--\n" + licenses + "\n--></head>")
for marker, asset in {
    "/* XTERM_CSS */": "@xterm/xterm/css/xterm.css",
    "/* XTERM_JS */": "@xterm/xterm/lib/xterm.js",
    "/* FIT_JS */": "@xterm/addon-fit/lib/addon-fit.js",
}.items():
    page = page.replace(marker, (ROOT / "node_modules" / asset).read_text().replace("</script", "<\\/script"))
(ROOT / "src" / "gen" / "terminal-page.ts").write_text("// Generated by scripts/gen.py; do not edit.\nexport const terminalPage = " + json.dumps(page) + ";\n")
# Review builds only: NEXUS_PHONE_PREVIEW=1 makes a web build the phone client (plans/05 5.2 screenshots). Normal builds: false.
(ROOT / "src" / "gen" / "preview.ts").write_text("// Generated by scripts/gen.py; do not edit.\nexport const PHONE_PREVIEW = " + ("true" if os.environ.get("NEXUS_PHONE_PREVIEW") == "1" else "false") + ";\n")
# The experimental installable phone client (plans/63-pwa-experiment.md): NEXUS_PWA=1 makes a web build the phone
# client in a standalone PWA, with its own service worker, manifest and push notifications. Normal builds: false.
(ROOT / "src" / "gen" / "pwa.ts").write_text("// Generated by scripts/gen.py; do not edit.\nexport const PWA = " + ("true" if os.environ.get("NEXUS_PWA") == "1" else "false") + ";\n")
print("generated gen/theme.json, src/gen/theme.ts, src/gen/manifest.ts, src/gen/terminal-page.ts, src/gen/preview.ts, src/gen/pwa.ts")
