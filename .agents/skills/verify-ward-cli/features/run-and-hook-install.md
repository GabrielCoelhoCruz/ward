# ward run and hook install

`ward run claude|codex [--strict] [args…]` starts one agent session guarded by both ward hooks
with no edit to the user's settings: Claude gets a temp `--settings` file layered over its own,
Codex gets a temp `CODEX_HOME` that links every entry of the real one except `hooks.json`. The
temp folder is removed when the agent exits, and ward exits with the agent's code. To guard
every session instead, `ward claude-hook install` / `ward codex-hook install` (app binary only)
add the hooks to `settings.json` / `hooks.json`.

## Sub-features

- `run-claude` `run claude <args>` starts `claude --settings <tmp>/claude-settings.json <args>` with `PreToolUse` (`… hook claude --pre-tool`) and `PermissionRequest` (`… hook claude`) hooks, `WARD_EPHEMERAL=1`, `WARD_POLICY_MODE=guard`.
- `run-codex` `run codex <args>` sets `CODEX_HOME=<tmp>/codex-home` holding a fresh `hooks.json` (matcher `^(Bash|apply_patch)$`) and links to the real CODEX_HOME's other entries.
- `run-strict` `--strict` sets `WARD_POLICY_MODE=strict`.
- `run-cleanup` after the agent exits, no `ward-run-*` folder remains in TMPDIR and the real `~/.claude` / `$CODEX_HOME` are untouched.
- `run-exit` ward exits with the agent's exit code; a missing agent says `` `claude` is not on PATH ``.
- `run-usage` `run` with no agent exits 2 with `usage: ward run`.
- `run-user-settings` a user `--settings <file|json>` is merged (their hooks first) into the one file ward passes.
- `install-claude` `ward claude-hook install --config DIR` adds both hooks to `DIR/settings.json`; `uninstall` removes them.
- `install-codex` `ward codex-hook install --config DIR` writes both hooks to `DIR/hooks.json`; `uninstall` removes them.

## How to get to it (user POV)

- `ward run claude`, `ward run codex`, `ward-cli run …` in a terminal (the README's first-run path).
- `ward claude-hook install`, `ward codex-hook install` (and the app's onboarding), always with `--config` here.

## Driving it with ward.sh / hook.sh

Preconditions:

- Baseline sandbox; `doctor.sh` confirms `claude` and `codex` resolve to the sandbox stubs. The stubs never contact a model; they record argv, env, the settings file or `hooks.json`, and the CODEX_HOME listing into `$SB/captures/<agent>-<n>/`.

- **Claude run.** `$S/ward.sh "$SB" run claude -p hi`. Exit 0, stdout `[stub claude] captured to …/captures/claude-1`. `captures/claude-1/argv.txt` is `--settings`, `<path>`, `-p`, `hi`; `settings.json` has `hooks.PreToolUse[0].hooks[0].command` ending `ward-cli hook claude --pre-tool` and `hooks.PermissionRequest[0].hooks[0].command` ending `ward-cli hook claude`; `env.txt` has `WARD_EPHEMERAL=1`, `WARD_POLICY_MODE=guard`.
- **Codex strict run.** `$S/ward.sh "$SB" run --strict codex exec hi`. `captures/codex-1/env.txt` has `WARD_POLICY_MODE=strict` and `CODEX_HOME=$SB/tmp/ward-run-…/codex-home`; `hooks.json` has `PreToolUse` with `… hook codex --pre-tool` and matcher `^(Bash|apply_patch)$`.
- **Links.** `printf 'model = "x"\n' > "$SB/home/.codex/config.toml"; printf '{}' > "$SB/home/.codex/hooks.json"`, rerun the Codex run: `codex-home.ls.txt` shows `config.toml -> $SB/home/.codex/config.toml` and a regular `hooks.json` (ward's), and `$SB/home/.codex/hooks.json` still reads `{}`.
- **Cleanup and no edits.** `ls -A "$SB/tmp"` is empty; `ls -A "$SB/home"` shows no `.claude/settings.json`.
- **Exit code.** `$S/ward.sh "$SB" STUB_EXIT=7 -- run claude` exits 7.
- **Usage.** `$S/ward.sh "$SB" run` exits 2 with `usage: ward run`.
- **Hook install (app binary).** `cargo build -p ward-app`, then `$S/ward.sh "$SB" --app claude-hook install --config "$SB/home/.claude"`; `jq .hooks "$SB/home/.claude/settings.json"` shows `PreToolUse` and `PermissionRequest` commands ending `ward hook claude --pre-tool` / `ward hook claude`. `… --app claude-hook uninstall --config "$SB/home/.claude"` removes them. Same with `codex-hook … --config "$SB/home/.codex"` and `hooks.json`.
- **Proof.** `EV=$($S/evidence.sh "$SB" run)`; `captures/` holds what each agent received.

## Gotchas

- `ward run` without the sandbox PATH would start the real `claude`/`codex` and spend tokens. Only run it through `ward.sh` after `doctor.sh` shows the stubs.
- `ward run` inherits the sandbox TMPDIR; a `ward-run-*` folder left in `$SB/tmp` after the agent exits is a bug (or a still-running agent).
- Never run `claude-hook install` or `codex-hook install` without `--config <sandbox dir>`: the defaults are the real `~/.claude` and `~/.codex`.
- The app binary's `run` also passes the rail socket when a Ward app is running; `ward-cli run` never does. Drive `ward-cli` for this map.
- `--strict` must come before the agent name: `run --strict codex`, not `run codex --strict` (that passes `--strict` to Codex).
