#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=10"]
# ///
"""Puts headless `--snap` frames side by side for the README. Each frame is cropped to what the
rail drew (everything that differs from the corner pixel, the window's clear colour), then the
frames are aligned at the top on that colour.

usage: compose.py OUT.png FRAME.png [FRAME.png ...]
"""
import sys

from PIL import Image, ImageChops

PAD = 24  # pixels around each frame and between frames


def drawn(im):
    bg = im.getpixel((0, 0))
    diff = ImageChops.difference(im, Image.new(im.mode, im.size, bg)).convert("L").point(lambda v: 255 if v > 6 else 0)
    box = diff.getbbox() or (0, 0, im.width, im.height)
    return im.crop(box), bg


def main():
    out, frames = sys.argv[1], [Image.open(p).convert("RGB") for p in sys.argv[2:]]
    crops = [drawn(f) for f in frames]
    bg = crops[0][1]
    w = sum(c.width for c, _ in crops) + PAD * (len(crops) + 1)
    h = max(c.height for c, _ in crops) + PAD * 2
    sheet = Image.new("RGB", (w, h), bg)
    x = PAD
    for c, _ in crops:
        sheet.paste(c, (x, PAD))
        x += c.width + PAD
    sheet.save(out)


if __name__ == "__main__":
    main()
