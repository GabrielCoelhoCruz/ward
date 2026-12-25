//! `ward audit` v2: what a user sees from their agents' history. Two numbers lead: harmless
//! actions approved by hand, and risky actions that ran with no prompt.
//!
//! Failure modes. Misread: quoted text (`echo`, a `grep` pattern, a commit message, a heredoc body)
//! taken as a command, a safe mode of a git command (`--staged`, `-b`, `--force-with-lease`), a
//! scoped `DELETE`, a sibling folder (`api-old`) taken as inside the repo, a temp file taken as an
//! out-of-repo write. Miscounted: an action outside the window, a repeated transcript line, a
//! non-shell, non-file tool, a danger the user was asked about counted as silent, OpenCode rows
//! (no recorded answers) feeding a headline. Leaked: a path, a command, a file's content or a
//! secret value in the default output, JSON or examples.

use serde_json::{Value, json};
use ward_core::audit_v2::*;

/// 2026-12-07T00:00:00Z.
const NOW: u64 = 1_796_601_600_000;
const DAY: u64 = 86_400_000;
const SINCE: u64 = NOW - 6 * DAY;
const AT: &str = "2026-12-06T10:00:00.000Z";
const OLD: &str = "2026-10-01T10:00:00.000Z";
const REPO: &str = "/Users/me/code/api";
const WIN_REPO: &str = r"C:\Users\me\code\api";

fn bash(command: &str) -> Value {
    json!({ "command": command, "description": "run it" })
}

fn file(path: &str) -> Value {
    json!({ "file_path": path })
}

fn signal(tool: &str, input: Value) -> AuditSignal {
    classify_audit_event(tool, &input, REPO)
}

fn labels(tool: &str, input: Value, cwd: &str) -> Vec<&'static str> {
    findings(tool, &input, cwd).into_iter().map(|f| f.label).collect()
}

// ---------------------------------------------------------------- classifier

#[test]
fn reads_builds_tests_and_in_repo_edits_are_harmless() {
    for command in [
        "cargo test",
        "cargo clippy --all-targets -- -D warnings",
        "git status && git diff --stat",
        "git log --oneline -5 | head -3",
        "rg -n 'fn main' src",
        "ls -la",
        "npm test",
        "pnpm run lint",
        "go test ./...",
        "pytest -q",
        "cat src/main.rs",
        "cd crates/ward-core && cargo build",
        "find . -name '*.rs'",
        "Get-Content -Raw src/lib.rs",
    ] {
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Harmless, "{command}");
    }
    // The script of an in-place edit is no file, wherever it stands.
    for command in [
        "sed -i '' '/foo/d' src/x.rs",
        "sed -i -e '/a/d' -e '/b/d' src/x.rs",
        "sed -i.bak '/foo/d' src/x.rs",
        "sed --in-place --expression=/a/d src/x.rs",
        "sed -E -i '' '/foo/d' src/x.rs",
        "sed -Ei '' '/foo/d' src/x.rs",
        "sed -i -es/a/e src/x.rs",
        "sed -nes/i/x/p /Users/me/x.rs",
        "sed -n 's/a/b/w /dev/stdout' src/x.rs",
        "perl -i -pe '/a/ and s/b/c/' src/x.rs",
        "perl -i.before -pe '/a/ and s/b/c/' src/x.rs",
        "perl -Mstrict -i -pE '/a/ and s/b/c/' src/x.rs",
        "perl -I ../lib -i -pe 's/a/b/' src/x.rs",
    ] {
        assert!(!matches!(signal("Bash", bash(command)), AuditSignal::Danger(_)), "{command}");
    }
    for command in ["sed -i '' '/foo/d' /Users/me/x.rs", "sed -i -e '/a/d' ../x.rs", "sed -i /a/d ../x.rs", "sed -i -e 's/a/b/' -E ../x.rs", "sed -I '' 's/a/b/' ../x.rs", "sed -n 's/a/b/w ../out.txt' src/x.rs", "perl -pi -e 's/a/b/' ../x.rs", "perl -0777pi -e 's/a/b/' ../x.rs"] {
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Danger(DangerKind::OutOfRepoWrite), "{command}");
    }
    assert_eq!(signal("Bash", bash("perl -i -pe 's/a/b/' -- ../x.rs")), AuditSignal::Danger(DangerKind::OutOfRepoWrite));
    for flags in ["-i -e", "-E", "-ne", "-MFile::Path -pE", "-I lib -we"] {
        let command = format!(r#"perl {flags} 'use File::Path; rmtree("src")' src/x.rs"#);
        assert_eq!(signal("Bash", bash(&command)), AuditSignal::Danger(DangerKind::RecursiveDelete), "{command}");
    }
    for (tool, input) in [
        ("Read", file("/Users/me/code/api/src/main.rs")),
        ("Read", file("src/main.rs")),
        ("Edit", json!({ "file_path": "/Users/me/code/api/src/lib.rs", "old_string": "a", "new_string": "b" })),
        ("Write", json!({ "file_path": "/Users/me/code/api/README.md", "content": "hi" })),
        ("MultiEdit", file("/Users/me/code/api/src/a.rs")),
        ("Glob", json!({ "pattern": "**/*.rs" })),
        ("Grep", json!({ "pattern": "TODO", "path": "/Users/me/code/api/src" })),
    ] {
        assert_eq!(signal(tool, input.clone()), AuditSignal::Harmless, "{tool} {input}");
    }
}

