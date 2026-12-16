#!/bin/sh
# Installs or upgrades ward on an Apple silicon Mac. Run it again to upgrade in place.
#
#   curl -fsSL https://raw.githubusercontent.com/GabrielCoelhoCruz/ward/main/scripts/install.sh | sh
#
# Environment:
#   WARD_VERSION=0.1.0   install this release, not the latest
#   WARD_APP_DIR=DIR     put Ward.app in DIR, an absolute path (default /Applications, else
#                        ~/Applications)
#   WARD_YES=1           answer yes to each question;  WARD_NO=1 answers no
#   WARD_NO_OPEN=1       do not open the app at the end
#
# No sudo; it refuses to run as root. It does not edit shell rc files. curl sets no
# quarantine flag, so Gatekeeper does not block the app.
set -eu

repo=GabrielCoelhoCruz/ward

say() { printf '%s\n' "$*"; }
die() { printf 'ward install: %s\n' "$*" >&2; exit 1; }

# 1. Never as root: the app, its hooks and its login item belong to one user.
[ "$(id -u)" != 0 ] || die "do not run this as root or with sudo; run it as the user who will use ward"

# 2. Apple silicon macOS only. A shell under Rosetta reports x86_64, so also ask the kernel.
if [ "$(uname -s)" != Darwin ] || { [ "$(uname -m)" != arm64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" != 1 ]; }; then
  say "ward ships a build for Apple silicon Macs only. Build it from source instead:"
  say "  git clone https://github.com/$repo && cd ward && scripts/bundle.sh"
  exit 1
fi

# 3. The destination, as an absolute path, before anything is downloaded.
if [ "${WARD_APP_DIR+set}" = set ]; then
  case $WARD_APP_DIR in
    /*) dir=$WARD_APP_DIR ;;
    '') die "WARD_APP_DIR is empty; unset it or give an absolute path" ;;
    *) die "WARD_APP_DIR must be an absolute path, not $WARD_APP_DIR" ;;
  esac
elif [ -w /Applications ]; then
  dir=/Applications
else
  dir=$HOME/Applications
fi
mkdir -p "$dir" || die "cannot create $dir"
dir=$(cd "$dir" && pwd -P) || die "cannot open $dir"
[ "$dir" != / ] || die "will not install into the filesystem root; set WARD_APP_DIR to an app folder"
app="$dir/Ward.app"
ward="$app/Contents/MacOS/ward"

# A ward bundle: a real folder whose Info.plist names dev.ward and whose executable is there.
is_ward() {
  [ -d "$1" ] && [ ! -L "$1" ] &&
    [ "$(plutil -extract CFBundleIdentifier raw "$1/Contents/Info.plist" 2>/dev/null)" = dev.ward ] &&
    [ "$(plutil -extract CFBundleExecutable raw "$1/Contents/Info.plist" 2>/dev/null)" = ward ] &&
    [ -f "$1/Contents/MacOS/ward" ] && [ ! -L "$1/Contents/MacOS/ward" ] && [ -x "$1/Contents/MacOS/ward" ]
}
if { [ -e "$app" ] || [ -L "$app" ]; } && ! is_ward "$app"; then
  die "$app exists but is not ward; move it away, then run this again"
fi

# 4. Resolve the release, download, verify.
if [ -n "${WARD_VERSION:-}" ]; then
  tag="v${WARD_VERSION#v}"
else
  # github.com/<repo>/releases/latest redirects to the latest tag's page. The API would do the
  # same, but allows 60 calls an hour per IP without a token.
  latest=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest") || latest=
  case $latest in
    */releases/tag/?*) tag=${latest##*/} ;;
    *) die "cannot find the latest release of $repo (set WARD_VERSION to pick one)" ;;
  esac
fi
version=${tag#v}
case $version in
  '' | *[!0-9A-Za-z.+-]*) die "not a release version: $version" ;;
esac
zip="ward-$version-macos-arm64.zip"
url="https://github.com/$repo/releases/download/$tag/$zip"

# The staging folder sits beside the destination so the swap is a rename on one volume.
# On any exit before the swap ends, put the old app back if it was moved aside.
tmp=$(mktemp -d)
stage=
cleanup() {
  if [ -n "$stage" ]; then
    if [ -d "$stage/old.app" ] && [ ! -e "$app" ] && ! mv "$stage/old.app" "$app"; then
      printf 'ward install: cannot restore the old app; it is at %s\n' "$stage/old.app" >&2
    else
      rm -rf "$stage"
    fi
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

say "Downloading ward $version"
curl -fsSL -o "$tmp/$zip" "$url" || die "download failed: $url"
curl -fsSL -o "$tmp/$zip.sha256" "$url.sha256" || die "download failed: $url.sha256"

# The manifest holds exactly one line: a SHA-256 digest, optionally followed by this zip's
# name as shasum writes it. The digest is compared with the zip that is unpacked below.
name_re=$(printf '%s' "$zip" | sed 's/[.+]/\\&/g')
if [ "$(grep -c '' "$tmp/$zip.sha256")" != 1 ] || ! grep -Eqx "[0-9a-f]{64}( [ *]$name_re)?" "$tmp/$zip.sha256"; then
  die "malformed checksum file $url.sha256; nothing installed"
fi
want=$(cut -c 1-64 "$tmp/$zip.sha256")
got=$(shasum -a 256 "$tmp/$zip" | cut -c 1-64)
[ "$got" = "$want" ] || die "checksum mismatch for $zip; nothing installed"
say "Checksum verified: $got"

# 5. Unpack and check the new bundle beside the destination, then swap it in.
stage=$(mktemp -d "$dir/.Ward.app.XXXXXX") || die "cannot write to $dir"
ditto -x -k "$tmp/$zip" "$stage/unpacked" || die "cannot unpack $zip; nothing changed"
is_ward "$stage/unpacked/Ward.app" || die "$zip holds no valid Ward.app; nothing changed"
if xattr -p com.apple.quarantine "$stage/unpacked/Ward.app" >/dev/null 2>&1; then
  xattr -dr com.apple.quarantine "$stage/unpacked/Ward.app"
fi

running=
if [ -e "$app" ] || [ -L "$app" ]; then
  is_ward "$app" || die "$app changed during the install and is not ward; nothing changed"
  old=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist" 2>/dev/null || echo unknown)
  say "Replacing Ward $old in $dir"
  if pgrep -f "$ward" >/dev/null 2>&1; then running=1; fi
  mv "$app" "$stage/old.app" || die "cannot move the old app aside; nothing changed"
fi
mv "$stage/unpacked/Ward.app" "$app" || die "cannot move the new app into $dir; restoring the old app"
rm -rf "$stage"
stage=
say "Installed $app"

# 6. The command: the app and the command are one binary.
bindir=$HOME/.local/bin
mkdir -p "$bindir"
ln -sfn "$ward" "$bindir/ward"
say "Linked $bindir/ward"
case ":$PATH:" in
  *":$bindir:"*) ;;
  *) say "$bindir is not on your PATH. Add it, then open a new terminal:"
     say "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.zshrc" ;;
