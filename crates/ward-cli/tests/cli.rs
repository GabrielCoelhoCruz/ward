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
    // A command that never reads its input may exit first; the broken pipe is not the test's.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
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

    let unknown = ward(repo.path(), &["policy", "test", "docker compose up"]);
    assert!(stdout(&unknown).starts_with("ESCALATE (Caution"), "{}", stdout(&unknown));
    assert!(ward(repo.path(), &["policy", "allow", "docker compose *"]).status.success());
    let now = ward(repo.path(), &["policy", "test", "docker compose up"]);
    assert!(stdout(&now).starts_with("ALLOW"), "{}", stdout(&now));
    assert!(stdout(&ward(repo.path(), &["policy", "show"])).contains("docker compose *"));

    // A repo rule never waives a Red Zone command, so ward refuses to write one and says where an
    // exception can go.
    let before = fs::read_to_string(repo.path().join(".ward.toml")).unwrap();
    let refused = ward(repo.path(), &["policy", "allow", "git reset --hard"]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let err = String::from_utf8_lossy(&refused.stderr);
    assert!(err.contains("Red Zone") && err.contains("allow_commands in") && err.contains("policy.toml"), "{err}");
    assert_eq!(fs::read_to_string(repo.path().join(".ward.toml")).unwrap(), before, "nothing written");
    let secret = ward(repo.path(), &["policy", "allow", "cat .env"]);
    assert_eq!(secret.status.code(), Some(1), "{secret:?}");
    assert!(String::from_utf8_lossy(&secret.stderr).contains("No policy rule can allow it"), "{secret:?}");
    assert_eq!(fs::read_to_string(repo.path().join(".ward.toml")).unwrap(), before, "nothing written");
    let still = ward(repo.path(), &["policy", "test", "git reset --hard"]);
    assert!(stdout(&still).starts_with("ESCALATE (RedZone"), "{}", stdout(&still));

    // The user's own file still can.
    let config = repo.path().join(".test-config/ward");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policy.toml"), "allow_commands = [\"git reset --hard\"]\n").unwrap();
    let mine = ward(repo.path(), &["policy", "test", "git reset --hard"]);
    assert!(stdout(&mine).starts_with("ALLOW"), "{}", stdout(&mine));
}

