#!/usr/bin/env bash
# usage: ward.sh <sandbox> [--app] [-C dir] [-i stdin-file] [VAR=value ...] [--] <ward-cli args...>
# Runs the sandbox's ward-cli with only the sandbox environment (plus any VAR=value given), in
# <sandbox>/repo unless -C names another folder (relative paths are under the sandbox). Prints a
# transcript block (command, stdout, stderr, exit) and appends it to <sandbox>/transcript.txt.
# The raw streams are also in <sandbox>/last.{stdout,stderr,exit}. Exits with ward-cli's code.
#   scripts/ward.sh "$SB" policy test git status
#   scripts/ward.sh "$SB" -C repo/src WARD_POLICY_MODE=strict -- policy show
# --app runs the GUI app binary target/debug/ward instead (build it first with
# `cargo build -p ward-app`), for the commands only it has: claude-hook, codex-hook, doctor.
set -uo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"; shift

cwd="$SB/repo" stdin=/dev/null bin=$WARD_BIN name=ward-cli
declare -a extra=()
while [[ $# -gt 0 ]]; do
  case $1 in
    --app) bin="$WARD_TARGET/debug/ward" name=ward; [[ -x $bin ]] || die "no $bin: run cargo build -p ward-app"; shift ;;
    -C) [[ $2 == /* ]] && cwd=$2 || cwd="$SB/$2"; shift 2 ;;
    -i) stdin=$2; shift 2 ;;
    --) shift; break ;;
    [A-Z_]*=*) extra+=("$1"); shift ;;
    *) break ;;
  esac
done
[[ $# -gt 0 ]] || die "usage: ward.sh <sandbox> [-C dir] [-i stdin-file] [VAR=value ...] [--] <ward-cli args...>"

sb_exec "$SB" "$cwd" ${extra[@]+"${extra[@]}"} -- "$bin" "$@" < "$stdin" > "$SB/last.stdout" 2> "$SB/last.stderr"
code=$?
echo "$code" > "$SB/last.exit"

{
  printf '$ %s' "${extra[*]:+${extra[*]} }$name"
  printf ' %q' "$@"
  printf '   # cwd: %s' "${cwd#"$SB"/}"
  [[ $stdin != /dev/null ]] && printf ', stdin: %s' "${stdin#"$SB"/}"
  printf '\n--- stdout\n'; cat "$SB/last.stdout"
  printf -- '--- stderr\n'; cat "$SB/last.stderr"
  printf -- '--- exit %s\n\n' "$code"
} | tee -a "$SB/transcript.txt"
exit "$code"
