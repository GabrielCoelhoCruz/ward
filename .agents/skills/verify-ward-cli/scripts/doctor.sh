#!/usr/bin/env bash
# usage: doctor.sh <sandbox>
# Read-only: is this sandbox worth driving? Prints one line per check and exits 1 if any fails.
set -uo pipefail
source "$(dirname "$0")/lib.sh"
SB=${1:-}; sb_check "$SB"
fails=0
ok()  { echo "ok    $*"; }
bad() { echo "FAIL  $*"; fails=$((fails + 1)); }

# The binary: there, the workspace's version, and newer than the sources it builds from.
want=$(sed -n 's/^version = "\(.*\)"/\1/p' "$WARD_REPO/Cargo.toml" | head -1)
if [[ -x $WARD_BIN ]]; then
  got=$("$WARD_BIN" --version 2>&1)
  [[ $got == "ward-cli $want" ]] && ok "binary $WARD_BIN says '$got'" || bad "binary says '$got', workspace is $want"
  newer=$(find "$WARD_REPO/crates/ward-cli" "$WARD_REPO/crates/ward-core" -name '*.rs' -newer "$WARD_BIN" | head -3)
  [[ -z $newer ]] && ok "binary is newer than every ward-cli/ward-core source" || bad "binary is stale (rerun sandbox.sh or cargo build -p ward-cli): $newer"
else
  bad "no binary at $WARD_BIN (run scripts/sandbox.sh)"
fi

# The environment ward-cli will see: only sandbox paths, nothing from the calling agent.
seen=$(sb_exec "$SB" "$SB" -- /usr/bin/env)
for key in HOME XDG_CONFIG_HOME XDG_DATA_HOME CODEX_HOME TMPDIR; do
  val=$(echo "$seen" | sed -n "s/^$key=//p")
  [[ $val == "$SB"/* ]] && ok "$key=$val" || bad "$key is '$val', not inside the sandbox"
done
leak=$(echo "$seen" | grep -E '^(CLAUDE|WARD_EPHEMERAL|WARD_POLICY_MODE|WARD_SOCKET|CI=|GIT_DIR|GIT_WORK_TREE|GIT_INDEX_FILE)')
[[ -z $leak ]] && ok "no CLAUDE_*, WARD_EPHEMERAL, WARD_POLICY_MODE, CI or GIT_* override reaches ward-cli" || bad "leaked into ward-cli's env: $leak"
for agent in claude codex; do
  found=$(sb_exec "$SB" "$SB" -- /bin/sh -c "command -v $agent")
  [[ $found == "$SB/bin/$agent" ]] && ok "$agent on the sandbox PATH is the stub" || bad "$agent resolves to '$found', not the stub"
done

# The repo: its own top level (not nested in the ward checkout), with a commit.
top=$(sb_exec "$SB" "$SB/repo" -- git rev-parse --show-toplevel 2>&1)
[[ $top == "$SB/repo" ]] && ok "repo top level is $top" || bad "repo top level is '$top'"
head=$(sb_exec "$SB" "$SB/repo" -- git rev-parse --verify -q HEAD) && ok "repo HEAD $head" || bad "repo has no commit"

# The global policy ward-cli will load.
policy="$SB/xdg-config/ward/policy.toml"
[[ -f $policy ]] && ok "global policy: $policy (present)" || ok "global policy: $policy (absent: defaults)"
leftover=$(ls -d "$SB"/tmp/ward-run-* 2>/dev/null)
[[ -z $leftover ]] && ok "no ward run scratch folder left in tmp/" || echo "note  ward run scratch still present (a run is live or did not clean up): $leftover"

[[ $fails -eq 0 ]] && echo "doctor: sandbox $SB is ready" || echo "doctor: $fails check(s) failed"
[[ $fails -eq 0 ]]
