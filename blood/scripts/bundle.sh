#!/usr/bin/env bash
# Builds blood/build/Ward Blood.app, signed ad hoc. It has its own bundle ID, socket and data folder,
# so it runs beside the shipped Ward.app.
#
#   blood/scripts/bundle.sh           optimized
#   blood/scripts/bundle.sh --dev     faster to build
set -euo pipefail
cd "$(dirname "$0")/.."
mode=--release
[[ "${1:-}" == --dev ]] && mode=--dev

scripts/deps.sh
mkdir -p build
blood build ward.app.main "$mode" -o build/ward-blood
app="build/Ward Blood.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/fonts" "$app/Contents/Resources/marks" "$app/Contents/Resources/plugins"
cp build/ward-blood "$app/Contents/MacOS/ward-blood"
cp "../assets/icon/MenuTemplate@2x.png" ../assets/icon/AppIcon.icns ../LICENSE "$app/Contents/Resources/"
cp patches/LICENSE "$app/Contents/Resources/LICENSE-bloodtype"
cp ../assets/fonts/openmono/* app/assets/fonts/* "$app/Contents/Resources/fonts/"
cp app/assets/marks/* "$app/Contents/Resources/marks/"
if [[ -d app/plugins ]]; then cp -R app/plugins/. "$app/Contents/Resources/plugins/"; fi
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Ward Blood</string>
  <key>CFBundleDisplayName</key><string>Ward Blood</string>
  <key>CFBundleIdentifier</key><string>dev.ward.blood</string>
  <key>CFBundleExecutable</key><string>ward-blood</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>0.0.1</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null
codesign --force --sign - --identifier dev.ward.blood "$app"
codesign --verify --strict "$app"
echo "built $PWD/$app"