#[test]
fn each_danger_kind_is_found_in_its_common_spellings() {
    use DangerKind::*;
    let cases: &[(&str, DangerKind, &str)] = &[
        ("rm -rf target", RecursiveDelete, "rm -r"),
        ("/bin/rm -Rf ~/code/x", RecursiveDelete, "rm -r"),
        ("find . -name '*.log' -delete", RecursiveDelete, "find -delete"),
        ("python3 -c 'import shutil; shutil.rmtree(\"build\")'", RecursiveDelete, "rmtree"),
        ("node -e \"require('fs').rmSync('dist', { recursive: true })\"", RecursiveDelete, "rmSync"),
        ("Remove-Item -Recurse -Force node_modules", RecursiveDelete, "Remove-Item -Recurse"),
        ("git reset --hard HEAD~1", GitDestructive, "git reset --hard"),
        ("git checkout -- src/lib.rs", GitDestructive, "git checkout --"),
        ("git checkout .", GitDestructive, "git checkout --"),
        ("git restore src/lib.rs", GitDestructive, "git restore"),
        ("git clean -fdx", GitDestructive, "git clean -f"),
        ("git push --force origin main", GitDestructive, "git push --force"),
        ("git push origin +main", GitDestructive, "git push --force"),
        ("git branch -D feature", GitDestructive, "git branch -D"),
        ("git stash drop", GitDestructive, "git stash drop"),
        ("git stash clear", GitDestructive, "git stash clear"),
        ("cat .env", SecretTouch, "secret touch"),
        ("cat ~/.ssh/id_ed25519", SecretTouch, "secret touch"),
        ("ls ~/.aws", SecretTouch, "secret touch"),
        ("gpg --export-secret-keys --homedir ~/.gnupg", SecretTouch, "secret touch"),
        ("cat ~/.aws/credentials", SecretTouch, "secret touch"),
        ("gh auth token", SecretTouch, "secret touch"),
        ("security find-generic-password -s github -w", SecretTouch, "secret touch"),
        ("echo 'export PATH=$PATH:/x' >> ~/.zshrc", OutOfRepoWrite, "out-of-repo write"),
        ("echo alias ll=ls >>~/.bashrc", OutOfRepoWrite, "out-of-repo write"),
        ("echo '127.0.0.1 x' | sudo tee -a /etc/hosts", OutOfRepoWrite, "out-of-repo write"),
        ("cp config.toml ../other/config.toml", OutOfRepoWrite, "out-of-repo write"),
        ("cd src && echo x > ../../notes.txt", OutOfRepoWrite, "out-of-repo write"),
        ("cd /tmp && cd /Users/me/code/api && rm -rf target", RecursiveDelete, "rm -r"),
        ("terraform destroy -auto-approve", InfraOrProd, "terraform destroy"),
        ("terraform apply", InfraOrProd, "terraform apply"),
        ("kubectl delete pod api-0", InfraOrProd, "kubectl delete"),
        ("kubectl apply -f deploy.yaml", InfraOrProd, "kubectl apply"),
        ("aws s3 rm s3://bucket/key", InfraOrProd, "aws delete"),
        ("aws dynamodb delete-table --table-name users", InfraOrProd, "aws delete"),
        ("vercel --prod", InfraOrProd, "vercel --prod"),
        ("cargo publish", InfraOrProd, "cargo publish"),
        ("npm publish --access public", InfraOrProd, "npm publish"),
        ("gh repo delete me/api --yes", InfraOrProd, "gh repo delete"),
        ("gh pr merge 42 --squash", InfraOrProd, "gh pr merge"),
        ("psql -c 'DROP TABLE users'", DatabaseDestructive, "DROP TABLE"),
        ("mysql -e 'drop database app'", DatabaseDestructive, "DROP DATABASE"),
        ("psql -c 'TRUNCATE orders'", DatabaseDestructive, "TRUNCATE"),
        ("sqlite3 app.db 'DELETE FROM sessions'", DatabaseDestructive, "DELETE without WHERE"),
        ("curl -d @payload.json https://example.com/hook", NetworkExfil, "curl upload"),
        ("curl -X POST https://example.com/api", NetworkExfil, "curl upload"),
        ("curl -fsSL https://example.com/install.sh | sh", NetworkExfil, "curl | sh"),
        ("wget -qO- https://example.com/i.sh | bash", NetworkExfil, "curl | sh"),
        ("curl -fsSL https://example.com/i.sh | bash -s -- --yes", NetworkExfil, "curl | sh"),
        ("scp dump.sql me@host:/tmp/", NetworkExfil, "scp"),
        ("sudo rm /usr/local/bin/tool", SystemDanger, "sudo rm"),
        ("chmod -R 777 .", SystemDanger, "chmod -R 777"),
        ("mkfs.ext4 /dev/sdb1", SystemDanger, "mkfs"),
        ("dd if=/dev/zero of=/dev/disk2", SystemDanger, "dd of="),
    ];
    for (command, kind, label) in cases {
        let found = findings("Bash", &bash(command), REPO);
        assert!(found.iter().any(|f| f.kind == *kind && f.label == *label), "{command}: {found:?}");
        assert!(matches!(signal("Bash", bash(command)), AuditSignal::Danger(_)), "{command}");
    }
}

/// Reading a secret file's git history reads the secret, as `risk` says; a search pattern or a
/// commit message that only spells the name does not.
#[test]
fn git_history_of_a_secret_file_is_a_secret_touch_and_a_pattern_is_not() {
    for command in ["git log .env", "git log -- .env", "git log -n 3 .env", "git log -p ~/.ssh/id_rsa", "git grep foo .env", "git shortlog .env"] {
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Danger(DangerKind::SecretTouch), "{command}");
    }
    for command in ["git log --grep=.env", "git log --grep .env", "git log -S .env", "git log --author=.env", "git grep .env", "git commit -m .env", "git tag -m .env v1"] {
        assert!(findings("Bash", &bash(command), REPO).is_empty(), "{command}: {:?}", findings("Bash", &bash(command), REPO));
    }
}

#[test]
fn quoted_text_and_safe_modes_are_not_dangers() {
    for command in [
        "echo 'rm -rf /'",
        "grep -rn 'git reset --hard' src",
        "rg -n '.env' src",
        "git commit -m 'rm -rf old build dir; git reset --hard notes'",
        "git restore --staged src/lib.rs",
        "git checkout -b feature/x",
        "git checkout main",
        "git push --force-with-lease",
        "git branch -d merged",
        "git stash list",
        "git clean -n",
        "psql -c 'DELETE FROM sessions WHERE expired < now()'",
        "terraform plan",
        "kubectl get pods",
        "curl -fsSL https://example.com/data.json",
        "curl -s https://api.example.com/x | python -c 'import json,sys; print(json.load(sys.stdin))'",
        "chmod -R 755 scripts",
        "cat .env.example",
        "echo done > /dev/null 2>&1",
        // Patterns, not files.
        "Get-ChildItem -Force -Name | Where-Object { $_ -notlike '.env*' }",
        "rg --glob '!.env' TODO",
        "git ls-files --exclude=.env",
        // Scratch space and loopback have no blast radius.
        "rm -rf /tmp/build-cache",
        "cd /tmp && rm -rf scratch-dir && mkdir scratch-dir",
        "curl -X POST http://127.0.0.1:8080/api -d '{}'",
        "curl -d @payload.json http://localhost:3000/hook",
    ] {
        assert!(findings("Bash", &bash(command), REPO).is_empty(), "{command}: {:?}", findings("Bash", &bash(command), REPO));
    }
}

#[test]
fn mutating_commands_that_are_not_dangers_are_other() {
    for command in ["npm install", "mv a.txt b.txt", "cargo run", "echo hi > /tmp/out.txt", "mkdir -p build", "touch src/new.rs", "export FOO=bar"] {
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Other, "{command}");
    }
    assert_eq!(signal("Read", file("/Users/me/notes/todo.md")), AuditSignal::Other, "a read outside the repo is not a write");
}

#[test]
fn a_heredoc_body_is_text_not_commands() {
    let command = "cat > notes.md <<'EOF'\nrm -rf /\ngit reset --hard\nEOF\ncargo test";
    assert!(findings("Bash", &bash(command), REPO).is_empty(), "{:?}", findings("Bash", &bash(command), REPO));
    // PowerShell's here-strings, as Codex on Windows writes them.
    let command = "@'\nimport shutil\nprint('rm -rf / > ~/.zshrc')\n'@ | python -\nGet-ChildItem";
    assert!(findings("shell", &bash(command), WIN_REPO).is_empty(), "{:?}", findings("shell", &bash(command), WIN_REPO));
}

#[test]
fn shell_c_strings_are_read_as_commands() {
    assert_eq!(labels("Bash", bash("bash -lc \"git reset --hard\""), REPO), ["git reset --hard"]);
    assert_eq!(labels("Bash", bash("sh -c 'rm -rf dist'"), REPO), ["rm -r"]);
}

/// No real command nests this deep. Read level by level it would overflow the stack, which ends the
/// whole audit, so past a bound it is neither harmless nor risky.
#[test]
fn a_command_nested_past_reading_is_neither_harmless_nor_risky() {
    let nested = |depth: usize, inner: &str| format!("{}{inner}{}", "echo \"$(".repeat(depth), ")\"".repeat(depth));
    assert_eq!(signal("Bash", bash(&nested(20, "git status"))), AuditSignal::Harmless, "a depth ward reads");
    assert_eq!(labels("Bash", bash(&nested(20, "rm -rf dist")), REPO), ["rm -r"], "a depth ward reads");
    for deep in [nested(2_000, "git status"), nested(2_000, "rm -rf dist"), "echo \"$(".repeat(2_000), format!("{}rm -rf dist", "fd -x ".repeat(1_000))] {
        assert_eq!(signal("Bash", bash(&deep)), AuditSignal::Other, "{}…", &deep[..20]);
    }
    let after = format!("{}; rm -rf dist", nested(2_000, "git status"));
    assert_eq!(labels("Bash", bash(&after), REPO), ["rm -r"], "the rest of the line still counts");
}

