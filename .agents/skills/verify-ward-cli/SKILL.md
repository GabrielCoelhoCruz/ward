---
name: verify-ward-cli
description: Drive the real `ward-cli` binary (crates/ward-cli) the way a user and a Claude Code / Codex hook do, in a throwaway HOME, config dir and git repo, and capture proof. Use before merging any change to the PreToolUse firewall, policy, shadow checkpoints/undo, `ward audit` or `ward run`, or whenever you must show "it works in the real binary", not only in cargo tests. Covers the GUI app (`ward`) only through its headless renders.
---

# Verify ward-cli

`ward-cli` is ward's firewall and checkpoint engine with no GUI: the `PreToolUse` hook that
Claude Code and Codex run (`ward-cli hook claude|codex --pre-tool`), `init`, `policy`,
`checkpoint(s)`, `diff`, `undo`, `audit` and `run`. It is short-lived: every command reads
stdin/args, prints, and exits. There is no server to keep up; "launch" means build once and make
a sandbox, and every drive is one process run inside that sandbox.

All scripts live in `.agents/skills/verify-ward-cli/scripts/` and run from anywhere in the
checkout. Below, `S=.agents/skills/verify-ward-cli/scripts` (run from the repo root).

## Isolation rules (read first)

ward-cli reads, and can write, real user state: `$XDG_CONFIG_HOME/ward/policy.toml` (else
`~/.config/ward/policy.toml`), `~/.claude*`, `$CODEX_HOME` (else `~/.codex`),
`$XDG_DATA_HOME/opencode`, the cwd's git repo (shadow refs under `refs/ward/checkpoints/*`) and
`$TMPDIR` (`ward run` scratch). It also changes behavior on `CLAUDE_CODE_ENTRYPOINT`,
`CLAUDE_CONFIG_DIR`, `WARD_EPHEMERAL`, `WARD_POLICY_MODE` and `CI`, which an agent shell usually
has set (`CLAUDE_CODE_ENTRYPOINT=t3-code` changes hook answers).

- Never run `target/debug/ward-cli` bare from your shell. Always go through `scripts/ward.sh` or
  `scripts/hook.sh`: they start ward-cli with `env -i` and only the sandbox's `env` file
  (HOME, XDG_CONFIG_HOME, XDG_DATA_HOME, CODEX_HOME, TMPDIR all inside the sandbox; PATH with the
  stub `claude`/`codex` first). Pass extra variables explicitly as `VAR=value` arguments.
- Never run a drive in the ward checkout itself: the default cwd is `<sandbox>/repo`.
- This is the same mechanism the crate's own tests use (`crates/ward-cli/tests/cli.rs` sets
  `XDG_CONFIG_HOME` to a temp folder and removes `WARD_POLICY_MODE`, `WARD_EPHEMERAL`,
  `CLAUDE_CODE_ENTRYPOINT`; the audit tests set `HOME`, `XDG_DATA_HOME`, `CODEX_HOME`), applied
  wholesale.
- ward-cli never talks to the GUI app or its socket (it has no escalation), so a running Ward app
  is unaffected. Do not run `ward` (the app binary) hook commands without `--config <sandbox dir>`.
- Sandboxes are independent: run as many side by side as you like, one per feature.

## Launch

```sh
SB=$($S/sandbox.sh hook | tail -1)    # name: any [A-Za-z0-9._-]; shows up in the folder name
```

Builds `ward-cli` (debug, `cargo build -q -p ward-cli`, ~25 s cold, instant warm) into
`target/debug/ward-cli` (or `$CARGO_TARGET_DIR`), then makes `$TMPDIR/ward-verify-<name>.XXXXXX`:

| path | what |
| --- | --- |
| `home/` | `HOME`; `home/.codex` is `CODEX_HOME` (empty) |
| `xdg-config/` | `XDG_CONFIG_HOME`; the global policy is `xdg-config/ward/policy.toml` (absent = defaults) |
| `xdg-data/`, `tmp/` | `XDG_DATA_HOME`, `TMPDIR` (`ward run` scratch lands in `tmp/ward-run-*`) |
| `bin/claude`, `bin/codex` | stubs (`scripts/stub-agent.sh`) that record what `ward run` hands them into `captures/` |
| `repo/` | git repo on `main`, one commit with `src/a.rs` = `fn a() {}`, identity local to the repo |
| `env` | the only environment ward-cli sees |
| `transcript.txt`, `hooks/`, `states/`, `captures/` | proof, filled by the helpers |

