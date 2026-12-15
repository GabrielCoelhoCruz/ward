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
use ward_core::risk::RiskCategory;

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
    assert!(lines[3].starts_with("[ward] Allow once [y], Allow for repo [r], or Deny [N]? "), "{text}");
    assert!(!repo.path().join(".ward.toml").exists(), "allow once saves no rule");
}

#[test]
fn allow_for_repo_at_the_terminal_saves_the_exact_command_and_it_then_runs_unasked() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let tty = terminal(&home, "r\n");
    let env_tty = HookEnv { terminal: Some(tty.clone()), ..env(&home) };
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "git reset --hard"), &env_tty, NO_RAIL);
    assert_eq!(decision(out).as_deref(), Some("allow"));
    let saved = PolicyConfig::parse_toml(&fs::read_to_string(repo.path().join(".ward.toml")).unwrap()).unwrap();
    assert_eq!(saved.allow_commands, vec!["git reset --hard"]);
    assert!(shown(&tty).contains(".ward.toml"), "says where the rule went: {}", shown(&tty));

    let again = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "git reset --hard"), &env(&home), NO_RAIL);
    assert_eq!(decision(again).as_deref(), Some("allow"), "the saved rule covers it with no terminal");
}

#[test]
fn allow_for_repo_is_refused_for_secrets_and_denies() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    let tty = terminal(&home, "r\n");
    let env = HookEnv { terminal: Some(tty.clone()), ..env(&home) };
    let out = evaluate_claude_pre_tool(&bash(repo.path(), "bypassPermissions", "cat .env"), &env, NO_RAIL);
    assert_eq!(decision(out).as_deref(), Some("deny"));
    assert!(shown(&tty).contains("Not saved"), "says why: {}", shown(&tty));
    assert!(!repo.path().join(".ward.toml").exists());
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

fn red(rule: Option<&str>, category: RiskCategory) -> RedZone {
    RedZone { category, summary: "git reset --hard".into(), reason: "discards uncommitted work".into(), rule: rule.map(str::to_owned) }
}

fn answer(typed: &str, red: &RedZone) -> (PreToolReply, String) {
    let mut out = Vec::new();
    let reply = prompt_decision(&mut Cursor::new(typed.as_bytes()), &mut out, red);
    (reply, String::from_utf8(out).unwrap())
}

#[test]
fn prompt_decision_reads_one_line() {
    let waivable = red(Some("git reset --hard"), RiskCategory::DestructiveGit);
    for typed in ["y\n", "Y\n", "yes\n", " yes \r\n"] {
        assert!(matches!(answer(typed, &waivable).0, PreToolReply::Allow { .. }), "{typed:?}");
    }
    for typed in ["r\n", "repo\n"] {
        assert!(matches!(answer(typed, &waivable).0, PreToolReply::AllowAndSaveRepoRule { ref rule, .. } if rule == "git reset --hard"), "{typed:?}");
    }
    for typed in ["", "\n", "n\n", "deny\n", "allow\n"] {
        assert!(matches!(answer(typed, &waivable).0, PreToolReply::Deny { .. }), "{typed:?}");
    }
    let (reply, shown) = answer("y\n", &waivable);
    assert!(matches!(reply, PreToolReply::Allow { .. }));
    assert_eq!(
        shown.lines().take(3).collect::<Vec<_>>(),
        ["[ward] RedZone (destructive git): git reset --hard", "[ward] discards uncommitted work", "[ward] Allow once [y], Allow for repo [r], or Deny [N]? "]
    );
}

#[test]
fn prompt_decision_never_saves_a_rule_for_secrets_scope_or_raw_disks() {
    for (rule, category) in [(None, RiskCategory::SecretAccess), (Some("../x/**"), RiskCategory::ScopeEscape), (None, RiskCategory::DestructiveFs)] {
        let (reply, shown) = answer("r\n", &red(rule, category));
        assert!(matches!(reply, PreToolReply::Deny { .. }), "{category:?}");
        assert!(shown.contains("Not saved"), "{shown}");
    }
}

#[test]
fn prompt_decision_shows_control_characters_escaped() {
    let sneaky = RedZone { category: RiskCategory::DestructiveFs, summary: "rm -rf x\u{1b}[2K".into(), reason: "r".into(), rule: None };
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
}

#[test]
fn the_repo_policy_and_mode_override_layer_over_the_global_file() {
    let (home, repo) = (Scratch::new("ward-cli-home"), repo());
    fs::write(home.path().join("policy.toml"), "allow_commands = [\"make deploy\"]\n").unwrap();
    fs::write(repo.path().join(".ward.toml"), "allow_commands = [\"docker compose up\"]\n").unwrap();
    let (policy, root) = policy_eval::load_effective_policy(&home.path().join("policy.toml"), &repo.path().join("src"), Some("strict"));
    assert_eq!(root.as_deref(), Some(repo.path()));
    assert_eq!(policy.allow_commands, vec!["make deploy", "docker compose up"]);
    assert_eq!(policy.mode, ward_core::policy::PolicyMode::Strict);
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
