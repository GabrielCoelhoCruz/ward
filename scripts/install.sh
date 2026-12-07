#!/bin/sh
# Installs or upgrades ward on an Apple silicon Mac. Run it again to upgrade in place.
#
#   curl -fsSL https://raw.githubusercontent.com/GabrielCoelhoCruz/ward/main/scripts/install.sh | sh
#
# Environment:
#   WARD_VERSION=0.1.0   install this release, not the latest
#   WARD_APP_DIR=DIR     put Ward.app in DIR (default /Applications, else ~/Applications)
#   WARD_YES=1           answer yes to each question;  WARD_NO=1 answers no
#   WARD_NO_OPEN=1       do not open the app at the end
#
# No sudo. It does not edit shell rc files. curl sets no quarantine flag, so Gatekeeper
# does not block the app.
set -eu

repo=GabrielCoelhoCruz/ward

say() { printf '%s\n' "$*"; }
die() { printf 'ward install: %s\n' "$*" >&2; exit 1; }

# 1. Apple silicon macOS only. A shell under Rosetta reports x86_64, so also ask the kernel.
if [ "$(uname -s)" != Darwin ] || { [ "$(uname -m)" != arm64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" != 1 ]; }; then
  say "ward ships a build for Apple silicon Macs only. Build it from source instead:"
  say "  git clone https://github.com/$repo && cd ward && scripts/bundle.sh"
  exit 1
fi

# 2. Resolve the release, download, verify, unpack.
if [ -n "${WARD_VERSION:-}" ]; then
  tag="v${WARD_VERSION#v}"
else
  tag=$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)
  [ -n "$tag" ] || die "cannot find the latest release of $repo (set WARD_VERSION to pick one)"
fi
version=${tag#v}
zip="ward-$version-macos-arm64.zip"
url="https://github.com/$repo/releases/download/$tag/$zip"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

say "Downloading ward $version"
curl -fsSL -o "$tmp/$zip" "$url" || die "download failed: $url"
curl -fsSL -o "$tmp/$zip.sha256" "$url.sha256" || die "download failed: $url.sha256"
(cd "$tmp" && shasum -a 256 -c "$zip.sha256" >/dev/null 2>&1) || die "checksum mismatch for $zip; nothing installed"
say "Checksum verified: $(cut -d ' ' -f 1 "$tmp/$zip.sha256")"
ditto -x -k "$tmp/$zip" "$tmp/unpacked"
[ -d "$tmp/unpacked/Ward.app" ] || die "$zip has no Ward.app"

if [ -n "${WARD_APP_DIR:-}" ]; then
  dir=$WARD_APP_DIR
elif [ -w /Applications ]; then
  dir=/Applications
else
  dir=$HOME/Applications
fi
mkdir -p "$dir"
app="$dir/Ward.app"
ward="$app/Contents/MacOS/ward"

running=
if [ -d "$app" ]; then
  old=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist" 2>/dev/null || echo unknown)
  say "Replacing Ward $old in $dir"
  pgrep -f "$ward" >/dev/null 2>&1 && running=1
  rm -rf "$app"
fi
ditto "$tmp/unpacked/Ward.app" "$app"
if xattr -p com.apple.quarantine "$app" >/dev/null 2>&1; then
  xattr -dr com.apple.quarantine "$app"
fi
say "Installed $app"

# 3. The command: the app and the command are one binary.
bindir=$HOME/.local/bin
mkdir -p "$bindir"
ln -sfn "$ward" "$bindir/ward"
say "Linked $bindir/ward"
case ":$PATH:" in
  *":$bindir:"*) ;;
  *) say "$bindir is not on your PATH. Add it, then open a new terminal:"
     say "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.zshrc" ;;
esac

# 4. Questions. Under `curl | sh` stdin is this script, so read the answer from the terminal.
ask() {
  if [ "${WARD_YES:-}" = 1 ]; then say "$1 [y/N] y (WARD_YES=1)"; return 0; fi
  if [ "${WARD_NO:-}" = 1 ]; then say "$1 [y/N] n (WARD_NO=1)"; return 1; fi
  if ! (: </dev/tty) 2>/dev/null; then say "$1 [y/N] n (no terminal)"; return 1; fi
  printf '%s [y/N] ' "$1"
  read -r answer </dev/tty || answer=
  case $answer in [yY] | [yY][eE][sS]) return 0 ;; *) return 1 ;; esac
}
if ask "Answer Claude Code asks from ward? (adds one hook to ~/.claude/settings.json, backed up first)"; then
  "$ward" claude-hook install
fi
if command -v codex >/dev/null 2>&1 && ask "Answer Codex CLI asks from ward? (adds one hook to ~/.codex/hooks.json, backed up first; then run /hooks in Codex to trust it)"; then
  "$ward" codex-hook install || say "This ward version cannot answer Codex yet; skipped."
fi
if ask "Open ward at login?"; then
  "$ward" login-item on
fi

# 5. What the rail can see, after the answers above. doctor exits 1 while a FIX line
# remains; that is not an install error.
say ""
say "ward doctor:"
"$ward" doctor || true

# 6. Open the app and say what comes next.
if [ "${WARD_NO_OPEN:-}" != 1 ]; then
  open "$app"
fi
say ""
if [ -n "$running" ]; then
  say "The old ward is still running: quit it from the menu bar icon, then run: open \"$app\""
fi
say "Next:"
say "  1. Run: ward try   (or ~/.local/bin/ward try). A demo ask shows on the rail; answer it there. It runs nothing."
say "  2. Click Allow when macOS asks about notifications."
say "  3. Start a new Claude Code, Codex or OpenCode session. Sessions already running are not connected."
say "  4. When an agent asks, point at the strip on the right edge of the screen to answer."
say "Uninstall: quit ward, then run"
say "  ~/.local/bin/ward claude-hook uninstall; ~/.local/bin/ward codex-hook uninstall; ~/.local/bin/ward login-item off; rm -rf \"$app\" ~/.local/bin/ward \"\$HOME/Library/Application Support/ward\""
