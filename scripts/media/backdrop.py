#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=10"]
# ///
"""A neutral desktop backdrop for `--desktop` renders: a plain gradient, a menu bar and a few
blurred generic window shapes. With `--tray N`, the menu bar shows ward's own item, its ring and
the count of asks that need you, as the live app draws it; nothing else has a logo or text.

usage: backdrop.py dark|light WIDTH HEIGHT OUT.png [--tray N]   (pixels)
"""
import sys

from PIL import Image, ImageDraw, ImageFilter, ImageFont

THEMES = {
    "dark": {
        "top": (38, 42, 58), "bottom": (16, 17, 24),
        "window": (54, 58, 74), "bar": (66, 70, 88), "line": (84, 90, 110),
        "menu": (12, 13, 18, 150), "shadow": 90, "ink": (236, 238, 244),
    },
    "light": {
        "top": (214, 222, 236), "bottom": (176, 186, 204),
        "window": (244, 245, 248), "bar": (226, 229, 236), "line": (204, 209, 220),
        "menu": (250, 250, 252, 170), "shadow": 28, "ink": (24, 25, 30),
    },
}


def gradient(w, h, top, bottom):
    col = Image.new("RGB", (1, h))
    for y in range(h):
        t = y / max(h - 1, 1)
        col.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)))
    return col.resize((w, h))


def window(img, box, c, s):
    """A generic window: a rounded body, a title bar and a few grey lines, then blurred."""
    x0, y0, x1, y1 = box
    # Transparent in the window's own colour, so the blur fades its edge to nothing, not to black.
    layer = Image.new("RGBA", img.size, c["window"] + (0,))
    d = ImageDraw.Draw(layer)
    shadow = Image.new("RGBA", img.size, (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle((x0, y0 + 12 * s, x1, y1 + 12 * s), 14 * s, fill=(0, 0, 0, c["shadow"]))
    img.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(24 * s)))
    d.rounded_rectangle(box, 14 * s, fill=c["window"] + (255,))
    d.rounded_rectangle((x0, y0, x1, y0 + 34 * s), 14 * s, fill=c["bar"] + (255,))
    d.rectangle((x0, y0 + 20 * s, x1, y0 + 34 * s), fill=c["bar"] + (255,))
    y = y0 + 62 * s
    widths = [0.62, 0.48, 0.71, 0.35, 0.55, 0.66, 0.4, 0.58, 0.3, 0.5, 0.69, 0.44]
    i = 0
    while y < y1 - 30 * s:
        w = (x1 - x0 - 60 * s) * widths[i % len(widths)]
        d.rounded_rectangle((x0 + 30 * s, y, x0 + 30 * s + w, y + 9 * s), 4 * s, fill=c["line"] + (255,))
        y += 26 * s
        i += 1
    img.alpha_composite(layer.filter(ImageFilter.GaussianBlur(7 * s)))


def tray(img, count, c, s):
    """ward's menu bar item, right of centre above the HUD: the ring and dot of `tray_icon`, then
    the count (`tray_title`)."""
    d = ImageDraw.Draw(img)
    cx, cy, r = img.width - 300 * s, 24 * s, 13 * s
    d.ellipse((cx - r, cy - r, cx + r, cy + r), outline=c["ink"], width=max(1, round(3 * s)))
    d.ellipse((cx - 5 * s, cy - 5 * s, cx + 5 * s, cy + 5 * s), fill=c["ink"])
    font = ImageFont.load_default(size=round(26 * s))
    d.text((cx + r + 10 * s, cy), str(count), font=font, fill=c["ink"], anchor="lm")


def main():
    theme, w, h, out = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
    c = THEMES[theme]
    s = w / 2880
    img = gradient(w, h, c["top"], c["bottom"]).convert("RGBA")
    # Two generic windows on the left and middle; the right edge stays clear for the rail.
    window(img, (int(150 * s), int(170 * s), int(1350 * s), int(1250 * s)), c, s)
    window(img, (int(900 * s), int(520 * s), int(2050 * s), int(1640 * s)), c, s)
    # A menu bar along the top, empty but for ward's item when asked.
    bar = Image.new("RGBA", img.size, (0, 0, 0, 0))
    ImageDraw.Draw(bar).rectangle((0, 0, w, int(48 * s)), fill=c["menu"])
    img.alpha_composite(bar)
    if "--tray" in sys.argv:
        tray(img, int(sys.argv[sys.argv.index("--tray") + 1]), c, s)
    img.convert("RGB").save(out)


if __name__ == "__main__":
    main()
