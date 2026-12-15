# ward

**YOLO with a seatbelt: a local firewall, shadow git checkpoints, and a menu bar HUD for coding agents.**

For Claude Code, Codex CLI, OpenCode, and T3 Code. Local only, zero telemetry, MIT licensed.

Coding agents force a bad tradeoff: leave permission prompts on and waste half an hour a day clicking Allow on `cargo test` and in-repo edits, or turn on `--dangerously-skip-permissions` and hope an agent never runs `git reset --hard`, reads `.env`, or wipes files outside your repo.

**ward flips that:**
1. **`PreToolUse` Policy Firewall** — silently auto-allows safe in-repo reads, edits, builds, tests, and local git ops, while intercepting hard boundaries (secrets, out-of-repo writes, destructive git/FS/SQL/script one-liners, prod/infra mutations) **even in bypass/auto mode**.
2. **Shadow Git Checkpoints + Instant `ward undo`** — automatically snapshots your working tree in ~30 ms (`refs/ward/checkpoints/*`) before mutations without touching `git status`, `git log`, `git stash`, or `.gitignore`d build artifacts. Every undo takes a safety snapshot first.
3. **Zero-Config Single-Session Trial** — run `ward run claude` or `ward run codex` to guard one session with zero edits to `~/.claude/settings.json` or `~/.codex/hooks.json`.
4. **Menu Bar HUD (with opt-in Edge Rail)** — stays completely out of your way at rest (0 animating frames, no forced screen-edge hover strip). Only surfaces real boundary hits, agent questions, and finished sessions with live git diff stats (`+142 -38 · 4f`), one-press Allow on non-destructive asks, **Allow repo** (writes `.ward.toml`), and two-press **Undo**.

---

## See what your agents have been doing: `ward audit`

`ward audit` reads your local Claude Code, Codex CLI, and OpenCode history (read-only, zero network) and prints the two numbers that matter:

- **Manual friction:** how many harmless actions you approved by hand and how much interruption time that cost.
- **Silent risks (`no ask`):** how many risky actions (destructive git, recursive deletes, secret reads, infra/prod mutations, out-of-repo writes) ran with zero prompts.

```sh
ward audit                # last 30 days (counts only, no paths or commands)
ward audit --days 7       # last 7 days
ward audit --examples     # include redacted examples (home as ~, secrets masked)
ward audit --json         # machine-readable JSON
```

## Try on one session with zero config edits: `ward run`

No LaunchAgent, no editing `~/.claude/settings.json`, no global commitment:

```sh
ward run claude --dangerously-skip-permissions
ward run codex
ward run --strict claude   # ask before every edit and non-routine command
```

`ward run` creates a temporary settings overlay, cleans it up automatically on exit, checkpoints your git working tree before mutations, auto-allows safe in-repo work, and blocks Red Zone commands even when the HUD isn't running.

## Policy as code: `.ward.toml`

Run `ward init` in any git repo to create a check-in-able `.ward.toml` (merged over `~/.config/ward/policy.toml`):

```toml
mode = "guard"
checkpoint = true
protected_branches = ["main", "master"]

# allow_commands = ["rm -rf dist", "docker compose *"]
# deny_commands = ["terraform destroy *"]
# allow_paths = ["../shared/**"]
# deny_paths = ["secrets/**"]
```

Inspect, test, or update policy straight from the terminal:

```sh
ward policy show
ward policy test "rm -rf target && git reset --hard"
ward policy allow "docker compose *"
```

### What the firewall catches (Red Zone)

ward parses shell commands, pipes, `sh -c`, wrappers (`sudo`, `env`, `xargs`), scripting one-liners, and file tool paths:

- **Destructive FS:** `rm -rf`, `rm -r`, `sudo rm`, multi-file/glob `rm`, `find -delete`, `shred`, `chmod -R 777`, `mkfs`, `dd of=`.
- **Destructive Git:** `git reset --hard`, `git checkout --`, `git restore` (working tree), `git clean -f`, `git push --force` / `+refspec`, `git push` to protected branches, `git branch -D`, `git branch -f`, `git stash drop` / `clear`, `git reflog expire`.
- **Scripting one-liners:** `python -c` (`shutil.rmtree`, `os.remove`, `os.unlink`), `node -e` (`rmSync`, `unlinkSync`, `rmdirSync`), `ruby -e` (`rm_rf`).
- **Database & Infra/Prod:** `DROP TABLE`/`DATABASE`, `TRUNCATE`, unscoped `DELETE FROM`, `terraform apply`/`destroy`, `kubectl delete`/`apply`, `aws`/`gcloud` deletes, `fly destroy`/`deploy`, `vercel --prod`, `cargo publish`, `npm publish`, `gh repo delete`/`pr merge`.
- **Secrets & Exfiltration:** touching `.env` (excluding `.env.example`/`.sample`), `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.netrc`, macOS Keychain (`security find-generic-password`), `gh auth token`; `curl -X POST`/`-d`/`-F`, `curl ... | sh`, `wget ... | sh`, `scp`, `rsync --delete`, `nc`.
- **Scope Escape:** writing outside the repo/worktree (e.g. `~/.zshrc`, `.git/hooks/*`, `../other-repo`, `/etc/*`).

