# Shared by the verify-ward-cli helpers. Sourced, never run.
# Every ward-cli run goes through `sb_exec`, which starts from an empty environment (`env -i`) so
# nothing from the calling agent (CLAUDE_CODE_ENTRYPOINT, CLAUDE_CONFIG_DIR, WARD_EPHEMERAL, CI,
# GIT_DIR, the real HOME) reaches ward-cli.

SKILL_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
WARD_REPO=$(git -C "$SKILL_DIR" rev-parse --show-toplevel)
WARD_TARGET=${CARGO_TARGET_DIR:-$WARD_REPO/target}
WARD_BIN="$WARD_TARGET/debug/ward-cli"
SB_MARKER=.ward-verify-sandbox

die() { echo "$*" >&2; exit 2; }

# sb_check <sandbox>: refuse anything that is not a sandbox sandbox.sh made.
sb_check() {
  [[ -n "${1:-}" && -f "$1/$SB_MARKER" && -f "$1/env" ]] || die "not a verify-ward-cli sandbox: ${1:-<none>} (make one with scripts/sandbox.sh)"
}

# sb_exec <sandbox> <cwd> [VAR=value ...] -- <program> [args...]
sb_exec() {
  local sb=$1 cwd=$2; shift 2
  local -a extra=()
  while [[ $# -gt 0 && $1 != -- ]]; do extra+=("$1"); shift; done
  [[ ${1:-} == -- ]] && shift
  local -a base=()
  while IFS= read -r line; do [[ -n $line ]] && base+=("$line"); done < "$sb/env"
  (cd "$cwd" && env -i "${base[@]}" ${extra[@]+"${extra[@]}"} "$@")
}
