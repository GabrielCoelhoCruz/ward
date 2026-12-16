#!/bin/sh
# Checks that every release asset README.md links to is the version in Cargo.toml's
# [workspace.package], so the manual install never points at another release.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd -P)

version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$root/Cargo.toml")
[ -n "$version" ] || { echo "check-release-docs: no version in Cargo.toml [workspace.package]" >&2; exit 1; }

# Each releases/download/vX/ward-Y-macos-arm64.zip link, and each bare ward-Y-macos-arm64.zip.
links=$(grep -o 'releases/download/v[^/]*/ward-[^/ ]*-macos-arm64\.zip' "$root/README.md" || true)
zips=$(grep -o 'ward-[0-9][^/ ]*-macos-arm64\.zip' "$root/README.md" || true)
[ -n "$links" ] || { echo "check-release-docs: README.md links no release asset" >&2; exit 1; }

bad=0
for link in $links; do
  [ "$link" = "releases/download/v$version/ward-$version-macos-arm64.zip" ] && continue
  echo "check-release-docs: README.md links $link; Cargo.toml says $version" >&2
  bad=1
done
for zip in $zips; do
  [ "$zip" = "ward-$version-macos-arm64.zip" ] && continue
  echo "check-release-docs: README.md names $zip; Cargo.toml says $version" >&2
  bad=1
done
[ "$bad" -eq 0 ] || exit 1
echo "check-release-docs: README.md release assets match $version"
