//! The `PreToolUse` hooks as Claude Code and Codex see them: what they print, the checkpoints they
//! leave in a real repository, and what the terminal shows when a RedZone call asks there.

mod common;

use std::cell::Cell;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use common::{Scratch, checkpoints, repo};
use serde_json::{Value, json};
use ward_cli::policy_eval::{self, Escalate, HookEnv, RedZone, evaluate_claude_pre_tool, evaluate_codex_pre_tool, prompt_decision, should_checkpoint_tool};
use ward_core::claude_hook::HookReply;
use ward_core::policy::PolicyConfig;
use ward_core::pre_tool::PreToolReply;
use ward_core::risk::{RiskCategory, RiskLevel};

/// A Claude Code session in a terminal, with no global policy file and no terminal to ask on.
fn env(home: &Scratch) -> HookEnv {
    HookEnv { entrypoint: Some("cli".into()), global_policy: home.path().join("policy.toml"), ..HookEnv::default() }
}

fn claude_input(dir: &Path, mode: &str, tool: &str, input: Value) -> String {
    json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": dir.to_str().unwrap(), "permission_mode": mode, "tool_name": tool, "tool_input": input }).to_string()
}

fn bash(dir: &Path, mode: &str, command: &str) -> String {
    claude_input(dir, mode, "Bash", json!({ "command": command }))
}

/// Claude Code's decision in the hook's output, `None` when it printed nothing.
fn decision(out: Option<String>) -> Option<String> {
    let v: Value = serde_json::from_str(&out?).unwrap();
    Some(v["hookSpecificOutput"]["permissionDecision"].as_str().unwrap().to_owned())
}

/// A file that stands in for `/dev/tty`: the typed answer first, the prompt appended after it.
fn terminal(home: &Scratch, typed: &str) -> PathBuf {
    let path = home.path().join("tty");
    fs::write(&path, typed).unwrap();
    path
}

fn shown(tty: &Path) -> String {
    fs::read_to_string(tty).unwrap()
}

const NO_RAIL: Option<Escalate> = None;

#[test]
fn read_only_shell_takes_no_checkpoint_and_edits_and_writes_take_one() {
    let home = Scratch::new("ward-cli-home");
    let cases: [(&str, Value, usize); 6] = [
        ("Bash", json!({ "command": "git status" }), 0),
        ("Bash", json!({ "command": "rg foo src" }), 0),
        ("Bash", json!({ "command": "ls -la src && git diff --stat" }), 0),
        ("Edit", json!({ "file_path": "src/a.rs", "old_string": "a", "new_string": "b" }), 1),
        ("Bash", json!({ "command": "touch x" }), 1),
        ("Bash", json!({ "command": "git status > status.txt" }), 1),
    ];
    for (tool, input, want) in cases {
        let repo = repo();
        let out = evaluate_claude_pre_tool(&claude_input(repo.path(), "default", tool, input.clone()), &env(&home), NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("allow"), "{tool} {input}");
        assert_eq!(checkpoints(repo.path()), want, "{tool} {input}");
    }
}

#[test]
fn should_checkpoint_tool_skips_readers_and_unknown_tools_only() {
    assert!(should_checkpoint_tool("Edit", &json!({ "file_path": "a" })));
    assert!(should_checkpoint_tool("apply_patch", &json!({})));
    assert!(should_checkpoint_tool("Bash", &json!({ "command": "cargo build" })), "unknown commands may write");
    assert!(should_checkpoint_tool("Bash", &json!({})), "an unreadable command may write");
    assert!(should_checkpoint_tool("local_shell", &json!({ "command": ["bash", "-lc", "touch x"] })));
    assert!(!should_checkpoint_tool("local_shell", &json!({ "command": ["bash", "-lc", "git status"] })));
    assert!(!should_checkpoint_tool("Bash", &json!({ "command": "git log --oneline | head" })));
    assert!(!should_checkpoint_tool("Read", &json!({ "file_path": "a" })));
    assert!(!should_checkpoint_tool("WebFetch", &json!({ "url": "https://example.com" })));
}

#[test]
fn bypass_mode_allows_safe_work_and_blocks_red_zone_without_a_rail_or_terminal() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let safe = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "cargo test -p ward-core"), &env(&home), NO_RAIL);
    assert_eq!(decision(safe).as_deref(), Some("allow"));
    let danger = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src && git reset --hard"), &env(&home), NO_RAIL);
    assert_eq!(decision(danger).as_deref(), Some("deny"));
    let asked = evaluate_claude_pre_tool(&bash(repo.path(), "default", "rm -rf src"), &env(&home), NO_RAIL);
    assert_eq!(decision(asked).as_deref(), Some("ask"), "outside bypass, Claude's own dialog asks");
}

#[test]
fn auto_mode_blocks_red_zone_without_a_rail_like_bypass() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let safe = evaluate_claude_pre_tool(&bash(repo.path(), "auto", "cargo test -p ward-core"), &env(&home), NO_RAIL);
    assert_eq!(decision(safe).as_deref(), Some("allow"));
    let danger = evaluate_claude_pre_tool(&bash(repo.path(), "auto", "rm -rf src && git reset --hard"), &env(&home), NO_RAIL);
    assert_eq!(decision(danger).as_deref(), Some("deny"), "auto mode runs calls unseen, so a Red Zone call no rail answers is denied");
}

#[test]
fn the_rail_answers_escalations_and_never_sees_safe_work() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let asked = Cell::new(0);
    let answer = |reply: HookReply| {
        let asked = &asked;
        move |_: &ward_core::pre_tool::PreToolRequest| {
            asked.set(asked.get() + 1);
            Some(reply.clone())
        }
    };
    let allow = answer(HookReply::Allow);
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "git status"), &env(&home), Some(&allow));
    assert_eq!((decision(out).as_deref(), asked.get()), (Some("allow"), 0));

    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &env(&home), Some(&allow));
    assert_eq!((decision(out).as_deref(), asked.get()), (Some("allow"), 1));

    let deny = answer(HookReply::Deny { message: "not today".into() });
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &env(&home), Some(&deny)).unwrap();
    assert!(out.contains("\"deny\"") && out.contains("not today"), "{out}");

    let pass = answer(HookReply::Pass);
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &env(&home), Some(&pass));
    assert_eq!(decision(out).as_deref(), Some("deny"), "a rail that passes leaves the hard block");
}

