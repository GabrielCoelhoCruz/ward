# Policy

A user shapes what the hook allows with two files: their own `~/.config/ward/policy.toml`
(`$XDG_CONFIG_HOME/ward/policy.toml` when set) and the repo's `.ward.toml`. `ward init` writes a
starter `.ward.toml`, `ward policy show` prints the merged policy with warnings, `policy test
<cmd>` says what the hook would do, and `policy allow <pattern>` adds a repo rule. A repo rule
never allows a Red Zone command, an all-wildcard rule, or an interpreter wildcard (`bash *`);
only an exact rule in the user's own file can waive Red Zone. A broken global file is fatal for
`show`/`test` and makes the hook ask or deny everything.

## Sub-features

- `policy-init` `init` writes `.ward.toml` at the repo root from any subfolder; a second `init` exits 1 and keeps the file; `--force` overwrites.
- `policy-show` `show` prints mode, checkpoint, repo_root, protected_branches, allow/deny lists and `warning:` lines.
- `policy-test` `test` prints `ALLOW: …` (exit 0), `ESCALATE (<level> · <category>): …` (exit 0) with a rule suggestion only when one would work, or `DENY (…)` (exit 1).
- `policy-allow` `allow '<pattern>'` writes the rule and the next `test` allows it.
- `policy-allow-refuse` `allow` refuses Red Zone (`git reset --hard`), secrets (`cat .env`), all-wildcards (`* *`) and interpreter wildcards (`python3 *`) with exit 1, and writes nothing.
- `policy-repo-wildcard` a repo file holding `bash *` shows a warning and the rule is not in effect.
- `policy-broken-global` a global file with a syntax error: `show` and `test` exit 1 naming file and line; the hook denies in bypass and asks in default.
- `policy-global-waiver` an exact global rule turns a Red Zone `test` into ALLOW.
- `policy-strict` `WARD_POLICY_MODE=strict` (what `ward run --strict` sets) ignores repo allow rules.

## How to get to it (user POV)

- `ward init [--force]`, `ward policy show | test <cmd> | allow <pattern>` (app binary), or the same under `ward-cli`.
- Editing `~/.config/ward/policy.toml` or `<repo>/.ward.toml` by hand.
- The suggestion line `allow rule suggestion: ward policy allow '<rule>'` printed by `policy test`.

## Driving it with ward.sh / hook.sh

Preconditions:

- Baseline sandbox: no `.ward.toml`, no global policy, `doctor.sh` ok.

- **Init from a subfolder.** `$S/ward.sh "$SB" -C repo/src init`. Exit 0, `Wrote $SB/repo/.ward.toml`; the file contains `mode = "guard"`.
- **Init twice.** `$S/ward.sh "$SB" init`. Exit 1, stderr `… already exists (use --force to overwrite)`. `$S/ward.sh "$SB" init --force` exits 0.
- **Show.** `$S/ward.sh "$SB" policy show`. Exit 0; lines `mode: Guard`, `checkpoint: true`, `repo_root: $SB/repo`, `protected_branches: ["main", "master"]`, `deny_paths: [".env", ".env.*", ".git/hooks/*", "~/.ssh/*", "~/.aws/*"]`.
- **Test.** `$S/ward.sh "$SB" policy test git status` prints `ALLOW: local command`. `… policy test docker compose up` prints `ESCALATE (Caution · Unclassified)` and `allow rule suggestion: ward policy allow 'docker compose *'`. `… policy test git reset --hard` prints `ESCALATE (RedZone · …)` and `To allow exactly this command, add it to allow_commands in $SB/xdg-config/ward/policy.toml.`
- **Allow.** `$S/ward.sh "$SB" policy allow 'docker compose *'` prints ``Added `docker compose *` to $SB/repo/.ward.toml``; `… policy test docker compose up` now prints `ALLOW`.
- **Refusals write nothing.** `cp "$SB/repo/.ward.toml" "$SB/states/ward.toml.before"`, then `… policy allow 'git reset --hard'` (exit 1, `is Red Zone … a rule in .ward.toml never allows it`), `… policy allow '* *'` (exit 1, `is only wildcards`), `… policy allow 'python3 *'` (exit 1, `lets python3 run any code`), `… policy allow 'cat .env'` (exit 1, `No policy rule can allow it`). `cmp "$SB/repo/.ward.toml" "$SB/states/ward.toml.before"` succeeds.
- **Repo wildcard.** `printf 'allow_commands = ["bash *", "npm run *"]\n' > "$SB/repo/.ward.toml"`; `… policy show` prints a `warning: $SB/repo/.ward.toml: allow rule \`bash *\` lets \`bash\` run any code, so it is ignored…` line and `repo_allow_commands: ["npm run *"]`; `… policy test bash evil.sh` prints `ESCALATE`; `… policy test npm run lint` prints `ALLOW`.
- **Broken global.** `mkdir -p "$SB/xdg-config/ward"; printf 'allow_commands = ["cargo run *"\n' > "$SB/xdg-config/ward/policy.toml"`. `… policy show` and `… policy test git status` exit 1 with stderr `ward policy: your policy file $SB/xdg-config/ward/policy.toml is invalid: line 1: … Fix it, or move it away…`, and stdout empty. `$S/hook.sh "$SB" claude bypassPermissions Bash '{"command":"cargo test"}'` gives `deny`; with `default` it gives `ask`; Codex gives `block`.
- **Global waiver.** `printf 'allow_commands = ["git reset --hard"]\n' > "$SB/xdg-config/ward/policy.toml"`; `… policy test git reset --hard` prints `ALLOW`; the bypass hook call allows.
- **Strict.** With a repo rule `docker compose *` and a valid global file: `$S/ward.sh "$SB" WARD_POLICY_MODE=strict -- policy test docker compose up` prints `ESCALATE` with no `ward policy allow` suggestion.
- **Proof.** `EV=$($S/evidence.sh "$SB" policy)`; it carries `repo-ward.toml` and `global-policy.toml` as they ended.

## Gotchas

- `ward.sh` treats a leading `WORD=value` as an env var; put `--` before the ward-cli args after any env vars.
- The hint paths in `policy test`/`policy allow` follow `XDG_CONFIG_HOME`; the hook's deny reason does not (see hook-decision gotchas).
- `policy test` exits 0 for ESCALATE: assert on stdout, not the exit code. Only DENY exits 1.
- A broken repo `.ward.toml` is ignored with a stderr line (`ward: ignoring invalid policy …`), unlike a broken global file which blocks.
- `ALLOW: local command` is also the reason for a Red Zone command waived by the global file; the reason text does not say "waived".
