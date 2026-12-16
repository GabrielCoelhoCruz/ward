# Security Policy

## Project Status

Ward is an early public preview with no guaranteed security maintenance window.

## Reporting A Vulnerability

Do not open a public issue for a suspected vulnerability. Use the repository's **Security >
Report a vulnerability** flow, or contact the owner privately.

Include the ward version or commit, the macOS version and architecture, the impact and a minimal
reproduction. Redact session text, project names and local paths that the report does not need.

## Scope Notes

- Ward approves actions in coding agents, so a bug that allows an action the user did not see is
  a security bug.
- The Claude Code hook talks to the rail over a Unix socket with mode 0600, in a 0700 folder. The
  rail checks the peer's user id and refuses other users.
- The OpenCode password is read from OpenCode's own service file and never printed. The T3 Code
  token lives in memory for up to one hour and is revoked on Quit.
- There is no telemetry and no network access beyond loopback, the tools' own command lines and
  the tool APIs the user turns on. Capy is the one such API today: HTTPS to api.capy.ai only, off
  until `ward capy login`. Its key lives in the login Keychain and in the rail's memory, never in
  argv, logs, error text or files. `ward capy logout` removes it; the running rail stops calling
  Capy within 30 s.
- `WARD_TRACE=<file>` writes timings with ids, kinds and text lengths, never what an ask says.