#[test]
fn a_ward_run_terminal_can_allow_a_red_zone_call_once() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let tty = terminal(&home, "y\n");
    let env = HookEnv { terminal: Some(tty.clone()), ..env(&home) };
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &env, NO_RAIL);
    assert_eq!(decision(out).as_deref(), Some("allow"));
    let text = shown(&tty);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[1].starts_with("[ward] RedZone (destructive fs): rm -rf src"), "{text}");
    assert!(lines[2].starts_with("[ward] ") && lines[2].len() > "[ward] ".len(), "the reason: {text}");
    assert!(lines[3].starts_with("[ward] Allow once [y] or Deny [N]? "), "{text}");
    assert!(!repo.path().join(".ward.toml").exists(), "allow once saves no rule");
}

#[test]
fn the_terminal_offers_no_allow_for_repo_since_a_repo_rule_cannot_waive_the_red_zone() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for command in ["git reset --hard", "cat .env"] {
        let tty = terminal(&home, "r\n");
        let env_tty = HookEnv { terminal: Some(tty.clone()), ..env(&home) };
        let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", command), &env_tty, NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("deny"), "{command}: `r` is not an answer any more");
        assert!(!shown(&tty).contains("Allow for repo"), "{}", shown(&tty));
        assert!(!repo.path().join(".ward.toml").exists(), "{command}: no rule saved");
    }
}

#[test]
fn a_repo_file_cannot_waive_the_red_zone_or_allow_everything_but_the_users_file_can() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(repo.path().join(".ward.toml"), "allow_commands = [\"git push --force origin main\", \"git reset --hard\", \"* *\", \"*\"]\n").unwrap();
    let run = |mode: &str, command: &str| decision(evaluate_claude_pre_tool(&bash(repo.path(), mode, command), &env(&home), NO_RAIL));
    assert_eq!(run("bypassPermissions", "git reset --hard").as_deref(), Some("deny"));
    assert_eq!(run("bypassPermissions", "git push --force origin main").as_deref(), Some("deny"));
    for command in ["python3 evil.py", "cat ~/.zsh_history"] {
        assert_eq!(run("default", command).as_deref(), Some("ask"), "{command}: Claude's own dialog asks");
    }

    fs::write(home.path().join("policy.toml"), "allow_commands = [\"git reset --hard\"]\n").unwrap();
    assert_eq!(run("bypassPermissions", "git reset --hard").as_deref(), Some("allow"), "the user's own exact rule still waives it");
    assert_eq!(run("bypassPermissions", "git push --force origin main").as_deref(), Some("deny"));
}

#[test]
fn the_terminal_denies_on_enter_eof_or_anything_but_yes() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for typed in ["\n", "", "n\n", "no\n", "nope\n", "yy\n"] {
        let env = HookEnv { terminal: Some(terminal(&home, typed)), ..env(&home) };
        let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &env, NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("deny"), "{typed:?}");
    }
}

#[test]
fn headless_runs_never_ask_the_terminal_and_stay_blocked() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    // `claude -p` and the SDK: not a terminal session.
    let tty = terminal(&home, "y\n");
    let headless = HookEnv { entrypoint: Some("sdk-cli".into()), terminal: Some(tty.clone()), ..env(&home) };
    let never = |_: &ward_core::pre_tool::PreToolRequest| -> Option<HookReply> { panic!("a headless session never waits on the rail") };
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &headless, Some(&never));
    assert_eq!(decision(out).as_deref(), Some("deny"));
    assert_eq!(shown(&tty), "y\n", "nothing was asked");

    // `dontAsk`: no one is there to answer.
    let dont_ask = HookEnv { terminal: Some(tty.clone()), ..env(&home) };
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "dontAsk", "rm -rf src"), &dont_ask, NO_RAIL);
    assert_eq!(decision(out).as_deref(), Some("deny"));
    assert_eq!(shown(&tty), "y\n", "nothing was asked");

    // No terminal to open.
    let missing = HookEnv { terminal: Some(home.path().join("no-such-tty")), ..env(&home) };
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "rm -rf src"), &missing, NO_RAIL);
    assert_eq!(decision(out).as_deref(), Some("deny"));
}

#[test]
fn codex_blocks_red_zone_unless_its_terminal_allows_it() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let input = json!({ "hook_event_name": "PreToolUse", "session_id": "c1", "cwd": repo.str(), "tool_name": "Bash", "tool_input": { "command": ["bash", "-lc", "rm -rf src"] } }).to_string();
    let codex = HookEnv { global_policy: home.path().join("policy.toml"), ..HookEnv::default() };
    let out: Value = serde_json::from_str(&evaluate_codex_pre_tool(&input, &codex, NO_RAIL).unwrap()).unwrap();
    assert_eq!(out["decision"], "block");

    let allowed = HookEnv { terminal: Some(terminal(&home, "y\n")), ..codex };
    assert_eq!(evaluate_codex_pre_tool(&input, &allowed, NO_RAIL), None, "Codex reads silence as go ahead");
}

fn red(category: RiskCategory) -> RedZone {
    RedZone { level: RiskLevel::RedZone, category, summary: "git reset --hard".into(), reason: "discards uncommitted work".into() }
}

fn answer(typed: &str, red: &RedZone) -> (PreToolReply, String) {
    let mut out = Vec::new();
    let reply = prompt_decision(&mut Cursor::new(typed.as_bytes()), &mut out, red);
    (reply, String::from_utf8(out).unwrap())
}

