# /// script
# dependencies = ["pillow"]
# ///
"""Joins each scene's Rust and Blood pictures: sheet.py FOLDER [SCENE-THEME ...] -> FOLDER/side/<scene>-<theme>.png

The Rust picture is the whole screen edge, so it is cut to the panel first.
"""
import sys
from pathlib import Path
from PIL import Image, ImageChops, ImageDraw

folder = Path(sys.argv[1])
names = sys.argv[2:] or sorted(p.name[: -len("-blood.png")] for p in folder.glob("*-blood.png"))
(folder / "side").mkdir(exist_ok=True)
for name in names:
    blood = Image.open(folder / f"{name}-blood.png").convert("RGBA")
    ground = (90, 90, 90, 255) if "-dark" in name else (200, 200, 200, 255)
    path = folder / f"{name}-rust.png"
    rust = Image.open(path).convert("RGBA") if path.exists() else Image.new("RGBA", (blood.width, blood.height), ground)
    corner = Image.new("RGBA", rust.size, rust.getpixel((0, rust.height - 1)))
    box = ImageChops.difference(rust, corner).convert("RGB").point(lambda v: 255 if v > 3 else 0).getbbox()
    if box:
        rust = rust.crop(box)
    out = Image.new("RGBA", (rust.width + blood.width + 72, max(rust.height, blood.height) + 72), ground)
    draw = ImageDraw.Draw(out)
    ink = (255, 255, 255) if "-dark" in name else (0, 0, 0)
    draw.text((24, 12), "Rust", fill=ink, font_size=24)
    draw.text((rust.width + 48, 12), "Blood", fill=ink, font_size=24)
    out.alpha_composite(rust, (24, 48))
    out.alpha_composite(blood, (rust.width + 48, 48))
    out.convert("RGB").save(folder / "side" / f"{name}.png")
