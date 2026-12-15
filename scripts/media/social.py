#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=10"]
# ///
"""The GitHub social preview, 1280x640: the name, the pitch and the four tools on the left, and
the right part of the dark hero (the HUD open under the menu bar) on the right.

usage: social.py HERO-DARK.png OUT.png
"""
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

W, H = 1280, 640
FONTS = Path(__file__).resolve().parents[2] / "assets/fonts/openmono"
BG, FADE = (17, 18, 26), 160
TEXT, MUTED, ACCENT = (236, 238, 244), (150, 156, 172), (120, 140, 255)


def font(weight, size):
    return ImageFont.truetype(str(FONTS / f"OpenMono-{weight}.ttf"), size)


def main():
    hero, out = Image.open(sys.argv[1]).convert("RGB"), sys.argv[2]
    # The hero is a 1440x900 pt desktop at 2x; keep the menu bar, the HUD under it and the
    # desktop just left of it.
    crop = hero.crop((hero.width - 1300, 0, hero.width, 1400))
    crop = crop.resize((round(crop.width * H / crop.height), H), Image.LANCZOS)
    img = Image.new("RGB", (W, H), BG)
    img.paste(crop, (W - crop.width, 0))
    # Fade from the plain background into the desktop over FADE px.
    fade = Image.new("L", (FADE, H))
    fade.putdata([255 - 255 * x // FADE for _ in range(H) for x in range(FADE)])
    img.paste(Image.new("RGB", (FADE, H), BG), (W - crop.width, 0), fade)
    d = ImageDraw.Draw(img)
    x, y = 64, 150
    d.text((x, y), "ward", font=font("Bold", 64), fill=TEXT)
    y += 110
    for line in ["A firewall and undo", "for your coding agents.", "YOLO with a seatbelt."]:
        d.text((x, y), line, font=font("Medium", 30), fill=TEXT if "YOLO" not in line else ACCENT)
        y += 44
    y += 30
    for line in ["Claude Code · Codex CLI", "OpenCode · T3 Code · Capy", "macOS · free · MIT"]:
        d.text((x, y), line, font=font("Regular", 22), fill=MUTED)
        y += 32
    img.save(out)


if __name__ == "__main__":
    main()
