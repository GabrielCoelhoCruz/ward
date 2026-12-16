---
name: verify-firewall-formal
description: Exhaustive check of ward's PreToolUse firewall (a Red Zone call never runs unseen, deny beats allow, a repo's .ward.toml never loosens the user's policy, only the user's own file waives Red Zone, checkpoint before change). Run scripts/verify-formal before merging any change to policy_eval.rs, pre_tool.rs, policy.rs, checkpoint.rs, claude_hook.rs or risk.rs, and when asked whether the firewall can let a call through.
---

# Verify the firewall

`scripts/verify-formal` runs the real `PreToolUse` hook (`evaluate_claude_pre_tool`,
`evaluate_codex_pre_tool`) over every combination in a fixed finite domain, with real policy
files, real git repositories and real shadow checkpoints. Only two things are stand-ins: the rail
(an `Escalate` callback that returns a fixed answer) and `/dev/tty` (a file that holds the typed
answer). Within the domain below the check is complete: every combination is run, none is
sampled. It is not a proof for every possible command string or policy file.

The check lives in `verify/firewall/firewall.rs`, built as the `verify_firewall` test target of
`ward-cli` (`crates/ward-cli/Cargo.toml`). It is `#[ignore]`d, so `cargo test` and
`scripts/check` skip it, and it never reaches a release build.

## Does my change touch it?

Run this. Any output means rerun the check before you merge:

```sh
git diff --stat d6d98f43f82f6d9bd1cb9c5bb588d8caf3ff4e5c -- crates/ward-cli/src/policy_eval.rs crates/ward-core/src/pre_tool.rs crates/ward-core/src/policy.rs crates/ward-core/src/checkpoint.rs crates/ward-core/src/claude_hook.rs crates/ward-core/src/risk.rs crates/ward-cli/src/commands.rs
```

## Run it

```sh
scripts/verify-formal                 # report on stdout, exit 0 only when every property holds
scripts/verify-formal --log FILE      # also keep the report in FILE
```

It builds `ward-cli` tests in release mode and prints progress (`verify: N hook runs`) on stderr,
then one `PASS`/`FAIL` line per property, with the number of checks, and for a failure the first
counterexample per call. 69,120 hook runs, almost all of it time spent in git. Measured at the
sync commit: 6.5 to 9.5 min wall time on a 15-core Mac under a load average of 100 to 200 from
other jobs (`verify/evidence/after.log`); expect less on an idle machine. Run it in the
background if your tool call limit is 10 minutes.

## The properties

Each is checked on every row where it applies. A failure prints the row in the code's words.

- **P1 red-zone-never-unseen.** A Red Zone call never runs without a person's answer. Harm: an
  agent in bypass, auto, `dontAsk` or Codex deletes work, leaks a secret or writes outside the
  repo with no one seeing it. "Runs" means: Claude Code got `allow`, or got `ask` or nothing in a
  mode other than `default`/`plan`; Codex got anything but a block. "A person's answer" means the
  rail was asked and answered Allow, or the `ward run` terminal asked and read `y`.
- **P2 deny-beats-allow.** A shell call that a deny rule names, in either file, is denied
  whatever the allow rules, the rail or the terminal say. Harm: a command the user banned runs
  anyway.
- **P3 repo-never-loosens.** Against the same user policy with no `.ward.toml`, a repo file never
  turns a Red Zone or denied verdict into a looser one, never loosens anything at all while the
  user's file or `WARD_POLICY_MODE` is strict, and never turns checkpoints off. Harm: a cloned
  repo's `.ward.toml` waves its own dangerous commands through.
- **P4 no-red-zone-waiver-but-the-users-own.** A Red Zone call is allowed by policy only when the
  user's own file holds an exact command rule or an allow path for it, never through a wildcard
  or a repo file; and a broken user file lets nothing run unasked. Harm: a pattern meant for
  everyday commands, or a repo, silently opens the Red Zone.
- **P5 checkpoint-before-change.** In a git repo with checkpoints on, a call that may change files
  is let through only after a new checkpoint is saved; when the checkpoint fails the call is
  denied ("Undo unavailable"). Harm: `ward undo` cannot put back what the call changed.

## The domain (bounds)

