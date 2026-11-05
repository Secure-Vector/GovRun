#!/usr/bin/env python3
"""render.py <snap.json> <out.png>: draw a pyte screen dump as a PNG.
Fonts: Menlo on macOS, DejaVu Sans Mono elsewhere."""
import json
import os
import sys

from PIL import Image, ImageDraw, ImageFont

FONTS = [
    ("/System/Library/Fonts/Menlo.ttc", 0, 1),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0, 0),
]
BOLD_FILE = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"
SIZE = 15
CW, CH = 9, 19
PAD = 14
BG = (16, 18, 22)
FG = (222, 226, 230)
NAMED = {
    "black": (30, 32, 36), "red": (224, 96, 96), "green": (92, 196, 120), "brown": (214, 178, 80),
    "blue": (92, 140, 232), "magenta": (196, 120, 220), "cyan": (84, 196, 212), "white": (222, 226, 230),
    "brightblack": (110, 116, 124), "brightred": (240, 120, 120), "brightgreen": (120, 220, 150),
    "brightbrown": (236, 204, 110), "brightblue": (130, 170, 250), "brightmagenta": (220, 150, 240),
    "brightcyan": (120, 220, 235), "brightwhite": (248, 250, 252),
}
_FONTS = {}


def fonts():
    if "r" not in _FONTS:
        for path, reg, bold in FONTS:
            if os.path.exists(path):
                _FONTS["r"] = ImageFont.truetype(path, SIZE, index=reg)
                if path.endswith(".ttc"):
                    _FONTS["b"] = ImageFont.truetype(path, SIZE, index=bold)
                elif os.path.exists(BOLD_FILE):
                    _FONTS["b"] = ImageFont.truetype(BOLD_FILE, SIZE)
                else:
                    _FONTS["b"] = _FONTS["r"]
                break
        else:
            _FONTS["r"] = _FONTS["b"] = ImageFont.load_default()
    return _FONTS["r"], _FONTS["b"]


def colour(v, default):
    if v == "default" or v is None:
        return default
    if v in NAMED:
        return NAMED[v]
    if isinstance(v, str) and len(v) == 6:
        try:
            return tuple(int(v[i:i + 2], 16) for i in (0, 2, 4))
        except ValueError:
            return default
    return default


def render(d, dst):
    cols, rows, cells = d["cols"], d["rows"], d["cells"]
    img = Image.new("RGB", (cols * CW + 2 * PAD, rows * CH + 2 * PAD), BG)
    draw = ImageDraw.Draw(img)
    font, font_b = fonts()
    for y, row in enumerate(cells):
        for x, (ch, fg, bg, bold, rev) in enumerate(row):
            f, b = colour(fg, FG), colour(bg, BG)
            if rev:
                f, b = b, f
            x0, y0 = PAD + x * CW, PAD + y * CH
            if b != BG:
                draw.rectangle([x0, y0, x0 + CW - 1, y0 + CH - 1], fill=b)
            if ch and ch != " ":
                draw.text((x0, y0), ch, font=font_b if bold else font, fill=f)
    img.save(dst)


def main():
    with open(sys.argv[1]) as f:
        render(json.load(f), sys.argv[2])


if __name__ == "__main__":
    main()
