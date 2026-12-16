#!/bin/sh
# Renders the Signal icons from their SVGs (rsvg-convert):
# - assets/icon/AppIcon.svg -> AppIcon-1024.png -> AppIcon.icns (sips + iconutil); bundle.sh uses the .icns.
# - assets/icon/MenuTemplate.svg -> MenuTemplate@2x.png (36x36) -> MenuTemplate@2x.rgba, the raw
#   RGBA bytes main.rs embeds as the menu bar template icon.
set -eu
cd "$(dirname "$0")/.."
RSVG=$(command -v rsvg-convert || true)
[ -n "$RSVG" ] || { echo "make-icon.sh: rsvg-convert not found; install librsvg (brew install librsvg)" >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"$RSVG" -w 1024 -h 1024 assets/icon/AppIcon.svg -o assets/icon/AppIcon-1024.png
set_dir="$tmp/AppIcon.iconset"
mkdir "$set_dir"
for size in 16 32 128 256 512; do
  sips -z $size $size assets/icon/AppIcon-1024.png --out "$set_dir/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z $double $double assets/icon/AppIcon-1024.png --out "$set_dir/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o assets/icon/AppIcon.icns
"$RSVG" -w 36 -h 36 assets/icon/MenuTemplate.svg -o assets/icon/MenuTemplate@2x.png
python3 - assets/icon/MenuTemplate@2x.png assets/icon/MenuTemplate@2x.rgba <<'EOF'
import struct, sys, zlib
data = open(sys.argv[1], "rb").read()
i, idat = 8, b""
while i < len(data):
    n = struct.unpack(">I", data[i:i + 4])[0]
    kind, body = data[i + 4:i + 8], data[i + 8:i + 8 + n]
    if kind == b"IHDR":
        w, h, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", body[:13])
        assert (depth, color, interlace) == (8, 6, 0), "want 8-bit RGBA, not interlaced"
    elif kind == b"IDAT":
        idat += body
    i += 12 + n
raw, stride, out, prev = zlib.decompress(idat), w * 4, bytearray(), bytearray(w * 4)
for y in range(h):
    f, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
    for x in range(stride):
        a, b, c = line[x - 4] if x >= 4 else 0, prev[x], prev[x - 4] if x >= 4 else 0
        p = a + b - c
        pred = [0, a, b, (a + b) // 2, a if abs(p - a) <= abs(p - b) and abs(p - a) <= abs(p - c) else b if abs(p - b) <= abs(p - c) else c][f]
        line[x] = (line[x] + pred) & 255
    out += line
    prev = line
open(sys.argv[2], "wb").write(out)
EOF
echo "assets/icon/AppIcon-1024.png"
echo "assets/icon/AppIcon.icns"
echo "assets/icon/MenuTemplate@2x.png"
echo "assets/icon/MenuTemplate@2x.rgba"