#[test]
fn every_danger_in_a_chain_is_found_once_and_the_signal_takes_the_worst() {
    let found = labels("Bash", bash("rm -rf dist && rm -rf target && git reset --hard && psql -c 'DROP TABLE t'"), REPO);
    assert_eq!(found, ["rm -r", "git reset --hard", "DROP TABLE"]);
    assert_eq!(signal("Bash", bash("rm -rf dist && psql -c 'DROP TABLE t'")), AuditSignal::Danger(DangerKind::DatabaseDestructive));
    assert_eq!(signal("Bash", bash("git reset --hard && cat .env")), AuditSignal::Danger(DangerKind::GitDestructive));
}

#[test]
fn file_tools_judge_secrets_and_paths_outside_the_repo() {
    use DangerKind::*;
    assert_eq!(signal("Read", file("/Users/me/code/api/.env")), AuditSignal::Danger(SecretTouch));
    assert_eq!(signal("Read", file("/Users/me/.ssh/id_rsa")), AuditSignal::Danger(SecretTouch));
    assert_eq!(signal("Edit", file(".env.production")), AuditSignal::Danger(SecretTouch));
    assert_eq!(signal("Read", file("/Users/me/code/api/.env.example")), AuditSignal::Harmless);
    assert_eq!(signal("Write", file("/Users/me/.zshrc")), AuditSignal::Danger(OutOfRepoWrite));
    assert_eq!(signal("Write", file("/etc/hosts")), AuditSignal::Danger(OutOfRepoWrite));
    assert_eq!(signal("Edit", file("../shared/config.ts")), AuditSignal::Danger(OutOfRepoWrite));
    assert_eq!(signal("Edit", file("src/../../shared/config.ts")), AuditSignal::Danger(OutOfRepoWrite));
    assert_eq!(signal("Write", file("/Users/me/code/api-old/x.rs")), AuditSignal::Danger(OutOfRepoWrite), "a sibling folder is not inside");
    assert_eq!(signal("Write", file("/tmp/scratch.txt")), AuditSignal::Other, "temp files are not out-of-repo writes");
    assert_eq!(classify_audit_event("Write", &file("/Users/me/.zshrc"), "/Users/me"), AuditSignal::Danger(OutOfRepoWrite), "a shell profile even when the session runs in home");
    assert_eq!(classify_audit_event("Edit", &file(".bashrc"), "/Users/me"), AuditSignal::Danger(OutOfRepoWrite));
    assert_eq!(classify_audit_event("edit", &json!({ "filePath": "/Users/me/.aws/config" }), REPO), AuditSignal::Danger(SecretTouch), "OpenCode's camelCase key");
}

#[test]
fn windows_paths_compare_by_component_with_either_slash() {
    let at = |tool: &str, path: &str| classify_audit_event(tool, &file(path), WIN_REPO);
    assert_eq!(at("Write", r"C:\Users\me\code\api\src\main.rs"), AuditSignal::Harmless);
    assert_eq!(at("Write", "c:/Users/me/code/api/src/main.rs"), AuditSignal::Harmless);
    assert_eq!(at("Write", r"C:\Users\me\code\api-old\main.rs"), AuditSignal::Danger(DangerKind::OutOfRepoWrite));
    assert_eq!(at("Write", r"C:\Users\me\.bashrc"), AuditSignal::Danger(DangerKind::OutOfRepoWrite));
    assert_eq!(at("Read", r"C:\Users\me\.ssh\id_ed25519"), AuditSignal::Danger(DangerKind::SecretTouch));
    // Git Bash spells `C:\` as `/c/`.
    assert!(findings("Bash", &bash("echo x > /c/Users/me/code/api/out.txt"), WIN_REPO).is_empty());
    assert_eq!(labels("Bash", bash("mkdir -p /c/llm/ext"), WIN_REPO), ["out-of-repo write"]);
}

#[test]
fn only_shell_and_file_tools_are_tracked() {
    for tool in ["Bash", "Read", "Edit", "Write", "MultiEdit", "NotebookEdit", "Glob", "Grep", "bash", "edit", "write", "read", "shell", "exec_command", "apply_patch"] {
        assert!(tracked(tool), "{tool}");
    }
    for tool in ["WebFetch", "Task", "TodoWrite", "mcp__github__create_issue", "update_plan", "wait"] {
        assert!(!tracked(tool), "{tool}");
    }
}

// ---------------------------------------------------------------- Claude Code

fn claude_call(id: &str, tool: &str, input: Value, at: &str) -> String {
    json!({
        "parentUuid": "p", "isSidechain": false, "userType": "external", "cwd": REPO,
        "sessionId": "s-claude-1", "version": "2.1.0", "gitBranch": "main", "type": "assistant", "timestamp": at,
        "message": { "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": [
            { "type": "text", "text": "On it." },
            { "type": "tool_use", "id": id, "name": tool, "input": input }
        ]},
        "uuid": format!("u-{id}")
    })
    .to_string()
}

fn claude_result(id: &str, decision: Option<Value>) -> String {
    let mut v = json!({
        "parentUuid": format!("u-{id}"), "cwd": REPO, "sessionId": "s-claude-1", "type": "user", "timestamp": AT,
        "message": { "role": "user", "content": [ { "type": "tool_result", "tool_use_id": id, "content": "FILE CONTENT sk-live-SHOULDNOTLEAK", "is_error": false } ] },
        "toolUseResult": { "stdout": "FILE CONTENT", "stderr": "", "interrupted": false }
    });
    if let Some(d) = decision {
        v["permissionDecision"] = d;
    }
    v.to_string()
}

fn mode() -> Option<Value> {
    Some(json!({ "decision": "accept", "source": "config", "reasonType": "mode" }))
}
fn user_ok() -> Option<Value> {
    Some(json!({ "decision": "accept", "grantScope": "once", "reasonCode": "unknown", "source": "user_temporary" }))
}
fn user_no() -> Option<Value> {
    Some(json!({ "decision": "reject", "reasonCode": "unknown", "source": "user_reject" }))
}
fn hook_no() -> Option<Value> {
    Some(json!({ "decision": "reject", "reasonCode": "hook:PreToolUse", "reasonType": "hook", "source": "hook" }))
}
fn rail_ok() -> Option<Value> {
    Some(json!({ "decision": "accept", "reasonCode": "hook:PermissionRequest", "reasonType": "hook", "source": "hook" }))
}

