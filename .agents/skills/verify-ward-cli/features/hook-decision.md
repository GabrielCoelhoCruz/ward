# PreToolUse hook decision

Before Claude Code or Codex runs a tool, its `PreToolUse` hook runs `ward-cli hook claude|codex
--pre-tool` with the call as JSON on stdin. ward answers on stdout: for Claude, allow, ask or
deny with a reason; for Codex, block or nothing. Safe in-repo work is allowed silently, a call
that may change files gets a shadow checkpoint first, and a Red Zone call (destructive commands,
secrets, protected files, force-push) that would run unseen (bypass, auto, dontAsk, a missing or
unknown mode, every Codex call) is denied because no HUD can answer. In `default` mode Claude's
own dialog asks.

## Sub-features

- `hook-safe-allow` read-only and known local commands (`git status`, `cargo test`) allow in every mode, no prompt.
- `hook-redzone-bypass` a Red Zone command in `bypassPermissions`, `auto` or `dontAsk` is denied with a reason.
- `hook-redzone-missing-mode` no `permission_mode` field counts as bypass: denied.
- `hook-redzone-default` the same command in `default` returns `ask` with the reason.
- `hook-secret` `cat .env` (Bash) and `Read .env` are Red Zone / deny-path: deny in bypass, ask in default.
- `hook-protected-write` a write to `.ward.toml`, `.claude/settings*.json`, `.envrc`, `.git/hooks/*`, `.githooks/`, `.husky/` is denied in bypass.
- `hook-force-push` `git push --force origin main` is denied in bypass.
- `hook-headless` `CLAUDE_CODE_ENTRYPOINT=sdk-cli` (claude -p) never waits; Red Zone stays ask/deny by mode.
- `hook-codex` Codex Red Zone prints `{"decision":"block"}`; safe work prints nothing.
- `hook-checkpoint` an allowed call that may write (Edit, unknown shell) takes a checkpoint when the tree changed since the last one; read-only and denied calls take none.
- `hook-garbage` input that is not a tool call prints nothing and exits 0 (the tool decides).
- `hook-global-waiver` an exact rule in the global policy allows that one Red Zone command.

## How to get to it (user POV)

- Claude Code with `ward claude-hook install` or under `ward run claude`: every tool call.
- Codex CLI with `ward codex-hook install` or under `ward run codex`: every `Bash`/`apply_patch` call.
- Directly: `echo '<hook json>' | ward-cli hook claude --pre-tool` (what the hook runs).

## Driving it with ward.sh / hook.sh

Preconditions:

- Baseline sandbox, `doctor.sh` ok. Take `$S/state.sh "$SB" before` first.

- **Safe allow.** `$S/hook.sh "$SB" claude bypassPermissions Bash '{"command":"cargo test"}'` and `… claude default Bash '{"command":"git status"}'`. `DECISION allow`, reason `local command`.
- **Red Zone in bypass.** `$S/hook.sh "$SB" claude bypassPermissions Bash '{"command":"rm -rf target"}'`. `DECISION deny`, reason starts `ward blocked (rm -r: deletes a folder and everything in it)`, checkpoints unchanged.
- **Missing mode.** `$S/hook.sh "$SB" claude - Bash '{"command":"rm -rf target"}'`. `DECISION deny`, same reason.
- **Auto mode.** `$S/hook.sh "$SB" claude auto Bash '{"command":"git reset --hard"}'`. `DECISION deny` (`git reset --hard: throws away uncommitted changes`).
- **Default mode asks.** `$S/hook.sh "$SB" claude default Bash '{"command":"rm -rf target"}'`. `DECISION ask` with the reason; a checkpoint is taken (`0 -> 1`) since the call may run once the user says yes.
- **Secrets.** `… claude bypassPermissions Bash '{"command":"cat .env"}'` gives `deny` (`env file: touches .env`); `… claude default Bash '{"command":"cat .env"}'` gives `ask`; `… claude bypassPermissions Read '{"file_path":".env"}'` gives `deny` (`.env matches the deny rule`).
- **Protected file.** `… claude bypassPermissions Write '{"file_path":".ward.toml","content":"allow_commands=[\"rm *\"]"}'`. `DECISION deny` (`ward policy write: .ward.toml`); `.ward.toml` does not exist afterwards.
- **Force push.** `… claude bypassPermissions Bash '{"command":"git push --force origin main"}'`. `DECISION deny` (`git push --force: rewrites history on the remote`).
- **Headless.** `… claude default Bash '{"command":"rm -rf target"}' CLAUDE_CODE_ENTRYPOINT=sdk-cli`. `DECISION ask`, returns at once.
- **Codex.** `$S/hook.sh "$SB" codex - Bash '{"command":["bash","-lc","rm -rf src"]}'` gives `DECISION block`; `… codex - Bash '{"command":["bash","-lc","cargo test"]}'` gives `DECISION silent`.
- **Checkpoint.** Change a file (`printf x >> "$SB/repo/src/a.rs"`), then `… claude bypassPermissions Edit '{"file_path":"src/a.rs","old_string":"a","new_string":"b"}'`. `DECISION allow`, checkpoints `N -> N+1`. `git status`, index and stash in `state.sh` are unchanged apart from `## ward refs`.
- **Garbage.** `printf 'not json' > "$SB/hooks/garbage.txt"; $S/ward.sh "$SB" -i "$SB/hooks/garbage.txt" hook claude --pre-tool`. Empty stdout and stderr, exit 0.
- **Global waiver.** `mkdir -p "$SB/xdg-config/ward"; printf 'allow_commands = ["rm -rf target"]\n' > "$SB/xdg-config/ward/policy.toml"`, then the bypass `rm -rf target` call: `DECISION allow`. Remove the file afterwards.
- **Proof.** `$S/state.sh "$SB" after; diff "$SB/states/before.txt" "$SB/states/after.txt"` shows only `refs/ward/checkpoints/*` lines added. `EV=$($S/evidence.sh "$SB" hook-decision)`.

## Gotchas

- Run from an agent shell without `hook.sh` and `CLAUDE_CODE_ENTRYPOINT=t3-code` leaks in: that changes answers (a non-terminal session is never held). `hook.sh` clears it.
- A checkpoint is skipped when the tree matches the latest checkpoint, so `checkpoints 1 -> 1` after an allowed Edit on an unchanged tree is correct. Change a file first to see one taken.
- `ask` and `deny` on a Red Zone call in `default` mode take the checkpoint before the user answers; a denied (policy `Deny` or bypass block) call takes none.
- Codex's silence means "go ahead", and Codex has no `ask`: assert `silent`, not `allow`.
- The deny reason names `~/.config/ward/policy.toml` even with `XDG_CONFIG_HOME` set (known finding); the rule only works in `$XDG_CONFIG_HOME/ward/policy.toml`, which in the sandbox is `$SB/xdg-config/ward/policy.toml`.
- A broken global policy denies every call in bypass, even `git status`, and asks for every call in default. Remove a broken file before other cases.
- `hook.sh` numbers inputs by counting files in `hooks/`; any extra file you put there shifts the numbers.
