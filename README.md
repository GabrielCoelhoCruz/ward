# ward

**YOLO with a seatbelt: a local firewall, shadow git checkpoints, and a menu bar HUD for coding agents.**

For Claude Code, the Codex CLI, OpenCode and T3 Code, with Capy and Rex sessions on the same
panel. macOS, free and open source (MIT).

```sh
curl -fsSL https://raw.githubusercontent.com/GabrielCoelhoCruz/ward/main/scripts/install.sh | sh
```

Then run `ward audit` to see what your agents did in the last 30 days, and `ward try` for a demo
ask that runs nothing.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="media/hero-light.png">
  <img src="media/hero-dark.png" alt="A Mac desktop with two blurred windows. In the menu bar, ward's ring shows 4. Under it the ward HUD is open: 4 need you, with one waiting ask each from OpenCode (bun test), T3 Code (rm -rf target/debug/incremental, marked Destructive), Claude Code (cargo test) and Codex (rm -rf target && git reset --hard, marked Destructive), each with Allow once and Deny.">
</picture>

Coding agents force a bad tradeoff: leave permission prompts on and waste half an hour a day clicking Allow on `cargo test` and in-repo edits, or turn on `--dangerously-skip-permissions` and hope an agent never runs `git reset --hard`, reads `.env`, or wipes files outside your repo.

**ward flips that:**
1. **`PreToolUse` Policy Firewall** — silently auto-allows safe in-repo reads, edits, builds, tests, and local git ops, while intercepting hard boundaries (secrets, out-of-repo writes, destructive git/FS/SQL/script one-liners, prod/infra mutations) **even in bypass/auto mode**.
2. **Shadow Git Checkpoints + Instant `ward undo`** — automatically snapshots your working tree (`refs/ward/checkpoints/*`) before mutations without touching `git status`, `git log`, `git stash`, or `.gitignore`d build artifacts. Every undo takes a safety snapshot first.
3. **Zero-Config Single-Session Trial** — run `ward run claude` or `ward run codex` to guard one session with zero edits to `~/.claude/settings.json` or `~/.codex/hooks.json`.
4. **Menu Bar HUD (with opt-in Edge Rail)** — stays completely out of your way at rest (0 animating frames, no forced screen-edge hover strip). Only surfaces real boundary hits, agent questions, and finished sessions with live git diff stats (`+142 -38 · 4f`), one-press Allow on non-destructive asks, **Allow repo** (writes `.ward.toml`), and two-press **Undo**.