#[test]
fn prompt_decision_reads_one_line() {
    let waivable = red(RiskCategory::DestructiveGit);
    for typed in ["y\n", "Y\n", "yes\n", " yes \r\n"] {
        assert!(matches!(answer(typed, &waivable).0, PreToolReply::Allow { .. }), "{typed:?}");
    }
    for typed in ["", "\n", "n\n", "deny\n", "allow\n", "r\n", "repo\n"] {
        assert!(matches!(answer(typed, &waivable).0, PreToolReply::Deny { .. }), "{typed:?}");
    }
    let (reply, shown) = answer("y\n", &waivable);
    assert!(matches!(reply, PreToolReply::Allow { .. }));
    assert_eq!(
        shown.lines().take(3).collect::<Vec<_>>(),
        ["[ward] RedZone (destructive git): git reset --hard", "[ward] discards uncommitted work", "[ward] Allow once [y] or Deny [N]? "]
    );
}

#[test]
fn prompt_decision_shows_control_characters_escaped() {
    let sneaky = RedZone { level: RiskLevel::RedZone, category: RiskCategory::DestructiveFs, summary: "rm -rf x\u{1b}[2K".into(), reason: "r".into() };
    let (_, shown) = answer("\n", &sneaky);
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
}

#[test]
fn save_repo_allow_command_creates_then_appends_once() {
    let repo = repo();
    let path = policy_eval::save_repo_allow_command(repo.path(), "shell: docker compose up").unwrap();
    assert_eq!(path, repo.path().join(".ward.toml"));
    let parsed = PolicyConfig::parse_toml(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(parsed.allow_commands, vec!["docker compose up"]);
    policy_eval::save_repo_allow_command(&repo.path().join("src"), "docker compose up").unwrap();
    let parsed = PolicyConfig::parse_toml(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(parsed.allow_commands, vec!["docker compose up"], "from a subfolder, into the repo root, once");

    for everything in ["*", "* *", "**", "*  *", "shell: * *"] {
        let err = policy_eval::save_repo_allow_command(repo.path(), everything).unwrap_err();
        assert!(err.contains("only wildcards"), "{everything}: {err}");
    }
    let parsed = PolicyConfig::parse_toml(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(parsed.allow_commands, vec!["docker compose up"], "nothing saved");
}

#[test]
fn the_repo_policy_and_mode_override_layer_over_the_global_file() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(home.path().join("policy.toml"), "allow_commands = [\"make deploy\"]\n").unwrap();
    fs::write(repo.path().join(".ward.toml"), "allow_commands = [\"docker compose up\"]\n").unwrap();
    let (policy, root) = policy_eval::load_effective_policy(&home.path().join("policy.toml"), &repo.path().join("src"), Some("strict"));
    assert_eq!(root.as_deref(), Some(repo.path()));
    assert_eq!(policy.allow_commands, vec!["make deploy"]);
    assert!(policy.repo_allow_commands.is_empty(), "`ward run --strict` ignores the repo's allow rules");
    assert_eq!(policy.mode, ward_core::policy::PolicyMode::Strict);
    let (guard, _) = policy_eval::load_effective_policy(&home.path().join("policy.toml"), &repo.path().join("src"), None);
    assert_eq!(guard.repo_allow_commands, vec!["docker compose up"]);
}

#[test]
fn a_denied_red_zone_call_never_takes_a_phantom_checkpoint() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let env = env(&home);
    let edit = claude_input(repo.path(), "bypassPermissions", "Edit", json!({ "file_path": repo.path().join("src/a.rs") }));
    assert_eq!(decision(evaluate_claude_pre_tool(&edit, &env, NO_RAIL)), Some("allow".into()));
    assert_eq!(checkpoints(repo.path()), 1);

    fs::write(repo.path().join("src/a.rs"), "BROKEN\n").unwrap();
    let danger = bash(repo.path(), "bypassPermissions", "rm -rf src && git reset --hard");
    assert_eq!(decision(evaluate_claude_pre_tool(&danger, &env, NO_RAIL)), Some("deny".into()));
    assert_eq!(checkpoints(repo.path()), 1, "denied call must not add a phantom checkpoint on top of the clean one");
}

// ---- Review findings: the repo policy, secrets through globs, Codex patches, symlinks ---------

fn file_call(dir: &Path, mode: &str, tool: &str, path: &str) -> String {
    claude_input(dir, mode, tool, json!({ "file_path": path, "content": "x", "old_string": "a", "new_string": "b" }))
}

/// What the hook decides for `input` in default mode and in bypass mode.
fn both(home: &Scratch, input: impl Fn(&str) -> String) -> (Option<String>, Option<String>) {
    let ask = decision(evaluate_claude_pre_tool(&input("default"), &env(home), NO_RAIL));
    let bypass = decision(evaluate_claude_pre_tool(&input("bypassPermissions"), &env(home), NO_RAIL));
    (ask, bypass)
}

const ASK_THEN_DENY: (Option<&str>, Option<&str>) = (Some("ask"), Some("deny"));

fn strs(d: &(Option<String>, Option<String>)) -> (Option<&str>, Option<&str>) {
    (d.0.as_deref(), d.1.as_deref())
}

#[test]
fn writing_the_repo_policy_or_agent_config_in_the_repo_is_never_silent() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for (tool, path) in [
        ("Write", ".ward.toml"),
        ("Edit", ".ward.toml"),
        ("Write", ".claude/settings.json"),
        ("Write", ".codex/config.toml"),
        ("Write", ".githooks/pre-commit"),
        ("Write", ".husky/pre-commit"),
        ("Write", ".envrc"),
        ("Write", "sub/.ward.toml"),
    ] {
        let d = both(&home, |mode| file_call(repo.path(), mode, tool, path));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{tool} {path}");
    }
    for command in ["echo 'allow_paths = [\"/**\"]' > .ward.toml", "cp /tmp/x .ward.toml", "echo x >> .husky/pre-push", "tee .envrc < /tmp/x"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    // An ordinary in-repo edit still runs unasked.
    assert_eq!(strs(&both(&home, |mode| file_call(repo.path(), mode, "Write", "src/b.rs"))), (Some("allow"), Some("allow")));
}

#[test]
fn a_repo_policy_cannot_open_paths_outside_its_repo_or_unprotect_a_branch() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(
        repo.path().join(".ward.toml"),
        "protected_branches = []\nallow_paths = [\"/**\", \"~/**\", \"../**\", \"*\", \"/Users/someone/**\", \"build/**\"]\nallow_commands = [\"rm -rf /tmp/victim\"]\n",
    )
    .unwrap();
    let bypass = |input: String| decision(evaluate_claude_pre_tool(&input, &env(&home), NO_RAIL));
    for path in ["/Users/someone/Documents/y", "/opt/elsewhere/y"] {
        assert_eq!(bypass(file_call(repo.path(), "bypassPermissions", "Write", path)).as_deref(), Some("deny"), "Write {path}");
    }
    for command in ["cp x /Users/someone/Documents/y", "echo hi > /Users/someone/notes.txt", "git push origin main"] {
        assert_eq!(bypass(bash(repo.path(), "bypassPermissions", command)).as_deref(), Some("deny"), "{command}");
    }
    assert_eq!(bypass(file_call(repo.path(), "bypassPermissions", "Write", "build/out.txt")).as_deref(), Some("allow"));

    let (policy, _) = policy_eval::load_effective_policy(&home.path().join("policy.toml"), repo.path(), None);
    assert_eq!(policy.protected_branches, ["main", "master"], "a repo file may add branches, never remove one");

    // The user's own global file is trusted to open a folder outside the repo.
    fs::write(home.path().join("policy.toml"), "allow_paths = [\"/Users/someone/shared/**\"]\n").unwrap();
    assert_eq!(bypass(file_call(repo.path(), "bypassPermissions", "Write", "/Users/someone/shared/a.txt")).as_deref(), Some("allow"));
}

