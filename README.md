# ward

**Answer your coding agents from the edge of your screen.**

A thin rail on your Mac's screen edge watches your Claude Code, Codex, OpenCode and T3 Code
sessions and answers what they ask. Allow a dangerous command and its row catches fire. Built with
[Rune](https://github.com/anomalyco/rune).

<a href="media/ward-burns.mp4"><img src="media/ward-burns.gif" width="400" alt="A real OpenCode session asks to run rm -rf target && git reset --hard. Allow once arms the rail row and it catches fire. A typed reason, use cargo clean, keep my changes, denies it with a shockwave, and the agent runs cargo clean instead."></a>

The row burns, then Deny with a reason puts the fire out and the agent changes its plan. One real
take, no cuts ([MP4](media/ward-burns.mp4)).

| Tool | You answer from the rail | Setup |
|---|---|---|
| Claude Code | Allow once, Deny (with a reason), a one-question choice, a message to an idle session | `ward claude-hook install` |
| Codex CLI | Allow once, Deny (with a reason), for shell commands and one-file patches | `ward codex-hook install` |
| OpenCode 2.4+ | Allow once, Always, Deny (with a reason), a question, a message | `opencode service start` |
| T3 Code | Allow once, Deny (with a reason), a one-question choice, a message | Open T3 Code |

Each ask shows the agent's last words before it asked. A file edit also shows its diff. Rex
sessions show on the rail too, with no buttons. macOS only. The release zip is for Apple
silicon (arm64).

**What ward never does:** send data off your Mac, collect telemetry, allow a request you did not
see, or ask for Accessibility or Input Monitoring access. Details in
[Safety and privacy](#safety-and-privacy).

## Install (about 1 minute)

```sh
curl -fsSL https://raw.githubusercontent.com/GabrielCoelhoCruz/ward/main/scripts/install.sh | sh
```

It checks the zip's SHA-256, puts `Ward.app` in `/Applications` and `ward` in `~/.local/bin`,
asks before it adds the Claude Code hook or a login item, then opens the app. Run it again to
upgrade. Read it first: [`scripts/install.sh`](scripts/install.sh).

Then run `ward try`. A demo ask, labelled DEMO, shows on the rail: review it, arm Allow and see
it burn, or deny it with a reason. Its answer goes to no tool and runs nothing. The menu bar
icon's **Show a demo ask** and the empty panel's button do the same.

<details>
<summary>Install by hand (about 2 minutes)</summary>

1. Download the zip and unpack the app into `/Applications`:

   ```sh
   curl -fL -o /tmp/ward.zip https://github.com/GabrielCoelhoCruz/ward/releases/download/v0.1.0/ward-0.1.0-macos-arm64.zip
   ditto -x -k /tmp/ward.zip /Applications
   ```

   Or download the zip from the Releases page in a browser, then run
   `ditto -x -k ~/Downloads/ward-0.1.0-macos-arm64.zip /Applications`. If Safari already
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

<img src="media/review-flow-dark.png" alt="Three frames: a Claude Code edit with Review, then its diff unfolded with Allow once, then Allow once turned into Confirm?">

- **Open the panel.** Rest the pointer on the strip, or click the menu bar icon.
- **Open a session.** Click its row. The rail focuses its terminal tab in Ghostty 1.4+, Rex,
  iTerm2 or Terminal.app, or opens the thread in T3 Code. `⌥⇧Space` opens the oldest wait.
- **Allow a command.** Click **Allow once**. It turns into **Confirm?** for 3 s. Click again.
- **Review first.** When the rail cuts a long command or hides a diff, the button says
  **Review**. The first click unfolds the full text. Then Allow once works as above.
- **Allow a file edit.** Allow works only when the edit's own diff shows every added and
  removed line. A diff the rail cannot match to the request, or one too long for the row, makes
  the button **Open session**, which opens the session.
- **Keyboard.** `⌥⇧↩` (or **Answer oldest request** in the menu) opens a card for the oldest
  ask. `⇥` moves, `↩` presses, `⎋` closes and gives the keys back. After each answer the card
  moves to the next oldest ask, until none is left. The card follows the same rules as the row,
  so each ask needs its own two presses. The rail itself never takes the keyboard from your editor.
- **Finished runs.** When a session that worked for 2 min or more stops, a notification says
  `<title> finished` with the agent's last words. Click it to open the session.
- **Deny.** One click. Or click the speech bubble next to Deny, type what the agent should do
  instead, and press `↩`. The agent gets your text.
- **Share a near miss.** After you deny a destructive command, its row offers **Copy receipt**
  for about 10 s. It puts a 1200x630 image of the command and your reason on the clipboard, with
  home written as `~` and the project by name only. Nothing is saved or sent; you paste it.
- **Message a session.** Hover a row, click the speech bubble, type, press `↩`.
- **Settings.** Right-click the menu bar icon: alerts, left or right edge, quit, and
  **Allow routine commands in one click** (off by default; only known read-only and test
  commands such as `git status` or `cargo test` with known flags, never Always or file edits.
  A test command still runs your project's own test code).

<img src="media/deny-reason-dark.png" alt="Two frames: a burning rm -rf row with a reason typed in the box, then the shockwave as the deny goes out">

**The dangerous one burns.** Arm Allow once on `rm -rf`, `git reset --hard`, `git push --force`,
`DROP TABLE` and similar, and the row catches fire until you confirm, or it disarms after 3 s. Deny, with or
without a reason, puts it out with a shockwave. Those commands never offer **Always**. Under
Reduce Motion the row gets a still red border instead.

<table><tr>
<td><img src="media/strip-dark.png" width="36" alt="The closed strip: a count of 3 and one pixel glyph per session"></td>
<td><img src="media/empty-light.png" width="364" alt="The empty panel: All clear, a dot grid, No active or recent sessions"></td>
<td><img src="media/stale-light.png" width="364" alt="A stale feed: rows dimmed, last seen 30s, no buttons"></td>
</tr></table>

The closed strip shows one glyph per session. Under the count, it shows how long the oldest
ask has waited (`45s`, `7m`, `2h`). After 5 min the count, the age and that glyph turn amber. A feed that goes down dims its rows to `last
seen 30s` and removes their buttons. Light and dark follow macOS. Each image in
[`media/`](media/) has a light and a dark copy.

## Safety and privacy

- **Local only.** The rail talks to OpenCode and T3 Code over loopback, and to Claude Code, Rex
  and T3 Code through their own commands. It sends nothing off your Mac and has no telemetry.
- **Nothing allowed unseen.** Allow needs two clicks, pinned to one request, so it never allows
  a newer one. A cut command must unfold first. A file edit allows only when every changed line
  of its own diff is on screen.
- **Secrets stay in memory.** The rail reads OpenCode's password from its `service.json` and
  never prints it. The T3 Code token lasts one hour and is revoked when you quit.
- **Claude Code hook.** It reaches the rail on a socket with mode 0600, and the rail refuses
  other users. When the rail is not running, the hook does nothing and Claude's own dialog
  decides. That dialog still shows in the terminal, and the first answer wins.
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

**Do I need all these tools?** No. Each tool is optional. `ward doctor` shows which ones the
rail can see.

## Limits

- macOS only, Apple silicon zip. Intel can build from source, untested.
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

- **`OpenCode stale`.** Run `opencode service start`. The rail reconnects by itself.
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

Step 2 keeps `~/.claude/settings.json.ward-backup`, your settings from before the first
install. Delete it when you no longer need it.

## Build from source

You need the Xcode command line tools and Rust (tested with 1.100.1 on macOS 27.2). The first
build downloads Rune and takes about 3 minutes.

```sh
git clone https://github.com/GabrielCoelhoCruz/ward && cd ward
cargo test --workspace
scripts/bundle.sh      # dist/Ward.app and dist/ward-<version>-macos-<arch>.zip
ditto "dist/Ward.app" "/Applications/Ward.app"
```

Then follow install steps 3 to 6. A debug build renders demo scenes headless, with no screen:
`cargo build -p ward-app && ./target/debug/ward --list-scenes`, then
`./target/debug/ward --scene stakes --snap out.png`.

- `crates/ward-core`: the state model, each tool's parser and the replies. No UI, no I/O.
- `crates/ward-app`: the Rune overlays, feeds, terminal jumps, `doctor` and the shaders.
- `scripts/`: `bundle.sh` and `make-icon.sh`.

## Credits

The edge idea comes from [Gsimone's Rune dock](https://x.com/Gsimone/status/2128869273879863520).
The fire follows [thdxr's Rune demo](https://x.com/thdxr/status/2118582237738234338). The look
uses OpenCode's theme from the Rune repo. [OpenMono](https://openmono.com) by Anomaly ships in
`assets/fonts/openmono/` under the SIL OFL 1.1 (`OFL.txt`). The code is MIT ([LICENSE](LICENSE)).
