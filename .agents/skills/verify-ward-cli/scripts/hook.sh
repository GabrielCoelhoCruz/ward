#!/usr/bin/env bash
# usage: hook.sh <sandbox> <claude|codex> <mode|-> <tool> <tool_input-json> [VAR=value ...]
# Pipes a PreToolUse input shaped like the agent's own (Claude Code: session_id, transcript_path,
# cwd, permission_mode, hook_event_name, tool_name, tool_input, tool_use_id; Codex adds turn_id
# and model) into `ward-cli hook <agent> --pre-tool`, the command the agent's hook runs, with cwd
# <sandbox>/repo. `-` as the mode leaves permission_mode out (ward reads that as bypass).
# VAR=value pairs reach ward-cli (e.g. CLAUDE_CODE_ENTRYPOINT=sdk-cli, WARD_POLICY_MODE=strict).
# Saves the input under <sandbox>/hooks/, prints the transcript block, then one summary line:
#   DECISION <allow|deny|ask|block|silent> | checkpoints <before> -> <after> | reason: ...
#   scripts/hook.sh "$SB" claude bypassPermissions Bash '{"command":"rm -rf target"}'
#   scripts/hook.sh "$SB" codex - Bash '{"command":["bash","-lc","rm -rf src"]}'
set -uo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"
[[ $# -ge 5 ]] || die "usage: hook.sh <sandbox> <claude|codex> <mode|-> <tool> <tool_input-json> [VAR=value ...]"
agent=$2 mode=$3 tool=$4 input=$5; shift 5
[[ $agent == claude || $agent == codex ]] || die "agent: claude or codex"
echo "$input" | jq -e . > /dev/null || die "tool_input is not JSON: $input"

n=$(( $(ls "$SB/hooks" | wc -l) + 1 ))
file="$SB/hooks/$(printf %03d "$n")-$agent.json"
jq -nc --arg agent "$agent" --arg mode "$mode" --arg tool "$tool" --argjson input "$input" \
  --arg cwd "$SB/repo" --arg sid "verify-$n" --arg tp "$SB/home/.claude/projects/verify/verify-$n.jsonl" '
  {session_id: $sid, transcript_path: $tp, cwd: $cwd, hook_event_name: "PreToolUse",
   tool_name: $tool, tool_input: $input, tool_use_id: ("toolu_verify_" + $sid)}
  + (if $mode == "-" then {} else {permission_mode: $mode} end)
  + (if $agent == "codex" then {turn_id: "t1", transcript_path: null, model: "gpt-6.2-sol", tool_use_id: ("call_" + $sid)} else {} end)
' > "$file"

refs() { sb_exec "$SB" "$SB/repo" -- git for-each-ref refs/ward/checkpoints/ | wc -l | tr -d ' '; }
before=$(refs)
"$SKILL_DIR/scripts/ward.sh" "$SB" -i "$file" "$@" -- hook "$agent" --pre-tool
code=$?
after=$(refs)

out=$(cat "$SB/last.stdout")
if [[ -z $out ]]; then
  decision=silent reason="(no output: the agent's own rules decide)"
elif [[ $agent == claude ]]; then
  decision=$(echo "$out" | jq -r '.hookSpecificOutput.permissionDecision // "unparsed"')
  reason=$(echo "$out" | jq -r '.hookSpecificOutput.permissionDecisionReason // ""')
else
  decision=$(echo "$out" | jq -r '.decision // "unparsed"')
  reason=$(echo "$out" | jq -r '.reason // ""')
fi
line="DECISION $decision | exit $code | checkpoints $before -> $after | reason: $reason"
echo "$line" | tee -a "$SB/transcript.txt"
echo >> "$SB/transcript.txt"
exit "$code"