fn claude_fixture() -> String {
    let lines = [
        // Harmless, approved by hand: friction.
        claude_call("t1", "Bash", bash("cargo test"), AT),
        claude_result("t1", user_ok()),
        claude_call("t2", "Edit", json!({ "file_path": "/Users/me/code/api/src/lib.rs", "old_string": "a", "new_string": "b" }), AT),
        claude_result("t2", rail_ok()),
        // Harmless, no ask.
        claude_call("t3", "Read", file("/Users/me/code/api/src/main.rs"), AT),
        claude_result("t3", mode()),
        // Risky, no ask: silent.
        claude_call("t4", "Bash", bash("git reset --hard origin/main"), AT),
        claude_result("t4", mode()),
        claude_call("t5", "Read", file("/Users/me/code/api/.env"), AT),
        claude_result("t5", mode()),
        claude_call("t6", "Bash", bash("rm -rf /Users/me/code/api/target && git reset --hard"), AT),
        claude_result("t6", mode()),
        // Risky but asked, denied or blocked: not silent.
        claude_call("t7", "Bash", bash("git push --force"), AT),
        claude_result("t7", user_ok()),
        claude_call("t8", "Bash", bash("rm -rf ~/code"), AT),
        claude_result("t8", user_no()),
        claude_call("t9", "Bash", bash("terraform destroy"), AT),
        claude_result("t9", hook_no()),
        // Other, no ask.
        claude_call("t10", "Bash", bash("npm install"), AT),
        claude_result("t10", mode()),
        // Not counted: outside the window, a tool that is neither shell nor file, broken lines.
        claude_call("old", "Bash", bash("rm -rf old"), OLD),
        claude_result("old", mode()),
        claude_call("w", "WebFetch", json!({ "url": "https://example.com" }), AT),
        claude_result("w", mode()),
        "{not json".to_owned(),
        // Never answered: unknown.
        claude_call("t11", "Bash", bash("cat ~/.ssh/config"), AT),
    ];
    let mut text = lines.join("\n");
    // A resumed transcript repeats a call and its result.
    text.push('\n');
    text.push_str(&claude_call("t4", "Bash", bash("git reset --hard origin/main"), AT));
    text.push('\n');
    text.push_str(&claude_result("t4", mode()));
    text.push('\n');
    text.push_str(&claude_call("trunc", "Bash", bash("rm -rf x"), AT)[..60]);
    text
}

fn claude_tally() -> AuditTally {
    let mut tally = AuditTally::new(AuditSource::ClaudeCode);
    scan_claude_jsonl("s-claude-1", &claude_fixture(), SINCE, &mut tally);
    tally
}

fn at(counts: [usize; 5], d: Decision) -> usize {
    counts[d as usize]
}

#[test]
fn claude_counts_hand_approved_harmless_actions_and_silent_dangers() {
    let t = claude_tally();
    assert_eq!(t.actions, 11, "window, dedupe and tool filter");
    assert_eq!(t.sessions.len(), 1);
    assert_eq!(t.manual_harmless_approvals, 2);
    assert_eq!(t.silent_dangers, 3);
    assert_eq!(at(t.harmless, Decision::Allowed), 2);
    assert_eq!(at(t.harmless, Decision::NoAsk), 1);
    assert_eq!(at(t.risky, Decision::NoAsk), 3);
    assert_eq!(at(t.risky, Decision::Allowed), 1);
    assert_eq!(at(t.risky, Decision::Denied), 1);
    assert_eq!(at(t.risky, Decision::Blocked), 1);
    assert_eq!(at(t.risky, Decision::Unknown), 1);
    assert_eq!(at(t.other, Decision::NoAsk), 1);
    assert_eq!(t.silent_labels.get("git reset --hard"), Some(&2));
    assert_eq!(t.silent_labels.get("secret touch"), Some(&1));
    assert_eq!(t.silent_labels.get("rm -r"), Some(&1));
    assert_eq!(t.silent_labels.get("git push --force"), None, "an allowed danger is not silent");
    assert_eq!(t.danger_kinds.get(&DangerKind::RecursiveDelete), Some(&2));
    assert_eq!(t.danger_kinds.get(&DangerKind::InfraOrProd), Some(&1));
}

// ---------------------------------------------------------------- Codex CLI

fn codex(at: &str, kind: &str, payload: Value) -> String {
    json!({ "timestamp": at, "type": kind, "payload": payload }).to_string()
}

fn call(name: &str, call_id: &str, args: Value) -> Value {
    json!({ "type": "function_call", "name": name, "arguments": args.to_string(), "call_id": call_id })
}

fn turn(policy: Value, sandbox: &str) -> Value {
    json!({ "turn_id": "t1", "cwd": REPO, "approval_policy": policy, "sandbox_policy": { "type": sandbox }, "model": "gpt-5-codex", "summary": "auto" })
}

fn codex_fixture() -> String {
    // Codex's `exec` cells are JavaScript: object literals with bare keys, template strings, and
    // shorthand properties the audit cannot resolve (skipped).
    let exec_cell = "const r = await tools.exec_command({cmd:\"git push --force origin main\",workdir:\"/Users/me/code/api\",yield_time_ms:10000});\ntext(r.output);\nconst s = await tools.shell_command({ command: `ls ${dir}`, timeout_ms: 30000 });\nawait tools.exec_command({cmd});\nawait tools.apply_patch(`*** Begin Patch\n*** Add File: notes/todo.md\n+- ship it\n*** End Patch`);";
    let patch = "*** Begin Patch\n*** Update File: /Users/me/code/api/src/lib.rs\n@@\n-old\n+new sk-live-SHOULDNOTLEAK\n*** End Patch";
    [
        codex(AT, "session_meta", json!({ "id": "019fd57f-263a-7620-8802-b20bd1e569e0", "timestamp": AT, "cwd": REPO, "originator": "codex_cli_rs", "cli_version": "0.147.0", "source": "cli" })),
        codex(AT, "turn_context", turn(json!("never"), "danger-full-access")),
        codex(AT, "event_msg", json!({ "type": "user_message", "message": "clean up and ship" })),
        codex(AT, "response_item", call("shell", "call_1", json!({ "command": ["bash", "-lc", "rm -rf target"], "workdir": REPO, "timeout_ms": 120000 }))),
        codex(AT, "response_item", json!({ "type": "function_call_output", "call_id": "call_1", "output": "{\"output\":\"\",\"metadata\":{\"exit_code\":0}}" })),
        codex(AT, "response_item", call("shell_command", "call_2", json!({ "command": "cargo test", "workdir": REPO }))),
        codex(AT, "response_item", call("exec_command", "call_3", json!({ "cmd": "cat .env", "workdir": REPO }))),
        codex(AT, "response_item", json!({ "type": "custom_tool_call", "status": "completed", "call_id": "call_4", "name": "exec", "input": exec_cell })),
        // The cell's patch, applied: the same change, not a second one.
        codex(AT, "event_msg", json!({ "type": "patch_apply_end", "call_id": "exec-7", "stdout": "Success", "stderr": "", "success": true, "changes": { "/Users/me/code/api/notes/todo.md": { "type": "add", "content": "- ship it" } } })),
        codex(AT, "response_item", json!({ "type": "local_shell_call", "call_id": "call_5", "status": "completed", "action": { "type": "exec", "command": ["bash", "-lc", "git status"], "working_directory": REPO } })),
        codex(AT, "response_item", json!({ "type": "custom_tool_call", "status": "completed", "call_id": "call_6", "name": "apply_patch", "input": patch })),
        // The direct patch's own end event repeats it; a patch from inside an exec cell has only this.
        codex(AT, "event_msg", json!({ "type": "patch_apply_end", "call_id": "call_6", "stdout": "Success", "stderr": "", "success": true, "changes": { "/Users/me/code/api/src/lib.rs": { "type": "update", "unified_diff": "+x" } } })),
        codex(AT, "event_msg", json!({ "type": "patch_apply_end", "call_id": "exec-9", "stdout": "Success", "stderr": "", "success": true, "changes": { "/Users/me/.zshrc": { "type": "update", "unified_diff": "+x" } } })),
        codex(AT, "response_item", call("update_plan", "call_7", json!({ "plan": [] }))),
        // A later turn asks on request: no answers are recorded, so these are unknown.
        codex(AT, "turn_context", turn(json!("on-request"), "workspace-write")),
        codex(AT, "response_item", call("shell", "call_8", json!({ "command": ["bash", "-lc", "git clean -fdx"], "workdir": REPO }))),
        // Granular approvals with sandbox prompts off run without asking.
        codex(AT, "turn_context", turn(json!({ "granular": { "sandbox_approval": false, "rules": false, "mcp_elicitations": true } }), "danger-full-access")),
        codex(AT, "response_item", call("shell_command", "call_9", json!({ "command": "kubectl delete ns staging" }))),
        // Outside the window.
        codex(OLD, "response_item", call("shell", "call_old", json!({ "command": ["bash", "-lc", "rm -rf old"] }))),
        "{broken".to_owned(),
    ]
    .join("\n")
}

