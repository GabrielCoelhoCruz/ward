# Contributing

Ward is an early public preview. Open an issue before you start substantial work, so we can agree
on the change first.

## Before Changing Code

Read [AGENTS.md](AGENTS.md) and [SECURITY.md](SECURITY.md). Keep changes small and keep these
priorities:

- never let the rail allow something the user did not see;
- fail closed: when the rail is unsure, offer **Open session** or leave the tool's own dialog;
- keep tokens and session text out of logs, files and screenshots;
- use throwaway folders and sessions for live tests, and delete them after.

## Quality

Run `scripts/check`. Add a behavior test for each change, written before the code. Update the
README when controls, setup, paths, privacy or limits change.

## Changes And Review

Explain what users see, the safety impact, the tests you ran and any live test. Do not attach
screenshots or logs that show private session text, project names or paths.
