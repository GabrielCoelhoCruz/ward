#!/usr/bin/env bash
# Stages Blood's own packages and the Psychoscript engine in blood/pkg/ (not in git) at pinned
# versions. `ui` is patched so a menu bar app stays out of the Dock and its panel shows no square
# backing; the patches come from ryanmiville/bloodtype (MIT, see patches/LICENSE).
set -euo pipefail
cd "$(dirname "$0")/.."

tag=v0.0.25
# What the tag names. A tag can move; the commit can't.
blood=427981f4d5a53da52eaa1f70b75170bd23c2de46
packages=(abi color gpu html http motion regex schedule time tls toml ui verify)
# anomalyco/psychoscript, a commit whose `rt_*` sessions are public.
engine=02a954549d25e0fe9feaaa66fe1cdd1566300155

stamp="$tag $engine $(cat scripts/deps.sh patches/*.patch | cksum)"
if [[ "$(cat pkg/.tag 2>/dev/null)" == "$stamp" ]]; then exit 0; fi
source=$(mktemp -d)
trap 'rm -rf "$source"' EXIT

# Only these packages' files come down, not the whole compiler.
{
    git -c advice.detachedHead=false clone --quiet --depth 1 --filter=blob:none --no-checkout --branch "$tag" https://github.com/anomalyco/blood "$source/blood"
    git -C "$source/blood" sparse-checkout set --no-cone "${packages[@]/#//pkg/}"
    git -C "$source/blood" checkout --quiet
} &
blood_clone=$!
git init --quiet "$source/engine"
git -C "$source/engine" fetch --quiet --depth 1 https://github.com/anomalyco/psychoscript "$engine"
wait "$blood_clone"
got=$(git -C "$source/blood" rev-parse HEAD)
if [[ "$got" != "$blood" ]]; then
    echo "deps.sh: $tag is $got, expected $blood" >&2
    exit 1
fi

staged="$source/pkg"
mkdir "$staged"
for package in "${packages[@]}"; do cp -R "$source/blood/pkg/$package" "$staged/$package"; done
git -C "$source/engine" archive FETCH_HEAD blood/psychoscript/package.blood blood/psychoscript/src | tar xf - -C "$source/engine"
mv "$source/engine/blood/psychoscript" "$staged/psychoscript"
# Upstream's tests are upstream's to run, and some need capabilities their manifests don't declare.
find "$staged" -name '*_tests.blood' -delete
find "$staged" -name package.blood -exec sed -i.bak '/unloaded:/d; /name: "tests"/d' {} \;
find "$staged" -name '*.bak' -delete
# What is left of a package that was only tests.
find "$staged" -name package.blood | while read -r manifest; do
    [[ -n "$(find "$(dirname "$manifest")" -name '*.blood' ! -name package.blood -print -quit)" ]] || rm "$manifest"
done
rm -rf "$staged"/ui/{android,web,terminal,examples,inbox}
# HTTP/3 needs QUIC, and `refusals` holds code that must not compile.
rm -rf "$staged"/http/{h3,refusals}
for patch in patches/*.patch; do patch --quiet --directory "$staged" --strip 1 < "$patch"; done
find "$staged" -name '*.orig' -delete
echo "$stamp" > "$staged/.tag"
rm -rf pkg
mv "$staged" pkg