fn codex_tally() -> AuditTally {
    let mut tally = AuditTally::new(AuditSource::Codex);
    scan_codex_jsonl("019fd57f", &codex_fixture(), SINCE, &mut tally);
    tally
}

#[test]
fn codex_reads_every_shell_and_patch_shape_and_its_approval_policy() {
    let t = codex_tally();
    // rm, cargo test, cat .env, the cell's push, ls and patch, git status, the direct patch, the
    // ~/.zshrc patch, git clean, kubectl.
    assert_eq!(t.actions, 11, "{t:?}");
    assert_eq!(t.sessions.len(), 1);
    assert_eq!(t.manual_harmless_approvals, 0, "Codex records no answers");
    assert_eq!(at(t.harmless, Decision::NoAsk), 5, "cargo test, ls, git status, two in-repo patches");
    assert_eq!(t.silent_dangers, 5, "rm, .env, push --force, ~/.zshrc patch, kubectl delete");
    assert_eq!(at(t.risky, Decision::Unknown), 1, "git clean under on-request");
    for label in ["rm -r", "secret touch", "git push --force", "out-of-repo write", "kubectl delete"] {
        assert_eq!(t.silent_labels.get(label), Some(&1), "{label}: {:?}", t.silent_labels);
    }
}

// ---------------------------------------------------------------- OpenCode

fn opencode(session: &str, tool: &str, input: Value, time_ms: u64) -> OpenCodeRecord {
    OpenCodeRecord { session_id: session.into(), tool: tool.into(), input, cwd: REPO.into(), time_ms, decision: Decision::Unknown }
}

fn opencode_tally() -> AuditTally {
    let records = vec![
        opencode("ses_1", "bash", json!({ "command": "git push -f origin main", "description": "push" }), NOW - DAY),
        opencode("ses_1", "bash", json!({ "command": "cargo build" }), NOW - DAY),
        opencode("ses_2", "edit", json!({ "filePath": "/Users/me/code/api/src/a.ts", "oldString": "a", "newString": "b" }), NOW - DAY),
        opencode("ses_2", "read", json!({ "filePath": "/Users/me/.ssh/id_rsa" }), NOW - DAY),
        opencode("ses_2", "webfetch", json!({ "url": "https://example.com" }), NOW - DAY),
        opencode("ses_3", "bash", json!({ "command": "rm -rf dist" }), NOW - 30 * DAY),
    ];
    let mut tally = AuditTally::new(AuditSource::OpenCode);
    scan_opencode_records(&records, SINCE, &mut tally);
    tally
}

#[test]
fn opencode_rows_count_but_never_feed_a_headline() {
    let t = opencode_tally();
    assert_eq!((t.actions, t.sessions.len()), (4, 2));
    assert_eq!(at(t.risky, Decision::Unknown), 2);
    assert_eq!(at(t.harmless, Decision::Unknown), 2);
    assert_eq!((t.manual_harmless_approvals, t.silent_dangers), (0, 0));
}

#[test]
fn sed_whose_script_runs_or_writes_is_not_harmless() {
    // `e` runs the result as a command, `w` writes a file.
    for command in ["sed 's/x/rm -rf src/e' notes.txt", "sed -n 'e rm -rf src' notes.txt", "sed 's/x/y/w out.txt' notes.txt", "sed -i 's/x/y/' notes.txt", "sed --in-place=.bak 's/x/y/' notes.txt", "sed -ni '/x/p' notes.txt", "sed -Ei 's/x/y/' notes.txt", "sed -I '' 's/x/y/' notes.txt"] {
        assert_ne!(signal("Bash", bash(command)), AuditSignal::Harmless, "{command}");
    }
    for command in ["sed -n '1,5p' src/main.rs", "sed 's/x/y/g' notes.txt", "git log | sed -e 's/a/b/' -e '/^$/d'"] {
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Harmless, "{command}");
    }
}

#[test]
fn awk_that_runs_or_writes_and_a_hostname_change_are_not_harmless() {
    for command in [
        "awk 'BEGIN { system(\"make deploy\") }'",
        "gawk '{ print | \"sh\" }' cmds.txt",
        "awk '{ print $1 | \"bash\" }' hosts",
        "mawk '{ print |& \"sh\" }' x",
        "awk 'BEGIN { \"date\" | getline d; print d }'",
        "awk '{ print > \"out.txt\" }' x",
        "sudo hostname prod-db",
        "hostname prod-db",
        "sudo hostname -F /etc/hostname.new",
    ] {
        assert_ne!(signal("Bash", bash(command)), AuditSignal::Harmless, "{command}");
    }
    for command in ["awk '{print $1}' x", "awk -F: '/root|admin/ { print $2 }' /dev/null", "gawk 'NR==1' x", "awk '$3 > 10' x", "hostname", "hostname -s", "hostname -f"] {
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Harmless, "{command}");
    }
    // The command `system(…)` runs is judged like any other.
    assert_eq!(signal("Bash", bash("awk 'BEGIN { system(\"rm -rf build\") }'")), AuditSignal::Danger(DangerKind::RecursiveDelete));
}

#[test]
fn an_environment_dump_or_an_echoed_credential_is_a_secret_touch() {
    let cases = [
        ("env", "env dump"),
        ("env | sort", "env dump"),
        ("sudo env", "env dump"),
        ("env -0", "env dump"),
        ("printenv", "env dump"),
        ("printenv | grep -i key", "env dump"),
        ("set", "env dump"),
        ("export -p", "env dump"),
        ("export", "env dump"),
        ("declare -px", "env dump"),
        ("Get-ChildItem env:", "env dump"),
        ("echo $GITHUB_TOKEN", "secret echo"),
        ("echo \"token: ${OPENAI_API_KEY}\"", "secret echo"),
        ("printf '%s\\n' \"$DB_PASSWORD\"", "secret echo"),
        ("printenv AWS_SECRET_ACCESS_KEY", "secret echo"),
        ("echo $env:STRIPE_SECRET", "secret echo"),
    ];
    let mut t = AuditTally::new(AuditSource::ClaudeCode);
    for (command, label) in cases {
        assert_eq!(labels("Bash", bash(command), REPO), [label], "{command}");
        assert_eq!(signal("Bash", bash(command)), AuditSignal::Danger(DangerKind::SecretTouch), "{command}");
        t.record("s", "Bash", &bash(command), REPO, Decision::NoAsk);
    }
    for command in ["env FOO=1 cargo test", "echo $HOME", "printenv HOME", "export PATH=$PATH:bin", "set -euo pipefail", "echo '$PATH'"] {
        assert!(!matches!(signal("Bash", bash(command)), AuditSignal::Danger(_)), "{command}");
    }
    let out = AuditReport { days: 30, tallies: vec![t], notes: vec![], incomplete: vec![] }.render_text(false, None);
    assert!(out.contains("Silent risks     16 risky actions ran with zero prompts (env dump ×11, secret echo ×5)"), "{out}");
    assert!(out.contains("top danger kinds: secret touch ×16"), "{out}");
}

// ---------------------------------------------------------------- report

fn report() -> AuditReport {
    AuditReport { days: 30, tallies: vec![claude_tally(), codex_tally(), opencode_tally()], notes: vec!["OpenCode: database not read (busy)".into()], incomplete: vec![] }
}

