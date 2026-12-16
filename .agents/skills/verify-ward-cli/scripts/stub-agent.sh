#!/usr/bin/env bash
# Verification scaffolding: stands in for `claude` / `codex` at the process boundary when
# `ward-cli run` starts one inside a sandbox. It never contacts a model. It records what ward
# handed it (argv, WARD_* and CODEX_HOME, the --settings file or $CODEX_HOME/hooks.json and the
# links in $CODEX_HOME) under $WARD_VERIFY_SANDBOX/captures/<agent>-<n>/, then exits with
# $STUB_EXIT (default 0).
set -uo pipefail
agent=$(basename "$0")
sb=${WARD_VERIFY_SANDBOX:?stub-agent runs only inside a verify-ward-cli sandbox}
n=$(ls "$sb/captures" | grep -c "^$agent-" || true)
out="$sb/captures/$agent-$((n + 1))"
mkdir -p "$out"
printf '%s\n' "$@" > "$out/argv.txt"
env | grep -E '^(WARD_|CODEX_HOME=|TMPDIR=|HOME=)' | sort > "$out/env.txt"
if [[ $agent == claude ]]; then
  prev=""
  for a in "$@"; do
    [[ $prev == --settings ]] && cp "$a" "$out/settings.json" && echo "$a" > "$out/settings-path.txt"
    prev=$a
  done
else
  ls -la "$CODEX_HOME" > "$out/codex-home.ls.txt" 2>&1
  echo "$CODEX_HOME" > "$out/codex-home-path.txt"
  cp "$CODEX_HOME/hooks.json" "$out/hooks.json" 2>/dev/null
fi
echo "[stub $agent] captured to $out"
exit "${STUB_EXIT:-0}"