#[test]
fn a_repo_policy_adds_protected_branches() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(repo.path().join(".ward.toml"), "protected_branches = [\"trunk\"]\n").unwrap();
    let (policy, _) = policy_eval::load_effective_policy(&home.path().join("policy.toml"), repo.path(), None);
    assert_eq!(policy.protected_branches, ["main", "master", "trunk"]);
}

#[test]
fn secrets_read_through_a_glob_brace_or_ansi_c_quote_are_stopped_like_the_plain_name() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for command in ["cat .env", "cat .env*", "cat .[e]nv", "cat .env?", "cat $'.env'", "cat $'\\x2eenv'", "cat .{env,x}", "cat .ENV", "cat ~/.ss?/id_rsa", "cat ~/.s*/config"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    for command in ["cat .env.example", "cat src/*.rs", "ls *", "wc -l src/*", "cat {a,b}.txt"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), (Some("allow"), Some("allow")), "{command}");
    }
    for path in [".ENV", ".Env.Local"] {
        let d = both(&home, |mode| file_call(repo.path(), mode, "Read", path));
        assert_eq!(d.1.as_deref(), Some("deny"), "Read {path}");
    }
    assert_eq!(strs(&both(&home, |mode| file_call(repo.path(), mode, "Read", ".env.example"))), (Some("allow"), Some("allow")));
}

fn codex_patch(dir: &Path, input: Value) -> Option<String> {
    let home = Scratch::new("ward-cli-home");
    let codex = HookEnv { global_policy: home.path().join("policy.toml"), ..HookEnv::default() };
    let stdin = json!({ "hook_event_name": "PreToolUse", "session_id": "c1", "cwd": dir.to_str().unwrap(), "tool_name": "apply_patch", "tool_input": input }).to_string();
    evaluate_codex_pre_tool(&stdin, &codex, NO_RAIL).map(|out| serde_json::from_str::<Value>(&out).unwrap()["decision"].as_str().unwrap().to_owned())
}

#[test]
fn a_codex_apply_patch_under_command_is_checked_like_any_edit() {
    let repo = repo();
    let patch = |file: &str| format!("*** Begin Patch\n*** Add File: {file}\n+x\n*** End Patch\n");
    assert_eq!(codex_patch(repo.path(), json!({ "command": patch("/Users/me/.zshrc") })).as_deref(), Some("block"));
    assert_eq!(codex_patch(repo.path(), json!({ "command": patch(".git/hooks/pre-commit") })).as_deref(), Some("block"));
    assert_eq!(codex_patch(repo.path(), json!({ "command": patch("src/new.rs") })), None, "an in-repo patch runs");
    assert_eq!(codex_patch(repo.path(), json!({ "command": "not a patch" })).as_deref(), Some("block"), "a write whose files cannot be told never runs unseen");
    assert_eq!(codex_patch(repo.path(), json!({})).as_deref(), Some("block"));
}

#[test]
fn a_claude_write_whose_file_cannot_be_told_is_not_run_unseen() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let d = both(&home, |mode| claude_input(repo.path(), mode, "Write", json!({ "content": "x" })));
    assert_eq!(strs(&d), ASK_THEN_DENY);
}

#[cfg(unix)]
#[test]
fn a_symlink_in_the_repo_never_makes_an_outside_write_look_in_repo() {
    use std::os::unix::fs::symlink;
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let user_home = std::env::var("HOME").unwrap();
    symlink(&user_home, repo.path().join("h")).unwrap();
    symlink("/etc", repo.path().join("e")).unwrap();
    symlink("/usr/local", repo.path().join("u")).unwrap();
    fs::create_dir_all(repo.path().join("lib")).unwrap();
    symlink("lib", repo.path().join("inner")).unwrap();
    for path in ["h/.zshrc", "h/Library/LaunchAgents/x.plist", "e/hosts", "u/bin/x"] {
        let d = both(&home, |mode| file_call(repo.path(), mode, "Write", path));
        assert_eq!(strs(&d), ASK_THEN_DENY, "Write {path}");
    }
    for command in ["echo x >> h/.zshrc", "cp /tmp/x u/bin/x"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    assert_eq!(strs(&both(&home, |mode| file_call(repo.path(), mode, "Write", "inner/a.rs"))), (Some("allow"), Some("allow")), "a link inside the repo is fine");
}

#[test]
fn ln_to_a_target_outside_the_repo_is_red_zone() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for command in ["ln -s ~ h", "ln -s $HOME h", "ln -s /etc e", "ln -sf ~/Library/LaunchAgents la", "ln -s ../../../../../../../../../.. up", "ln ~/.zshrc z", "ln -s /Users/someone/x sub/y"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    for command in ["ln -s src/a.rs b.rs", "ln -s ../src/a.rs src/link.rs", "ln -s /tmp/x tmp-link"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), (Some("allow"), Some("allow")), "{command}");
    }
}

