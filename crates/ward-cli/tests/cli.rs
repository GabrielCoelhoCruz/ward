//! `ward-cli` as a user runs it: what it prints, its exit code, and the files it leaves.

mod common;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::{Scratch, checkpoints, repo};
use serde_json::{Value, json};

/// `ward-cli args…` in `dir`, isolated from the user's policy file and from any `ward run` around
/// the test, with `stdin` piped in.
fn ward_in(dir: &Path, args: &[&str], stdin: &str) -> Output {
    let config = dir.join(".test-config");
    let mut child = Command::new(env!("CARGO_BIN_EXE_ward-cli"))
        .args(args)
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", &config)
        .env_remove("WARD_POLICY_MODE")
        .env_remove("WARD_EPHEMERAL")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn ward(dir: &Path, args: &[&str]) -> Output {
    ward_in(dir, args, "")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn version_and_help_name_the_binary_and_its_commands() {
    let dir = Scratch::new("ward-cli-bin");
    let version = ward(dir.path(), &["--version"]);
    assert!(version.status.success());
    assert_eq!(stdout(&version).trim(), format!("ward-cli {}", env!("CARGO_PKG_VERSION")));
    let help = stdout(&ward(dir.path(), &["--help"]));
    for command in ["ward-cli run", "ward-cli init", "ward-cli policy", "ward-cli checkpoint", "ward-cli undo", "ward-cli diff", "ward-cli hook claude|codex --pre-tool"] {
        assert!(help.contains(command), "{command} in {help}");
    }
    let unknown = ward(dir.path(), &["frobnicate"]);
    assert_eq!(unknown.status.code(), Some(2));
}

#[test]
fn init_writes_a_starter_policy_once() {
    let repo = repo();
    let first = ward(&repo.path().join("src"), &["init"]);
    assert!(first.status.success(), "{first:?}");
    let text = fs::read_to_string(repo.path().join(".ward.toml")).unwrap();
    assert!(text.contains("mode = \"guard\""), "{text}");
    assert_eq!(ward(repo.path(), &["init"]).status.code(), Some(1), "an existing file needs --force");
    assert!(ward(repo.path(), &["init", "--force"]).status.success());
}

#[test]
fn policy_test_says_what_the_hook_would_do_and_allow_saves_a_rule() {
    let repo = repo();
    let safe = ward(repo.path(), &["policy", "test", "git", "status"]);
    assert!(stdout(&safe).starts_with("ALLOW"), "{}", stdout(&safe));
    let red = ward(repo.path(), &["policy", "test", "git reset --hard"]);
    assert!(stdout(&red).starts_with("ESCALATE (RedZone"), "{}", stdout(&red));

    assert!(ward(repo.path(), &["policy", "allow", "git reset --hard"]).status.success());
    let now = ward(repo.path(), &["policy", "test", "git reset --hard"]);
    assert!(stdout(&now).starts_with("ALLOW"), "{}", stdout(&now));
    assert!(stdout(&ward(repo.path(), &["policy", "show"])).contains("git reset --hard"));
}

#[test]
fn checkpoint_diff_and_undo_restore_the_work_tree() {
    let repo = repo();
    assert!(stdout(&ward(repo.path(), &["checkpoint", "before", "edit"])).starts_with("Created checkpoint"));
    fs::write(repo.path().join("src/a.rs"), "fn b() {}\n").unwrap();

    let list = stdout(&ward(repo.path(), &["checkpoints"]));
    assert!(list.contains("before edit"), "{list}");
    let diff = stdout(&ward(repo.path(), &["diff"]));
    assert!(diff.contains("-fn a() {}") && diff.contains("+fn b() {}"), "{diff}");

    let undo = ward(repo.path(), &["undo"]);
    assert!(undo.status.success(), "{undo:?}");
    assert_eq!(fs::read_to_string(repo.path().join("src/a.rs")).unwrap(), "fn a() {}\n");
}

#[test]
fn the_pre_tool_hook_reads_stdin_and_prints_the_decision() {
    let repo = repo();
    let call = |mode: &str, command: &str| {
        json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": repo.str(), "permission_mode": mode, "tool_name": "Bash", "tool_input": { "command": command } }).to_string()
    };
    let decision = |out: Output| -> String {
        assert!(out.status.success());
        let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
        v["hookSpecificOutput"]["permissionDecision"].as_str().unwrap().to_owned()
    };
    assert_eq!(decision(ward_in(repo.path(), &["hook", "claude", "--pre-tool"], &call("bypassPermissions", "git status"))), "allow");
    assert_eq!(decision(ward_in(repo.path(), &["hook", "claude", "--pre-tool"], &call("bypassPermissions", "rm -rf src"))), "deny");
    assert_eq!(checkpoints(repo.path()), 0, "neither read-only git status nor a denied call creates a checkpoint");
    assert_eq!(decision(ward_in(repo.path(), &["hook", "claude", "--pre-tool"], &call("bypassPermissions", "touch x"))), "allow");
    assert_eq!(checkpoints(repo.path()), 1, "an allowed mutating call saves the tree first");

    let codex = json!({ "hook_event_name": "PreToolUse", "session_id": "c1", "cwd": repo.str(), "tool_name": "Bash", "tool_input": { "command": "rm -rf src" } }).to_string();
    let out = ward_in(repo.path(), &["hook", "codex", "--pre-tool"], &codex);
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["decision"], "block");
}

#[test]
fn the_permission_request_hook_prints_nothing_so_the_tool_asks() {
    let repo = repo();
    let ask = json!({ "hook_event_name": "PermissionRequest", "session_id": "s1", "cwd": repo.str(), "tool_name": "Bash", "tool_input": { "command": "rm -rf src" } }).to_string();
    for agent in ["claude", "codex"] {
        let out = ward_in(repo.path(), &["hook", agent], &ask);
        assert!(out.status.success());
        assert_eq!(stdout(&out), "", "{agent}");
    }
}

#[test]
fn run_names_its_usage_without_an_agent() {
    let dir = Scratch::new("ward-cli-bin");
    let out = ward(dir.path(), &["run"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: ward run"), "{out:?}");
}
