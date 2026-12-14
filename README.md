# ward

**Answer your coding agents from one rail. Nothing gets allowed unseen.**

For Claude Code, the Codex CLI, OpenCode and T3 Code, on macOS. Free and open source (MIT).

```sh
curl -fsSL https://raw.githubusercontent.com/GabrielCoelhoCruz/ward/main/scripts/install.sh | sh
```

Then run `ward try`: a demo ask shows on the rail. It runs nothing.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="media/hero-light.png">
  <img src="media/hero-dark.png" alt="A Mac desktop with two blurred windows. On the right screen edge, the ward panel is open: 4 need you, with one waiting ask each from OpenCode (bun test), T3 Code (rm -rf target/debug/incremental), Claude Code (cargo test) and Codex (rm -rf target && git reset --hard), each with Allow once and Deny.">
</picture>

<table><tr>
<td><img src="media/strip-dark.png" width="48" alt="The closed strip: 4 waiting, the oldest for 1m, one glyph per session"></td>
<td>

ward is a thin rail on the edge of your Mac's screen. Closed, it is a strip that counts the
asks that wait and shows how long the oldest has waited. Point at it and the panel opens over
your windows, with every waiting ask from every tool in one list. Answer one, and the agent
goes on.

</td>
</tr></table>

**What ward never does:** send data off your Mac (except to a tool API you turn on, like Capy),
collect telemetry, allow a request you did not see, or ask for Accessibility or Input Monitoring access. Details in
[Safety and privacy](#safety-and-privacy).

## Try it in 30 seconds

1. Install with the line above. The installer opens the app.
2. Run `ward try`. A demo ask, labelled DEMO, shows on the rail.
3. Point at the strip on the right screen edge. The panel opens.
4. Click **Review** to unfold the ask, then **Allow once** and **Yes, allow** while the row burns. Or click **Deny**, or the speech bubble to deny with a reason.

The demo's answer goes to no tool and runs nothing. The menu bar icon's **Show a demo ask** and
the empty panel's button do the same.

## Dangerous commands catch fire

<a href="media/ward-burns.mp4"><img src="media/ward-burns.gif" width="400" alt="A real OpenCode session asks to run rm -rf target && git reset --hard. Allow once arms the rail row and it catches fire. A typed reason, use cargo clean, keep my changes, denies it with a shockwave, and the agent runs cargo clean instead."></a>

Arm Allow once on a destructive command and its row burns until you confirm, or it disarms
after 3 s. Deny with a reason puts the fire out, and the agent changes its plan. One real take,
no cuts ([MP4](media/ward-burns.mp4)). Destructive commands never offer **Always**. Under Reduce
Motion the row gets a still red border instead.

### What burns

ward reads the command the way a shell splits it, so quoted text stays text. Every row below is
a case in the tests of [`risk.rs`](crates/ward-core/src/risk.rs).

| Burns | Does not burn | Why |
|---|---|---|
| `rm -rf target`, `rm -r`, `rm --recursive` | `rm -f notes.txt` | Only a recursive delete burns. |
| `find . -name '*.o' \| xargs rm -rf` | `echo "rm -rf /"` | A command anywhere in a chain counts. Quoted text is not a command. |
| `bash -c "rm -rf target"`, `sudo rm notes.txt` | `grep -rn "rm -rf" src` | `sh -c`, `sudo`, `env` and `nohup` do not hide the command. |
| `git push --force`, `git push -f origin main` | `git push --force-with-lease` | A lease push stops when the remote changed. |
| `git reset --hard` | `git reset --soft HEAD~1` | A soft reset keeps your changes. |
| `git clean -fdx` | `git clean -n` | `-n` only lists files. |
| `psql -c "DROP TABLE users"` | `cat drop_table.sql` | An SQL client runs its text; `cat` does not. |
| `chmod -R 777 .`, `mkfs.ext4 /dev/sdb1`, `dd if=image.iso of=/dev/disk2` | `chmod -R 755 .`, `chmod 777 script.sh` | Only a recursive 777, a new file system or a write to a device. |

## `ward audit`

`ward audit` counts the destructive commands that your agents ran or asked for, from the local
history of Claude Code and OpenCode. It only reads and sends nothing. By default it prints counts,
not commands or paths. Add `--days N` (default 30), `--json`, or `--examples` to list each
command, with home written as `~`.

An illustrative run, from the test fixture in
[`crates/ward-core/src/audit.rs`](crates/ward-core/src/audit.rs), not real numbers:

```text
ward audit · last 30 days · 3 sessions · 5 shell commands

tool          commands  destructive   no ask  allowed   denied  blocked  unknown
Claude Code          4            3        2        0        1        0        0
OpenCode             1            1        0        0        0        0        1

top kinds: rm -r ×2 · git push --force ×1 · git reset --hard ×1
no ask: ran with no prompt (bypass, auto mode, allow rule). blocked: a rule, hook or classifier stopped it.

read 3 files (2.4 MB) in 1.2 s

ward would have set 4 of these on fire. github.com/GabrielCoelhoCruz/ward
```

**No ask** is the column to read: those commands ran before anyone saw them. Codex history is not
read yet; the audit says so in a note.

## Burn receipt

After you deny a destructive command, its row offers **Copy receipt** for about 30 s. It puts a
1200x630 image of the command and your reason on the clipboard, with home written as `~` and the
project by name only. Nothing is saved or sent; you paste it where you like.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="media/receipt-light.png">
  <img src="media/receipt-dark.png" width="600" alt="A burn receipt: An agent tried to run this, rm -rf target && git reset --hard on fire, then Denied, use cargo clean, keep my changes, and caught by ward.">
</picture>

This receipt comes from the demo ask (`cargo run -p ward-app --example receipt -- dark out.png`).

## Tools

| Tool | You answer from the rail | Setup |
|---|---|---|
| Claude Code | Allow once, Deny (with a reason), a one-question choice, a message to an idle session | `ward claude-hook install` |
| Codex CLI | Allow once, Deny (with a reason), for shell commands and one-file patches | `ward codex-hook install`, then trust the hook in Codex |
| OpenCode 2.4+ | Allow once, Always, Deny (with a reason), a question, a message | `opencode service start` |
| T3 Code | Allow once, Deny (with a reason), a one-question choice, a message | Open T3 Code |
| Capy (cloud) | A typed reply to a thread that waits for you | `ward capy login` ([below](#capy-setup)) |

Each ask shows the agent's last words before it asked. A file edit also shows its diff.
Sessions in Rex, a terminal that reports each program's status
([protocol](https://www.superlogical.com/rex/docs/build/program-status.md)), show on the rail
too, with no buttons. The release zip is for Apple silicon (arm64).

### Codex setup

1. Run `ward codex-hook install`. It adds one hook to `~/.codex/hooks.json` (or
   `$CODEX_HOME/hooks.json`) and backs the file up first.
2. Start `codex`. Choose **Review hooks**, or run `/hooks`.
3. Trust `ward hook codex`. Codex runs a new hook only after you trust it.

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
asks before it adds the Claude Code hook, the Codex hook (when `codex` is installed) or a login
item, then opens the app. Run it again to
upgrade. Read it first: [`scripts/install.sh`](scripts/install.sh).

<details>
<summary>Install by hand (about 2 minutes)</summary>

1. Download the zip and unpack the app into `/Applications`:

   ```sh
   curl -fL -o /tmp/ward.zip https://github.com/GabrielCoelhoCruz/ward/releases/download/v0.2.1/ward-0.2.1-macos-arm64.zip
   ditto -x -k /tmp/ward.zip /Applications
   ```

   Or download the zip from the Releases page in a browser, then run
   `ditto -x -k ~/Downloads/ward-0.2.1-macos-arm64.zip /Applications`. If Safari already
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

   A thin strip shows on the right edge, and a ring icon shows in the menu bar.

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
   sessions. The command adds one hook to `~/.claude/settings.json` and backs the file up first.
   Use `--config DIR` for another config folder.

7. Optional, for the Codex CLI: `ward codex-hook install`. The command adds one hook to
   `~/.codex/hooks.json` (or `$CODEX_HOME/hooks.json`) and backs the file up first. Codex runs
   a new hook only after you trust it: at the next `codex` start, choose **Review hooks** (or run
   `/hooks`) and trust `ward hook codex`.

To open the rail at login: `ward login-item on`.

</details>

## Daily use

<picture>
  <source media="(prefers-color-scheme: light)" srcset="media/review-flow-light.png">
  <img src="media/review-flow-dark.png" alt="Three frames: a Claude Code edit with Review, then its diff unfolded with Allow once, then Allow once turned into Yes, allow">
</picture>

- **Open the panel.** Rest the pointer on the strip, or click the menu bar icon.
- **Open a session.** Click its row. The rail focuses its terminal tab in Ghostty 1.4+, Rex,
  iTerm2 or Terminal.app, or opens the thread in T3 Code. `⌥⇧Space` opens the oldest wait.
- **Allow a command.** Click **Allow once**. It turns into **Yes, allow** for 3 s. Click again.
- **Review first.** When the rail cuts a long command or hides a diff, the button says
  **Review**. The first click unfolds the full text. When the ask is taller than the panel, the
  button stays **Review**: each click scrolls to the part you have not seen, and Allow once
  comes once all of it has shown.
- **Allow a file edit.** Allow works only when the edit's own diff shows every added and
  removed line. A diff the rail cannot match to the request, or one too long for the row, makes
  the button **Open session**, which opens the session.
- **Keyboard.** `⌥⇧↩` (or **Answer oldest request** in the menu) opens a card for the oldest
  ask. `⇥` moves, `↩` presses, `⎋` closes and gives the keys back. After each answer the card
  moves to the next oldest ask, until none is left. The card follows the same rules as the row,
  so each ask needs its own two presses. When the ask is taller than the card, its Allow says
  **Review**: each `↩` scrolls to the part you have not seen, and Allow comes once all of it has
  shown. The rail itself never takes the keyboard from your editor.
- **Finished runs.** When a session that worked for 2 min or more stops, a notification says
  `<title> finished` with the agent's last words. Click it to open the session.
- **Deny.** One click. Or click the speech bubble next to Deny, type what the agent should do
  instead, and press `↩`. The agent gets your text.
- **Share a near miss.** After you deny a destructive command, **Copy receipt** puts its
  [burn receipt](#burn-receipt) on the clipboard.
- **Message a session.** Hover a row, click the speech bubble, type, press `↩`.
- **Settings.** Right-click the menu bar icon: alerts, left or right edge, quit, and
  **Allow routine commands in one click** (off by default; only known read-only and test
  commands such as `git status` or `cargo test` with known flags, never Always or file edits.
  A test command still runs your project's own test code).

<picture>
  <source media="(prefers-color-scheme: light)" srcset="media/deny-reason-light.png">
  <img src="media/deny-reason-dark.png" alt="Two frames: a burning rm -rf row with a reason typed in the box, then the shockwave as the deny goes out">
</picture>

Deny with a reason on a burning row: the reason goes to the agent, and a shockwave puts the
fire out. See [What burns](#what-burns).

<table><tr>
<td><img src="media/strip-dark.png" width="48" alt="The closed strip: a count of 4, the oldest waited 1m, one pixel glyph per session"></td>
<td><img src="media/empty-light.png" width="364" alt="The empty panel: All clear, the live tools named, and Show a demo ask"></td>
<td><img src="media/stale-light.png" width="364" alt="An offline feed: No live asks, the chip OpenCode offline 30s, rows dimmed with no buttons"></td>
</tr></table>

The closed strip shows one glyph per session. Under the count, it shows how long the oldest
ask has waited (`45s`, `7m`, `2h`). After 5 min the count, the age and that glyph turn amber.
A feed that goes down shows one chip, `OpenCode offline 30s`, dims its rows and removes their buttons. Light and dark follow macOS. Each image in
[`media/`](media/) has a light and a dark copy.

## Safety and privacy

- **Local unless you turn a tool API on.** The rail talks to OpenCode and T3 Code over loopback,
  and to Claude Code, Rex and T3 Code through their own commands. The only tool API it can reach
  is Capy's, at api.capy.ai over HTTPS, and only after `ward capy login`. It has no telemetry.
- **Nothing allowed unseen.** Allow needs two clicks, pinned to one request, so it never allows
  a newer one. A cut command must unfold first. A file edit allows only when every changed line
  of its own diff is on screen. Allow comes only after every line of the ask has been in view.
- **Secrets stay in memory.** The rail reads OpenCode's password from its `service.json` and
  never prints it. The T3 Code token lasts one hour and is revoked when you quit. The Capy key
  is in your login Keychain; the rail holds it in memory only while it runs, and never prints it,
  logs it or passes it on a command line.
- **Claude Code hook.** It reaches the rail on a socket with mode 0600, and the rail refuses
  other users. When the rail is not running, the hook does nothing and Claude's own dialog
  decides. That dialog still shows in the terminal, and the first answer wins. An ask the row
  cannot show whole (an MCP tool's arguments, a plan, a command outside the sandbox) stays in
  Claude's dialog only.
- **Codex hook.** The same socket and checks. Codex shows its own prompt only after the hook
  ends, so the hook passes at once when the rail is not running, when the session is not
  Codex's terminal UI, or when the rail cannot show the request whole (another tool, a patch
  over several files, a diff too long for the row). Otherwise it waits up to 10 minutes for your
  answer, and Codex's status line says `Waiting for your answer in ward`. Then Codex's own prompt
  decides.
- **Light polling.** Claude Code's session files are checked every 500 ms with no process
  started. `claude agents` runs only when they change, plus a safety read every 30 s, or every
  300 s while nothing changes.
- **What it writes.** Its own folder `~/Library/Application Support/ward/`. It changes
  `~/.claude/settings.json` only on `claude-hook install` or `uninstall`, Codex's `hooks.json`
  only on `codex-hook install` or `uninstall`, and
  `~/Library/LaunchAgents/dev.ward.plist` only on `login-item on`.

## FAQ

**Does ward need Accessibility or Input Monitoring access?** No. The shortcuts `⌥⇧↩` and
`⌥⇧Space` use a macOS hot key that needs no permission. macOS asks for two things only:
notifications on first launch, and Automation for your terminal on the first row click.

**What happens when ward is closed?** Each tool works as before. The Claude Code and Codex hooks
do nothing, and each tool's own prompt decides. OpenCode and T3 Code ask in their own UI.

**If I ignore the rail, does my agent wait forever?** No. Claude Code still shows its own dialog
in the terminal, and the first answer wins. Codex waits up to 10 minutes for the rail, then shows
its own prompt. OpenCode and T3 Code still show the ask in their own UI.

**What does "Allow routine commands in one click" allow?** Only known read-only and test
commands with known flags, such as `git status` or `cargo test`. It is off by default. It never
covers file edits, **Always**, `sudo`, redirects, `$` expansion or a program path.

**Does ward change my Claude Code settings?** Only when you run `ward claude-hook install` or
`uninstall`. Install adds one `PermissionRequest` hook and first saves
`~/.claude/settings.json.ward-backup`.

**Does ward send anything off my Mac?** Only to a tool API you turn on. Today that is Capy:
after `ward capy login`, the rail reads your threads from api.capy.ai and sends the replies you
type there. Without it, nothing leaves your Mac.

**Do I need all these tools?** No. Each tool is optional. `ward doctor` shows which ones the
rail can see.

## Limits

- macOS 14 or later, Apple silicon zip. Intel can build from source, untested.
- Signed ad hoc, not notarized.
- **Always** is OpenCode only. T3 Code reads an "always" answer as a deny, and the rail saves
  no Claude Code or Codex rules.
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
  Run `/hooks` in Codex and trust `ward hook codex`. After `ward codex-hook install` points the
  hook at a moved app, trust it again.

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
cargo test --workspace
scripts/bundle.sh      # dist/Ward.app and dist/ward-<version>-macos-<arch>.zip
ditto "dist/Ward.app" "/Applications/Ward.app"
```

Then follow install steps 3 to 7. A debug build renders demo scenes headless, with no screen:
`cargo build -p ward-app && ./target/debug/ward --list-scenes`, then
`./target/debug/ward --scene stakes --snap out.png`. `scripts/media/render.sh` renders every
still in `media/` this way.

- `crates/ward-core`: the state model, each tool's parser and the replies. No UI, no I/O.
- `crates/ward-app`: the Rune overlays, feeds, terminal jumps, `doctor` and the shaders.
- `scripts/`: `install.sh`, `bundle.sh`, `make-icon.sh` and `media/` (the README images).

## Credits

The edge idea comes from [Gsimone's Rune dock](https://x.com/Gsimone/status/2128869273879863520).
The fire follows [thdxr's Rune demo](https://x.com/thdxr/status/2118582237738234338). The look
uses OpenCode's theme from the Rune repo. [OpenMono](https://openmono.com) by Anomaly ships in
`assets/fonts/openmono/` under the SIL OFL 1.1 (`OFL.txt`). The code is MIT ([LICENSE](LICENSE)).
