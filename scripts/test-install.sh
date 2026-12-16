#!/bin/sh
# Tests scripts/install.sh offline. Stubs on PATH stand in for curl, uname, id, ditto and mv;
# each case runs the installer in a scratch HOME against a fake release built here.
#
#   scripts/test-install.sh            run every case under sh and dash
#   SHELLS=sh scripts/test-install.sh  one shell only
#   INSTALLER=old.sh SKIP_EMPTY_DEST=1 scripts/test-install.sh   test another copy
set -eu

root=$(cd "$(dirname "$0")/.." && pwd -P)
installer=${INSTALLER:-$root/scripts/install.sh}
work=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "$work"' EXIT INT TERM
version=9.9.9
zip=ward-$version-macos-arm64.zip
stubs=$work/stubs
mkdir -p "$stubs"

# Off macOS (Linux CI) there is no ditto or plutil: stand-ins do the part these cases use.
# ditto zips with -c -k --keepParent and unzips with -x -k, keeping the executable bit;
# plutil reads one string with -extract KEY raw.
if [ -x /usr/bin/ditto ]; then
  ditto=/usr/bin/ditto
else
  ditto=$work/ditto
  cat >"$ditto" <<'SHIM'
#!/bin/sh
exec python3 -I -c '
import os, sys, zipfile
src, dst = [a for a in sys.argv[1:] if not a.startswith("-")]
if "-c" in sys.argv[1:]:
    base = os.path.dirname(os.path.abspath(src))
    with zipfile.ZipFile(dst, "w") as z:
        for d, _, files in os.walk(src):
            for f in [d] + [os.path.join(d, n) for n in files]:
                z.write(f, os.path.relpath(f, base))
else:
    with zipfile.ZipFile(src) as z:
        for i in z.infolist():
            out = z.extract(i, dst)
            if i.external_attr >> 16:
                os.chmod(out, i.external_attr >> 16)
' "$@"
SHIM
  chmod +x "$ditto"
fi
if [ -x /usr/bin/plutil ]; then
  plutil=/usr/bin/plutil
else
  plutil=$stubs/plutil
  cat >"$plutil" <<'SHIM'
#!/bin/sh
# plutil -extract KEY raw FILE
[ "$1" = -extract ] && [ "$3" = raw ] || exit 2
[ -f "$4" ] || exit 1
v=$(sed -n "s|.*<key>$2</key><string>\([^<]*\)</string>.*|\1|p" "$4")
[ -n "$v" ] || exit 1
printf '%s\n' "$v"
SHIM
  chmod +x "$plutil"
fi

# A fake Ward.app: id, version and whether it has the executable.
make_app() { # dir bundle-id version with-exec
  mkdir -p "$1/Contents/MacOS"
  cat >"$1/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$2</string>
<key>CFBundleExecutable</key><string>ward</string>
<key>CFBundleShortVersionString</key><string>$3</string>
</dict></plist>
EOF
  if [ "$4" = 1 ]; then
    # Logs each call; FAKE_FAIL names one subcommand that fails.
    cat >"$1/Contents/MacOS/ward" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$HOME/ward-calls.log"
[ "${FAKE_FAIL:-}" != "$1" ]
EOF
    chmod +x "$1/Contents/MacOS/ward"
  fi
}

# A release folder with the zip and a .sha256 in the format scripts/bundle.sh writes.
make_release() { # dir bundle-id with-exec
  mkdir -p "$1/src"
  make_app "$1/src/Ward.app" "$2" "$version" "$3"
  (cd "$1/src" && "$ditto" -c -k --norsrc --keepParent Ward.app "../$zip")
  (cd "$1" && shasum -a 256 "$zip" >"$zip.sha256")
}
make_release "$work/good" dev.ward 1
make_release "$work/noexec" dev.ward 0
make_release "$work/otherid" com.example.other 1

cat >"$stubs/curl" <<'EOF'
#!/bin/sh
# Serves release files from $STUB_RELEASE by URL basename; logs each call. With -w it prints
# where the URL redirects: $STUB_LATEST, else the tag page of $STUB_VERSION.
printf '%s\n' "$*" >>"$STUB_LOG"
out= url= write=
while [ $# -gt 0 ]; do
  case $1 in -o) out=$2; shift ;; -w) write=$2; shift ;; -*) ;; *) url=$1 ;; esac
  shift
done
if [ -n "$write" ]; then
  printf '%s' "${STUB_LATEST:-https://github.com/GabrielCoelhoCruz/ward/releases/tag/v$STUB_VERSION}"
  exit 0
fi
src=$STUB_RELEASE/${url##*/}
[ -f "$src" ] || exit 22
if [ -n "$out" ]; then cat "$src" >"$out"; else cat "$src"; fi
EOF
cat >"$stubs/uname" <<'EOF'
#!/bin/sh
case $1 in -s) echo Darwin ;; -m) echo arm64 ;; *) exec /usr/bin/uname "$@" ;; esac
EOF
cat >"$stubs/id" <<'EOF'
#!/bin/sh
if [ -n "${STUB_UID:-}" ] && [ "$*" = -u ]; then echo "$STUB_UID"; exit 0; fi
exec /usr/bin/id "$@"
EOF
cat >"$stubs/ditto" <<EOF
#!/bin/sh
# Fails when the last argument starts with \$STUB_DITTO_FAIL_UNDER.
for last in "\$@"; do :; done
case \${STUB_DITTO_FAIL_UNDER:-} in
  '') ;;
  *) case \$last in "\$STUB_DITTO_FAIL_UNDER"*) echo "ditto: stub failure" >&2; exit 1 ;; esac ;;