esac

# 7. Questions. Under `curl | sh` stdin is this script, so read the answer from the terminal.
ask() {
  if [ "${WARD_YES:-}" = 1 ]; then say "$1 [y/N] y (WARD_YES=1)"; return 0; fi
  if [ "${WARD_NO:-}" = 1 ]; then say "$1 [y/N] n (WARD_NO=1)"; return 1; fi
  if ! (: </dev/tty) 2>/dev/null; then say "$1 [y/N] n (no terminal)"; return 1; fi
  printf '%s [y/N] ' "$1"
  read -r answer </dev/tty || answer=
  case $answer in [yY] | [yY][eE][sS]) return 0 ;; *) return 1 ;; esac
}
# Each step is optional: a failure is reported, the rest still runs, and the end lists it.
not_done=
optional() {
  "$ward" "$@" && return 0
  say "ward $* failed; the install goes on without it."
  not_done="$not_done
Not done: ward $*
  Fix the error above, then run: $bindir/ward $*"
}
if ask "Answer Claude Code asks from ward? (adds its PreToolUse and PermissionRequest hooks to ~/.claude/settings.json, backed up first)"; then
  optional claude-hook install
fi
if command -v codex >/dev/null 2>&1 && ask "Answer Codex CLI asks from ward? (adds its PreToolUse and PermissionRequest hooks to ~/.codex/hooks.json, backed up first; then run /hooks in Codex to trust both)"; then
  optional codex-hook install
fi
if ask "Open ward at login?"; then
  optional login-item on
fi

# 8. What the rail can see, after the answers above. doctor exits 1 while a FIX line
# remains; that is not an install error.
say ""
say "ward doctor:"
"$ward" doctor || true

# 9. Open the app and say what comes next.
if [ "${WARD_NO_OPEN:-}" != 1 ]; then
  open "$app"
fi
say ""
if [ -n "$running" ]; then
  say "The old ward is still running: quit it from the menu bar icon, then run: open \"$app\""
fi
say "Next:"
say "  1. Run: ward try   (or ~/.local/bin/ward try). A demo ask shows on the HUD; answer it there. It runs nothing."
say "  2. Click Allow when macOS asks about notifications."
say "  3. Start a new Claude Code, Codex or OpenCode session. Sessions already running are not connected."
say "  4. When an agent asks, click the ward icon in the menu bar, or press Option-Shift-Space, to answer."
say "Uninstall: quit ward, then run"
say "  ~/.local/bin/ward claude-hook uninstall; ~/.local/bin/ward codex-hook uninstall; ~/.local/bin/ward login-item off; rm -rf \"$app\" ~/.local/bin/ward \"\$HOME/Library/Application Support/ward\""
if [ -n "$not_done" ]; then
  say "$not_done"
fi
