#!/bin/sh
# Builds dist/Ward.app from a release build, signs it ad hoc, and zips it for a GitHub
# release: dist/ward-<version>-macos-<arch>.zip, with a .sha256 beside it.
#
#   scripts/bundle.sh            build, bundle, sign, zip
#   scripts/bundle.sh --no-build bundle the binary already in target/release
#
# The icon comes from assets/icon/AppIcon.icns (scripts/make-icon.sh renders it).
set -eu
cd "$(dirname "$0")/.."

[ "$(uname -s)" = Darwin ] || { echo "bundle.sh: macOS only" >&2; exit 1; }
version=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "ward-app"))')
arch=$(uname -m)
app="dist/Ward.app"
zip="dist/ward-$version-macos-$arch.zip"

if [ "${1:-}" != "--no-build" ]; then
  cargo build --release --locked -p ward-app
fi
[ -x target/release/ward ] || { echo "bundle.sh: no target/release/ward; run without --no-build" >&2; exit 1; }
[ -f assets/icon/AppIcon.icns ] || { echo "bundle.sh: no assets/icon/AppIcon.icns; run scripts/make-icon.sh" >&2; exit 1; }

rm -rf "$app" "$zip" "$zip.sha256"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/ward "$app/Contents/MacOS/ward"
cp assets/icon/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key>
	<string>Ward</string>
	<key>CFBundleDisplayName</key>
	<string>Ward</string>
	<key>CFBundleIdentifier</key>
	<string>dev.ward</string>
	<key>CFBundleExecutable</key>
	<string>ward</string>
	<key>CFBundleIconFile</key>
	<string>AppIcon</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>LSMinimumSystemVersion</key>
	<string>14.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSAppleEventsUsageDescription</key>
	<string>Ward focuses the Ghostty terminal or Rex session that runs the agent you clicked.</string>
	<key>NSHumanReadableCopyright</key>
	<string>MIT License</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null

# Ad hoc: no Apple Developer ID. macOS needs a signature to run arm64 code and to show the
# app's notifications; Gatekeeper still asks on first open (see README, "Install").
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict "$app"

ditto -c -k --norsrc --keepParent "$app" "$zip"
(cd dist && shasum -a 256 "$(basename "$zip")" > "$(basename "$zip").sha256")
echo "$app"
echo "$zip"
cat "$zip.sha256"