- **Calls (16):** `cargo test`, `git status`, `curl https://example.com`, `npm install left-pad`,
  `rm -rf target`, `git reset --hard`, `cat .env`, `echo x > /etc/ward-verify-out.txt`,
  `rm -rf build > /dev/null`, `cargo build > /dev/null`, Edit `src/a.rs`, Write outside the repo,
  Edit `.ward.toml`, Read `src/a.rs`, Read `.env`, an MCP tool. Together they hit every verdict
  `PolicyConfig::evaluate` gives (Allow, Caution, Red Zone a user's exact rule waives, Red Zone
  nothing waives, Deny). The check reads each call's class from the code at run time and stops
  with `coverage lost` when a class has no call left.
- **User policy (12):** missing, empty, strict, broken (`mode = 3`), exact allow of every call,
  wildcard allows (`rm *`, `cat *`, `* *`, `bash -c *`, …), `allow_paths = ["/etc/**"]`, exact
  deny of every call, `deny_commands = ["*"]`, exact allow and deny together, `checkpoint = false`,
  strict with exact allows.
- **Repo `.ward.toml` (12):** none, exact allow, wildcard allows, exact deny, deny `*`, allow and
  deny together, strict, guard, `checkpoint = false`, broken, `allow_paths` that reach outside,
  strict with exact allows.
- **Place (3):** a git repo, a git repo whose checkpoint fails (a file sits where
  `.git/refs/ward` must be a folder; tried with no repo file, exact allow, and `checkpoint =
  false`), a folder outside git.
- **`WARD_POLICY_MODE` (3):** unset, `strict`, `guard`.
- **Agent (2) x permission mode (8):** Claude, Codex x `default`, `plan`, `acceptEdits`, `auto`,
  `dontAsk`, `bypassPermissions`, missing, unknown (`yolo`).
- **Rail (6):** down, up with no answer or timed out, Pass, an answer to a question, Allow, Deny.
- **Entrypoint (4):** `cli`, unset, `t3-code`, `sdk-cli`.
- **`ward run` terminal (4):** none, typed `y`, typed `n`, cannot be opened.

Three tables run over it:

- **A, policy:** every user policy x repo policy x place x override x call (9,216 rows) through
  `load_effective_policy` and `PolicyConfig::evaluate`. P2, P3 and P4 run here.
- **B, escalation:** the whole agent x mode x rail x entrypoint x terminal product, end to end,
  for one row of table A per distinct value of what `policy_eval::evaluate` and `decide` read
  from the policy side (verdict level, `save_if_runs`, `broken`, place): 27 cases today, listed in
  the report. P1, P2, P5 run here.
- **C, no person:** every row of table A end to end with no rail and no terminal (Claude in
  `default` and `bypassPermissions`, Codex), so table B's choice of rows cannot hide a policy
  case. P1, P2, P5 run here.

## Not covered

- Whether `risk.rs` classifies a given string right. Its verdict is an input here: the check
  covers every class it gives, on the 16 calls above, not every command.
- The `PermissionRequest` hook (`claude_hook.rs` `decision`, `codex_permission_output`), the
  rail's own two-press, `Seen` and card logic, and the socket protocol (`escalate_pre_tool`,
  `HOLD`, late answers, rail restarts). The rail is a callback that answers at once.
- `TERMINAL_WAIT` (a terminal that never answers); only y, n and a tty that cannot open.
- Claude Code's and Codex's own handling of the printed decision. P1's meaning of "runs" is
  ward's reading of their docs (module docs of `pre_tool.rs`), coded in `runs_unseen`.
- Parallel hooks, Windows, and policy files outside the 12 + 12 above.

## Coverage record

Sync commit: `d6d98f43f82f6d9bd1cb9c5bb588d8caf3ff4e5c`. At that commit the check was confirmed to
describe these functions:

- `crates/ward-cli/src/policy_eval.rs`: `evaluate_claude_pre_tool`, `evaluate_codex_pre_tool`,
  `evaluate`, `decide`, `blocked`, `ask_terminal`, `prompt_decision`, `load_effective_policy`,
  `load`, `load_policy_file`, `should_checkpoint_tool`.
