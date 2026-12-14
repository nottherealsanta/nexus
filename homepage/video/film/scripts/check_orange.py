#!/usr/bin/env python3
"""Count orange pixels in stills: hue 12-45 deg, saturation > .22, value > .18.

    python3 scripts/check_orange.py stills/v7/*.png
"""
import glob, os, sys

try:
    from PIL import Image
    import numpy as np
except ImportError:
    raise SystemExit("needs Pillow and numpy (python3 -m pip install pillow numpy)")

paths = []
for a in sys.argv[1:] or ["stills/v7/*.png"]:
    paths.extend(sorted(glob.glob(a)) if any(c in a for c in "*?[]") else [a])
bad = 0
for path in paths:
    im = np.asarray(Image.open(path).convert("RGB")).astype(np.float32) / 255.0
    r, g, b = im[..., 0], im[..., 1], im[..., 2]
    mx, mn = im.max(-1), im.min(-1)
    df = mx - mn
    hue = np.zeros_like(mx)
    nz = df > 1e-5
    idx = (mx == r) & nz
    hue[idx] = ((g[idx] - b[idx]) / df[idx]) % 6
    idx = (mx == g) & nz
    hue[idx] = (b[idx] - r[idx]) / df[idx] + 2
    idx = (mx == b) & nz
    hue[idx] = (r[idx] - g[idx]) / df[idx] + 4
    hue *= 60
    sat = np.where(mx > 0, df / np.maximum(mx, 1e-6), 0)
    count = int(((hue >= 12) & (hue <= 45) & (sat > .22) & (mx > .18)).sum())
    bad += count
    print(f"{os.path.basename(path)}: orange={count}")
print("OK: no orange pixels" if bad == 0 else f"FAIL: {bad} orange pixels")
sys.exit(0 if bad == 0 else 1)