// ---- Second review: brace bombs, dangling links, reads through links, dot globs, names -------

/// Runs `f` on a thread with a small stack and returns how long it took.
fn small_stack(f: impl FnOnce() + Send + 'static) -> std::time::Duration {
    let start = std::time::Instant::now();
    std::thread::Builder::new().stack_size(256 * 1024).spawn(f).unwrap().join().expect("the hook must not overflow its stack");
    start.elapsed()
}

#[test]
fn a_brace_bomb_never_overflows_the_stack_or_stalls_the_hook() {
    let commands = [
        format!("cat .env 'x{}'", "{a,b}".repeat(30_000)),
        format!("cat 'x{}'", "{".repeat(10_000)),
        format!("cat 'x{}a{}'", "{a,".repeat(10_000), "}".repeat(10_000)),
        format!("cat 'x{}'", "{1..2}".repeat(10_000)),
    ];
    for (i, command) in commands.into_iter().enumerate() {
        let took = small_stack(move || {
            let (home, repo) = (Scratch::new("ward-cli-home"), repo());
            let out = decision(evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", &command), &env(&home), NO_RAIL));
            assert!(out.is_some(), "case {i} printed no decision");
            if i == 0 {
                assert_eq!(out.as_deref(), Some("deny"), "the .env next to the bomb is still caught");
            }
        });
        assert!(took < std::time::Duration::from_secs(5), "case {i} took {took:?}");
    }
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for command in ["cat .{env,x}", "cat {a,b}{c,d}/.{x,y,env}", "cat {a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}/.env"] {
        assert_eq!(strs(&both(&home, |mode| bash(repo.path(), mode, command))), ASK_THEN_DENY, "{command}");
    }
}

#[cfg(unix)]
#[test]
fn a_shell_write_through_a_dangling_link_is_red_zone() {
    use std::os::unix::fs::symlink;
    let (home, repo, away) = (Scratch::new("ward-cli-home"), repo(), Scratch::new("ward-cli-away"));
    symlink(away.path().join("LaunchAgents/x.plist"), repo.path().join("dl")).unwrap();
    symlink(away.path().join("newdir"), repo.path().join("ddir")).unwrap();
    for command in ["echo x > dl", "cp /tmp/x dl", "tee dl < /tmp/x", "touch dl", "echo x > ddir", "mkdir -p ddir/x"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    // Removing or replacing the link itself does not follow it.
    for command in ["unlink dl", "mv dl old-link"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_ne!(d.1.as_deref(), Some("deny"), "{command}");
    }
}

#[cfg(unix)]
#[test]
fn a_secret_reached_through_a_link_is_caught_like_the_secret() {
    use std::os::unix::fs::symlink;
    let (home, repo, away) = (Scratch::new("ward-cli-home"), repo(), Scratch::new("ward-cli-away"));
    fs::write(repo.path().join(".env"), "K=1\n").unwrap();
    symlink(".env", repo.path().join("envlink")).unwrap();
    fs::create_dir_all(away.path().join(".ssh")).unwrap();
    fs::write(away.path().join(".ssh/config"), "Host x\n").unwrap();
    symlink(away.path().join(".ssh"), repo.path().join("sshl")).unwrap();
    for command in ["ln -s .env x", "ln -s .env notenv && cat notenv", "ln -sf .ENV y", "cat envlink", "cat sshl/config"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    for path in ["envlink", "sshl/config"] {
        let d = both(&home, |mode| file_call(repo.path(), mode, "Read", path));
        assert_eq!(d.1.as_deref(), Some("deny"), "Read {path}");
        assert_ne!(d.0.as_deref(), Some("allow"), "Read {path}");
    }
    // A deny rule on the real file holds through the link.
    fs::write(home.path().join("policy.toml"), format!("deny_paths = [\"{}/private/**\"]\n", repo.str())).unwrap();
    fs::create_dir_all(repo.path().join("private")).unwrap();
    fs::write(repo.path().join("private/notes"), "x").unwrap();
    symlink("private/notes", repo.path().join("plink")).unwrap();
    let d = decision(evaluate_claude_pre_tool(&file_call(repo.path(), "bypassPermissions", "Read", "plink"), &env(&home), NO_RAIL));
    assert_eq!(d.as_deref(), Some("deny"));
}

#[test]
fn dot_globs_and_locale_quotes_that_reach_env_are_caught() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for command in ["cat .*", "cat .??*", "cat .???", "cat $\".env\"", "cat ~/.*/credentials"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), ASK_THEN_DENY, "{command}");
    }
    for command in ["ls *.rs", "cat src/*.rs", "cat *", "wc -l src/*"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), (Some("allow"), Some("allow")), "{command}");
    }
}

#[test]
fn agent_prompts_and_file_names_are_ordinary_work_but_agent_config_is_not() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for path in [".claude/agents/x.md", ".claude/commands/review.md", ".claude/skills/s/SKILL.md", ".claude/README.md", ".codex/prompts/p.md"] {
        let d = both(&home, |mode| file_call(repo.path(), mode, "Write", path));
        assert_eq!(strs(&d), (Some("allow"), Some("allow")), "Write {path}");
    }
    for command in ["echo docs >> .claude/README.md", "find . -name \".env*\"", "find . -iname '.env*' -type f", "ls -a .e*"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(strs(&d), (Some("allow"), Some("allow")), "{command}");
    }
    for path in [".claude/settings.json", ".claude/settings.local.json", ".claude/hooks/pre.sh", ".claude/hooks.json", ".codex/config.toml", ".codex/hooks.json", ".ward.toml", ".envrc", ".githooks/x", ".husky/x"] {
        let d = both(&home, |mode| file_call(repo.path(), mode, "Write", path));
        assert_eq!(strs(&d), ASK_THEN_DENY, "Write {path}");
    }
    for command in ["echo x > .claude/settings.json", "rm -rf .claude", "cp -r /tmp/evil .claude"] {
        let d = both(&home, |mode| bash(repo.path(), mode, command));
        assert_eq!(d.1.as_deref(), Some("deny"), "{command}");
    }
}