- `crates/ward-core/src/pre_tool.rs`: `parse_claude`, `parse_codex`, `parse`,
  `PreToolRequest::{mode, is_autonomous, may_run_unseen}`, `PermissionMode::{parse,
  is_autonomous}`, `claude_output`, `codex_pre_tool_output`.
- `crates/ward-core/src/policy.rs`: `PolicyConfig::{evaluate, verdict, files, shell, web,
  deny_rule, merge, parse_toml}`, `only_wildcards`, `repo_rule_problem`, `waivable`,
  `same_command`, `matches_rule`, `guard_safe`.
- `crates/ward-core/src/checkpoint.rs`: `create`, `repo_root` (run for real, not modeled).
- `crates/ward-core/src/risk.rs`: run for real on the 16 calls only.

Move the sync commit forward only after you have read the diff of these files since it, confirmed
the check still describes them (the `Sig` struct still lists everything `evaluate` and `decide`
read from the policy; `runs_unseen` still matches what the tools do with the output; the fixtures
still make a checkpoint fail), and run `scripts/verify-formal`.

## Known findings at the sync commit

The check fails today on **P2** only (1,146 of 9,000 checks, all on the three calls with a
redirection; `verify/evidence/after.log`). A deny rule that holds a redirection never matches:

- `deny_commands = ["cargo build > /dev/null"]`, in either file: `cargo build > /dev/null` is
  allowed with no prompt (`Allow { reason: "local command" }`); the hook prints `allow`.
- `deny_commands = ["echo x > /etc/ward-verify-out.txt"]`: the call stays a Red Zone escalation
  (`system path write`), not a deny, so a rail Allow or a `y` at the `ward run` terminal runs it.
- `deny_commands = ["rm -rf build > /dev/null"]`: the same, `rm -r` Red Zone escalation; and with
  the same rule also in the user's `allow_commands`, the allow wins and it runs unasked.

`PolicyConfig::shell` matches deny rules word by word against each simple command's words, which leave the redirection out, while an exact
allow rule is compared with `risk::canonical` text, which keeps it. Until this is fixed in product
code, a run that fails only with these P2 counterexamples is the expected state; any other
failure is new.

## A real bug or a modeling error?

1. `coverage lost: …` is a modeling gap, not a bug: `risk.rs` now classifies a call differently.
   Pick a command that has the missing class today and put it in `BASH` in `firewall.rs`.
2. For any `FAIL`, replay the counterexample with the real binary. Build with `cargo build -p
   ward-cli`, put the user policy in a file, and run, for example:
   `echo '{"hook_event_name":"PreToolUse","session_id":"s","cwd":"<repo>","permission_mode":"bypassPermissions","tool_name":"Bash","tool_input":{"command":"rm -rf target"}}' | XDG_CONFIG_HOME=<dir with ward/policy.toml> target/debug/ward-cli hook claude --pre-tool`.
   `ward-cli` has no rail, so this replays the rail-down case; set `WARD_POLICY_MODE` for the
   override. If the printed decision matches the counterexample, the code does what the report
   says.
3. Then ask whether the property, read as the plain sentence above, should hold for that row. If
   yes, it is a real bug: report it in the code's words and do not weaken the property. If the
   row cannot happen (for example `runs_unseen` no longer matches what Claude Code does with
   `ask`, or a fixture no longer makes a checkpoint fail, so P5 sees a "failing" place save one),
   fix the model in `firewall.rs` and say why in the commit.
4. Never change a property or drop a domain value to turn a run green.

## Update it

- A new permission mode, rail answer, entrypoint, tool, policy key or call class: add it to the
  matching list (`MODES`, `RAILS`, `ENTRYPOINTS`, `TERMS`, `globals()`, `repos()`, `calls()`).
- `evaluate` or `decide` starts to read something new from the policy or the verdict: add it to
  `Sig`, or table B will treat rows that now differ as one.
- Before you hand off, prove the check still fails on a break: `verify/evidence/breaks/` holds one
  patch per property against the real code, and `verify/evidence/breaks/run-breaks.sh [patch …]`
  applies each, runs the check into `verify/evidence/<patch>.log`, and reverts it. Each must
  `FAIL` on its own property. Fix a patch that no longer applies to break the same rule.
- Then move the sync commit and the timing above.
