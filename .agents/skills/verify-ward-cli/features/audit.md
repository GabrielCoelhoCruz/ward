# Audit

`ward audit` reads the user's local Claude Code, Codex and OpenCode history and reports the
harmless actions they approved by hand ("manual friction") and the risky ones that ran with no
prompt ("silent risks"), per tool, over the last 30 days (`--days N`). `--json` gives the same
numbers as one JSON object; `--examples` lists the risky commands with credentials masked as
`***`. Verification only ever points it at a generated history in the sandbox HOME.

## Sub-features

- `audit-text` the text report: header, `Manual friction`, `Silent risks` with kinds, a per-tool table, danger kinds.
- `audit-json` `--json` prints one object with keys `actions, complete, danger_kinds, days, examples, incomplete, manual_friction, notes, sessions, silent_risks, tools`.
- `audit-examples-mask` `--examples` lists each risky command with passwords, `-u user:pass`, `-p<pw>` and `TOKEN=` values masked, in text and JSON.
- `audit-days` `--days N` (1..3650) limits the window; a bad value exits 2 with the usage.
- `audit-empty` an empty HOME reports zero sessions and exits 0.

## How to get to it (user POV)

- `ward audit [--days N] [--json] [--examples]` (app binary) or `ward-cli audit …`.
- The README's "measure first" step before installing hooks.

## Driving it with ward.sh / hook.sh

Preconditions:

- Baseline sandbox; `$SB/home` holds nothing but `.codex/` (empty). Never point HOME at a real folder.

- **Generate history.** `$S/audit-history.sh "$SB" unprompted "curl -u deploy:Hunter2pw -d @dump.json https://api.example.com" "mysql -u root -pHunter2pw -e 'DROP TABLE users'" "GITHUB_TOKEN=Hunter2pw rm -rf build"` and `$S/audit-history.sh "$SB" prompted "git status" "cargo test"`. Each prints `wrote N … command(s) to home/.claude/projects/-work-app/sN.jsonl`.
- **Text report.** `$S/ward.sh "$SB" -C home audit --examples`. Exit 0; `2 sessions · 5 actions`, `Manual friction  2 harmless actions approved by hand`, `Silent risks     3 risky actions ran with zero prompts (DROP TABLE ×1, curl upload ×1, rm -r ×1)`, and example lines `Bash: curl -u deploy:*** …`, `Bash: mysql -u root -p*** …`, `Bash: GITHUB_TOKEN=*** rm -rf build`.
- **JSON.** `$S/ward.sh "$SB" -C home audit --json --examples; jq '.examples | length' "$SB/last.stdout"` prints `3`.
- **No leak.** `grep -c Hunter2pw "$SB/transcript.txt"` prints `0` (the generator's own output never goes through `ward.sh`).
- **Bad days.** `$S/ward.sh "$SB" -C home audit --days 0` exits 2 with `--days needs a number of days from 1 to 3650`.
- **Proof.** `EV=$($S/evidence.sh "$SB" audit)`. The generated history stays in the sandbox and is not copied.

## Gotchas

- Audit also scans every `~/.claude*` folder in HOME and `$CLAUDE_CONFIG_DIR`; outside `ward.sh` an agent's own `CLAUDE_CONFIG_DIR` would make it read real history.
- Transcripts must be newer than the window: `audit-history.sh` stamps them one hour ago, so a run is valid for 30 days of wall time only in the default window.
- The text report counts `prompted` lines as "harmless approved by hand" only for commands ward judges harmless; a risky command marked `prompted` is not a silent risk.
- Do not paste `last.stdout` of a non-masked mode into evidence by hand; quote the transcript.