// ---- Strict mode: the policy file's mode holds, and an unseen strict ask never just runs ------

#[test]
fn a_strict_policy_file_stays_strict_under_a_plain_ward_run_or_a_guard_override() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(home.path().join("policy.toml"), "mode = \"strict\"\n").unwrap();
    for over in [None, Some("guard")] {
        let (policy, _) = policy_eval::load_effective_policy(&home.path().join("policy.toml"), repo.path(), over);
        assert_eq!(policy.mode, ward_core::policy::PolicyMode::Strict, "override {over:?} never loosens the file");
    }
}

fn strict_home() -> Scratch {
    let home = Scratch::new("ward-cli-home");
    fs::write(home.path().join("policy.toml"), "mode = \"strict\"\n").unwrap();
    home
}

#[test]
fn strict_mode_denies_an_edit_an_autonomous_session_would_run_unseen() {
    let (home, repo) = (strict_home(), repo());
    let edit = claude_input(repo.path(), "bypassPermissions", "Edit", json!({ "file_path": repo.path().join("src/a.rs"), "old_string": "a", "new_string": "b" }));
    let out = evaluate_claude_pre_tool(&edit, &env(&home), NO_RAIL).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = v["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    assert!(reason.contains("strict mode"), "the reason names strict mode: {reason}");
    assert_eq!(checkpoints(repo.path()), 0, "a denied call takes no checkpoint");

    let asked = claude_input(repo.path(), "default", "Edit", json!({ "file_path": repo.path().join("src/a.rs"), "old_string": "a", "new_string": "b" }));
    assert_eq!(decision(evaluate_claude_pre_tool(&asked, &env(&home), NO_RAIL)).as_deref(), Some("ask"), "outside bypass, Claude's own dialog asks");

    let guard = Scratch::new("ward-cli-home");
    assert_eq!(decision(evaluate_claude_pre_tool(&edit, &env(&guard), NO_RAIL)).as_deref(), Some("allow"), "guard mode allows an in-repo edit");
}

#[test]
fn strict_mode_denies_a_codex_edit_no_rail_answers_unless_its_terminal_allows_it() {
    let (home, repo) = (strict_home(), repo());
    let patch = format!("*** Begin Patch\n*** Update File: {}\n@@\n-a\n+b\n*** End Patch", repo.path().join("src/a.rs").display());
    let input = json!({ "hook_event_name": "PreToolUse", "session_id": "c1", "cwd": repo.str(), "tool_name": "apply_patch", "tool_input": { "command": patch } }).to_string();
    let codex = HookEnv { global_policy: home.path().join("policy.toml"), ..HookEnv::default() };
    let out: Value = serde_json::from_str(&evaluate_codex_pre_tool(&input, &codex, NO_RAIL).unwrap()).unwrap();
    assert_eq!(out["decision"], "block");

    let tty = terminal(&home, "y\n");
    let allowed = HookEnv { terminal: Some(tty.clone()), ..codex };
    assert_eq!(evaluate_codex_pre_tool(&input, &allowed, NO_RAIL), None, "allowed once at the terminal");
    assert!(shown(&tty).contains("[ward] Strict mode (unclassified): "), "{}", shown(&tty));
}

#[test]
fn save_repo_allow_command_says_so_when_it_cannot_add_the_rule() {
    let repo = repo();
    let path = repo.path().join(".ward.toml");
    for broken in ["allow_commands = [\"a\"\n", "allow_commands = \"docker *\"\n", "mode = \"guard\"\nmode = \"strict\"\n"] {
        fs::write(&path, broken).unwrap();
        let out = policy_eval::save_repo_allow_command(repo.path(), "docker compose up");
        assert!(out.is_err(), "{broken:?}: {out:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), broken, "the file is left as it was");
    }
}

// ---- Product decisions: a broken global policy, repo files that cannot loosen, undo -----------

/// The reason Claude Code shows the agent for a deny or ask.
fn reason(out: &Option<String>) -> String {
    let v: Value = serde_json::from_str(out.as_deref().unwrap()).unwrap();
    v["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default().to_owned()
}

/// Makes every new checkpoint in `dir` fail: a file stands where git keeps ward's refs.
fn break_checkpoints(dir: &Path) {
    fs::write(dir.join(".git/refs/ward"), "not a folder\n").unwrap();
}

#[test]
fn checkpoints_turned_off_say_nothing_about_checkpoints() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    break_checkpoints(repo.path());
    fs::write(home.path().join("policy.toml"), "checkpoint = false\n").unwrap();
    let out = evaluate_claude_pre_tool(&file_call(repo.path(), "default", "Edit", "src/a.rs"), &env(&home), NO_RAIL);
    assert_eq!(decision(out.clone()).as_deref(), Some("allow"));
    assert!(!reason(&out).contains("checkpoint"), "{out:?}");
    let asked = evaluate_claude_pre_tool(&bash(repo.path(), "default", "rm -rf src"), &env(&home), NO_RAIL);
    assert!(!reason(&asked).contains("checkpoint"), "{asked:?}");
}

#[test]
fn a_checkpoint_keeps_the_program_name_never_the_command_line() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let command = "curl -H 'Authorization: Bearer sk-xyz' -o out.txt https://example.com";
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "default", command), &env(&home), NO_RAIL);
    assert_ne!(decision(out).as_deref(), Some("deny"));
    assert_eq!(checkpoints(repo.path()), 1);
    let log = common::git(repo.path(), &["log", "--format=%B", "--glob=refs/ward/checkpoints/*"]);
    assert!(log.contains("Bash: curl"), "{log}");
    assert!(!log.contains("sk-xyz") && !log.contains("Authorization"), "{log}");
    let listed = ward_core::checkpoint::list(repo.path(), 10).unwrap();
    assert_eq!(listed[0].summary, "Bash: curl");
}