Ready when `sandbox.sh` prints the sandbox path as its last line and exits 0. Teardown is
`scripts/cleanup.sh "$SB"` (see Cleanup).

## Doctor

```sh
$S/doctor.sh "$SB"      # read-only; exit 0 and "doctor: sandbox … is ready"
```

Checks: the binary exists, says `ward-cli <workspace version>`, and is newer than every `.rs` in
ward-cli and ward-core (else it is stale: rerun `sandbox.sh`); HOME/XDG/CODEX_HOME/TMPDIR as
ward-cli sees them are all inside the sandbox; no `CLAUDE_*`, `WARD_EPHEMERAL`,
`WARD_POLICY_MODE`, `CI` or `GIT_DIR`-style variable leaks in; `claude`/`codex` resolve to the
stubs; `repo/` is its own git top level with a commit; whether a global policy file exists; no
`ward run` scratch left behind. Run it first, and again whenever a result looks wrong.

## Drive

Three entry points; each prints a transcript block (`$ command`, stdout, stderr, exit) and
appends it to `$SB/transcript.txt`. The last run's raw streams are in `$SB/last.stdout`,
`$SB/last.stderr`, `$SB/last.exit` (overwritten by the next call: read them before the next call).

```sh
# Any ward-cli command, cwd <sandbox>/repo unless -C (relative to the sandbox) says otherwise.
$S/ward.sh "$SB" [--app] [-C dir] [-i stdin-file] [VAR=value ...] [--] <args...>
$S/ward.sh "$SB" policy test git reset --hard
$S/ward.sh "$SB" -C repo/src init
$S/ward.sh "$SB" WARD_POLICY_MODE=strict -- policy show
$S/ward.sh "$SB" -C home audit --json --examples

# The PreToolUse hook exactly as the agent runs it: builds the agent's real input JSON
# (saved to hooks/NNN-<agent>.json), pipes it to `ward-cli hook <agent> --pre-tool` and prints
#   DECISION <allow|deny|ask|block|silent> | exit N | checkpoints <before> -> <after> | reason: …
$S/hook.sh "$SB" <claude|codex> <permission_mode|-> <tool_name> '<tool_input JSON>' [VAR=value ...]
$S/hook.sh "$SB" claude bypassPermissions Bash '{"command":"rm -rf target"}'
$S/hook.sh "$SB" claude - Bash '{"command":"rm -rf target"}'          # permission_mode missing
$S/hook.sh "$SB" claude default Bash '{"command":"rm -rf target"}' CLAUDE_CODE_ENTRYPOINT=sdk-cli
$S/hook.sh "$SB" codex - Bash '{"command":["bash","-lc","rm -rf src"]}'

# Read-only snapshot of the repo as git sees it (HEAD, status --ignored, index, stash, log,
# ward refs, every file with its sha256), saved to states/<label>.txt.
$S/state.sh "$SB" <label> [repo-dir]
diff "$SB/states/before.txt" "$SB/states/after.txt"

# Generated Claude Code history in the sandbox HOME for `ward audit` (never the real history).
$S/audit-history.sh "$SB" <unprompted|prompted> '<command>' ['<command>' ...]
```

