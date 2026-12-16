# Checkpoints and undo

Before a call that may change files, the hook snapshots the working tree into a shadow commit
under `refs/ward/checkpoints/*`, through a temporary index, so the user's `git status`, index,
`git log` and `git stash` never move. A user lists them with `ward checkpoints`, compares with
`ward diff [id]`, and restores with `ward undo [id]`, which saves a safety checkpoint first,
keeps what was staged, and prints the safety id so the undo can itself be undone. An undo that
would destroy something no checkpoint holds (ignored files in the way, nested repos) refuses and
changes nothing.

## Sub-features

- `cp-hook` an allowed Edit/unknown shell call through the hook takes a checkpoint (summary `Edit: <path>` / `shell: <cmd>`).
- `cp-manual` `checkpoint [summary]` prints `Created checkpoint <id> (<summary>)`, or `Working tree matches the latest checkpoint; nothing new saved.`
- `cp-list` `checkpoints [--limit N]` lists `<id>  <tool>  <summary>`, newest first; `No checkpoints in this repo yet.` when empty.
- `cp-diff` `diff [id]` prints a unified diff from the checkpoint (latest by default) to the tree, covering edits, new and deleted untracked files.
- `cp-undo` `undo [id]` restores files, prints `Restored checkpoint <id> (<n> files changed): <summary>` and `Pre-undo state saved as checkpoint <safety>`.
- `cp-undo-undo` `undo <safety>` puts the pre-undo files back.
- `cp-git-untouched` index, stash, log, branch, status and ignored files are identical before and after checkpoint and undo; only `refs/ward/*` grows.
- `cp-refuse` an undo that would replace an ignored file exits 1 with `Undo unavailable until safe: … <path>. Nothing was changed.` and nothing on disk, in git or in ward refs changes.
- `cp-errors` an unknown id exits 1 (`ward undo: no checkpoint <id>`); outside a git repo exits 1 (`not inside a git repository`).

## How to get to it (user POV)

- Automatically, through the `PreToolUse` hook, on every allowed call that may write.
- `ward checkpoint`, `ward checkpoints`, `ward diff`, `ward undo` (app binary or `ward-cli`).
- The HUD's two-press **Undo** on a finished run (app only; not driven here).

## Driving it with ward.sh / hook.sh

Preconditions:

- Baseline sandbox, `doctor.sh` ok. Set `R=$SB/repo` and `G() { (cd "$R" && env -i $(cat "$SB/env") git "$@"); }`.

- **User state.** `printf 'target/\n' > "$R/.gitignore"; G add .gitignore; G commit -qm ignore; printf 'stash me\n' >> "$R/src/a.rs"; G stash push -q -m user-stash; printf 'fn a() { staged }\n' > "$R/src/a.rs"; G add src/a.rs; printf 'notes\n' > "$R/notes.txt"; mkdir -p "$R/target"; printf 'build\n' > "$R/target/out.bin"; $S/state.sh "$SB" 0-user-state`. The state shows a staged `M  src/a.rs`, untracked `notes.txt`, ignored `target/`, one stash.
- **Checkpoint through the hook.** `$S/hook.sh "$SB" claude bypassPermissions Edit '{"file_path":"src/a.rs","old_string":"staged","new_string":"agent"}'`. `DECISION allow`, `checkpoints 0 -> 1`. `$S/state.sh "$SB" 1-after-hook-checkpoint; diff "$SB/states/0-user-state.txt" "$SB/states/1-after-hook-checkpoint.txt"` shows only one added `refs/ward/checkpoints/… ward checkpoint: Edit: src/a.rs` line.
- **Agent edits.** `printf 'fn a() { agent edit }\n' > "$R/src/a.rs"; printf 'new\n' > "$R/src/b.rs"; rm "$R/notes.txt"`.
- **List.** `$S/ward.sh "$SB" checkpoints`. One line `<id>  Edit       Edit: src/a.rs`.
- **Diff.** `$S/ward.sh "$SB" diff`. Shows `deleted file mode` for `notes.txt`, `-fn a() { staged }` / `+fn a() { agent edit }`, `new file mode` for `src/b.rs`.
- **Undo.** `$S/ward.sh "$SB" undo`, then at once `safety=$(sed -n 's/.*`ward undo \([0-9-]*\)`.*/\1/p' "$SB/last.stdout")`. Prints `Restored checkpoint <id> (3 files changed)` and the safety id. `$S/state.sh "$SB" 3-after-undo; diff "$SB/states/0-user-state.txt" "$SB/states/3-after-undo.txt"` shows only added ward refs: same files, same index (still staged), same stash, `target/out.bin` intact.
- **Undo the undo.** `$S/ward.sh "$SB" undo "$safety"`. The `## files` section of a new state equals the one taken after the agent edits.
- **Refusal.** `printf 'target/\n*.log\n' > "$R/.gitignore"; printf 'a file\n' > "$R/a"; $S/ward.sh "$SB" checkpoint before mkdir a; id=$(sed -n 's/^Created checkpoint \([0-9-]*\) .*/\1/p' "$SB/last.stdout"); rm "$R/a"; mkdir "$R/a"; printf 'only copy\n' > "$R/a/k.log"; printf 'saved anyway\n' > "$R/a/inner"; $S/state.sh "$SB" 4-before`, then `$S/ward.sh "$SB" undo "$id"`. Exit 1, stderr `ward undo: Undo unavailable until safe: undo would overwrite or delete these, and no checkpoint holds them (ignored files, or files inside a folder in the way); move them out of the way first: a/k.log. Nothing was changed.` `$S/state.sh "$SB" 5-after; diff` of 4 and 5 is empty.
- **Errors.** `$S/ward.sh "$SB" undo nope` exits 1 `ward undo: no checkpoint nope`; `$S/ward.sh "$SB" -C home diff` exits 1 `ward diff: not inside a git repository`.
- **Proof.** `EV=$($S/evidence.sh "$SB" checkpoint-undo)`; `states/` holds every snapshot.

## Gotchas

- Read ids from `last.stdout` right after the command that printed them; any later `ward.sh` call overwrites it.
- Plain `ward undo` restores the newest checkpoint not taken by an undo, so a second `undo` right after the first restores the same one again (`0 files changed`) and adds another safety checkpoint.
- `ward checkpoint` right after an undo says `Working tree matches the latest checkpoint` because the safety checkpoint is the latest.
- Checkpoint ids are `<ms since epoch>-<n>`; never hard-code them.
- Use `G` (sandbox env) for git in the sandbox repo; the agent shell's own git env (`GIT_DIR`, a worktree) can point elsewhere.