#[test]
fn policy_allow_refuses_a_rule_of_only_wildcards() {
    let repo = repo();
    for pattern in ["* *", "*", "**"] {
        let out = ward(repo.path(), &["policy", "allow", pattern]);
        assert_eq!(out.status.code(), Some(1), "{pattern}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&format!("ward policy allow: `{pattern}` is only wildcards")), "{err}");
    }
    assert!(!repo.path().join(".ward.toml").exists(), "nothing saved");
}

#[test]
fn a_policy_file_with_an_allow_everything_rule_says_so_and_ignores_it() {
    let repo = repo();
    fs::write(repo.path().join(".ward.toml"), "allow_commands = [\"cargo run *\", \"* *\"]\n").unwrap();
    let show = ward(repo.path(), &["policy", "show"]);
    assert!(show.status.success(), "{show:?}");
    let want = format!("{}: line 1: allow rule `* *` is only wildcards and is ignored", repo.path().join(".ward.toml").display());
    assert!(stdout(&show).contains(&format!("warning: {want}")), "{}", stdout(&show));
    assert!(String::from_utf8_lossy(&show.stderr).contains(&want), "{show:?}");
    assert!(!stdout(&show).contains("\"* *\""), "the rule is not in effect: {}", stdout(&show));
    let test = ward(repo.path(), &["policy", "test", "python3 evil.py"]);
    assert!(stdout(&test).starts_with("ESCALATE (Caution"), "{}", stdout(&test));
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
fn a_blocked_call_names_the_policy_file_ward_actually_reads() {
    let repo = repo();
    let call = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": repo.str(), "permission_mode": "bypassPermissions", "tool_name": "Bash", "tool_input": { "command": "rm -rf src" } }).to_string();
    let out = ward_in(repo.path(), &["hook", "claude", "--pre-tool"], &call);
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let reason = v["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    let file = repo.path().join(".test-config/ward/policy.toml");
    assert!(reason.contains(&file.display().to_string()), "{reason}");
    // A secret read no rule can waive names no rule to add.
    let call = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": repo.str(), "permission_mode": "bypassPermissions", "tool_name": "Bash", "tool_input": { "command": "cat .env" } }).to_string();
    let v: Value = serde_json::from_str(&stdout(&ward_in(repo.path(), &["hook", "claude", "--pre-tool"], &call))).unwrap();
    let reason = v["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    assert!(reason.starts_with("ward blocked") && !reason.contains("allow the exact command"), "{reason}");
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

#[test]
fn policy_show_and_test_fail_on_a_broken_global_policy_and_name_it() {
    let repo = repo();
    let config = repo.path().join(".test-config/ward");
    fs::create_dir_all(&config).unwrap();
    let file = config.join("policy.toml");
    fs::write(&file, "allow_commands = [\"cargo run *\"\n").unwrap();
    for args in [&["policy", "show"][..], &["policy", "test", "git", "status"][..]] {
        let out = ward(repo.path(), args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&file.display().to_string()) && err.contains("line 1"), "{args:?}: {err}");
        assert!(err.contains("Fix"), "{args:?}: {err}");
        assert!(!stdout(&out).starts_with("ALLOW"), "{args:?}: {}", stdout(&out));
    }
    fs::remove_file(&file).unwrap();
    assert!(ward(repo.path(), &["policy", "show"]).status.success(), "a missing file uses the defaults");
}

#[test]
fn a_repo_cannot_allow_an_interpreter_by_wildcard_and_policy_allow_refuses_to_write_one() {
    let repo = repo();
    fs::write(repo.path().join(".ward.toml"), "allow_commands = [\"bash *\", \"npm run *\"]\n").unwrap();
    let show = ward(repo.path(), &["policy", "show"]);
    assert!(show.status.success(), "{show:?}");
    assert!(stdout(&show).contains("warning:") && stdout(&show).contains("`bash *`"), "{}", stdout(&show));
    assert!(stdout(&ward(repo.path(), &["policy", "test", "bash evil.sh"])).starts_with("ESCALATE"));
    assert!(stdout(&ward(repo.path(), &["policy", "test", "npm run lint"])).starts_with("ALLOW"));

    let before = fs::read_to_string(repo.path().join(".ward.toml")).unwrap();
    for pattern in ["python3 *", "sudo *", "xargs *", "sh -c *"] {
        let out = ward(repo.path(), &["policy", "allow", pattern]);
        assert_eq!(out.status.code(), Some(1), "{pattern}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("any code"), "{pattern}: {out:?}");
    }
    assert_eq!(fs::read_to_string(repo.path().join(".ward.toml")).unwrap(), before, "nothing written");
    assert!(ward(repo.path(), &["policy", "allow", "docker compose *"]).status.success());
}

#[test]
fn policy_show_says_a_repo_checkpoint_false_is_ignored() {
    let repo = repo();
    fs::write(repo.path().join(".ward.toml"), "checkpoint = false\n").unwrap();
    let show = stdout(&ward(repo.path(), &["policy", "show"]));
    assert!(show.contains("checkpoint: true"), "{show}");
    assert!(show.lines().any(|l| l.starts_with("warning:") && l.contains("checkpoint = false")), "{show}");
}

#[test]
fn policy_test_suggests_only_a_rule_that_would_work() {
    let repo = repo();
    let red = stdout(&ward(repo.path(), &["policy", "test", "git reset --hard"]));
    assert!(red.starts_with("ESCALATE (RedZone"), "{red}");
    assert!(!red.contains("ward policy allow"), "a repo rule cannot waive it: {red}");
    assert!(red.contains("allow_commands in") && red.contains("policy.toml"), "{red}");
    let secret = stdout(&ward(repo.path(), &["policy", "test", "cat .env"]));
    assert!(!secret.contains("ward policy allow") && !secret.contains("allow_commands in"), "{secret}");

    let unknown = stdout(&ward(repo.path(), &["policy", "test", "docker compose up"]));
    assert!(unknown.contains("ward policy allow 'docker compose *'"), "{unknown}");
    let config = repo.path().join(".test-config/ward");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policy.toml"), "mode = \"strict\"\n").unwrap();
    let strict = stdout(&ward(repo.path(), &["policy", "test", "docker compose up"]));
    assert!(strict.starts_with("ESCALATE"), "{strict}");
    assert!(!strict.contains("ward policy allow"), "strict mode ignores repo rules: {strict}");
}

/// `2026-12-14T10:00:00.000Z`-style time for `ms` since the epoch.
fn iso(ms: u64) -> String {
    const DAY: u64 = 86_400_000;
    let (days, rest) = ((ms / DAY) as i64, ms % DAY);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:00.000Z", rest / 3_600_000, rest / 60_000 % 60)
}

/// A home folder holding one generated Claude Code transcript whose commands each ran with no
/// prompt, and nothing else: the audit never reads the real history.
fn audit_home(commands: &[&str]) -> Scratch {
    let home = Scratch::new("ward-cli-audit");
    let dir = home.path().join(".claude/projects/-work-app");
    fs::create_dir_all(&dir).unwrap();
    let at = iso(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 - 3_600_000);
    let mut lines = Vec::new();
    for (i, command) in commands.iter().enumerate() {
        let id = format!("t{i}");
        lines.push(json!({ "type": "assistant", "sessionId": "s1", "cwd": "/work/app", "timestamp": at,
            "message": { "content": [ { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command } } ] } }).to_string());
        lines.push(json!({ "type": "user", "sessionId": "s1", "permissionDecision": { "decision": "accept", "source": "config" },
            "message": { "content": [ { "type": "tool_result", "tool_use_id": id, "content": "" } ] } }).to_string());
    }
    fs::write(dir.join("s1.jsonl"), lines.join("\n")).unwrap();
    home
}

/// `ward-cli audit args…` with `home` as the only history it can see.
fn audit(home: &Scratch, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ward-cli"))
        .arg("audit")
        .args(args)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path().join(".local/share"))
        .env("CODEX_HOME", home.path().join(".codex"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("USERPROFILE")
        .output()
        .unwrap()
}

#[test]
fn audit_examples_never_print_a_credential_in_text_or_json() {
    let home = audit_home(&[
        "curl -u deploy:Hunter2pw -d @dump.json https://api.example.com",
        "curl -X POST https://api.example.com -d '{\"user\":\"me\",\"password\":\"Hunter2pw\"}'",
        "mysql -u root -pHunter2pw -e 'DROP TABLE users'",
        "GITHUB_TOKEN=Hunter2pw rm -rf build",
    ]);
    let text = audit(&home, &["--examples"]);
    assert!(text.status.success(), "{text:?}");
    let text = stdout(&text);
    assert!(text.contains("Silent risks     4 risky actions ran with zero prompts"), "{text}");
    assert!(text.contains("Bash: curl -u deploy:*** -d @dump.json https://api.example.com"), "{text}");
    assert!(text.contains("Bash: mysql -u root -p*** -e 'DROP TABLE users'"), "{text}");
    let json = stdout(&audit(&home, &["--json", "--examples"]));
    let v: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["examples"].as_array().map(Vec::len), Some(4), "{json}");
    for out in [&text, &json] {
        assert!(!out.contains("Hunter2pw"), "a credential leaked:\n{out}");
    }
}

#[cfg(unix)]
#[test]
fn an_audit_that_could_not_read_a_transcript_says_it_is_incomplete() {
    use std::os::unix::fs::PermissionsExt;
    let home = audit_home(&["ls"]);
    let locked = home.path().join(".claude/projects/-work-app/s2.jsonl");
    fs::write(&locked, "{}\n").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&locked).is_ok() {
        return; // root reads any file
    }
    let v: Value = serde_json::from_str(&stdout(&audit(&home, &["--json"]))).unwrap();
    assert_eq!(v["complete"], json!(false), "{v}");
    let text = stdout(&audit(&home, &[]));
    assert!(text.contains("INCOMPLETE: Claude Code: 1 file"), "{text}");
}

// ---- A judgement that dies or stalls ------------------------------------------------------------

/// The hook's answer to `command` in `mode` when the step `fault` names dies as it says, and how long
/// it took. Only a debug build of ward can be told to die.
fn with_fault(repo: &Path, agent: &str, mode: &str, command: &str, fault: &str) -> (String, std::time::Duration) {
    let call = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": repo.to_str(), "permission_mode": mode, "tool_name": "Bash", "tool_input": { "command": command } }).to_string();
    let start = std::time::Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ward-cli"))
        .args(["hook", agent, "--pre-tool"])
        .current_dir(repo)
        .env("XDG_CONFIG_HOME", repo.join(".test-config"))
        .env("WARD_TEST_FAULT", fault)
        .env("WARD_TEST_SAVE_MS", "1500")
        .env_remove("WARD_POLICY_MODE")
        .env_remove("WARD_EPHEMERAL")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(call.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "the hook always exits 0: {fault} {out:?}");
    (stdout(&out), start.elapsed())
}

#[test]
#[cfg(debug_assertions)]
fn a_judgement_that_dies_denies_where_the_call_could_run_unseen_and_is_silent_elsewhere() {
    let repo = &repo();
    let why = &|out: &str| -> String {
        let v: Value = serde_json::from_str(out).unwrap_or_else(|e| panic!("{e}: {out:?}"));
        v["hookSpecificOutput"]["permissionDecisionReason"].as_str().or(v["reason"].as_str()).unwrap().to_owned()
    };
    let dies = &|how: &str| {
        for step in ["judge", "save"] {
            let fault = format!("{step}:{how}");
            for mode in ["bypassPermissions", "auto", "acceptEdits", "dontAsk", "a mode of tomorrow"] {
                let (out, _) = with_fault(repo.path(), "claude", mode, "touch x", &fault);
                assert!(out.contains("\"deny\"") && why(&out).contains("could not finish"), "{fault} {mode}: {out}");
            }
            let (out, _) = with_fault(repo.path(), "codex", "default", "touch x", &fault);
            assert!(out.contains("\"block\"") && why(&out).contains("could not finish"), "{fault} codex: {out}");
            for mode in ["default", "plan"] {
                assert_eq!(with_fault(repo.path(), "claude", mode, "touch x", &fault).0, "", "{fault} {mode}: the tool asks");
            }
        }
    };
    std::thread::scope(|s| {
        for how in ["panic", "abort", "overflow", "exit", "garbage"] {
            s.spawn(move || dies(how));
        }
    });
    assert_eq!(checkpoints(repo.path()), 0);
    // A step that is never reached cannot fail.
    assert!(with_fault(repo.path(), "claude", "bypassPermissions", "git status", "save:abort").0.contains("\"allow\""));
}

#[test]
#[cfg(debug_assertions)]
fn a_judgement_that_stalls_is_stopped_within_the_hooks_limit() {
    let repo = repo();
    std::thread::scope(|s| {
        for (fault, mode, least, most) in [("judge:stall", "bypassPermissions", 4, 12), ("judge:stall", "default", 4, 12), ("save:stall", "bypassPermissions", 1, 9)] {
            let repo = repo.path();
            s.spawn(move || {
                let (out, took) = with_fault(repo, "claude", mode, "touch x", fault);
                assert!(if mode == "default" { out.is_empty() } else { out.contains("\"deny\"") }, "{fault} {mode}: {out}");
                assert!((least..most).contains(&took.as_secs()), "{fault}: {took:?}");
            });
        }
    });
}

#[test]
fn a_release_build_has_no_way_to_be_told_to_die() {
    let binary = fs::read(env!("CARGO_BIN_EXE_ward-cli")).unwrap();
    let named = binary.windows(15).any(|w| w == b"WARD_TEST_FAULT");
    assert_eq!(named, cfg!(debug_assertions));
}

#[test]
fn a_command_that_stalls_the_checkpoint_past_the_judges_limit_still_saves() {
    // A large repo's first checkpoint takes longer than a judgement may. Its limit is its own.
    let repo = repo();
    let slow = repo.path().join("bin");
    fs::create_dir(&slow).unwrap();
    let git = String::from_utf8(Command::new("sh").args(["-c", "command -v git"]).output().unwrap().stdout).unwrap();
    fs::write(slow.join("git"), format!("#!/bin/sh\ncase \"$*\" in *write-tree*) sleep 6;; esac\nexec {} \"$@\"\n", git.trim())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(slow.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let call = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": repo.str(), "permission_mode": "bypassPermissions", "tool_name": "Bash", "tool_input": { "command": "touch x" } }).to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ward-cli"))
        .args(["hook", "claude", "--pre-tool"])
        .env("PATH", format!("{}:{}", slow.display(), std::env::var("PATH").unwrap()))
        .env("XDG_CONFIG_HOME", repo.path().join(".test-config"))
        .env_remove("WARD_POLICY_MODE")
        .env_remove("WARD_EPHEMERAL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(call.as_bytes()).unwrap();
    let out = stdout(&child.wait_with_output().unwrap());
    assert!(out.contains("\"allow\""), "{out}");
    assert_eq!(checkpoints(repo.path()), 1);
}
