#!/bin/sh
# Renders every still in media/ headless from the demo scenes, in dark and light. It opens no
# window and reads no real session. The fire GIF and MP4 are a screen take; this leaves them.
#   scripts/media/render.sh
set -eu
cd "$(dirname "$0")/../.."
cargo build -p ward-app --example hero --example receipt
cargo build -p ward-app
ward=target/debug/ward
hero=target/debug/examples/hero
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
media=scripts/media

for theme in dark light; do
  # The hero: the rail open on the right edge of a whole desktop.
  $media/backdrop.py $theme 2880 1800 "$tmp/backdrop-$theme.png"
  $hero --scene open --desktop "$tmp/backdrop-$theme.png" --theme $theme --snap media/hero-$theme.png

  # Review flow: Review unfolds the diff, Allow once, then Confirm?.
  for at in 0.2 1.4 2.2; do
    $ward --scene review --theme $theme --size 386x860 --script $media/review-flow.json --at $at --snap "$tmp/review-$at.png"
  done
  $media/compose.py media/review-flow-$theme.png "$tmp/review-0.2.png" "$tmp/review-1.4.png" "$tmp/review-2.2.png"

  # Deny with a reason on the burning row, then the shockwave.
  for at in 1.9 2.45; do
    $ward --scene stakes-open --theme $theme --script $media/deny-reason.json --at $at --snap "$tmp/deny-$at.png"
  done
  $media/compose.py media/deny-reason-$theme.png "$tmp/deny-1.9.png" "$tmp/deny-2.45.png"

  # The armed destructive row on fire.
  $ward --scene stakes-open --theme $theme --script $media/fire.json --at 1.5 --snap "$tmp/fire.png"
  $media/compose.py media/fire-$theme.png "$tmp/fire.png"

  # The closed strip, an empty panel and a stale feed.
  $ward --scene hero-closed --theme $theme --snap "$tmp/strip.png"
  $media/compose.py media/strip-$theme.png "$tmp/strip.png"
  $ward --scene empty --theme $theme --snap "$tmp/empty.png"
  $media/compose.py media/empty-$theme.png "$tmp/empty.png"
  $ward --scene stale --theme $theme --snap "$tmp/stale.png"
  $media/compose.py media/stale-$theme.png "$tmp/stale.png"

  # A burn receipt, as Copy receipt puts it on the clipboard.
  target/debug/examples/receipt $theme media/receipt-$theme.png
done

# The GitHub social preview: the pitch beside the rail on the desktop, 1280x640.
$media/social.py media/hero-dark.png media/social-preview.png
