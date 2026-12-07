#!/bin/sh
# Renders the app icon from the rail's own look (crates/ward-app/examples/app_icon.rs), masks its
# corners, and writes assets/icon/AppIcon-1024.png and assets/icon/AppIcon.icns.
# Needs a debug build: Rune's --snap works only there. bundle.sh uses the committed files.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cargo run -q -p ward-app --example app_icon -- --theme dark --scale 1 --snap "$tmp/raw.png" >/dev/null 2>&1
mkdir -p assets/icon
python3 scripts/mask-icon.py "$tmp/raw.png" assets/icon/AppIcon-1024.png
set_dir="$tmp/AppIcon.iconset"
mkdir "$set_dir"
for size in 16 32 128 256 512; do
  sips -z $size $size assets/icon/AppIcon-1024.png --out "$set_dir/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z $double $double assets/icon/AppIcon-1024.png --out "$set_dir/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o assets/icon/AppIcon.icns
echo "assets/icon/AppIcon-1024.png"
echo "assets/icon/AppIcon.icns"
