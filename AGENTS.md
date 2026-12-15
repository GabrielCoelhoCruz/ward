# Ward Contributor Guide

This file is the engineering contract for ward. `README.md` describes what users see.

## Working Here

- Run `scripts/check` before you open a PR, and say so in the PR. CI runs the same checks on macOS
  only for tags and manual runs.
- Release notes live in `changelog/<version>.md` (`date`/`summary` frontmatter, then `## Major`,
  `## Improvements`, `## Fixes`). `scripts/bundle.sh` builds `dist/Ward.app` and the release zip.
- Bundle ID is `dev.ward`. State lives in `~/Library/Application Support/ward/` (the app moves an
  old `agent-rail/` folder there once).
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
- Claude Code and Codex CLI connect via both `PreToolUse` (`ward hook claude|codex --pre-tool`)
  and `PermissionRequest` (`ward hook claude|codex`) hooks on a 0600 Unix socket:
  - `PreToolUse` evaluates `~/.config/ward/policy.toml` merged with `<repo>/.ward.toml` (`Guard`
    default: silently auto-allows safe in-repo work, takes shadow git checkpoints before mutations,
    escalates boundary hits to the HUD, and hard-blocks `RedZone` calls in autonomous/bypass mode
    when the HUD is closed; under `ward run` in a terminal it asks on `/dev/tty` instead).
  - `ward run claude|codex` injects these hooks ephemerally for one session without touching global
    settings files.
- OpenCode is SSE plus HTTP on loopback. T3 Code is its WebSocket orchestration API with an
  in-memory token.

## Product Invariants

- **Fast on safe work, uncompromising on blast radius.** Non-destructive asks allow on one press.
  Destructive / RedZone commands (`risk::destructive`, secrets, out-of-repo writes, infra/prod
  mutations, destructive git/SQL/script ops) never offer **Always** or **Allow repo**, unfold
  first when clipped, and require two-step confirmation (`Allow` → `Yes, allow` within 3 s, pinned
  to that request and its exact content). File edits show their diff before Allow (or open the
  session when the diff cannot be shown whole). **Undo** also takes two presses (`Undo` →
  `Yes, undo`) and always saves a pre-undo safety checkpoint first.
- **Shadow checkpoints never pollute git.** Checkpoints live under `refs/ward/checkpoints/*` built
  through a temporary `GIT_INDEX_FILE` cleaned up on drop; `git status`, `git log`, `git stash`,
  and `.gitignore`d directories are never touched.
- **Autonomous safety fallback.** Under `PermissionRequest`, when the HUD is down or unsure, the
  hook prints nothing and the tool's own dialog decides. Under `PreToolUse` in autonomous/bypass
  mode (`bypassPermissions`, `dontAsk`, or Codex without prompts), when the HUD is closed, a
  `RedZone` action is explicitly denied so it never slips through unseen. The one exception is a
  `ward run` session in a terminal (not `dontAsk`, `claude -p` or CI): it asks on `/dev/tty`, and
  Enter, end of input, or no answer in 50 s deny.
- **Menu bar HUD default, edge rail opt-in.** The default layout is a menu bar counter + hotkey
  floating HUD (`LayoutMode::Hud`) with 0 animating frames at rest. The screen-edge strip
  (`LayoutMode::EdgeRail`) is opt-in via the tray menu or `--edge`.
- **Keyboard hygiene.** A typed prompt goes only to an idle session: stash the draft, paste once,
  check idle again before Enter. The HUD/rail never steals keyboard focus from your editor; only
  the answer card and reason box take keys, and Escape gives them back.
- **Zero telemetry, local only.** No network beyond loopback and the tools' own CLIs. Tokens stay
  in memory.
