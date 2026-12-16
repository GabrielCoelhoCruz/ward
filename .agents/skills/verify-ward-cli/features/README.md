# ward-cli verification map

This directory is the maintained source for verifying what `ward-cli` does for a user and for
the agent hooks that call it. Read the index and the baseline before driving, then use the
matching feature file as the recipe. Commands assume `S=.agents/skills/verify-ward-cli/scripts`
from the repo root and a sandbox in `$SB`.

## Baseline preconditions

- Make a fresh sandbox per feature: `SB=$($S/sandbox.sh <feature> | tail -1)`.
- `$S/doctor.sh "$SB"` exits 0: binary current, every config path inside the sandbox, no
  `CLAUDE_*`/`WARD_*`/`CI` variable leaking in, stubs first on PATH.
- `$SB/repo` is a git repo on `main` with one commit holding `src/a.rs` = `fn a() {}`, no
  `.ward.toml`, no global policy file (`$SB/xdg-config/ward/policy.toml` absent), no checkpoints.
- No Ward app or rail is involved: ward-cli has no escalation, so every case is "HUD closed".
- Never run ward-cli outside `ward.sh`/`hook.sh`, and never in the ward checkout.

## Driving conventions

- Start every recipe from the baseline unless its preconditions say otherwise.
- Quote commands exactly. `ward.sh` joins the words after `policy test` into one command, as the
  CLI does; `policy allow` takes the pattern as one quoted argument.
- Hook cases go through `hook.sh` with the agent's own input shape, never a hand-piped JSON that
  drops fields, and assert on the `DECISION` line plus the checkpoint count.
- Anything that may write: `state.sh` before and after, and keep the `diff` in the transcript.
- Write files "as the agent" directly in `$SB/repo`; run git there with
  `(cd "$SB/repo" && env -i $(cat "$SB/env") git …)`.
- `last.stdout` holds only the latest call. Extract ids from it immediately after the call that
  printed them.

## Proof and skip reporting

- CLI proof is the transcript block: command, cwd, stdout, stderr, exit code.
- Hook proof adds the saved input (`hooks/NNN-<agent>.json`) and the `DECISION` line.
- Mutation proof is a second, read-only view: `state.sh` diff, `cmp` of a file, `captures/`.
- Save with `EV=$($S/evidence.sh "$SB" <feature>)`, then `$S/cleanup.sh "$SB"`, then confirm
  `ls "$EV"` still lists the files.
- Name the feature and sub-feature IDs you covered; list the ones you skipped and why. A sub-feature
  proven through a different entry point is not covered.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior,
then exactly four H2 sections in this order: `Sub-features` (short IDs, one line each), `How to
get to it (user POV)` (every entry point), `Driving it with ward.sh / hook.sh` (starts with
`Preconditions:`, then labeled bullets: action, exact command, observable result), `Gotchas`.

## Features

- [PreToolUse hook decision](./hook-decision.md): allow / ask / deny / block / silent for Claude
  Code and Codex across permission modes, Red Zone, secrets, protected paths, and the checkpoint
  the hook takes. The merge gate.
- [Policy](./policy.md): `init`, `policy show|test|allow`, repo vs global rules, wildcard and
  interpreter refusals, broken global file. The merge gate.
- [Checkpoints and undo](./checkpoint-undo.md): checkpoints from the hook and by hand, `checkpoints`,
  `diff`, `undo`, undoing an undo, the "Undo unavailable until safe" refusal; the user's git
  never moves. The merge gate.
- [Audit](./audit.md): `ward audit` text and `--json`, `--examples` masking credentials, over a
  generated history only.
- [ward run and hook install](./run-and-hook-install.md): `ward run claude|codex [--strict]` with
  zero settings edits; `ward claude-hook|codex-hook install` (app binary) into a sandbox config.