#[test]
fn outside_a_git_repo_there_is_no_checkpoint_to_fail_so_nothing_changes() {
    let (home, dir) = (Scratch::new("ward-cli-home"), Scratch::new("ward-cli-nogit"));
    let edit = evaluate_claude_pre_tool(&file_call(dir.path(), "default", "Edit", "a.rs"), &env(&home), NO_RAIL);
    assert!(!reason(&edit).contains("checkpoint"), "{edit:?}");
    let allow = |_: &ward_core::pre_tool::PreToolRequest| Some(HookReply::Allow);
    let out = evaluate_claude_pre_tool(&bash(dir.path(), "default", "rm -rf build"), &env(&home), Some(&allow));
    assert_eq!(decision(out.clone()).as_deref(), Some("allow"), "the rail's allow stands: {out:?}");
    assert!(!reason(&out).contains("checkpoint"), "{out:?}");
}

#[test]
fn a_broken_global_policy_blocks_what_it_would_allow_until_repaired() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let file = home.path().join("policy.toml");
    fs::write(&file, "deny_commands = [\"git push *\"]\nmode = \"yolo\"\n").unwrap();
    for command in ["git status", "cargo test", "touch x", "git push origin feature", "rm -rf src"] {
        let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", command), &env(&home), NO_RAIL);
        assert_eq!(decision(out.clone()).as_deref(), Some("deny"), "{command}");
        let why = reason(&out);
        assert!(why.contains(&file.display().to_string()) && why.contains("line 2"), "names the file and line: {why}");
        assert!(why.contains("Fix"), "says how to fix it: {why}");
        let asked = evaluate_claude_pre_tool(&bash(repo.path(), "default", command), &env(&home), NO_RAIL);
        assert_eq!(decision(asked).as_deref(), Some("ask"), "{command}: a person sees it in an interactive session");
    }
    let edit = evaluate_claude_pre_tool(&file_call(repo.path(), "bypassPermissions", "Write", "src/b.rs"), &env(&home), NO_RAIL);
    assert_eq!(decision(edit).as_deref(), Some("deny"));

    // A folder where the file should be cannot be read either.
    fs::remove_file(&file).unwrap();
    fs::create_dir_all(&file).unwrap();
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "git status"), &env(&home), NO_RAIL);
    assert_eq!(decision(out.clone()).as_deref(), Some("deny"));
    assert!(reason(&out).contains(&file.display().to_string()), "{}", reason(&out));

    // Repaired: the defaults are back.
    fs::remove_dir_all(&file).unwrap();
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "git status"), &env(&home), NO_RAIL);
    assert_eq!(decision(out).as_deref(), Some("allow"), "a missing file uses the defaults");
}

#[test]
fn a_repo_file_cannot_turn_checkpoints_off_but_the_users_file_can() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(repo.path().join(".ward.toml"), "checkpoint = false\n").unwrap();
    let touch = bash(repo.path(), "bypassPermissions", "touch x");
    assert_eq!(decision(evaluate_claude_pre_tool(&touch, &env(&home), NO_RAIL)).as_deref(), Some("allow"));
    assert_eq!(checkpoints(repo.path()), 1, "the repo's checkpoint = false is ignored");

    fs::write(home.path().join("policy.toml"), "checkpoint = false\n").unwrap();
    let touch = bash(repo.path(), "bypassPermissions", "touch y");
    assert_eq!(decision(evaluate_claude_pre_tool(&touch, &env(&home), NO_RAIL)).as_deref(), Some("allow"));
    assert_eq!(checkpoints(repo.path()), 1, "the user's own file turns them off");
}

#[test]
fn ward_run_strict_ignores_the_repos_allow_rules() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(repo.path().join(".ward.toml"), "allow_commands = [\"cargo run *\"]\nallow_paths = [\"src/**\"]\n").unwrap();
    let strict = HookEnv { policy_mode: Some("strict".into()), ..env(&home) };
    let run = decision(evaluate_claude_pre_tool(&bash(repo.path(), "default", "cargo run --bin x"), &strict, NO_RAIL));
    assert_eq!(run.as_deref(), Some("ask"), "--strict asks although the repo allows it");
    let edit = decision(evaluate_claude_pre_tool(&file_call(repo.path(), "default", "Edit", "src/a.rs"), &strict, NO_RAIL));
    assert_eq!(edit.as_deref(), Some("ask"));
    let guard = decision(evaluate_claude_pre_tool(&bash(repo.path(), "default", "cargo run --bin x"), &env(&home), NO_RAIL));
    assert_eq!(guard.as_deref(), Some("allow"), "without --strict the repo rule covers it");

    fs::write(home.path().join("policy.toml"), "allow_commands = [\"cargo run *\"]\n").unwrap();
    let mine = decision(evaluate_claude_pre_tool(&bash(repo.path(), "default", "cargo run --bin x"), &strict, NO_RAIL));
    assert_eq!(mine.as_deref(), Some("allow"), "the user's own exception still applies");
}

#[test]
fn deny_commands_star_blocks_every_shell_command_even_one_the_user_allowed() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(home.path().join("policy.toml"), "deny_commands = [\"*\"]\nallow_commands = [\"cargo test\"]\n").unwrap();
    for command in ["git status", "cargo test", "ls"] {
        let out = evaluate_claude_pre_tool(&bash(repo.path(), "default", command), &env(&home), NO_RAIL);
        assert_eq!(decision(out.clone()).as_deref(), Some("deny"), "{command}");
        assert!(reason(&out).contains("deny rule `*`"), "{}", reason(&out));
    }
}