**What ward never does:** send data off your Mac (except to a tool API you turn on, like Capy),
collect telemetry, let a destructive command run unseen, or ask for Accessibility or Input
Monitoring access. Details in [Safety and privacy](#safety-and-privacy).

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

`ward run` creates a temporary settings overlay, cleans it up automatically on exit, checkpoints your git working tree before mutations, auto-allows safe in-repo work, and stops Red Zone commands even when the HUD isn't running: it asks in the terminal ([below](#global-hook-setup-optional)).

`--strict` makes the run strict; without it, the `mode` in your policy files holds (a `mode = "strict"` in `~/.config/ward/policy.toml` stays strict). In strict mode, an edit or unknown command that an autonomous session (`bypassPermissions`, `auto`, `acceptEdits`, `dontAsk`, every Codex session) would run unseen is held like a Red Zone call: the HUD or the terminal must allow it, else it is denied. Keep the HUD open when you pair strict mode with one of those modes.

## Policy as code: `.ward.toml`

Run `ward init` in any git repo to create a check-in-able `.ward.toml` (merged over `~/.config/ward/policy.toml`):

```toml
mode = "guard"
checkpoint = true
protected_branches = ["main", "master"]

# allow_commands = ["make dist", "docker compose *"]
# deny_commands = ["terraform destroy *"]
# allow_paths = ["generated/**"]
# deny_paths = ["secrets/**"]
```

A repo's `.ward.toml` comes with the repo, so it can only narrow what reaches outside it: its
`protected_branches` add to yours, and its `allow_paths` stay inside the repo (a rule for `~`,
`..` or an absolute path outside the repo is ignored). Open a folder outside the repo in
`~/.config/ward/policy.toml`, e.g. `allow_paths = ["~/code/shared/**"]`.

Inspect, test, or update policy straight from the terminal:

```sh
ward policy show
ward policy test "rm -rf target && git reset --hard"
ward policy allow "docker compose *"
```

### What the firewall catches (Red Zone)

ward parses shell commands, pipes, `sh -c`, wrappers (`sudo`, `env`, `xargs`), scripting one-liners, and file tool paths:

- **Destructive FS:** `rm -rf`, `rm -r`, `sudo rm`, multi-file/glob `rm`, `find -delete`, `shred`, `chmod -R 777`, `mkfs`, `dd of=`, `rsync --delete`.
- **Destructive Git:** `git reset --hard`, `git checkout --`, `git restore` (working tree), `git clean -f`, `git push --force` / `+refspec`, `git push` to protected branches, `git branch -D`, `git branch -f`, `git stash drop` / `clear`, `git reflog expire`.
- **Scripting one-liners:** `python -c` (`shutil.rmtree`, `os.remove`, `os.unlink`), `node -e` (`rmSync`, `unlinkSync`, `rmdirSync`), `ruby -e` (`rm_rf`).
- **Database & Infra/Prod:** `DROP TABLE`/`DATABASE`, `TRUNCATE`, unscoped `DELETE FROM`, `terraform apply`/`destroy`, `kubectl delete`/`apply`, `aws`/`gcloud` deletes, `fly destroy`/`deploy`, `vercel --prod`, `cargo publish`, `npm publish`, `gh repo delete`/`pr merge`.
- **Secrets & Exfiltration:** touching `.env` (excluding `.env.example`/`.sample`; also through a glob, brace, `$'…'` or `$"…"` such as `.env*`, `.*`, `.[e]nv`, `.{env,x}`, through a symlink, and in any letter case; listing names with `ls` or `find -name` does not count), `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.netrc`, macOS Keychain (`security find-generic-password`), `gh auth token`; `curl -X POST`/`-d`/`-F`, `curl ... | sh`, `wget ... | sh`, `scp`, `nc`.
- **Scope Escape:** writing outside the repo/worktree (e.g. `~/.zshrc`, `.git/hooks/*`, `../other-repo`, `/etc/*`), also through a symlink in the repo; `ln` to a target outside the repo or to a secret; and in the repo, writing `.ward.toml`, `.envrc`, `.githooks/`, `.husky/`, or the settings and hooks under `.claude/` or `.codex/` (`settings*.json`, `hooks.json`, `config.toml`, `hooks/`; prompts, agents, commands and skills there are ordinary edits). An edit whose files ward cannot tell (an unreadable patch, a dangling symlink) counts too.

Rules in a repo's `.ward.toml` cover everyday commands only: they never allow a Red Zone command, not even an exact rule. Only an exact rule in your own `~/.config/ward/policy.toml` does. `mkfs`, `dd of=`, secrets, and out-of-repo writes can never be allowed by a command rule. An allow rule made only of wildcards (`*`, `* *`) is ignored with a warning, and `ward policy allow` refuses it.

## Shadow checkpoints & instant undo

Before mutating or Red Zone calls run, ward snapshots the working tree (tracked, staged, and untracked non-ignored files) into a hidden ref under `refs/ward/checkpoints/*` using a temporary `GIT_INDEX_FILE`. Your real index, `git status`, `git log`, `git stash`, and `.gitignore`d directories (`target/`, `node_modules/`) are never touched.

```sh
ward checkpoints             # list recent shadow checkpoints
ward diff                    # unified diff since the latest checkpoint
ward undo                    # restore working tree (saves a pre-undo safety checkpoint first)
ward undo <checkpoint-id>    # restore a specific checkpoint (or undo an undo)
ward checkpoint "before refactor"
```

## The HUD

<a href="media/ward-burns.mp4"><img src="media/ward-burns.gif" width="400" alt="A real OpenCode session asks to run rm -rf target && git reset --hard. Allow once arms the row and it catches fire. A typed reason, use cargo clean, keep my changes, denies it with a shockwave, and the agent runs cargo clean instead."></a>

When you run several sessions at once, the HUD puts every ask that needs you in one panel.

- **Open it.** Click the menu bar icon, or press `⌥⇧Space`. `⌥⇧↩` (or **Answer oldest request**
  in the menu) opens a card for the oldest ask: `⇥` moves, `↩` presses, `⎋` closes and gives the
  keys back. The rail never takes the keyboard from your editor.
- **Safe asks allow in one press.** A command that destroys nothing sends on **Allow once**.
- **Destructive commands catch fire.** On a destructive command, or a Claude Code or Codex call the
  firewall calls Red Zone where it runs (a write outside the repo, a push to a protected branch), **Allow once** turns into
  **Yes, allow** for 3 s and the row burns until you confirm. It never offers **Always** or
  **Allow repo**. Under Reduce Motion the row gets a still red border instead.
- **Nothing destructive is allowed unseen.** When a destructive command is cut or a diff is
  hidden, the button says **Review**: each click unfolds or scrolls to the part you have not
  seen. A file edit allows only when its own diff shows every changed line; otherwise the button
  is **Open session**.
- **Deny with a reason.** Click the speech bubble next to Deny, type what the agent should do
  instead, and press `↩`. The agent gets your text, and a shockwave puts the fire out.
- **Allow repo and Undo on the row.** **Allow repo** saves the command to the repo's
  `.ward.toml` (it never covers a Red Zone command). When a Claude Code or Codex run of 2 min or more
  that ward checkpointed ends while the panel is closed, its row shows the run's diff stats (`+142 -38 · 4f`) and a two-press **Undo** that restores
  the first checkpoint of that run; the row then names the safety checkpoint (`Undone · safety
  <id>`), and `ward undo <id>` puts back what Undo replaced.
- **Open a session.** Click its row. ward focuses its terminal tab in Ghostty 1.4+, Rex, iTerm2
  or Terminal.app, or opens the thread in T3 Code or Capy.
- **Message a session.** Hover a row, click the speech bubble, type, press `↩`.
- **Finished runs.** When a session that worked for 2 min or more stops, a notification says
  `<title> finished` with the agent's last words.
- **Screen-edge rail.** Prefer a strip on the screen edge? Pick it in the menu bar icon's menu, or
  pass `--edge left|right`.

Each row starts with its tool's logo. A feed that goes down shows one chip, `OpenCode offline
30s`, dims its rows and removes their buttons. Light and dark follow macOS.

## Tools

| Tool | You answer from ward | Setup |
|---|---|---|
| Claude Code | Allow once, Allow repo, Deny (with a reason), a one-question choice, a message to an idle session | `ward claude-hook install`, or `ward run claude` |
| Codex CLI | Allow once, Allow repo, Deny (with a reason), for shell commands and one-file patches | `ward codex-hook install`, then trust the hook in Codex; or `ward run codex` |
| OpenCode 2.4+ | Allow once, Always, Allow repo, Deny (with a reason), a question, a message | `opencode service start` |
| T3 Code | Allow once, Allow repo, Deny (with a reason), a one-question choice, a message (to a running thread: **Steer now** or **Queue for later**) | Open T3 Code |
| Capy (cloud) | A typed reply to a thread that waits for you | `ward capy login` ([below](#capy-setup)) |

Each ask shows the agent's last words before it asked. A file edit also shows its diff.
Sessions in Rex, a terminal that reports each program's status
([protocol](https://www.superlogical.com/rex/docs/build/program-status.md)), show on the panel
too, with no buttons.

### Codex setup

1. Run `ward codex-hook install`. It adds its `PreToolUse` and `PermissionRequest` hooks to
   `~/.codex/hooks.json` (or `$CODEX_HOME/hooks.json`) and backs the file up first.
2. Start `codex`. Choose **Review hooks**, or run `/hooks`.
3. Trust both ward hooks, `ward hook codex --pre-tool` and `ward hook codex`. Codex runs a new
   hook only after you trust it.

Only Codex's terminal UI is answered from the rail. When the rail is down, or cannot show the
request whole, the hook passes at once and Codex's own prompt decides. Otherwise Codex waits up
to 10 minutes for your answer. The model itself may end its turn after about a minute with
"pending your approval". A later Allow still runs the command; the model sees the result on its
next turn.

### Capy setup

Capy's cloud threads show on the rail only after you turn them on:

1. Create an API key at [capy.ai/settings/api](https://capy.ai/settings/api).
2. Run `ward capy login` and paste the key. It does not show as you type. You can also pipe it:
   `pbpaste | ward capy login`.
3. The rail checks the key with Capy, stores it in your login Keychain, and shows Capy threads
   within 30 s. `ward doctor` says `live`, `key rejected` or `off`.

A thread shows when Capy says it needs you, or its last run failed and you have not read it,
and it moved in the last 7 days. Older asks stay in Capy. Its row shows what Capy says the thread
waits on. **Answer…** sends your reply to the thread, queued after any work that started
meanwhile. An ask a reply cannot settle, such as a missing secret, opens Capy instead. A row click opens your threads on capy.ai. Threads
you are in that are working show under Working. The rail asks Capy every 15 s, and waits longer
when Capy says to slow down or does not answer. `ward capy logout` removes the key.

## Install (about 1 minute)

```sh
curl -fsSL https://raw.githubusercontent.com/GabrielCoelhoCruz/ward/main/scripts/install.sh | sh
```

It checks the zip's SHA-256, puts `Ward.app` in `/Applications` and `ward` in `~/.local/bin`,
asks before it adds the Claude Code hooks, the Codex hooks (when `codex` is installed) or a login
item, then opens the app. Run it again to
upgrade. Read it first: [`scripts/install.sh`](scripts/install.sh).

<details>
<summary>Install by hand (about 2 minutes)</summary>

1. Download the zip and unpack the app into `/Applications`:

   ```sh
   curl -fL -o /tmp/ward.zip https://github.com/GabrielCoelhoCruz/ward/releases/download/v0.3.0/ward-0.3.0-macos-arm64.zip
   ditto -x -k /tmp/ward.zip /Applications
   ```

   Or download the zip from the Releases page in a browser, then run
   `ditto -x -k ~/Downloads/ward-0.3.0-macos-arm64.zip /Applications`. If Safari already
   unzipped it, move `~/Downloads/Ward.app` to `/Applications`.

2. Only if you downloaded in a browser, clear the quarantine flag. The app is signed ad hoc,
   not notarized, so macOS otherwise says it cannot verify it.

   ```sh
   xattr -dr com.apple.quarantine "/Applications/Ward.app"
   ```

3. Open the app, and click **Allow** when macOS asks about notifications:

   ```sh
   open "/Applications/Ward.app"
   ```

   The ward icon shows in the menu bar; asks show in the panel under it (the HUD), not on a
   screen edge. Click the icon, or press `⌥⇧Space`, to open the panel. For a strip on the
   screen edge instead, pick it in the icon's menu or pass `--edge left|right`.

4. Put the command on your PATH. The app and the command are one binary.

   ```sh
   mkdir -p ~/.local/bin
   ln -sf "/Applications/Ward.app/Contents/MacOS/ward" ~/.local/bin/ward
   ```

   If `~/.local/bin` is not on your PATH, add `export PATH="$HOME/.local/bin:$PATH"` to
   `~/.zshrc` and open a new terminal.

5. Check what the rail can see:

   ```sh
   ward doctor
   ```

   `ok` works. `FIX` has its fix command on the next line. `--` is a note, such as a tool
   you do not have. It exits 1 only while a `FIX` line remains.

6. Optional, for Claude Code: `ward claude-hook install`. Then start new Claude Code
   sessions. The command adds two hooks to `~/.claude/settings.json` and backs the file up
   first: `PreToolUse` runs `ward hook claude --pre-tool` (the firewall, before every tool
   call) and `PermissionRequest` runs `ward hook claude` (Claude Code's own asks, on the HUD).
   Use `--config DIR` for another config folder.

7. Optional, for the Codex CLI: `ward codex-hook install`. The command adds the same two hooks,
   `PreToolUse` (`ward hook codex --pre-tool`) and `PermissionRequest` (`ward hook codex`), to
   `~/.codex/hooks.json` (or `$CODEX_HOME/hooks.json`) and backs the file up first. Codex runs
   a new hook only after you trust it: at the next `codex` start, choose **Review hooks** (or run
   `/hooks`) and trust both.

To open the rail at login: `ward login-item on`.

</details>

## Global hook setup (optional)

Once you've tried `ward run`, install the hooks globally so every terminal session is guarded automatically:

```sh
ward claude-hook install   # adds PreToolUse + PermissionRequest to ~/.claude/settings.json (backed up first)
ward codex-hook install    # adds PreToolUse + PermissionRequest to ~/.codex/hooks.json (trust once via /hooks)
ward doctor                # verify both hooks per tool, what ward can see, and how to fix any gap
```

Without the HUD, `ward-cli` (`cargo build -p ward-cli`) runs the same firewall and checkpoints on
macOS, Linux or Windows. Under `ward run` in a terminal, a Red Zone call that no HUD answers asks
there instead (`Allow once [y] or Deny [N]?`); `claude -p`, `dontAsk` and CI
runs stay blocked.

Uninstall cleanly anytime:

```sh
ward claude-hook uninstall
ward codex-hook uninstall
ward login-item off
```

## Safety and privacy

- **Local unless you turn a tool API on.** ward talks to OpenCode and T3 Code over loopback, and
  to Claude Code, Codex, Rex and T3 Code through their own commands. The only tool API it can
  reach is Capy's, at api.capy.ai over HTTPS, and only after `ward capy login`. It has no
  telemetry. `ward audit` reads your history on disk and sends nothing.
- **Nothing destructive allowed unseen.** A destructive command takes two presses pinned to one
  request and its exact text, so it never allows a newer one, and it must show whole first. A
  file edit allows only when every line of its own diff is on screen. Text that draws other than
  it reads (a carriage return, a zero-width or right-to-left character) opens the session.
- **Bypass mode is still guarded.** With the `PreToolUse` hook, a Red Zone call in
  `--dangerously-skip-permissions`, auto or `dontAsk` mode is denied when no HUD can answer it.
  Under `ward run` in a terminal, it asks there.
- **Checkpoints stay out of your git.** They live under `refs/ward/checkpoints/*`. Taking one never
  changes your index, `git status`, `git log` or `git stash`. Every undo saves a checkpoint first,
  then puts the files back. What you staged stays staged.
- **Secrets stay in memory.** ward reads OpenCode's password from its `service.json` and never
  prints it. The T3 Code token lasts one hour and is revoked when you quit. The Capy key is in
  your login Keychain; ward holds it in memory only while it runs, and never prints it, logs it
  or passes it on a command line.
- **Hooks.** Claude Code and Codex reach the HUD on a socket with mode 0600, and ward refuses
  other users. When ward is not running, the `PermissionRequest` hook does nothing and the tool's
  own dialog decides. An ask the row cannot show whole (an MCP tool's arguments, a plan, a
  patch over several files) stays in the tool's own dialog.
- **What it writes.** Its own folder `~/Library/Application Support/ward/`, the checkpoint refs,
  and `.ward.toml` only on `ward init`, `ward policy allow` or **Allow repo**. It changes `~/.claude/settings.json`
  only on `claude-hook install` or `uninstall`, Codex's `hooks.json` only on `codex-hook install`
  or `uninstall`, and `~/Library/LaunchAgents/dev.ward.plist` only on `login-item on`.

## FAQ

**Does ward need Accessibility or Input Monitoring access?** No. The shortcuts `⌥⇧↩` and
`⌥⇧Space` use a macOS hot key that needs no permission. macOS asks for two things only:
notifications on first launch, and Automation for your terminal on the first row click.

**What happens when ward is closed?** Safe in-repo work still runs, and checkpoints are still
taken. A Red Zone call in bypass or auto mode is denied. Any other ask goes to the tool's own
prompt. OpenCode and T3 Code ask in their own UI.

**If I ignore the HUD, does my agent wait forever?** No. Claude Code still shows its own dialog in
the terminal, and the first answer wins. Codex waits up to 10 minutes for ward, then shows its
own prompt. OpenCode and T3 Code still show the ask in their own UI.

**Does ward change my Claude Code settings?** Only on `ward claude-hook install` or `uninstall`.
Install adds a `PreToolUse` and a `PermissionRequest` hook and first saves
`~/.claude/settings.json.ward-backup`. `ward run claude` changes nothing.

**Does ward send anything off my Mac?** Only to a tool API you turn on. Today that is Capy:
after `ward capy login`, ward reads your threads from api.capy.ai and sends the replies you type
there. Without it, nothing leaves your Mac.

**Do I need all these tools?** No. Each tool is optional. `ward doctor` shows which ones ward can
see.

## Limits

- macOS 14 or later, Apple silicon zip. Intel can build from source, untested.
- Signed ad hoc, not notarized.
- **Always** is OpenCode only. T3 Code reads an "always" answer as a deny. For Claude Code and
  Codex, **Allow repo** saves the command to the repo's `.ward.toml` instead.
- Codex: only its terminal UI (`codex`) is answered from the rail. `codex exec` keeps its own
  behavior, and Codex threads in T3 Code show through T3 Code. A Codex row takes no typed
  message.
- A typed message to Claude Code needs an idle session in Ghostty, Rex or iTerm2. Terminal.app
  is refused: its `do script` presses Enter at once, so the rail cannot check first.
- iTerm2 jumps and typing are covered by unit tests only. Ghostty, Rex and Terminal.app were
  tested live.
- A question with more than four options, or a form with several fields, opens the session.
- The rail reads tools on this Mac only.

## Troubleshooting

Run `ward doctor` first. Each gap has its fix on the next line.

- **`OpenCode offline`.** Run `opencode service start`. The rail reconnects by itself.
- **A row click opens nothing.** Allow Ward under System Settings, Privacy & Security,
  Automation, for your terminal. macOS asks once on the first jump.
- **No notification.** Turn on notifications for Ward in System Settings, Notifications.
- **The Claude hook runs an old binary.** You moved the app. Run `ward claude-hook
  install` again.
- **Codex asks in the terminal, not on the rail.** Codex skips a hook you have not trusted.
  Run `/hooks` in Codex and trust both ward hooks (`ward hook codex --pre-tool` and `ward hook
  codex`). After `ward codex-hook install` points the hooks at a moved app, trust them again.

## Uninstall (under 1 minute)

1. Click **Quit ward** in the menu bar icon's menu.
2. Remove the Claude Code hook: `ward claude-hook uninstall` (add `--config DIR` for each
   other folder). Remove the Codex hook: `ward codex-hook uninstall`.
3. Stop the login item: `ward login-item off`.
4. Delete the app, the command and the settings:

   ```sh
   rm -rf "/Applications/Ward.app" ~/.local/bin/ward "$HOME/Library/Application Support/ward"
   ```

Step 2 keeps `~/.claude/settings.json.ward-backup` and `~/.codex/hooks.json.ward-backup`, your
settings from before the first install. Delete them when you no longer need them.

## Build from source

You need the Xcode command line tools and Rust (tested with 1.100.1 on macOS 27.2). The first
build downloads Rune and takes about 3 minutes.

```sh
git clone https://github.com/GabrielCoelhoCruz/ward && cd ward
scripts/check          # clippy -D warnings, cargo test --workspace
scripts/bundle.sh      # dist/Ward.app and dist/ward-<version>-macos-<arch>.zip
ditto "dist/Ward.app" "/Applications/Ward.app"
```

Then follow install steps 3 to 7. Without the HUD, `cargo build -p ward-cli` builds the firewall
and checkpoints alone, on macOS, Linux or Windows. A debug build renders demo scenes headless,
with no screen: `cargo build -p ward-app && ./target/debug/ward --list-scenes`, then
`./target/debug/ward --scene hud --snap out.png`. `scripts/media/render.sh` renders the hero
and social preview in `media/` this way.

### The Blood port is not protection

`blood/` holds an experimental port of ward to the Blood language. It has known holes: it can let
dangerous commands run that the Rust version stops, and the project's checks do not build or test
it. Do not use it to guard an agent. Every release and every command in this README is the Rust
version.

## Architecture

- `crates/ward-core`: pure cross-platform model — threat analyzer (`risk.rs`), `.ward.toml` policy engine (`policy.rs`), `PreToolUse` protocol (`pre_tool.rs`), shadow git checkpoints (`checkpoint.rs`), ephemeral runner (`runner.rs`), `audit_v2.rs`, board state & tool parsers. Zero extra dependencies beyond `serde`/`serde_json`.
- `crates/ward-cli`: the `PreToolUse` firewall (`policy_eval.rs`) and the shared commands (`run`, `init`, `policy`, `checkpoint(s)`, `undo`, `diff`), plus a standalone `ward-cli` binary with no HUD. Depends only on `ward-core` and `serde_json`, so it builds on macOS, Linux and Windows.
- `crates/ward-app`: native Rune HUD/rail, Unix hook server (plugged into `ward-cli` as the escalation), live feeds (Claude Code, Codex, OpenCode, T3 Code, Rex, Capy), terminal jumps, and CLI.

## Credits

The edge rail layout took inspiration from [Gsimone's Rune dock](https://x.com/Gsimone/status/2128869273879863520) and the fire shader from [thdxr's Rune demo](https://x.com/thdxr/status/2118582237738234338). Theme tokens come from OpenCode's Rune theme; [OpenMono](https://openmono.com) ships under SIL OFL 1.1 (`assets/fonts/openmono/OFL.txt`). Code is MIT ([LICENSE](LICENSE)).
