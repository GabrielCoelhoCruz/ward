# Ward Contributor Guide

This file is the engineering contract for ward. `README.md` describes what users see.

## Working Here

- Run `scripts/check` before you open a PR, and say so in the PR. CI runs the same checks on macOS
  only for tags and manual runs.
- Release notes live in `changelog/<version>.md` (`date`/`summary` frontmatter, then `## Major`,
  `## Improvements`, `## Fixes`). `scripts/bundle.sh` builds `dist/Ward.app` and the release zip.
- Bundle ID is `dev.ward`. State lives in `~/Library/Application Support/ward/` (the app moves an
  old `agent-rail/` folder there once).
- `cargo test -p ward-core-tests` runs ward-core's integration tests (`crates/ward-core/tests`, one
  program; a new file needs a line in `all.rs`). `-p ward-core` alone runs only its unit tests.
- Write the test before the code. Assert what a user sees (button labels, what is sent, files on
  disk), not helpers.
- Render UI changes headless before and after (`cargo run -p ward-app -- --scene <name> --snap
  <png>`), in dark and light, and keep the closed HUD and closed strip at 0 animating frames.
  Release builds have headless renders only with `--features tooling`.

## Architecture

- Three crates: `ward-core` (`crates/ward-core`, pure model: board, asks, answers, risk & policy
  engine, `PreToolUse` protocol, shadow git checkpoints, ephemeral runner, `audit_v2`, parsers for
  each tool), `ward-cli` (`crates/ward-cli`, the `PreToolUse` firewall and the shared commands,
  plus the `ward-cli` binary; depends only on `ward-core` and `serde_json`, no `unsafe`) and
  `ward-app` (`crates/ward-app`, the Rune HUD/rail app, feeds, hook server, jumps, and CLI, which
  plugs its rail into `ward-cli` as the escalation).
- Feeds run on their own threads and send board changes to the UI thread. All board changes run
  on the UI thread.
- One answer model for every tool: `Reply { route, shape }` with `Answer::{Allow, AllowAlways,
  Deny, Choose, Text}`. `feeds::sender(tool)` is the one table of what each tool can receive.
- Claude Code and Codex CLI connect through two hooks on a 0600 Unix socket:
  - `PreToolUse` (`ward hook claude|codex --pre-tool`) evaluates `~/.config/ward/policy.toml`
    merged with `<repo>/.ward.toml`. In `Guard` (the default) it allows safe in-repo work without a
    prompt, takes a shadow git checkpoint before a call that changes files, escalates boundary hits
    to the HUD, and denies `RedZone` calls in autonomous or bypass mode when the HUD is closed. Under
    `ward run` in a terminal it asks on `/dev/tty` instead.
  - `PermissionRequest` (`ward hook claude|codex`) puts the tool's own ask on the rail. Codex shows
    its prompt only after the hook returns, so the hook passes at once for an ask the rail cannot
    show whole and waits at most 10 minutes.
  - `ward run claude|codex` injects both hooks for one session without touching global settings.
- OpenCode is SSE plus HTTP on loopback. T3 Code is its WebSocket orchestration API with an
  in-memory token. Capy is its REST API at api.capy.ai over HTTPS (`capy_feed`), polled every 15 s,
  off until `ward capy login` stores a key in the login Keychain.

## Product Invariants

- **Fast on safe work, nothing destructive unseen.** An ask that destroys nothing allows on one
  press. A destructive command (`risk::destructive`: a `RedZone` risk the command shows with no
  context: deletes, secrets, writes to dotfiles, git hooks and system paths, infra and prod
  changes, destructive git, SQL and scripts) never offers **Always** or
  **Allow repo**, unfolds first when clipped, and takes two presses (`Allow` → `Yes, allow` within
  3 s), pinned to one request and its content (`Rail::body`: text, diff, Always patterns).
- A destructive command and a file edit say **Review** until a scroll view has shown the whole ask
  (one `Seen` record per request and pane for its current content, checked where the press lands).
  A span counts only once it has rested in view, faded in and not under the card. A file edit
  allows only when every changed and context line of its own diff shows as it reads; otherwise the
  button is **Open session**. An ask whose text draws other than it reads
  (`claude_hook::shows_as_is`) opens the session from any tool.
- A press within `SETTLE_S` of its buttons moving does nothing, and the rail drops a card press
  taken for an earlier request.
- The rail treats an ask the policy judges `RedZone` in its own folder (`HookRequest.red_zone`,
  `Rail::dangerous`) like a destructive command, a superset of `risk::destructive`.
- **Undo** takes two presses (`Undo` → `Yes, undo`), restores the first checkpoint the row's
  session took in that run, keeps the index, saves a safety checkpoint first and shows its id.
- A repo's `.ward.toml` never waives a `RedZone` call; only an exact rule in the user's
  `~/.config/ward/policy.toml` does. All-wildcard allow rules are ignored with a warning.
- **Shadow checkpoints never touch the user's git.** They live under `refs/ward/checkpoints/*`,
  built through a temporary `GIT_INDEX_FILE`; `git status`, `git log`, `git stash` and ignored
  directories never change. A call the policy denies takes no checkpoint.
- **When ward is down or unsure, the tool decides, except in bypass.** Under `PermissionRequest`
  the hook prints nothing and the tool's own dialog decides. Under `PreToolUse` in autonomous or
  bypass mode (`bypassPermissions`, `auto`, `acceptEdits`, `dontAsk`, and every Codex session,
  whose `PreToolUse` hook cannot ask) with the HUD closed, a
  `RedZone` call is denied so it never runs unseen; in `Strict`, so is every escalated call
  (`ward run` without `--strict` never loosens a strict policy file). `PreToolUse` input
  the hook cannot read is denied there too, unless it names Claude's `default` or `plan` mode, and so
  is a call whose judgement or checkpoint crashes or stalls: both run in a child of the hook
  (`ward-cli/src/supervise.rs`), under limits of their own (5 s and 300 s). A `ward run` session in a terminal (not
  `dontAsk`, `claude -p` or CI) asks on `/dev/tty`; Enter, end of input or 50 s without an answer
  deny.
- **Menu bar HUD by default, edge rail opt-in.** `LayoutMode::Hud` is a menu bar counter and a
  hotkey panel with 0 animating frames at rest; the screen-edge strip (`LayoutMode::EdgeRail`) is
  opt-in through the tray menu or `--edge`.
- A typed prompt goes only to an idle session: stash the draft, paste once, check idle again
  before Enter. The one exception is T3 Code: a running thread's message box offers **Steer now**
  and **Queue for later**, opens on Queue, and steers only when the user picks Steer now. A steer
  is pinned to the run that was active when it was picked (`Delivery::Steer { run }`, sent as
  `steer_active` with `targetRunId`); if that run ended or changed, nothing is sent and it never
  falls back to a queue. `feeds::send` refuses a steer to any other tool.
- The rail never takes the keyboard from the editor. Only the answer card and the reason box take
  keys, and Escape gives them back.
- No telemetry and no network beyond loopback, the tools' own CLIs, and the tool APIs the user
  turns on (Capy). Tokens stay in memory; the Capy key also lives in the login Keychain, and never
  in argv, logs, error text, Debug output or files.