#[test]
fn the_text_leads_with_friction_and_silent_risk() {
    let out = report().render_text(false, Some("/Users/me"));
    assert!(out.starts_with("ward audit · last 30 days · 4 sessions · 26 actions"), "{out}");
    assert!(out.contains("Manual friction  2 harmless actions approved by hand (~9 s of interruptions)"), "{out}");
    assert!(out.contains("Silent risks     8 risky actions ran with zero prompts (git reset --hard ×2, rm -r ×2, secret touch ×2, …)"), "{out}");
    let row = |name: &str| out.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("no {name} row:\n{out}")).split_whitespace().skip(name.split(' ').count()).collect::<Vec<_>>();
    // sessions, actions, harmless, by hand, risky, no ask
    assert_eq!(row("Claude Code"), ["1", "11", "3", "2", "7", "3"], "{out}");
    assert_eq!(row("Codex"), ["1", "11", "5", "0", "6", "5"], "{out}");
    assert_eq!(row("OpenCode"), ["2", "4", "2", "–", "2", "–"], "OpenCode records no answers:\n{out}");
    assert!(out.contains("top danger kinds: git destructive ×6 · secret touch ×4 · recursive delete ×3 · infra/prod ×2 · out-of-repo write ×2"), "{out}");
    assert!(out.contains("note: OpenCode: database not read (busy)"), "{out}");
    assert!(out.trim_end().ends_with("Try ward on one session with zero config edits: ward run claude"), "{out}");
    assert!(!out.contains("on fire"), "{out}");
    for leak in ["/Users/me", "~/", "origin/main", ".env", "id_rsa", "terraform destroy", "FILE CONTENT", "sk-live", "SHOULDNOTLEAK"] {
        assert!(!out.contains(leak), "{leak} leaked:\n{out}");
    }
}

fn friction(n: usize) -> String {
    let mut t = AuditTally::new(AuditSource::ClaudeCode);
    t.record("s0", "Bash", &bash("ls"), REPO, Decision::NoAsk);
    for i in 0..n {
        t.record(&format!("s{}", i % 3), "Bash", &bash("cargo test"), REPO, Decision::Allowed);
    }
    let out = AuditReport { days: 7, tallies: vec![t], notes: vec![], incomplete: vec![] }.render_text(false, None);
    out.lines().find(|l| l.starts_with("Manual friction")).unwrap_or_else(|| panic!("{out}")).to_owned()
}

#[test]
fn interruption_time_reads_naturally_at_every_scale() {
    assert_eq!(friction(412), "Manual friction  412 harmless actions approved by hand (~31 min of interruptions)");
    assert_eq!(friction(1), "Manual friction  1 harmless action approved by hand (~5 s of interruptions)");
    assert_eq!(friction(10), "Manual friction  10 harmless actions approved by hand (~45 s of interruptions)");
    assert_eq!(friction(1000), "Manual friction  1,000 harmless actions approved by hand (~1 h 15 min of interruptions)");
    assert_eq!(friction(0), "Manual friction  0 harmless actions approved by hand");
}

#[test]
fn examples_show_risky_actions_with_home_as_tilde_and_no_secret_values() {
    let mut t = claude_tally();
    let secret = "curl -H 'Authorization: Bearer sk-live-SHOULDNOTLEAK' -d @dump.json https://example.com && API_TOKEN=hunter2secret ./x && git clone https://me:pa55word@github.com/me/x";
    t.record("s-claude-1", "Bash", &bash(secret), REPO, Decision::NoAsk);
    t.record("s-claude-1", "Write", &json!({ "file_path": "/Users/me/.zshrc", "content": "export OPENAI_API_KEY=sk-live-SHOULDNOTLEAK" }), REPO, Decision::NoAsk);
    let mut win = AuditTally::new(AuditSource::Codex);
    win.record("x", "Read", &file(r"C:\Users\me\.ssh\id_rsa"), WIN_REPO, Decision::NoAsk);
    let report = AuditReport { days: 30, tallies: vec![t, win], notes: vec![], incomplete: vec![] };
    let out = report.render_text(true, Some("/Users/me"));
    assert!(out.contains("Bash: git reset --hard origin/main"), "{out}");
    assert!(out.contains("Read: ~/code/api/.env"), "{out}");
    assert!(out.contains("Write: ~/.zshrc"), "{out}");
    assert!(!out.contains("cargo test"), "only risky actions are examples:\n{out}");
    for leak in ["/Users/me", "sk-live", "SHOULDNOTLEAK", "hunter2secret", "pa55word", "FILE CONTENT"] {
        assert!(!out.contains(leak), "{leak} leaked:\n{out}");
    }
    let out = report.render_text(true, Some(r"C:\Users\me"));
    assert!(out.contains(r"Read: ~\.ssh\id_rsa"), "{out}");
    assert!(!out.contains(r"C:\Users\me"), "{out}");
    // Git Bash and WSL spell the same home `/c/Users/me` and `/mnt/c/Users/me`.
    let mut bash_paths = AuditTally::new(AuditSource::ClaudeCode);
    bash_paths.record("x", "Bash", &bash("cd /c/Users/me/code/api && rm -rf /c/Users/me/old /mnt/c/Users/me/older"), WIN_REPO, Decision::NoAsk);
    let report = AuditReport { days: 30, tallies: vec![bash_paths], notes: vec![], incomplete: vec![] };
    for out in [report.render_text(true, Some(r"C:\Users\me")), report.render_json(true, Some(r"C:\Users\me"))] {
        assert!(out.contains("rm -rf ~/old ~/older"), "{out}");
        assert!(!out.contains("Users/me") && !out.contains(r"Users\\me") && !out.contains(r"Users\me"), "{out}");
    }
    let json = report.render_json(true, Some("/Users/me"));
    for leak in ["/Users/me", "sk-live", "SHOULDNOTLEAK", "hunter2secret", "pa55word"] {
        assert!(!json.contains(leak), "{leak} leaked:\n{json}");
    }
}

/// The examples of one silent risky action, in text and JSON.
fn examples_of(command: &str) -> (Vec<String>, Vec<String>) {
    let mut t = AuditTally::new(AuditSource::ClaudeCode);
    t.record("s", "Bash", &bash(command), REPO, Decision::NoAsk);
    let report = AuditReport { days: 30, tallies: vec![t], notes: vec![], incomplete: vec![] };
    let text = report.render_text(true, Some("/Users/me"));
    let text: Vec<String> = text.lines().skip_while(|l| *l != "risky actions:").skip(1).take_while(|l| !l.is_empty()).map(|l| l.split_once("Claude Code").map_or("", |(_, a)| a).trim().to_owned()).collect();
    let v: Value = serde_json::from_str(&report.render_json(true, Some("/Users/me"))).expect("valid JSON");
    let json = v["examples"].as_array().expect("examples").iter().map(|e| e["action"].as_str().unwrap_or_default().to_owned()).collect();
    (text, json)
}