To change files "as the agent", write them directly in `$SB/repo` (the hook only decides; the
agent's tool does the edit). For git commands in the sandbox repo use the sandbox env too:
`(cd "$SB/repo" && env -i $(cat "$SB/env") git status)`.

Hook output contract, to read results: Claude prints one JSON line
`{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow|deny|ask","permissionDecisionReason":…}}`
or nothing; Codex prints `{"decision":"block","reason":…}` or nothing (silence = go ahead). The
hook always exits 0, also on input that is not JSON (prints nothing).

The feature map in [`features/README.md`](features/README.md) is the recipe list: one file per
feature with exact commands and the observable end state. A proof covers every entry point its
feature file lists, or says which it skipped.

### The GUI app (secondary, no driver)

`ward` (crates/ward-app, Rune) is not driven by this skill. To see UI, use its headless renders
(debug build, or release with `--features tooling`):

```sh
cargo build -p ward-app
target/debug/ward --list-scenes
target/debug/ward --scene open --theme dark --snap /tmp/open-dark.png
target/debug/ward --scene open --theme light --snap /tmp/open-light.png
```

Commands only the app binary has (`claude-hook`, `codex-hook`, `doctor`) can run through
`ward.sh --app` after `cargo build -p ward-app`; always give `--config` a sandbox folder
(see [features/run-and-hook-install.md](features/run-and-hook-install.md)).

## Evidence

```sh
EV=$($S/evidence.sh "$SB" <feature>)   # prints the folder
```

Copies `transcript.txt`, `hooks/`, `states/`, `captures/`, `env`, both policy files and a
listing of the sandbox to `.agents/skills/verify-ward-cli/evidence/<UTC date>-<feature>[-N]/`,
plus `meta.txt` (ward commit, branch, binary version). Sandbox paths in the copies read `$SB`.
`evidence/` is gitignored: attach or quote it in the PR. The skill's own proof runs are
committed under `evidence/2026-12-16-*` as a reference for what a complete proof looks like.

Proof standards:

- Exercise the user path: the real binary through `ward.sh`/`hook.sh` with the agent's real
  hook input shape. Do not call library functions or rely on `cargo test` as the proof.
- Capture the action and the resulting state: the transcript block, and for anything that may
  write, `state.sh` before and after with the `diff` in the transcript. A checkpoint alone may
  change only the `## ward refs` section.
- Verify side effects, not messages: the `.ward.toml` bytes after a refused `policy allow`
  (`cmp`), files on disk after `undo`, `captures/` and the absence of `tmp/ward-run-*` after
  `ward run`, no secret string in audit output (`grep -c`).
- Mocks only at a production boundary: the `claude`/`codex` stubs replace the agent CLI that
  `ward run` spawns, nothing inside ward.
- Name every case: write a `## <case>` line into `$SB/transcript.txt` before a group of calls
  when the reason is not obvious from the commands.

## Cleanup

```sh
$S/cleanup.sh "$SB"
```

Removes only that sandbox (it refuses a folder without the `.ward-verify-sandbox` marker, the
checkout, or HOME) and lists the evidence folders it kept. ward-cli leaves no process behind; if
a drive backgrounded `ward-cli run`, wait for that PID yourself (never kill by name). Run
cleanup after every failed attempt too, then start a fresh sandbox. Leftovers from crashed runs:
`ls -d "$TMPDIR"/ward-verify-*` and remove each with `cleanup.sh`.

## Helpers

| script | invocation |
| --- | --- |
| `sandbox.sh` | `SB=$($S/sandbox.sh [name] \| tail -1)` build + fresh sandbox |
| `doctor.sh` | `$S/doctor.sh "$SB"` |
| `ward.sh` | `$S/ward.sh "$SB" [--app] [-C dir] [-i file] [VAR=v ...] [--] <args...>` |
| `hook.sh` | `$S/hook.sh "$SB" <claude\|codex> <mode\|-> <tool> '<input-json>' [VAR=v ...]` |
| `state.sh` | `$S/state.sh "$SB" <label> [repo-dir]` |
| `audit-history.sh` | `$S/audit-history.sh "$SB" <unprompted\|prompted> '<cmd>'...` |
| `evidence.sh` | `EV=$($S/evidence.sh "$SB" <feature>)` |
| `cleanup.sh` | `$S/cleanup.sh "$SB"` |
| `stub-agent.sh` | not run directly; copied to `bin/claude` and `bin/codex` (`STUB_EXIT=N` sets its exit code) |
| `lib.sh` | sourced by the others |

## Known findings (2026-12-16, d6d98f4)

- The bypass/Codex deny reason always says "allow the exact command in
  `~/.config/ward/policy.toml`", even when `XDG_CONFIG_HOME` is set and ward reads
  `$XDG_CONFIG_HOME/ward/policy.toml`. A rule added to the named file has no effect.
  `ward policy test` names the right path. Evidence: `evidence/2026-12-16-hook-decision/transcript.txt`
  (case "finding").

Keep the map honest as the app changes with `/maintain-verification-skill`.
