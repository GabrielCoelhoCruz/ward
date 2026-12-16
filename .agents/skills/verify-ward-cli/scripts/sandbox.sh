#!/usr/bin/env bash
# usage: sandbox.sh [name]
# Builds ward-cli (debug) once, then makes a fresh sandbox under $TMPDIR:
#   home/ (HOME, with home/.codex as CODEX_HOME), xdg-config/ (XDG_CONFIG_HOME, so the global
#   policy is xdg-config/ward/policy.toml), xdg-data/, tmp/ (TMPDIR, where `ward run` puts its
#   scratch folder), bin/ (stub `claude` and `codex`, first on PATH), repo/ (a git repo on `main`
#   with one commit holding src/a.rs), env (the only environment ward-cli sees).
# Prints the sandbox path as the last line of stdout: SB=$(scripts/sandbox.sh hook | tail -1)
set -euo pipefail
source "$(dirname "$0")/lib.sh"

name=${1:-run}
[[ $name =~ ^[A-Za-z0-9._-]+$ ]] || die "name: letters, digits, . _ - only"

(cd "$WARD_REPO" && cargo build -q -p ward-cli) >&2
[[ -x $WARD_BIN ]] || die "build finished but $WARD_BIN is missing"

base=${TMPDIR:-/tmp}
SB=$(mktemp -d "${base%/}/ward-verify-$name.XXXXXX")
SB=$(cd "$SB" && pwd -P)
echo "verify-ward-cli sandbox, made $(date -u +%FT%TZ); safe to delete" > "$SB/$SB_MARKER"
mkdir -p "$SB"/{home/.codex,xdg-config,xdg-data,tmp,bin,repo,states,hooks,captures}

git_dir=$(dirname "$(command -v git)")
cat > "$SB/env" <<EOF
HOME=$SB/home
XDG_CONFIG_HOME=$SB/xdg-config
XDG_DATA_HOME=$SB/xdg-data
CODEX_HOME=$SB/home/.codex
TMPDIR=$SB/tmp
PATH=$SB/bin:$git_dir:/usr/bin:/bin:/usr/sbin:/sbin
LANG=en_US.UTF-8
TERM=dumb
GIT_CONFIG_NOSYSTEM=1
WARD_VERIFY_SANDBOX=$SB
EOF

# Stand-ins for the agent CLIs `ward run` starts (the real ones are never on the sandbox PATH).
for agent in claude codex; do
  cp "$SKILL_DIR/scripts/stub-agent.sh" "$SB/bin/$agent"
  chmod +x "$SB/bin/$agent"
done

# The repo, with git's identity local to it (HOME has no .gitconfig).
sb_exec "$SB" "$SB/repo" -- git init -q
sb_exec "$SB" "$SB/repo" -- git symbolic-ref HEAD refs/heads/main
for kv in user.name=Verify user.email=verify@example.com commit.gpgsign=false core.autocrlf=false; do
  sb_exec "$SB" "$SB/repo" -- git config "${kv%%=*}" "${kv#*=}"
done
mkdir -p "$SB/repo/src"
printf 'fn a() {}\n' > "$SB/repo/src/a.rs"
sb_exec "$SB" "$SB/repo" -- git add .
sb_exec "$SB" "$SB/repo" -- git commit -q -m init

echo "ward-cli: $WARD_BIN ($("$WARD_BIN" --version))" >&2
echo "$SB"
