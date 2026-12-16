#!/usr/bin/env bash
# usage: audit-history.sh <sandbox> <unprompted|prompted> <command> [command...]
# Writes a generated Claude Code transcript into the sandbox HOME (never the real history):
# <sandbox>/home/.claude/projects/-work-app/<n>.jsonl, one Bash tool_use per command, timestamped
# one hour ago. `unprompted` marks each as run with no prompt (permissionDecision source
# "config"); `prompted` marks each as approved by hand (source "user"). Then run:
#   scripts/ward.sh "$SB" -C home audit --examples
set -euo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"
kind=${2:?usage: audit-history.sh <sandbox> <unprompted|prompted> <command>...}; shift 2
case $kind in unprompted) source=config ;; prompted) source=user ;; *) die "kind: unprompted or prompted" ;; esac
[[ $# -gt 0 ]] || die "give at least one command"

dir="$SB/home/.claude/projects/-work-app"
mkdir -p "$dir"
n=$(( $(ls "$dir" | wc -l) + 1 ))
at=$(date -u -v-1H +%Y-%m-%dT%H:%M:00.000Z 2>/dev/null || date -u -d '1 hour ago' +%Y-%m-%dT%H:%M:00.000Z)
file="$dir/s$n.jsonl"
i=0
for cmd in "$@"; do
  i=$((i + 1))
  jq -nc --arg s "s$n" --arg at "$at" --arg id "t$n-$i" --arg cmd "$cmd" \
    '{type:"assistant", sessionId:$s, cwd:"/work/app", timestamp:$at,
      message:{content:[{type:"tool_use", id:$id, name:"Bash", input:{command:$cmd}}]}}'
  jq -nc --arg s "s$n" --arg id "t$n-$i" --arg src "$source" \
    '{type:"user", sessionId:$s, permissionDecision:{decision:"accept", source:$src},
      message:{content:[{type:"tool_result", tool_use_id:$id, content:""}]}}'
done > "$file"
echo "wrote $i $kind command(s) to ${file#"$SB"/}"
