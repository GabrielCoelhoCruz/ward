#!/usr/bin/env bash
# usage: state.sh <sandbox> <label> [repo-dir]
# Read-only snapshot of a repo (default <sandbox>/repo) as the user's git sees it, saved to
# <sandbox>/states/<label>.txt and printed: HEAD and branch, `git status` (with ignored files),
# the index (`git ls-files -s`), the stash, `git log` of the branch, ward's shadow refs, and every
# file on disk outside .git with its sha256. Diff two labels to prove what changed:
#   diff "$SB/states/before.txt" "$SB/states/after.txt"
# The index, stash, log and status sections must not change from a checkpoint alone.
set -uo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"
label=${2:?usage: state.sh <sandbox> <label> [repo-dir]}
repo=${3:-$SB/repo}
g() { sb_exec "$SB" "$repo" -- git "$@" 2>&1; }
{
  echo "## head";            g rev-parse HEAD; g symbolic-ref -q HEAD
  echo "## status";          g status --porcelain=v1 --ignored --untracked-files=all
  echo "## index";           g ls-files -s
  echo "## stash";           g stash list
  echo "## log";             g log --oneline
  echo "## ward refs";       g for-each-ref --format='%(refname) %(contents:subject)' refs/ward/
  echo "## files";           (cd "$repo" && find . -path ./.git -prune -o -type f -print | LC_ALL=C sort | while read -r f; do printf '%s  %s\n' "$(shasum -a 256 "$f" | cut -c1-12)" "$f"; done)
} | tee "$SB/states/$label.txt"