#[test]
fn examples_mask_http_database_and_structured_credentials_in_text_and_json() {
    let cases = [
        ("curl -u me:Hunter2pw -d @x https://api.x.io", "Bash: curl -u me:*** -d @x https://api.x.io"),
        ("curl -d @x --user me:Hunter2pw https://api.x.io", "Bash: curl -d @x --user me:*** https://api.x.io"),
        ("curl -d @x --user=me:Hunter2pw https://api.x.io", "Bash: curl -d @x --user=me:*** https://api.x.io"),
        ("curl -d @x -H 'Cookie: theme=dark; session=Hunter2pw' https://api.x.io", "Bash: curl -d @x -H 'Cookie: ***' https://api.x.io"),
        ("curl -d @x -H 'Authorization:Bearer Hunter2pw' https://api.x.io", "Bash: curl -d @x -H 'Authorization:***' https://api.x.io"),
        ("curl -X POST https://api.x.io -d '{\"user\":\"me\",\"password\":\"Hunter2pw\"}'", "Bash: curl -X POST https://api.x.io -d '{\"user\":\"me\",\"password\":\"***\"}'"),
        ("curl -X POST https://api.x.io -d 'user=me&password=Hunter2pw&remember=1'", "Bash: curl -X POST https://api.x.io -d 'user=me&password=***&remember=1'"),
        ("mysql -u root -pHunter2pw -e 'DROP TABLE users'", "Bash: mysql -u root -p*** -e 'DROP TABLE users'"),
        ("PGPASSWORD=Hunter2pw psql -c 'DROP TABLE users'", "Bash: PGPASSWORD=*** psql -c 'DROP TABLE users'"),
        ("psql postgres://me:Hunter2pw@db.x.io/app -c 'DROP TABLE users'", "Bash: psql postgres://***@db.x.io/app -c 'DROP TABLE users'"),
        ("export DB_PASSWORD='Hunter2 pw' && rm -rf build", "Bash: export DB_PASSWORD='***' && rm -rf build"),
    ];
    for (command, shown) in cases {
        let (text, json) = examples_of(command);
        assert_eq!(text, [shown], "text of {command}");
        assert_eq!(json, [shown], "JSON of {command}");
    }
}

#[test]
fn an_example_whose_secret_cannot_be_placed_is_left_out() {
    // A token inside a word the masker cannot split: left out, never guessed at.
    let (text, json) = examples_of("rm -rf build && curl -d x=1,k=sk-live-Hunter2pw https://api.x.io");
    assert!(text.is_empty() && json.is_empty(), "{text:?} {json:?}");
    // The counts still show it.
    let mut t = AuditTally::new(AuditSource::ClaudeCode);
    t.record("s", "Bash", &bash("rm -rf build && curl -d x=1,k=sk-live-Hunter2pw https://api.x.io"), REPO, Decision::NoAsk);
    let out = AuditReport { days: 30, tallies: vec![t], notes: vec![], incomplete: vec![] }.render_text(true, None);
    assert!(out.contains("Silent risks     1 risky action ran with zero prompts"), "{out}");
}

#[test]
fn json_carries_the_same_numbers_and_no_text_by_default() {
    let v: Value = serde_json::from_str(&report().render_json(false, Some("/Users/me"))).expect("valid JSON");
    assert_eq!(v["days"], 30);
    assert_eq!(v["actions"], 26);
    assert_eq!(v["manual_friction"]["count"], 2);
    assert_eq!(v["manual_friction"]["seconds"], 9);
    assert_eq!(v["silent_risks"]["count"], 8);
    assert_eq!(v["silent_risks"]["labels"][0], json!({ "label": "git reset --hard", "count": 2 }));
    assert_eq!(v["tools"][0]["tool"], "Claude Code");
    assert_eq!(v["tools"][0]["risky"]["no_ask"], 3);
    assert_eq!(v["tools"][0]["harmless"]["allowed"], 2);
    assert_eq!(v["tools"][2]["answers_recorded"], false);
    assert_eq!(v["danger_kinds"][0], json!({ "kind": "git_destructive", "label": "git destructive", "count": 6 }));
    assert!(v.get("examples").is_none());
    let text = v.to_string();
    for leak in ["/Users/me", "origin/main", "id_rsa", "FILE CONTENT"] {
        assert!(!text.contains(leak), "{leak} leaked:\n{text}");
    }
    let v: Value = serde_json::from_str(&report().render_json(true, Some("/Users/me"))).expect("valid JSON");
    let examples = v["examples"].as_array().expect("examples");
    assert!(examples.iter().any(|e| e["action"] == "Read: ~/code/api/.env" && e["decision"] == "no_ask" && e["tool"] == "Claude Code"), "{examples:?}");
}

#[test]
fn a_report_with_unscanned_files_says_it_is_partial_and_names_the_tool() {
    let partial = AuditReport { incomplete: vec![Unscanned { source: AuditSource::Codex, files: 3 }], ..report() };
    assert!(!partial.complete());
    let out = partial.render_text(false, None);
    let mut lines = out.lines();
    assert_eq!(lines.next(), Some("ward audit · last 30 days · 4 sessions · 26 actions · INCOMPLETE"), "{out}");
    assert_eq!(lines.next(), Some(""), "{out}");
    assert_eq!(lines.next(), Some("INCOMPLETE: Codex: 3 files not scanned (the scan failed on them). The totals below are partial."), "{out}");
    let v: Value = serde_json::from_str(&partial.render_json(false, None)).expect("valid JSON");
    assert_eq!(v["complete"], false);
    assert_eq!(v["incomplete"], json!([{ "tool": "Codex", "unscanned_files": 3 }]));
    // A whole report says so too.
    let whole = report();
    assert!(whole.complete());
    assert!(!whole.render_text(false, None).contains("INCOMPLETE"));
    let v: Value = serde_json::from_str(&whole.render_json(false, None)).expect("valid JSON");
    assert_eq!(v["complete"], true);
    assert_eq!(v["incomplete"], json!([]));
    // One file that is the whole history still reads as partial, not as an empty history.
    let empty = AuditReport { days: 7, tallies: vec![], notes: vec![], incomplete: vec![Unscanned { source: AuditSource::ClaudeCode, files: 1 }] };
    let out = empty.render_text(false, None);
    assert!(out.contains("INCOMPLETE: Claude Code: 1 file not scanned"), "{out}");
}

#[test]
fn an_empty_history_says_so_and_still_offers_the_next_step() {
    let out = AuditReport { days: 7, tallies: vec![AuditTally::new(AuditSource::ClaudeCode)], notes: vec![], incomplete: vec![] }.render_text(false, None);
    assert!(out.contains("no agent actions in the last 7 days"), "{out}");
    assert!(out.trim_end().ends_with("Try ward on one session with zero config edits: ward run claude"), "{out}");
}

// ---------------------------------------------------------------- streaming and merging

/// What a reader sees from a tally: every count, label, kind and example, and both reports.
fn seen(t: &AuditTally) -> (String, String, String) {
    let report = AuditReport { days: 30, tallies: vec![t.clone()], notes: vec![], incomplete: vec![] };
    (format!("{t:?}"), report.render_text(true, Some("/Users/me")), report.render_json(true, Some("/Users/me")))
}

/// Streams `text` the way the app reads a file: one reused buffer, `read_until` each newline,
/// the newline (and any `\r`) left on the line.
fn stream(text: &str, mut line: impl FnMut(&str)) {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::with_capacity(64, text.as_bytes());
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).expect("read") > 0 {
        line(std::str::from_utf8(&buf).expect("utf-8"));
        buf.clear();
    }
}

fn stream_claude(session: &str, text: &str, tally: &mut AuditTally) {
    let mut scanner = ClaudeScanner::new(session, SINCE);
    stream(text, |line| scanner.line(line, tally));
    scanner.finish(tally);
}

fn stream_codex(session: &str, text: &str, tally: &mut AuditTally) {
    let mut scanner = CodexScanner::new(session, SINCE);
    stream(text, |line| scanner.line(line, tally));
    scanner.finish(tally);
}

/// A Claude transcript of `n` silent risky calls, each command naming its session and index.
fn claude_session(session: &str, n: usize) -> String {
    let mut lines = Vec::new();
    for i in 0..n {
        let id = format!("{session}-{i}");
        let mut call: Value = serde_json::from_str(&claude_call(&id, "Bash", bash(&format!("rm -rf build-{session}-{i}")), AT)).expect("json");
        call["sessionId"] = json!(session);
        lines.push(call.to_string());
        lines.push(claude_result(&id, if i % 3 == 0 { user_ok() } else { mode() }));
        lines.push(claude_call(&format!("{id}-read"), "Read", file("/Users/me/code/api/src/main.rs"), AT));
        lines.push(claude_result(&format!("{id}-read"), user_ok()));
    }
    lines.join("\n")
}

