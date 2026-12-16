#!/usr/bin/env bash
# usage: cleanup.sh <sandbox>
# Removes one sandbox that sandbox.sh made (it refuses any folder without the sandbox marker).
# Never touches the evidence folder, the ward checkout, target/, or anything outside the sandbox.
# ward-cli runs are short-lived; nothing is left running unless a drive backgrounded a
# `ward-cli run`, which the drive must wait for itself (never kill by process name).
set -euo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"
case $SB in "$WARD_REPO"* | "$SKILL_DIR"* | "$HOME" | / ) die "refusing to remove $SB" ;; esac
rm -rf "$SB"
echo "removed $SB"
ls -d "$SKILL_DIR"/evidence/*/ 2>/dev/null | sed 's|^|evidence kept: |' || true
