#!/bin/sh
# Renders the README hero and the social preview headless from the demo scenes, in dark and
# light. It opens no window and reads no real session. The fire GIF and MP4 are a screen take; this leaves them.
#   scripts/media/render.sh
set -eu
cd "$(dirname "$0")/../.."
cargo build -p ward-app --example hero
hero=target/debug/examples/hero
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
media=scripts/media

for theme in dark light; do
  # The hero: the HUD open under ward's menu bar item, on a whole desktop.
  $media/backdrop.py $theme 2880 1800 "$tmp/backdrop-$theme.png" --tray 4
  $hero --scene hud --desktop "$tmp/backdrop-$theme.png" --theme $theme --snap media/hero-$theme.png
done

# The GitHub social preview: the pitch beside the rail on the desktop, 1280x640.
$media/social.py media/hero-dark.png media/social-preview.png