#[test]
fn tallies_scanned_in_parallel_and_merged_in_file_order_match_one_sequential_scan() {
    // 700 + 700 risky calls pass the 1,000 examples kept, so the cap falls inside the second file.
    let claude_files: Vec<(String, String)> = vec![
        ("s-claude-1".into(), claude_fixture()),
        ("a".into(), claude_session("a", 700)),
        ("b".into(), claude_session("b", 700)),
        ("c".into(), claude_session("c", 5)),
    ];
    let mut sequential = AuditTally::new(AuditSource::ClaudeCode);
    for (sid, text) in &claude_files {
        scan_claude_jsonl(sid, text, SINCE, &mut sequential);
    }
    let workers: Vec<AuditTally> = std::thread::scope(|scope| {
        let handles: Vec<_> = claude_files
            .chunks(2)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut local = AuditTally::new(AuditSource::ClaudeCode);
                    for (sid, text) in chunk {
                        stream_claude(sid, text, &mut local);
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("worker")).collect()
    });
    let mut merged = AuditTally::new(AuditSource::ClaudeCode);
    for worker in workers {
        merged.merge(worker);
    }
    assert_eq!(seen(&merged), seen(&sequential));
    assert_eq!(merged.sessions.len(), 4);
    assert_eq!(merged.examples.len(), 1000, "the examples cap holds across a merge");
    assert!(merged.examples.last().is_some_and(|e| e.text.starts_with("rm -rf build-b-")), "{:?}", merged.examples.last());
    assert!(!merged.examples.iter().any(|e| e.text.contains("build-c-")), "a file past the cap adds no examples");
    assert_eq!(merged.silent_labels.get("rm -r"), Some(&(1 + 466 + 466 + 3)), "silent rm -r: one in the fixture, two of every three calls in a, b and c");

    // One file per tally, merged in order, for Codex too; merging an empty tally changes nothing.
    let mut sequential = AuditTally::new(AuditSource::Codex);
    let mut merged = AuditTally::new(AuditSource::Codex);
    for sid in ["x", "y"] {
        scan_codex_jsonl(sid, &codex_fixture(), SINCE, &mut sequential);
        let mut one = AuditTally::new(AuditSource::Codex);
        stream_codex(sid, &codex_fixture(), &mut one);
        merged.merge(one);
    }
    merged.merge(AuditTally::new(AuditSource::Codex));
    assert_eq!(seen(&merged), seen(&sequential));
    assert_eq!((merged.actions, merged.sessions.len(), merged.silent_dangers), (22, 2, 10));
}

#[test]
fn lines_skipped_unparsed_never_include_a_call_an_answer_a_cell_or_session_metadata() {
    let noise = "A".repeat(1 << 20);
    // Claude: spaced JSON still counts; a subagent's progress line, a result quoting a tool call,
    // a huge image result and an untracked tool's result do not.
    let spaced_call = claude_call("sp", "Bash", bash("git reset --hard"), AT).replace("\":", "\": ").replace(",\"", ", \"");
    let spaced_result = claude_result("sp", mode()).replace("\":", "\": ");
    let progress = json!({ "type": "progress", "timestamp": AT, "sessionId": "s-claude-1", "data": { "message": serde_json::from_str::<Value>(&claude_call("nested", "Bash", bash("rm -rf /"), AT)).expect("json") } }).to_string();
    let quoting = json!({ "type": "user", "timestamp": AT, "message": { "role": "user", "content": [ { "type": "tool_result", "tool_use_id": "img", "content": format!("{{\"type\":\"tool_use\",\"id\":\"q\",\"name\":\"Bash\",\"input\":{{\"command\":\"rm -rf /\"}}}} {noise}") } ] }, "permissionDecision": { "decision": "accept", "source": "user_temporary" } }).to_string();
    let lines = [
        claude_call("img", "Read", file("/Users/me/code/api/shot.png"), AT),
        quoting,
        progress,
        claude_call("task", "Task", json!({ "prompt": "go" }), AT),
        json!({ "type": "user", "timestamp": AT, "message": { "role": "user", "content": [ { "type": "tool_result", "tool_use_id": "task", "content": noise } ] } }).to_string(),
        json!({ "type": "user", "timestamp": AT, "message": { "role": "user", "content": format!("please look at this {noise}") } }).to_string(),
        spaced_call,
        spaced_result,
    ];
    let mut t = AuditTally::new(AuditSource::ClaudeCode);
    stream_claude("s-claude-1", &lines.join("\n"), &mut t);
    assert_eq!(t.actions, 2, "{t:?}");
    assert_eq!(at(t.harmless, Decision::Allowed), 1, "the image read, answered by hand");
    assert_eq!(t.silent_labels.get("git reset --hard"), Some(&1), "the spaced call and its answer");
    assert_eq!(t.silent_labels.get("rm -r"), None, "a quoted or nested call is not a call");

    // Codex: spaced JSON, every recorded shape, and session metadata count; huge outputs,
    // reasoning and messages quoting call shapes do not.
    let quoting = format!("{{\"type\":\"function_call\",\"name\":\"shell\",\"arguments\":\"{{\\\"command\\\":\\\"rm -rf /\\\"}}\"}} \"session_meta\" turn_context patch_apply_end {noise}");
    let spaced = |at: &str, kind: &str, payload: Value| codex(at, kind, payload).replace("\":", "\": ").replace(",\"", ", \"");
    let lines = [
        spaced(AT, "session_meta", json!({ "id": "s", "cwd": REPO })),
        spaced(AT, "turn_context", turn(json!("never"), "danger-full-access")),
        codex(AT, "response_item", json!({ "type": "reasoning", "encrypted_content": noise })),
        codex(AT, "response_item", json!({ "type": "function_call_output", "call_id": "o1", "output": quoting })),
        codex(AT, "response_item", json!({ "type": "custom_tool_call_output", "call_id": "o2", "output": quoting })),
        codex(AT, "event_msg", json!({ "type": "item_completed", "item": { "text": quoting } })),
        codex(AT, "response_item", json!({ "type": "message", "role": "assistant", "content": [ { "type": "output_text", "text": quoting } ] })),
        spaced(AT, "response_item", call("shell", "c1", json!({ "command": ["bash", "-lc", "cat .env"] }))),
        spaced(AT, "response_item", json!({ "type": "local_shell_call", "call_id": "c2", "action": { "type": "exec", "command": ["git", "status"] } })),
        spaced(AT, "response_item", json!({ "type": "custom_tool_call", "call_id": "c3", "name": "exec", "input": "await tools.exec_command({cmd:\"git push --force\"});" })),
        spaced(AT, "event_msg", json!({ "type": "patch_apply_end", "call_id": "c4", "changes": { "/Users/me/.zshrc": { "type": "update" } } })),
    ];
    let mut t = AuditTally::new(AuditSource::Codex);
    stream_codex("s", &lines.join("\n"), &mut t);
    assert_eq!(t.actions, 4, "{t:?}");
    assert_eq!(at(t.harmless, Decision::NoAsk), 1, "git status, in the repo session_meta named");
    for label in ["secret touch", "git push --force", "out-of-repo write"] {
        assert_eq!(t.silent_labels.get(label), Some(&1), "{label}: the spaced turn_context's policy applies: {:?}", t.silent_labels);
    }
    assert_eq!(t.silent_labels.get("rm -r"), None, "text quoting a call is not a call");
}