Wildcard `allow_commands` cover everyday commands, never Red Zone commands; `mkfs`, `dd of=`, secrets, and out-of-repo writes can never be bypassed by a command rule.

## Shadow checkpoints & instant undo

Before mutating or Red Zone calls run, ward snapshots the working tree (tracked, staged, and untracked non-ignored files) into a hidden ref under `refs/ward/checkpoints/*` using a temporary `GIT_INDEX_FILE`. Your real index, `git status`, `git log`, `git stash`, and `.gitignore`d directories (`target/`, `node_modules/`) are never touched.

```sh
ward checkpoints             # list recent shadow checkpoints
ward diff                    # unified diff since the latest checkpoint
ward undo                    # restore working tree (saves a pre-undo safety checkpoint first)
ward undo <checkpoint-id>    # restore a specific checkpoint (or undo an undo)
ward checkpoint "before refactor"
```

## Native macOS HUD & opt-in Edge Rail

When you want a live control plane across parallel Claude Code, Codex, OpenCode, and T3 Code sessions:

- **Floating HUD (default):** sits quietly in the menu bar showing the count of sessions that need you. Click the icon or press `⌥⇧Space` to toggle the panel; press `⌥⇧↩` for the keyboard-only answer card. Zero permanent screen-edge chrome, zero animating frames at rest.
- **Screen-edge rail (opt-in):** switch anytime from the menu bar icon (left or right edge), or pass `--edge left|right`.
- **One-press Allow on safe asks, two-step Confirm on Red Zone:** normal asks send on the first click/Return; destructive asks require `Allow` → `Yes, allow` within 3 s and never offer `Always` or `Allow repo`.
- **Allow repo & Undo right on the row:** click **Allow repo** to save a command rule to `.ward.toml` (works uniformly across Claude Code, Codex, and OpenCode). Finished rows show live git diff stats (`+142 -38 · 4f`) and a two-press **Undo** button.

## Global hook setup (optional)

Once you've tried `ward run`, install the hooks globally so every terminal session is guarded automatically:

```sh
ward claude-hook install   # adds PreToolUse + PermissionRequest to ~/.claude/settings.json (backed up first)
ward codex-hook install    # adds PreToolUse + PermissionRequest to ~/.codex/hooks.json (trust once via /hooks)
ward doctor                # verify both hooks per tool, what ward can see, and how to fix any gap
```

Without the HUD, `ward-cli` (`cargo build -p ward-cli`) runs the same firewall and checkpoints on
macOS, Linux or Windows. Under `ward run` in a terminal, a Red Zone call that no HUD answers asks
there instead (`Allow once [y], Allow for repo [r], or Deny [N]?`); `claude -p`, `dontAsk` and CI
runs stay blocked.

Uninstall cleanly anytime:

```sh
ward claude-hook uninstall
ward codex-hook uninstall
ward login-item off
```

## Safety and privacy

- **Local only.** Loopback sockets/HTTP and your tools' own CLIs only. Zero telemetry, zero cloud.
- **Secrets stay in memory.** OpenCode's password is read from its `service.json` and never printed; T3 Code's token is revoked on Quit.
- **0600 Unix socket with peer UID verification.** Only your own user's hooks can talk to the running HUD.
- **No Accessibility or Input Monitoring permissions required.**

## Build from source

Requires Rust and Xcode command line tools on macOS:

```sh
git clone https://github.com/GabrielCoelhoCruz/ward && cd ward
scripts/check           # cargo check, cargo test --workspace, clippy -D warnings
scripts/bundle.sh       # dist/Ward.app
```

Headless UI verification (dark & light):

```sh
cargo run -p ward-app -- --list-scenes
cargo run -p ward-app -- --scene hud --theme dark --snap hud-dark.png
cargo run -p ward-app -- --scene finished-diff --theme light --snap diff-light.png
```

## Architecture

- `crates/ward-core`: pure cross-platform model — threat analyzer (`risk.rs`), `.ward.toml` policy engine (`policy.rs`), `PreToolUse` protocol (`pre_tool.rs`), shadow git checkpoints (`checkpoint.rs`), ephemeral runner (`runner.rs`), `audit_v2.rs`, board state & tool parsers. Zero extra dependencies beyond `serde`/`serde_json`.
- `crates/ward-cli`: the `PreToolUse` firewall (`policy_eval.rs`) and the shared commands (`run`, `init`, `policy`, `checkpoint(s)`, `undo`, `diff`), plus a standalone `ward-cli` binary with no HUD. Depends only on `ward-core` and `serde_json`, so it builds on macOS, Linux and Windows.
- `crates/ward-app`: native Rune HUD/rail, Unix hook server (plugged into `ward-cli` as the escalation), live feeds (Claude Code, Codex, OpenCode, T3 Code, Rex), terminal jumps, and CLI.

## Credits

The edge rail layout took inspiration from [Gsimone's Rune dock](https://x.com/Gsimone/status/2128869273879863520) and the fire shader from [thdxr's Rune demo](https://x.com/thdxr/status/2118582237738234338). Theme tokens come from OpenCode's Rune theme; [OpenMono](https://openmono.com) ships under SIL OFL 1.1 (`assets/fonts/openmono/OFL.txt`). Code is MIT ([LICENSE](LICENSE)).
