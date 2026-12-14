# Ward Contributor Guide

This file is the engineering contract for ward. `README.md` describes what users see.

## Working Here

- Run `scripts/check` before you open a PR, and say so in the PR. CI runs the same checks on macOS
  only for tags and manual runs.
- Release notes live in `changelog/<version>.md` (`date`/`summary` frontmatter, then `## Major`,
  `## Improvements`, `## Fixes`). `scripts/bundle.sh` builds `dist/Ward.app` and the release zip.
- Bundle ID is `dev.ward`. State lives in `~/Library/Application Support/ward/` (the app moves an
  old `agent-rail/` folder there once).
- Write the test before the code. Assert what a user sees (button labels, what is sent), not
  helpers.
- Render UI changes headless before and after (`cargo run -p ward-app -- --scene <name> --snap
  <png>`), in dark and light, and keep the closed strip at 0 animating frames. Release builds have
  headless renders only with `--features tooling`.

## Architecture

- Two crates: `ward-core` (`crates/ward-core`, pure model: board, asks, answers, risk, parsers for
  each tool) and `ward-app` (`crates/ward-app`, the Rune app, the feeds, the hook server, jumps and
  the CLI).
- Feeds run on their own threads and send board changes to the UI thread. All board changes run
  on the UI thread.
- One answer model for every tool: `Reply { route, shape }` with `Answer::{Allow, AllowAlways,
  Deny, Choose, Text}`. `feeds::sender(tool)` is the one table of what each tool can receive.
- Claude Code reaches the rail through a `PermissionRequest` hook (`ward hook claude`) on a 0600
  Unix socket. The Codex CLI's terminal UI uses the same socket through its own `PermissionRequest`
  hook (`ward hook codex`); Codex shows its prompt only after the hook returns, so the hook passes
  at once for an ask the rail cannot show whole and waits at most 10 minutes. OpenCode is SSE plus
  HTTP on loopback. T3 Code is its WebSocket orchestration API
  with an in-memory token. Capy is its REST API at api.capy.ai over HTTPS (`capy_feed`), polled
  every 15 s, off until `ward capy login` stores a key in the login Keychain.

## Product Invariants

- Nothing is allowed unseen. Allow takes two presses and is pinned to one request and its
  content (`Rail::body`: text, diff, Always patterns). A clipped command unfolds first. A file
  edit allows only when every changed line of its own diff shows; otherwise the button is
  **Open session**. A row's and the answer card's Allow say **Review** until a scroll view has
  shown the whole ask (one `Seen` record per request and pane for its current content, checked
  where the press arms). A span counts only once it has rested in view, faded in and not under
  the card. The rail drops a card press taken for an earlier request.
- Destructive commands (`risk::destructive`) never offer Always and always need Confirm. The
  opt-in one-click setting applies only to the `ROUTINE` table with each program's known flags.
- When the rail is down or unsure, a hook prints nothing and the tool's own dialog decides (Claude
  Code, Codex).
- A typed prompt goes only to an idle session: stash the draft, paste once, check idle again
  before Enter.
- The rail never takes the keyboard from the editor. Only the answer card and the reason box take
  keys, and Escape gives them back.
- No telemetry and no network beyond loopback, the tools' own CLIs, and the tool APIs the user
  turns on (Capy). Tokens stay in memory; the Capy key also lives in the login Keychain, and never
  in argv, logs, error text, Debug output or files.
