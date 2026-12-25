#!/usr/bin/env bash
# Shows the check can fail: applies each scratch break in this folder to the real code, runs
# scripts/verify-formal, and reverts it. Each must fail on its own property (p3-….patch on P3).
# With no arguments it runs every break, then the clean code, which must pass. The reports go to
# verify/evidence/<break>.log and after.log, which git ignores. Needs a clean work tree for the files
# the patches touch.
# Usage: verify/evidence/breaks/run-breaks.sh [patch ...]
set -uo pipefail
cd "$(dirname "$0")/../../.."
patches=("$@")
[ ${#patches[@]} -eq 0 ] && patches=(verify/evidence/breaks/*.patch)
# A run takes minutes, so a patch that no longer fits is named before the first one starts.
stale=0
for p in "${patches[@]}"; do
  git apply --check "$p" || { echo "$(basename "$p"): no longer applies; update it"; stale=1; }
done
[ "$stale" -eq 0 ] || exit 1
applied=""
trap '[ -z "$applied" ] || git apply -R "$applied"' EXIT
missed=0
for p in "${patches[@]}"; do
  name=$(basename "$p" .patch)
  property=P${name:1:1}
  git apply "$p" && applied=$p
  scripts/verify-formal --log "verify/evidence/$name.log" > /dev/null
  git apply -R "$p" && applied=""
  if grep -q "^FAIL $property " "verify/evidence/$name.log"; then
    echo "$name: caught by $property"
  else
    echo "$name: NOT caught by $property; see verify/evidence/$name.log"
    missed=1
  fi
done
if [ $# -eq 0 ]; then
  scripts/verify-formal --log verify/evidence/after.log > /dev/null && echo "clean code: passes" || { echo "clean code: FAILS; see verify/evidence/after.log"; missed=1; }
fi
exit "$missed"