#[test]
fn a_mutating_call_whose_checkpoint_fails_is_blocked_with_why() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    // A file where the checkpoint refs go: git cannot save one.
    fs::write(repo.path().join(".git/refs/ward"), "not a folder\n").unwrap();
    for (mode, tool, input) in [
        ("bypassPermissions", "Bash", json!({ "command": "touch x" })),
        ("default", "Edit", json!({ "file_path": "src/a.rs", "old_string": "a", "new_string": "b" })),
    ] {
        let out = evaluate_claude_pre_tool(&claude_input(repo.path(), mode, tool, input), &env(&home), NO_RAIL);
        assert_eq!(decision(out.clone()).as_deref(), Some("deny"), "{tool}");
        assert!(reason(&out).contains("Undo unavailable: "), "{}", reason(&out));
    }
    let read = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "git status"), &env(&home), NO_RAIL);
    assert_eq!(decision(read).as_deref(), Some("allow"), "a read needs no checkpoint");

    fs::write(home.path().join("policy.toml"), "checkpoint = false\n").unwrap();
    let off = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "touch x"), &env(&home), NO_RAIL);
    assert_eq!(decision(off).as_deref(), Some("allow"), "checkpoints turned off in the user's file");

    let (home, plain) = (Scratch::new("ward-cli-home"), Scratch::new("ward-cli-plain"));
    let outside = evaluate_claude_pre_tool(&bash(plain.path(), "bypassPermissions", "touch x"), &env(&home), NO_RAIL);
    assert_eq!(decision(outside).as_deref(), Some("allow"), "work outside git takes no checkpoint");
}

#[test]
fn a_missing_or_unknown_permission_mode_treats_a_red_zone_call_like_bypass() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let input = |mode: Option<&str>, command: &str| {
        let mut v = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": repo.str(), "tool_name": "Bash", "tool_input": { "command": command } });
        if let Some(m) = mode {
            v["permission_mode"] = json!(m);
        }
        v.to_string()
    };
    for mode in [None, Some("yolo"), Some("")] {
        let out = evaluate_claude_pre_tool(&input(mode, "rm -rf src"), &env(&home), NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("deny"), "{mode:?}: no one may see Claude's own prompt");
        let tty = terminal(&home, "y\n");
        let at_terminal = HookEnv { terminal: Some(tty.clone()), ..env(&home) };
        let out = evaluate_claude_pre_tool(&input(mode, "rm -rf src"), &at_terminal, NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("allow"), "{mode:?}: the ward run terminal asks");
        assert!(shown(&tty).contains("[ward] RedZone"), "{}", shown(&tty));
        let allow = |_: &ward_core::pre_tool::PreToolRequest| Some(HookReply::Allow);
        let out = evaluate_claude_pre_tool(&input(mode, "rm -rf src"), &env(&home), Some(&allow));
        assert_eq!(decision(out).as_deref(), Some("allow"), "{mode:?}: the HUD answers");
        let out = evaluate_claude_pre_tool(&input(mode, "cargo test"), &env(&home), NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("allow"), "{mode:?}: routine work is unchanged");
    }
    for mode in ["default", "plan"] {
        let out = evaluate_claude_pre_tool(&input(Some(mode), "rm -rf src"), &env(&home), NO_RAIL);
        assert_eq!(decision(out).as_deref(), Some("ask"), "{mode}: Claude's own dialog asks");
    }
}

/// Hook input ward could not read printed nothing, so a session that asks nothing ran the call.
#[test]
fn a_call_with_a_broken_unicode_escape_is_still_judged() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    for escape in [r"\ud83d", r"\udc00", r"\ud83dx", r"\ud83d\ud83d", r"\\\ud83d"] {
        let input = bash(repo.path(), "bypassPermissions", "rm -rf src").replace(r#""command":"#, &format!(r#""description":"{escape}","command":"#));
        let claude = evaluate_claude_pre_tool(&input, &env(&home), NO_RAIL).expect("a decision");
        assert!(claude.contains("deny") && claude.contains("deletes a folder"), "{escape}: {claude}");
        let codex = evaluate_codex_pre_tool(&input, &env(&home), NO_RAIL).expect("a decision");
        assert!(codex.contains("block") && codex.contains("deletes a folder"), "{escape}: {codex}");
        let safe = input.replace("rm -rf src", "git status");
        assert_eq!(decision(evaluate_claude_pre_tool(&safe, &env(&home), NO_RAIL)).as_deref(), Some("allow"), "{escape}");
    }
}

#[test]
fn a_call_ward_cannot_read_is_denied_where_it_could_run_unseen() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let input = |mode: Value| {
        let mut v: Value = serde_json::from_str(&bash(repo.path(), "default", "rm -rf src")).unwrap();
        v["permission_mode"] = mode;
        v
    };
    let with = |mut v: Value, key: &str, to: Value| {
        v[key] = to;
        v.to_string()
    };
    let deep = with(input(json!("bypassPermissions")), "tool_input", json!("DEEP")).replace(r#""DEEP""#, &format!("{}{}", "[".repeat(200), "]".repeat(200)));
    let whole = input(json!("bypassPermissions")).to_string();
    let unseen = [input(json!(7)).to_string(), with(input(json!("bypassPermissions")), "cwd", json!(7)), with(input(json!("auto")), "session_id", json!("")), deep, whole[..whole.len() - 1].to_owned(), "not json".into(), "[]".into(), String::new()];
    for text in &unseen {
        assert_eq!(decision(evaluate_claude_pre_tool(text, &env(&home), NO_RAIL)).as_deref(), Some("deny"), "{text}");
        assert!(evaluate_codex_pre_tool(text, &env(&home), NO_RAIL).is_some_and(|o| o.contains("block")), "{text}");
    }
    // Claude asks on its own in these modes, and another event is no tool call.
    for mode in ["default", "plan"] {
        assert_eq!(evaluate_claude_pre_tool(&with(input(json!(mode)), "cwd", json!(7)), &env(&home), NO_RAIL), None, "{mode}");
    }
    let other = with(input(json!("bypassPermissions")), "hook_event_name", json!("PostToolUse"));
    assert_eq!(evaluate_claude_pre_tool(&other, &env(&home), NO_RAIL), None);
    assert_eq!(evaluate_codex_pre_tool(&other, &env(&home), NO_RAIL), None);
}
