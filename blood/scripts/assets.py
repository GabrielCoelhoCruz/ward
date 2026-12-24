#!/usr/bin/env -S uv run --no-project --script
# /// script
# dependencies = ["fonttools", "resvg-py", "pillow"]
# ///
"""Makes the app's font and mark files, and `app/inter.blood` with Inter's widths.

    scripts/assets.py THEME    THEME: Rune's themes/opencode folder

Run it again only when a font or a mark changes; what it makes is in git."""
import io, re, sys
from pathlib import Path
from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer
from PIL import Image
import resvg_py

theme, app = Path(sys.argv[1]), Path(__file__).resolve().parent.parent / "app"
marks = app.parent.parent / "assets/marks"

# A job in the panel. Its number is drawn over it.
DROP = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 26 26"><path d="M13 1C16 7 22 12 22 18A9 9 0 0 1 4 18C4 12 10 7 13 1Z" fill="#ff3a44"/></svg>'

# Characters ward's own words use beside ASCII.
OTHERS = [0xB7, 0x2013, 0x2014, 0x2018, 0x2019, 0x201C, 0x201D, 0x2026, 0x2212]
widths, others = {}, {}
for name, weight in (("Inter-Text", 440), ("Inter-Strong", 530)):
    font = TTFont(theme / "assets/fonts/InterVariable.ttf")
    font = instancer.instantiateVariableFont(font, {"wght": weight, "opsz": 14})
    keep = subset.Subsetter(subset.Options(layout_features=["kern", "mark", "mkmk", "ccmp"], name_IDs=["*"]))
    keep.populate(unicodes=[*range(0x20, 0x250), *range(0x370, 0x530), *range(0x2000, 0x2070), *range(0x2190, 0x2200), 0x2212, 0x22EF])
    keep.subset(font)
    for record in font["name"].names:
        if record.nameID in (1, 3, 4, 6, 16):
            record.string = name
    font.save(app / f"assets/fonts/{name}.ttf")
    cmap, hmtx = font.getBestCmap(), font["hmtx"]
    widths[name] = [hmtx[cmap[c]][0] for c in range(32, 127)]
    others[name] = [hmtx[cmap[c]][0] for c in OTHERS]

lines = [
    "/// How wide Inter's ASCII characters are, in 1/2048 of the font's size, from the space on.",
    "/// Made by `scripts/assets.py`.",
    "namespace ward.app",
    "",
]
for const, name in (("TEXT_WIDTHS", "Inter-Text"), ("STRONG_WIDTHS", "Inter-Strong")):
    lines.append(f"const {const}: [u16; 95] = [{', '.join(map(str, widths[name]))}]")
lines += [
    "",
    "/// The same for the other characters ward's own words use: each with its regular and its strong width.",
    f"const OTHER_WIDTHS: [(u32, u16, u16); {len(OTHERS)}] = [{', '.join(f'(0x{c:X}, {a}, {b})' for c, a, b in zip(OTHERS, others['Inter-Text'], others['Inter-Strong']))}]",
]
(app / "inter.blood").write_text("\n".join(lines) + "\n")


def of_theme(file: str, name: str) -> str:
    """A theme icon as an SVG file, drawn in white where it takes the text's colour."""
    source = (theme / "src" / file).read_text()
    found = re.search(r'name: "%s", view: ([\d.]+), body: r(#+)"(.*?)"\2' % name, source, re.S)
    view, body = found[1], found[3].replace("currentColor", "#fff")
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {view} {view}" fill="none">{body}</svg>'


def own(name: str) -> str:
    return (marks / f"{name}.svg").read_text().replace("currentColor", "#fff")


# Side in pixels: 13 points and 16 points on a 2x screen.
for name, svg, side in (
    ("claude", own("claude"), 26), ("t3", own("t3"), 26), ("rex", own("rex"), 26),
    ("capy-dark", own("capy-dark"), 26), ("capy-light", own("capy-light"), 26),
    ("codex", of_theme("provider_icons.rs", "openai"), 26), ("opencode", of_theme("provider_icons.rs", "opencode"), 26),
    ("terminal", of_theme("icons.rs", "terminal"), 26), ("bubble", of_theme("icons.rs", "comment"), 32), ("close", of_theme("icons.rs", "close"), 32),
    ("drop", DROP, 52),
):
    # A mark that is wider than high keeps its shape, in the middle.
    png = Image.open(io.BytesIO(bytes(resvg_py.svg_to_bytes(svg_string=svg, width=side * 4)))).convert("RGBA")
    square = Image.new("RGBA", (side * 4, side * 4))
    square.paste(png, (0, (side * 4 - png.height) // 2))
    image = square.resize((side, side), Image.BOX)
    (app / f"assets/marks/{name}.rgba").write_bytes(image.tobytes())
