#!/usr/bin/env bash
# usage: evidence.sh <sandbox> <feature>
# Copies the run's proof out of the sandbox into the skill's evidence folder, which cleanup never
# touches: .agents/skills/verify-ward-cli/evidence/<UTC date>-<feature>/ (a -2, -3 suffix when it
# exists). Copies transcript.txt, hooks/ (every hook input sent), states/ (git and disk
# snapshots), captures/ (what a stub agent received from `ward run`), the sandbox's env and
# policy files, and a listing of the sandbox. In the copies the sandbox path reads $SB and the
# ward checkout reads <ward>, so evidence carries no machine-specific path. Prints the folder.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"
feature=${2:?usage: evidence.sh <sandbox> <feature>}
[[ $feature =~ ^[A-Za-z0-9._-]+$ ]] || die "feature: letters, digits, . _ - only"

base="$SKILL_DIR/evidence/$(date -u +%F)-$feature"
dest=$base n=1
while [[ -e $dest ]]; do n=$((n + 1)); dest="$base-$n"; done
mkdir -p "$dest"

for item in transcript.txt hooks states captures env; do
  [[ -e $SB/$item ]] && cp -R "$SB/$item" "$dest/"
done
[[ -f $SB/xdg-config/ward/policy.toml ]] && cp "$SB/xdg-config/ward/policy.toml" "$dest/global-policy.toml"
[[ -f $SB/repo/.ward.toml ]] && cp "$SB/repo/.ward.toml" "$dest/repo-ward.toml"
(cd "$SB" && find . -path ./repo/.git -prune -o -print | LC_ALL=C sort) > "$dest/sandbox-listing.txt"
{
  echo "feature: $feature"
  echo "captured: $(date -u +%FT%TZ)"
  echo "ward commit: $(git -C "$WARD_REPO" rev-parse --short HEAD) ($(git -C "$WARD_REPO" rev-parse --abbrev-ref HEAD))"
  echo "binary: $("$WARD_BIN" --version)"
  echo "sandbox: \$SB (a \$TMPDIR/ward-verify-* folder, removed by cleanup.sh)"
} > "$dest/meta.txt"

# Rewrite machine paths in text files (BSD and GNU sed both take -i.bak).
grep -rlF -e "$SB" -e "$WARD_REPO" "$dest" 2>/dev/null | while read -r f; do
  sed -i.bak -e "s|$SB|\$SB|g" -e "s|$WARD_REPO|<ward>|g" "$f" && rm -f "$f.bak"
done
echo "$dest"
