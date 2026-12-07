# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
# Generates the app icon (camera with a padlock) into assets/:
#   icon.ico       multi-size, for the exe resource and Start Menu shortcut
#   icon64.rgba    raw 64x64 RGBA, for the window/taskbar icon at runtime
# Usage: python scripts/make-icon.py   (needs Pillow)
from pathlib import Path
from PIL import Image, ImageDraw

S = 1024  # draw large, downscale for smooth edges
BG = (30, 41, 59, 255)        # slate
CAM = (241, 245, 249, 255)    # near-white
LENS = (30, 41, 59, 255)
LENS_RING = (56, 189, 248, 255)  # sky blue
LOCK = (245, 158, 11, 255)    # amber
LOCK_DARK = (120, 53, 15, 255)

img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(img)
d.rounded_rectangle([40, 40, S - 40, S - 40], radius=200, fill=BG)

# Camera body, viewfinder bump and lens.
d.rounded_rectangle([150, 330, 830, 760], radius=90, fill=CAM)
d.rounded_rectangle([270, 250, 470, 360], radius=40, fill=CAM)
cx, cy, r = 470, 545, 165
d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=LENS_RING)
r2 = 110
d.ellipse([cx - r2, cy - r2, cx + r2, cy + r2], fill=LENS)
d.ellipse([cx - 60, cy - 70, cx - 20, cy - 30], fill=CAM)

# Padlock, bottom right, overlapping the camera.
d.arc([655, 440, 865, 650], start=180, end=360, fill=LOCK, width=56)
d.rectangle([655, 545, 711, 640], fill=LOCK)  # shackle legs into the body
d.rectangle([809, 545, 865, 640], fill=LOCK)
d.rounded_rectangle([600, 600, 920, 900], radius=50, fill=LOCK, outline=BG, width=24)
d.ellipse([735, 690, 785, 740], fill=LOCK_DARK)
d.rectangle([750, 730, 770, 810], fill=LOCK_DARK)

out = Path(__file__).resolve().parent.parent / "assets"
out.mkdir(exist_ok=True)
img.resize((256, 256), Image.LANCZOS).save(
    out / "icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
)
(out / "icon64.rgba").write_bytes(img.resize((64, 64), Image.LANCZOS).tobytes())
img.resize((256, 256), Image.LANCZOS).save(out / "icon.png")
img.resize((512, 512), Image.LANCZOS).save(out / "icon-512.png")
print("wrote", out)