esac
exec "$ditto" "\$@"
EOF
cat >"$stubs/mv" <<'EOF'
#!/bin/sh
# Fails the first move whose destination equals $STUB_MV_FAIL_TO.
for last in "$@"; do :; done
if [ -n "${STUB_MV_FAIL_TO:-}" ] && [ "$last" = "$STUB_MV_FAIL_TO" ] && [ ! -e "$HOME/mv-failed" ]; then
  : >"$HOME/mv-failed"; echo "mv: stub failure" >&2; exit 1
fi
exec /bin/mv "$@"
EOF
cat >"$stubs/open" <<'EOF'
#!/bin/sh
printf 'open %s\n' "$*" >>"$STUB_LOG"
EOF
chmod +x "$stubs"/*

pass=0 fail=0
ok() { pass=$((pass + 1)); printf '  ok    %s\n' "$1"; }
bad() { fail=$((fail + 1)); printf '  FAIL  %s\n' "$1"; [ ! -s "$out" ] || sed 's/^/        | /' "$out"; }
check() { # description, then a test command
  d=$1; shift
  if "$@"; then ok "$d"; else bad "$d"; fi
}

# Sets up a fresh HOME for one case. The case then sets variables and calls run.
fresh() {
  home=$(mktemp -d "$work/home.XXXXXX")
  apps=$home/Applications
  release=$work/good
  out=$home/out.txt
  : >"$home/curl.log"
}
# Runs the installer through a pipe, as `curl ... | sh` does. Extra VAR=value args go to env.
run() {
  set +e
  cd "$home"
  env -i PATH="$stubs:/usr/bin:/bin:/usr/sbin:/sbin" HOME="$home" STUB_LOG="$home/curl.log" \
    STUB_VERSION=$version STUB_RELEASE="$release" WARD_VERSION=$version WARD_NO_OPEN=1 WARD_YES=1 \
    WARD_APP_DIR="$apps" "$@" "$shell" -c "cat '$installer' | $shell" >"$out" 2>&1
  status=$?
  cd "$root"
  set -e
}
app_version() { "$plutil" -extract CFBundleShortVersionString raw "$1/Contents/Info.plist" 2>/dev/null; }
has_version() { [ "$(app_version "$1")" = "$2" ]; }
failed() { [ "$status" -ne 0 ]; }
succeeded() { [ "$status" -eq 0 ]; }
absent() { [ ! -e "$1" ] && [ ! -L "$1" ]; }
no_downloads() { [ ! -s "$home/curl.log" ]; }
no_leftovers() { [ -z "$(find "$1" -maxdepth 1 -name '.Ward.app.*' 2>/dev/null)" ]; }
says() { grep -q "$1" "$out"; }
old_app() { make_app "$apps/Ward.app" dev.ward 0.0.9 1; }

for shell in ${SHELLS:-sh dash}; do
  echo "== $shell"

  fresh; run
  check "fresh install succeeds" succeeded
  check "fresh install puts the new bundle in place" has_version "$apps/Ward.app" $version
  check "the command link is absolute" [ "$(readlink "$home/.local/bin/ward")" = "$apps/Ward.app/Contents/MacOS/ward" ]
  check "doctor runs after install" grep -qx doctor "$home/ward-calls.log"
  check "the Claude Code question names both hooks" says "Claude Code asks from ward? (adds its PreToolUse and PermissionRequest hooks"
  check "the next steps point at the menu bar, not a screen edge" sh -c 'grep -q "menu bar" "$1" && ! grep -qi "edge of the screen" "$1"' _ "$out"
  check "no staging folder is left" no_leftovers "$apps"

  # The latest release comes from the releases/latest redirect: the GitHub API allows 60
  # calls an hour per IP without a token, which a shared network uses up on launch day.
  fresh; run WARD_VERSION=
  check "with no WARD_VERSION, the latest release installs" has_version "$apps/Ward.app" $version
  check "the latest release is found without the GitHub API" sh -c "! grep -q api.github.com '$home/curl.log'"

  fresh; run WARD_VERSION= STUB_LATEST=https://github.com/GabrielCoelhoCruz/ward/releases
  check "a repo with no release installs nothing" absent "$apps/Ward.app"
  check "a repo with no release says so" says "cannot find the latest release"

  fresh; old_app; run
  check "upgrade replaces the old bundle" has_version "$apps/Ward.app" $version
  check "upgrade leaves no backup or staging folder" no_leftovers "$apps"

  # 5. The digest must match the exact zip that is unpacked.
  fresh; release=$home/rel; cp -R "$work/good" "$release"
  shasum -a 256 /dev/null >"$release/$zip.sha256"; run
  check "#5 a manifest for another file is refused" failed
  check "#5 nothing is installed after a foreign manifest" absent "$apps/Ward.app"

  fresh; release=$home/rel; cp -R "$work/good" "$release"
  printf '%s  %s\n' "$(printf 0 | shasum -a 256 | cut -d ' ' -f 1)" "$zip" >"$release/$zip.sha256"; old_app; run
  check "#5 a wrong digest is refused" failed
  check "#5 the old app stays after a wrong digest" has_version "$apps/Ward.app" 0.0.9

  fresh; release=$home/rel; cp -R "$work/good" "$release"
  cat "$work/good/$zip.sha256" "$work/good/$zip.sha256" >"$release/$zip.sha256"; run
  check "#5 a manifest with two entries is refused" failed

  fresh; release=$home/rel; cp -R "$work/good" "$release"
  sed 's/^./ /' "$work/good/$zip.sha256" >"$release/$zip.sha256"; run
  check "#5 a malformed digest is refused" failed

  fresh; release=$home/rel; cp -R "$work/good" "$release"
  sed "s/ .*/  other.zip/" "$work/good/$zip.sha256" >"$release/$zip.sha256"; run
  check "#5 a manifest naming another file is refused" failed

  fresh; release=$home/rel; cp -R "$work/good" "$release"
  cut -d ' ' -f 1 "$work/good/$zip.sha256" >"$release/$zip.sha256"; run
  check "#5 a bare digest of the zip is accepted" succeeded

  # 6. A failed upgrade keeps the old app.
  fresh; old_app; run STUB_DITTO_FAIL_UNDER="$apps"
  check "#6 an unpack failure fails the install" failed
  check "#6 the old app stays after an unpack failure" has_version "$apps/Ward.app" 0.0.9
  check "#6 no staging folder is left after an unpack failure" no_leftovers "$apps"

  fresh; old_app; run STUB_MV_FAIL_TO="$apps/Ward.app"
  check "#6 a swap failure fails the install" failed
  check "#6 the old app is restored after a swap failure" has_version "$apps/Ward.app" 0.0.9
  check "#6 no staging folder is left after a swap failure" no_leftovers "$apps"

  fresh; old_app; release=$work/noexec; run
  check "#6 a bundle without the executable is refused" failed
  check "#6 the old app stays after a bundle without the executable" has_version "$apps/Ward.app" 0.0.9

  fresh; release=$work/otherid; run
  check "#6 a bundle with another id is refused" failed
  check "#6 nothing is installed from a bundle with another id" absent "$apps/Ward.app"

  fresh; mkdir -p "$apps/Ward.app/keep"; run
  check "#6 an unrelated Ward.app is not replaced" failed
  check "#6 the unrelated Ward.app keeps its files" [ -d "$apps/Ward.app/keep" ]

  refused_dest() {
    check "#6 destination '$1' is refused" failed
    check "#6 destination '$1' is refused before any download" no_downloads
  }
  # An installer that ignores an empty WARD_APP_DIR uses the real /Applications, so
  # SKIP_EMPTY_DEST=1 leaves that case out when testing an old installer.
  if [ -z "${SKIP_EMPTY_DEST:-}" ]; then fresh; apps=; run; refused_dest ""; fi
  for dest in / ../../../../../../../../../../.. Applications ./Applications; do
    fresh; apps=$dest; run; refused_dest "$dest"
  done
  fresh; apps=$home/../../../../../../../../../../..; run; refused_dest "\$HOME/../..(root)"
  check "#6 nothing was written to /Ward.app" absent /Ward.app

  fresh; apps="$home/My Apps"; run
  check "#6 a destination with spaces works" has_version "$home/My Apps/Ward.app" $version

  fresh; mkdir -p "$home/real"; ln -s "$home/real" "$home/link"; apps=$home/link/../real/Apps; run
  check "#6 the command link uses the resolved absolute path" [ "$(readlink "$home/.local/bin/ward")" = "$(cd "$home/real" && pwd -P)/Apps/Ward.app/Contents/MacOS/ward" ]

  # 10. Never as root.
  fresh; run STUB_UID=0
  check "#10 root is refused" failed
  check "#10 root is refused before any download" no_downloads
  check "#10 nothing is installed as root" absent "$apps/Ward.app"

  # Optional setup failures do not fail an installed bundle.
  fresh; run FAKE_FAIL=claude-hook
  check "a failed optional step still finishes the install" succeeded
  check "a failed optional step is reported" says "claude-hook install failed"
  check "the login question still runs after a failed optional step" grep -qx "login-item on" "$home/ward-calls.log"
  check "doctor still runs after a failed optional step" grep -qx doctor "$home/ward-calls.log"
  check "the end summary lists the failed step" sh -c 'tail -n 4 "$1" | grep -q "Not done: ward claude-hook install"' _ "$out"

  fresh; run FAKE_FAIL=login-item
  check "a failed login item still finishes the install" succeeded
  check "the end summary lists the failed login item" says "Not done: ward login-item on"
done

echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
