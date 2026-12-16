#!/usr/bin/env bash
# Shows the check can fail: applies each scratch break in this folder to the real code, runs
# scripts/verify-formal into verify/evidence/<break>.log, and reverts it. Then runs the clean
# code into verify/evidence/after.log. Needs a clean work tree for the files the patches touch.
# Usage: verify/evidence/breaks/run-breaks.sh [patch ...]
set -uo pipefail
cd "$(dirname "$0")/../../.."
patches=("$@")
[ ${#patches[@]} -eq 0 ] && patches=(verify/evidence/breaks/*.patch)
for p in "${patches[@]}"; do
  name=$(basename "$p" .patch)
  git apply "$p" || { echo "$name: patch no longer applies; update it"; exit 1; }
  echo "== $name"
  start=$(date +%s)
  scripts/verify-formal --log "verify/evidence/$name.log" > /dev/null
  echo "$name: exit $? in $(( $(date +%s) - start )) s"
  git apply -R "$p"
done
echo "== after (clean code)"
start=$(date +%s)
scripts/verify-formal --log verify/evidence/after.log > /dev/null
echo "after: exit $? in $(( $(date +%s) - start )) s"
