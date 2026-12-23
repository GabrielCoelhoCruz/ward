#!/usr/bin/env bash
# Draws every scene in dark and light with the Blood app into build/compare, beside the Rust app's own
# pictures when `target/debug/ward` is built: `<scene>-<theme>-{rust,blood}.png`.
#
#   blood/scripts/compare.sh [SCENE...]
set -euo pipefail
cd "$(dirname "$0")/.."
out=build/compare
mkdir -p "$out"
echo '{"events":[{"t":0.6,"type":"click","key":"allow-rm1"}]}' > "$out/fire.json"
scenes=("$@")
if [[ ${#scenes[@]} == 0 ]]; then while read -r s; do scenes+=("$s"); done < <(build/ward-blood --list-scenes); fi
for s in "${scenes[@]}"; do for t in dark light; do echo "$s $t"; done; done | xargs -P 6 -L 1 bash -c '
    light=(); [[ "$2" == light ]] && light=(--light)
    build/ward-blood --scene "$1" --snap "'"$out"'/$1-$2-blood.png" "${light[@]}" || echo "failed: $1 $2" >&2
    rust=../target/debug/ward
    if [[ -x "$rust" && ! -f "'"$out"'/$1-$2-rust.png" ]]; then shot=(--scene "$1" --at 1.2)
        # The Rust app has no burning scene: press its Allow.
        [[ "$1" == fire ]] && shot=(--scene stakes-open --script "'"$out"'/fire.json" --at 1.5)
        "$rust" "${shot[@]}" --theme "$2" --scale 2 --snap "'"$out"'/$1-$2-rust.png" >/dev/null 2>&1 || true; fi
' _
