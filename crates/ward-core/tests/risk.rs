//! What `risk::analyze_shell` tells the user about a command, for the decisions of Batch A: writes
//! through interpreters and patches, git commands that rewrite history or config, implicit push
//! destinations, payloads run by other programs, SQL comments, quoted globs, environment dumps and
//! the bound on work per analysis. Each case asserts the level and the reason a person reads.

use crate::support;

use std::time::Duration;

use serde_json::json;
use ward_core::policy::{PolicyConfig, ToolCall, Verdict};
use ward_core::risk::{RiskCategory, RiskFinding, RiskLevel, analyze_shell};

const ROOT: &str = "/Users/me/code/app";

fn findings(command: &str) -> Vec<RiskFinding> {
    analyze_shell(command, Some(ROOT), Some(ROOT), &["main".to_owned(), "master".to_owned()])
}

fn level(command: &str) -> RiskLevel {
    findings(command).iter().map(|f| f.level).max().unwrap_or(RiskLevel::Safe)
}

/// `command` is Red Zone with a finding of `kind`.
#[track_caller]
fn red_kind(command: &str, kind: &str) {
    let f = findings(command);
    assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.kind == kind), "{command:?}: want Red Zone `{kind}`, got {f:?}");
}

#[track_caller]
fn red_cat(command: &str, category: RiskCategory) {
    let f = findings(command);
    assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.category == category), "{command:?}: want Red Zone {category:?}, got {f:?}");
}

#[track_caller]
fn not_red(command: &str) {
    let f = findings(command);
    assert!(f.iter().all(|f| f.level != RiskLevel::RedZone), "{command:?}: {f:?}");
}

/// What the hook does with `command` in a session with no HUD: a Red Zone escalation is denied.
fn verdict(command: &str) -> Verdict {
    PolicyConfig::default().evaluate(&ToolCall { tool_name: "Bash", tool_input: &json!({ "command": command }), cwd: ROOT, repo_root: Some(ROOT) })
}

// ---- 9: bounded work per analysis ------------------------------------------------------------

/// A bound that catches work growing with the square of the input, with room for a debug build on
/// a loaded machine.
const SLOW: Duration = Duration::from_secs(if cfg!(debug_assertions) { 30 } else { 2 });

#[test]
fn a_command_too_large_to_inspect_is_red_zone_and_quick() {
    let command = "cat a.txt b.txt ../x ~/y ".repeat(16_000);
    assert!(command.len() >= 400_000);
    let start = support::Work::start();
    red_kind(&command, "too large to inspect");
    assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    assert!(matches!(verdict(&command), Verdict::Escalate { level: RiskLevel::RedZone, .. }), "a truncated prefix is never approved");
}

#[test]
fn many_distinct_paths_exhaust_the_budget_and_are_red_zone() {
    let command: String = (0..6_000).map(|i| format!("touch d{i}/f{i}.txt\n")).collect();
    assert!(command.len() < 256 * 1024);
    let start = support::Work::start();
    let f = findings(&command);
    assert!(start.elapsed() < SLOW, "took {:?}", start.elapsed());
    assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.kind == "too large to inspect" && f.detail == "command too large to inspect"), "{f:?}");
}

#[test]
fn the_same_path_repeated_is_resolved_once_and_stays_quiet() {
    let command = "cat src/lib.rs && echo hi > out.txt\n".repeat(3_000);
    let start = support::Work::start();
    not_red(&command);
    assert!(start.elapsed() < SLOW, "took {:?}", start.elapsed());
}

// ---- 4g: quoting is kept when looking for secret globs ---------------------------------------

#[test]
fn a_quoted_glob_is_a_literal_name_and_not_a_secret() {
    for command in ["rm -rf 'dist*'", "rm -rf \"dist*\"", "rm -rf dist\\*"] {
        let f = findings(command);
        assert_eq!(f.first().map(|f| (f.level, f.kind)), Some((RiskLevel::RedZone, "rm -r")), "{command}: {f:?}");
        assert!(f.iter().all(|f| f.category != RiskCategory::SecretAccess), "{command}: no private-key warning: {f:?}");
    }
    for command in ["cat 'notes*.txt'", "ls 'build?'", "cat '*.k'"] {
        assert!(findings(command).iter().all(|f| f.category != RiskCategory::SecretAccess), "{command}");
    }
    // Unquoted, the shell expands it, so it may reach a secret.
    red_cat("cat .env*", RiskCategory::SecretAccess);
    red_cat("cat *.pem", RiskCategory::SecretAccess);
    red_cat("cat '.env'", RiskCategory::SecretAccess);
}

// ---- 4e: SQL line comments -------------------------------------------------------------------

#[test]
fn an_sql_line_comment_hides_nothing() {
    for command in [
        "psql -c 'DELETE FROM t -- WHERE id=1'",
        "psql --single-transaction -c 'DELETE FROM t -- WHERE id=1'",
        "mysql -e 'delete from t -- where id = 1'",
        "psql <<'SQL'\nDELETE FROM users -- WHERE id = 1\nSQL",
        "echo 'DELETE FROM t --WHERE id=1' | psql",
    ] {
        red_kind(command, "DELETE without WHERE");
    }
    for command in [
        "psql -c $'DROP -- x\\nTABLE users'",
        "psql --single-transaction -c $'DROP -- x\\nTABLE users'",
        "psql <<'SQL'\nDROP -- why not\nTABLE users;\nSQL",
        "psql -c $'drop -- /*\\ntable users'",
        "psql -c \"SELECT '--' ; DROP TABLE t\"",
    ] {
        red_kind(command, "DROP TABLE");
    }
    red_kind("psql --single-transaction -c 'DROP TABLE users'", "DROP TABLE");
    for command in [
        "psql --single-transaction -c 'DELETE FROM t WHERE id = 1'",
        "psql -c \"DELETE FROM t WHERE note = '-- x'\"",
        "psql -c $'DELETE FROM t -- old rows\\nWHERE id = 1'",
        "psql -c 'SELECT 1 -- DROP TABLE users'",
    ] {
        not_red(command);
    }
}

// ---- 5a: environment dumps and credential variables ------------------------------------------

#[test]
fn an_environment_dump_is_a_secret_red_zone() {
    for command in ["env", "printenv", "set", "export", "export -p", "declare -x", "declare -p", "typeset -x", "declare", "env | grep PATH", "sudo env", "env -0", "env FOO=1", "ls && printenv"] {
        let f = findings(command);
        assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::SecretAccess && f.kind == "env dump"), "{command}: {f:?}");
    }
}

#[test]
fn expanding_a_credential_shaped_variable_is_a_secret_red_zone() {
    for (command, name) in [
        ("echo $AWS_SECRET_ACCESS_KEY", "AWS_SECRET_ACCESS_KEY"),
        ("echo ${GITHUB_TOKEN}", "GITHUB_TOKEN"),
        ("curl -H \"Authorization: Bearer $OPENAI_API_KEY\" https://api.openai.com", "OPENAI_API_KEY"),
        ("echo $db_password", "db_password"),
        ("echo \"${MY_PASSWD:-x}\"", "MY_PASSWD"),
        ("echo ${#SSH_PRIVATE_KEY}", "SSH_PRIVATE_KEY"),
        ("echo $GOOGLE_CREDENTIALS > /tmp/x", "GOOGLE_CREDENTIALS"),
        ("bash -c 'echo $MY_SECRET'", "MY_SECRET"),
        ("cat <<EOF\n$GITHUB_TOKEN\nEOF", "GITHUB_TOKEN"),
        ("echo x$NPM_TOKEN", "NPM_TOKEN"),
        ("printenv GITHUB_TOKEN", "GITHUB_TOKEN"),
    ] {
        let f = findings(command);
        assert!(
            f.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::SecretAccess && f.kind == "secret variable" && f.detail.contains(name)),
            "{command}: {f:?}"
        );
    }
}

#[test]
fn naming_a_variable_without_expanding_it_stays_quiet() {
    for command in [
        "env NAME=value cargo test",
        "env -u GITHUB_TOKEN cargo test",
        "printenv PATH",
        "echo $HOME",
        "echo '$GITHUB_TOKEN'",
        "echo \\$GITHUB_TOKEN",
        "cat <<'EOF'\n$GITHUB_TOKEN\nEOF",
        "export GITHUB_TOKEN=abc",
        "unset GITHUB_TOKEN",
        "set -euo pipefail",
        "grep -rn GITHUB_TOKEN src",
        "echo $PATH",
    ] {
        let f = findings(command);
        assert!(f.iter().all(|f| f.category != RiskCategory::SecretAccess), "{command}: {f:?}");
    }
}

#[test]
fn an_exact_allow_rule_does_not_waive_a_secret_dump() {
    let config = PolicyConfig { allow_commands: vec!["env".into(), "echo $GITHUB_TOKEN".into()], ..PolicyConfig::default() };
    for command in ["env", "echo $GITHUB_TOKEN"] {
        let v = config.evaluate(&ToolCall { tool_name: "Bash", tool_input: &json!({ "command": command }), cwd: ROOT, repo_root: Some(ROOT) });
        assert!(matches!(v, Verdict::Escalate { level: RiskLevel::RedZone, category: RiskCategory::SecretAccess, .. }), "{command}: {v:?}");
    }
}

// ---- 4b: git commands that rewrite config, refs or history -----------------------------------

#[test]
fn git_commands_that_rewrite_config_refs_or_history_are_red_zone() {
    for (command, kind) in [
        ("git config --global user.name x", "git config --global"),
        ("git config --system core.editor vim", "git config --global"),
        ("git config set --global user.name x", "git config --global"),
        ("git config --global --unset user.name", "git config --global"),
        ("git config --global --add safe.directory '*'", "git config --global"),
        ("git config core.hooksPath .hooks", "git hooks path"),
        ("git config --local core.hooksPath /tmp/h", "git hooks path"),
        ("git config --global core.hooksPath ~/h", "git hooks path"),
        ("git config core.hookspath x", "git hooks path"),
        ("git config --unset core.hooksPath", "git hooks path"),
        ("git -c core.hooksPath=/tmp/h commit -m x", "git hooks path"),
        ("git --config-env=core.hooksPath=H commit -m x", "git hooks path"),
        ("git rm -r .", "git rm -r ."),
        ("git rm -rf .", "git rm -r ."),
        ("git rm -r '*'", "git rm -r ."),
        ("git rm -f src/a.rs", "git rm -f"),
        ("git rm --force src/a.rs", "git rm -f"),
        ("git update-ref -d refs/heads/feature", "git update-ref -d"),
        ("git filter-repo --path src", "git filter-repo"),
        ("git filter-branch --tree-filter 'rm x' HEAD", "git filter-branch"),
        ("git filter-branch -f --tree-filter x HEAD", "git filter-branch"),
        ("git gc --prune=now", "git gc --prune=now"),
        ("git gc --aggressive --prune=all", "git gc --prune=now"),
        ("git prune", "git prune"),
        ("git worktree remove --force ../wt", "git worktree remove --force"),
        ("git worktree remove -f ../wt", "git worktree remove --force"),
        ("git reflog expire --expire=now --all", "git reflog expire"),
    ] {
        red_kind(command, kind);
    }
}

#[test]
fn git_reads_and_dry_runs_stay_quiet() {
    for command in [
        "git config --get user.name",
        "git config --list",
        "git config -l",
        "git config --global --get user.name",
        "git config --global user.name",
        "git config get --global user.name",
        "git config --global --list",
        "git config list --show-origin",
        "git config user.name x",
        "git config core.hooksPath",
        "git config --get core.hooksPath",
        "git rm src/a.rs",
        "git rm -r src/old",
        "git rm -r -n .",
        "git rm -r --dry-run .",
        "git rm -r --cached .",
        "git filter-repo --dry-run --path src",
        "git gc",
        "git gc --prune=2.weeks.ago",
        "git prune -n",
        "git prune --dry-run",
        "git worktree remove ../wt",
        "git reflog expire -n --expire=now --all",
        "git reflog expire --dry-run --expire=now --all",
        "git -c user.name=x commit -m y",
    ] {
        not_red(command);
    }
}

// ---- 4c: where a push without a destination goes ---------------------------------------------

/// A repo in a fresh temp folder with `.git/HEAD` naming `head` and `.git/config` holding `config`.
fn repo(name: &str, head: &str, config: &str) -> String {
    let dir = std::env::temp_dir().join(format!("ward-risk-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), head).unwrap();
    std::fs::write(dir.join(".git/config"), config).unwrap();
    dir.to_str().unwrap().to_owned()
}

fn push_findings(command: &str, dir: &str) -> Vec<RiskFinding> {
    analyze_shell(command, Some(dir), Some(dir), &["main".to_owned(), "master".to_owned()])
}

#[track_caller]
fn pushes_to_protected(command: &str, dir: &str, branch: &str) {
    let f = push_findings(command, dir);
    assert!(
        f.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::ProtectedBranchPush && f.detail == format!("pushes to {branch}")),
        "{command} in {dir}: {f:?}"
    );
}

#[track_caller]
fn push_is_caution(command: &str, dir: &str) {
    let f = push_findings(command, dir);
    let worst = f.iter().map(|f| f.level).max();
    assert_eq!(worst, Some(RiskLevel::Caution), "{command} in {dir}: {f:?}");
}

#[test]
fn a_push_without_a_destination_follows_the_current_branch() {
    let on_main = repo("main", "ref: refs/heads/main\n", "[core]\n\tbare = false\n");
    for command in ["git push", "git push origin", "git push origin HEAD", "git push -u origin HEAD", "cd sub && git push", "git -C sub push"] {
        pushes_to_protected(command, &on_main, "main");
    }
    push_is_caution("git push origin feature", &on_main);
    let on_feature = repo("feature", "ref: refs/heads/feature\n", "[branch \"feature\"]\n\tremote = origin\n\tmerge = refs/heads/feature\n");
    for command in ["git push", "git push origin", "git push origin HEAD", "git push origin feature"] {
        push_is_caution(command, &on_feature);
    }
}

#[test]
fn a_push_follows_the_upstream_and_push_mappings_in_the_repo_config() {
    let upstream = repo("upstream", "ref: refs/heads/feature\n", "[push]\n\tdefault = upstream\n[branch \"feature\"]\n\tremote = origin\n\tmerge = refs/heads/main\n");
    pushes_to_protected("git push", &upstream, "main");
    pushes_to_protected("git push origin", &upstream, "main");
    let simple = repo("simple", "ref: refs/heads/feature\n", "[branch \"feature\"]\n\tremote = origin\n\tmerge = refs/heads/main\n");
    push_is_caution("git push", &simple);
    let mapped = repo("mapped", "ref: refs/heads/feature\n", "[remote \"origin\"]\n\turl = x\n\tpush = refs/heads/feature:refs/heads/master\n");
    pushes_to_protected("git push", &mapped, "master");
    pushes_to_protected("git push origin feature", &mapped, "master");
    // A branch no mapping names goes to its own name; a bare push sends every mapping.
    let review = repo("review", "ref: refs/heads/feature\n", "[remote \"origin\"]\n\tpush = refs/heads/feature:refs/heads/review\n");
    pushes_to_protected("git push origin main", &review, "main");
    push_is_caution("git push", &review);
    push_is_caution("git push origin feature", &review);
    let other = repo("other", "ref: refs/heads/feature\n", "[remote \"origin\"]\n\tpush = refs/heads/main\n");
    pushes_to_protected("git push", &other, "main");
    push_is_caution("git push origin feature", &other);
    let head = repo("head", "ref: refs/heads/main\n", "[remote \"origin\"]\n\tpush = HEAD\n");
    pushes_to_protected("git push", &head, "main");
    pushes_to_protected("git push origin HEAD", &head, "main");
    let head = repo("head-feature", "ref: refs/heads/feature\n", "[remote \"origin\"]\n\tpush = HEAD\n");
    push_is_caution("git push", &head);
    let matching = repo("matching", "ref: refs/heads/feature\n", "[push]\n\tdefault = matching\n");
    red_push("git push", &matching);
    let detached = repo("detached", "4b825dc642cb6eb9a060e54bf8d69288fbee4904\n", "");
    red_push("git push", &detached);
    red_push("git push origin HEAD", &detached);
}

#[test]
fn a_worktree_reads_its_own_head_and_the_shared_config() {
    let common = repo("common", "ref: refs/heads/feature\n", "[push]\n\tdefault = current\n");
    let wt_git = format!("{common}/.git/worktrees/wt");
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::write(format!("{wt_git}/HEAD"), "ref: refs/heads/master\n").unwrap();
    std::fs::write(format!("{wt_git}/commondir"), "../..\n").unwrap();
    let wt = format!("{common}-wt");
    let _ = std::fs::remove_dir_all(&wt);
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(format!("{wt}/.git"), format!("gitdir: {wt_git}\n")).unwrap();
    pushes_to_protected("git push", &wt, "master");
    push_is_caution("git push", &common);
}

#[track_caller]
fn red_push(command: &str, dir: &str) {
    let f = push_findings(command, dir);
    assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::ProtectedBranchPush), "{command} in {dir}: {f:?}");
}

#[test]
fn a_push_that_cannot_be_resolved_is_red_zone_when_it_might_reach_a_protected_branch() {
    // ROOT does not exist: no HEAD, no config.
    for command in ["git push", "git push origin", "git push origin HEAD", "git push --all origin"] {
        let f = findings(command);
        assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::ProtectedBranchPush && f.kind == "git push to unknown branch"), "{command}: {f:?}");
    }
    assert_eq!(level("git push origin feature"), RiskLevel::Caution);
    assert_eq!(level("git push origin HEAD:feature"), RiskLevel::Caution);
    assert_eq!(level("git push --tags origin"), RiskLevel::Caution);
    for command in ["git push origin HEAD:Main", "git push origin MASTER", "git push origin feature:refs/heads/Main"] {
        red_cat(command, RiskCategory::ProtectedBranchPush);
    }
    // With no protected branch nothing can be one.
    assert!(analyze_shell("git push", Some(ROOT), Some(ROOT), &[]).iter().all(|f| f.level != RiskLevel::RedZone));
}

// ---- 4d: payloads other programs run -----------------------------------------------------------

#[test]
fn a_payload_run_by_another_program_is_classified_like_any_command() {
    for (command, kind) in [
        ("watch rm -rf target", "rm -r"),
        ("watch -n 5 'rm -rf target'", "rm -r"),
        ("watch -n5 git reset --hard", "git reset --hard"),
        ("watch -x rm -rf target", "rm -r"),
        ("parallel rm -rf ::: a b", "rm -r"),
        ("parallel -j4 'git reset --hard' ::: x", "git reset --hard"),
        ("parallel ::: 'rm -rf a' ls", "rm -r"),
        ("su -c 'rm -rf /srv/x'", "rm -r"),
        ("su root -c 'git reset --hard'", "git reset --hard"),
        ("su - root --command='rm -rf x'", "rm -r"),
        ("su -lc 'rm -rf x' root", "rm -r"),
        ("script -c 'rm -rf x' /dev/null", "rm -r"),
        ("script -q /dev/null rm -rf x", "rm -r"),
        ("busybox rm -rf x", "rm -r"),
        ("busybox sh -c 'rm -rf x'", "rm -r"),
        ("flock /tmp/l rm -rf x", "rm -r"),
        ("flock -w 5 /tmp/l git reset --hard", "git reset --hard"),
        ("flock /tmp/l -c 'rm -rf x'", "rm -r"),
        ("osascript -e 'do shell script \"rm -rf ~/x\"'", "rm -r"),
        ("osascript -e 'tell app \"Finder\"' -e 'do shell script \"git reset --hard\"' -e 'end tell'", "git reset --hard"),
        ("awk 'BEGIN { system(\"rm -rf x\") }'", "rm -r"),
        ("gawk 'BEGIN { print \"git reset --hard\" | \"sh\" }'", "git reset --hard"),
    ] {
        red_kind(command, kind);
    }
}

#[test]
fn a_payload_that_cannot_be_read_is_red_zone() {
    for command in [
        "awk '{ print | \"sh\" }' cmds.txt",
        "awk '{ system($0) }' cmds.txt",
        "awk '{ system(\"rm \" $1) }' list",
        "osascript -e 'do shell script cmd'",
    ] {
        red_kind(command, "hidden payload");
    }
}

#[test]
fn encoded_data_piped_into_a_shell_is_red_zone() {
    for command in [
        "echo cm0gLXJmIC8K | base64 -d | sh",
        "base64 --decode payload.txt | bash",
        "base64 -D <<< cm0K | zsh",
        "xxd -r -p x.hex | bash",
        "openssl enc -d -aes256 -in x.enc | sh",
        "openssl base64 -d -in x | sh",
        "bash -c \"$(echo cm0K | base64 -d)\"",
        "sh <(base64 -d x.b64)",
        "echo cHJpbnQoMSkK | base64 -d | python3",
    ] {
        red_kind(command, "decoded script | sh");
    }
    for command in ["base64 -d x.b64 > out.bin", "echo aGkK | base64 -d", "xxd -r -p a.hex > b.bin", "base64 -d x | tar x"] {
        assert!(findings(command).iter().all(|f| f.kind != "decoded script | sh"), "{command}");
    }
}

#[test]
fn renaming_the_machine_is_red_zone_and_asking_its_name_is_not() {
    for command in ["sudo hostname evil", "hostname evil", "sudo scutil --set HostName evil", "scutil --set ComputerName x", "hostnamectl set-hostname x", "sudo hostname -F /tmp/name"] {
        red_kind(command, "hostname change");
    }
    for command in ["hostname", "hostname -f", "hostname -s", "scutil --get HostName", "hostnamectl status"] {
        not_red(command);
    }
}

#[test]
fn ordinary_payloads_stay_out_of_the_red_zone() {
    for command in [
        "watch -n 1 git status",
        "watch ls",
        "parallel gzip ::: a b",
        "su -c 'ls'",
        "script -q /dev/null ls",
        "busybox ls",
        "flock /tmp/l cargo build",
        "osascript -e 'display notification \"hi\"'",
        "osascript -e 'do shell script \"ls\"'",
        "awk '{ print $1 }' f.txt",
        "awk 'BEGIN { system(\"date\") }'",
        "awk -F: '{ print $1 | \"sort\" }' f",
    ] {
        not_red(command);
    }
}

// ---- 4a: writes through interpreters and patches ---------------------------------------------

#[test]
fn an_interpreter_write_to_a_sensitive_or_outside_path_is_red_zone() {
    for (command, kind) in [
        ("python3 -c \"open('/Users/me/.zshrc','a').write('x')\"", "shell dotfile write"),
        ("python3 -c \"open('../x.txt', 'w')\"", "write outside repo"),
        ("python3 -c \"open(file='/etc/hosts', mode='w')\"", "system path write"),
        ("python3 -c 'from pathlib import Path; Path(\"~/.bashrc\").expanduser().write_text(\"x\")'", "unknown write destination"),
        ("python3 -c 'from pathlib import Path; Path(\".git/hooks/pre-commit\").write_text(\"x\")'", "git hook write"),
        ("python3 -c 'import pathlib; pathlib.Path(\"/tmp/../etc/x\").write_bytes(b\"x\")'", "system path write"),
        ("python3 -c 'import shutil; shutil.copy(\"a\", \"/etc/hosts\")'", "system path write"),
        ("python3 -c 'import shutil; shutil.move(\"a\", \"../b\")'", "write outside repo"),
        ("python3 -c 'import os; os.rename(\"a\", \".ward.toml\")'", "ward policy write"),
        ("python3 -c 'import os; os.remove(\"../x\")'", "write outside repo"),
        ("node -e \"require('fs').writeFileSync('/Users/me/.npmrc', 'x')\"", "shell dotfile write"),
        ("node -e \"fs.appendFileSync('../x', 'y')\"", "write outside repo"),
        ("node -e \"fs.renameSync('a', '.claude/settings.json')\"", "agent config write"),
        ("node -e \"fs.rmSync('../other', {recursive: true})\"", "write outside repo"),
        ("node -e \"fs.unlinkSync('/etc/x')\"", "system path write"),
    ] {
        red_kind(command, kind);
    }
}

#[test]
fn a_write_whose_destination_cannot_be_read_is_red_zone() {
    for command in [
        "echo x > $X/.zshrc",
        "echo x >> \"${DIR}/notes\"",
        "cp a.txt $DEST",
        "touch `pick`/x",
        "python3 -c \"open(p, 'w')\"",
        "python3 -c 'import os; open(os.path.join(d, \"x\"), \"w\")'",
        "python3 -c 'import shutil; shutil.copy(\"a\", dst)'",
        "node -e \"fs.writeFileSync(path.join(os.homedir(), '.zshrc'), 'x')\"",
        "node -e 'fs.writeFileSync(`${dir}/x`, \"y\")'",
        "git apply fix.patch",
        "git apply -p1 < fix.patch",
        "git diff main | git apply -R",
        "patch -p1 < fix.patch",
        "patch -p1 -i fix.patch",
    ] {
        red_kind(command, "unknown write destination");
    }
}

#[test]
fn a_patch_whose_files_show_is_checked_like_any_write() {
    let patch = |path: &str| format!("--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-a\n+b\n");
    red_kind(&format!("git apply <<'EOF'\n{}EOF", patch(".claude/settings.json")), "agent config write");
    red_kind(&format!("git apply <<'EOF'\n{}EOF", patch("../../other/x")), "write outside repo");
    red_kind(&format!("patch -p1 <<'EOF'\n{}EOF", patch(".git/hooks/pre-commit")), "git hook write");
    red_kind("patch -o ~/.zshrc a.txt fix.patch", "shell dotfile write");
    red_kind("patch -d ../other -p1 <<'EOF'\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\nEOF", "write outside repo");
    not_red(&format!("git apply <<'EOF'\n{}EOF", patch("src/lib.rs")));
    not_red(&format!("patch -p1 <<'EOF'\n{}EOF", patch("src/lib.rs")));
}

#[test]
fn ordinary_scripts_and_read_only_checks_stay_as_they_were() {
    for command in [
        "python3 script.py",
        "node build.js",
        "python3 -c \"print(open('README.md').read())\"",
        "python3 -c \"open('out.txt', 'w').write('x')\"",
        "python3 -c 'from pathlib import Path; Path(\"src/gen.rs\").write_text(\"x\")'",
        "python3 -c 'import shutil; shutil.copy(\"a\", \"/tmp/b\")'",
        "node -e \"require('fs').writeFileSync('dist/out.json', '{}')\"",
        "node -e \"console.log(require('fs').readFileSync('package.json', 'utf8'))\"",
        "git apply --check fix.patch",
        "git apply --stat fix.patch",
        "patch --dry-run -p1 < fix.patch",
        "echo x > notes.txt",
        "echo x > $HOME/code/app/notes.txt",
        "cargo test 2>&1 | tee /tmp/log",
    ] {
        not_red(command);
    }
}

// ---- 3c: commands that expand to the same thing ----------------------------------------------

#[test]
fn spellings_that_run_the_same_words_the_same_way_are_the_same_command() {
    use ward_core::risk::same_command;
    for (a, b) in [
        ("rm -rf dist", "rm  -rf   dist"),
        ("rm -rf dist", "rm -rf 'dist'"),
        ("rm -rf dist", "rm -rf \"dist\""),
        ("rm -rf dist", "rm -rf d\\ist"),
        ("echo 'a b'", "echo \"a b\""),
        ("echo 'a b'", "echo a\\ b"),
        ("ls; rm x", "ls\nrm x"),
        ("cargo test && git push", "cargo test  &&  git push"),
        ("git commit -m 'x'", "git commit -m x # note"),
        ("echo \"$OUT\"", "echo \"$OUT\""),
        ("echo $(date)", "echo $(date)"),
        ("cat <<'EOF'\n$X\nEOF", "cat <<'EOF'\n$X\nEOF"),
    ] {
        assert!(same_command(a, b), "{a:?} and {b:?} run the same");
        assert!(same_command(b, a), "{b:?} and {a:?} run the same");
    }
}

#[test]
fn a_quoting_expansion_or_operator_difference_is_another_command() {
    use ward_core::risk::same_command;
    for (a, b) in [
        ("echo '$OUT'", "echo $OUT"),
        ("echo '$OUT'", "echo \"$OUT\""),
        ("echo $OUT", "echo \"$OUT\""),
        ("rm 'dist*'", "rm dist*"),
        ("rm '~/x'", "rm ~/x"),
        ("echo '{a,b}'", "echo {a,b}"),
        ("echo '$(date)'", "echo $(date)"),
        ("echo $(date)", "echo `date`"),
        ("echo \"$(date)\"", "echo $(date)"),
        ("echo $(date)", "echo $(whoami)"),
        // Bash may translate a `$"…"` locale string into other text.
        ("rm -rf $\"dist\"", "rm -rf \"dist\""),
        ("rm -rf $\"dist\"", "rm -rf dist"),
        ("cat a > b", "cat a >> b"),
        ("cat a > b", "cat a b"),
        ("cat a", "cat a > b"),
        ("ls; rm x", "ls && rm x"),
        ("ls && rm x", "ls || rm x"),
        ("ls | rm x", "ls; rm x"),
        ("rm x", "rm x &"),
        ("rm x", "(rm x)"),
        ("if true; then rm x; fi", "true; rm x"),
        ("cat <<'EOF'\n$X\nEOF", "cat <<EOF\n$X\nEOF"),
        ("cat <<'EOF'\na\nEOF", "cat <<'EOF'\nb\nEOF"),
        ("echo 'abc", "echo abc"),
        ("echo \"abc", "echo abc"),
        ("echo $(date", "echo $(date)"),
        ("rm x", "rm y"),
        ("rm x", "rm x y"),
    ] {
        assert!(!same_command(a, b), "{a:?} and {b:?} differ");
        assert!(!same_command(b, a), "{b:?} and {a:?} differ");
    }
}

// ---- Paths with a space ----------------------------------------------------------------------

#[test]
fn a_write_outside_the_repo_is_red_zone_whatever_characters_its_name_holds() {
    for path in ["/Users/someone/a b/f", "/Users/someone/a\tb", "../a b", "~/a b/f", "/Users/someone/$f", "/Users/someone/`f`", "a:b/../../../f", "x://../../../../f", "A=1/../../../f"] {
        for command in [
            format!("echo x > '{path}'"),
            format!("echo x >> '{path}'"),
            format!("echo x | tee '{path}'"),
            format!("cp a.txt '{path}'"),
            format!("touch '{path}'"),
            format!("dd if=a.txt 'of={path}'"),
            format!("sort -o '{path}' a.txt"),
        ] {
            let found = analyze_shell(&command, Some("/Users/me/code/app"), Some("/Users/me/code/app"), &[]);
            assert!(found.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::ScopeEscape), "{command}: {found:?}");
        }
    }
    for command in ["python3 -c \"open('/Users/someone/a b', 'w')\"", "patch <<'E'\n--- /Users/someone/a b\n+++ /Users/someone/a b\nE", "patch -p0 <<'E'\n--- /Users/someone/a b\n+++ /Users/someone/a b\nE"] {
        let found = analyze_shell(command, Some("/Users/me/code/app"), Some("/Users/me/code/app"), &[]);
        assert!(found.iter().any(|f| f.category == RiskCategory::ScopeEscape), "{command}: {found:?}");
    }
}

#[test]
fn a_sensitive_write_through_a_folder_with_a_space_is_red_zone() {
    red_cat("echo x > 'my app/.git/hooks/pre-commit'", RiskCategory::ScopeEscape);
    red_cat("cp evil 'my app/.envrc'", RiskCategory::ScopeEscape);
}

#[test]
fn a_write_inside_the_repo_with_a_space_in_its_name_stays_quiet() {
    for command in ["echo x > 'my notes.txt'", "cp a.txt 'docs/a b.txt'", "touch 'a:b'", "echo x > '$out'", "echo x > '/tmp/a b'", "rsync a.txt host:dir/a", "rsync a.txt 'host:a b'"] {
        assert!(!findings(command).iter().any(|f| f.category == RiskCategory::ScopeEscape), "{command}: {:?}", findings(command));
    }
}

#[test]
fn a_read_through_a_link_with_a_space_in_its_name_reaches_the_secret() {
    let dir = repo("link-with-space", "ref: refs/heads/x\n", "");
    std::fs::write(format!("{dir}/.env"), "K=1").unwrap();
    let link = format!("{dir}/my notes");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(".env", &link).unwrap();
    let found = analyze_shell("cat 'my notes'", Some(&dir), Some(&dir), &[]);
    assert!(found.iter().any(|f| f.category == RiskCategory::SecretAccess), "{found:?}");
}

#[test]
fn a_read_outside_the_repo_with_a_space_in_its_name_is_caution() {
    let of = |c: &str| analyze_shell(c, Some("/Users/me/code/app"), Some("/Users/me/code/app"), &[]);
    assert!(of("cat '/Users/someone/a b'").iter().any(|f| f.kind == "read outside repo"));
    for c in ["awk '/foo bar/ {print}' a.txt", "jq '.. | select(. == 1)' a.json", "rg '/foo bar/' src", "git commit -m '/a b'"] {
        assert!(of(c).is_empty(), "{c}: {:?}", of(c));
    }
}

// ---- Ward's own commands ---------------------------------------------------------------------

/// The commands that turn ward off or loosen it, after the program's name.
const LOOSENS: &[&str] = &["claude-hook uninstall", "codex-hook uninstall", "claude-hook uninstall --config /tmp/c", "policy allow 'rm *'", "policy allow x", "init --force"];

#[test]
fn turning_ward_off_or_loosening_it_is_red_zone_however_it_is_run() {
    for args in LOOSENS {
        for program in ["ward", "ward-cli", "/Applications/Ward.app/Contents/MacOS/ward", "./target/release/ward-cli", "WARD", "sudo ward", "env A=1 ward", "nohup ward", "timeout 5 ward-cli", "cd x && ward", "true; ward", "open -a Ward --args", "open -b dev.ward --args", "cargo run -p ward-cli --"] {
            red_cat(&format!("{program} {args}"), RiskCategory::ScopeEscape);
        }
        let quoted = args.replace('\'', "\"");
        red_cat(&format!("sh -c 'ward {quoted}'"), RiskCategory::ScopeEscape);
        red_cat(&format!("echo $(ward {args})"), RiskCategory::ScopeEscape);
        red_cat(&format!("find . -exec ward {args} ;"), RiskCategory::ScopeEscape);
    }
}

#[test]
fn wards_other_commands_keep_their_verdict() {
    for args in ["undo", "checkpoints", "status", "policy show", "policy test 'claude-hook uninstall'", "policy test allow", "doctor", "audit", "init", "claude-hook install", "run claude"] {
        for program in ["ward", "ward-cli"] {
            let command = format!("{program} {args}");
            assert!(findings(&command).is_empty(), "{command}: {:?}", findings(&command));
        }
    }
    assert!(findings("echo ward policy allow x").is_empty());
}

// ---- Folders the system mounts on demand -----------------------------------------------------

#[test]
fn many_paths_in_a_folder_mounted_on_demand_are_judged_at_once() {
    // Each new name under `/home` takes macOS's automounter a third of a second or more to refuse,
    // and a hook that runs past its limit lets the call run.
    for prefix in ["/home", "/HOME", "/System/Volumes/Data/home", "/net"] {
        let names: Vec<String> = (0..12).map(|i| format!("{prefix}/ward{}x{i}/x", std::process::id())).collect();
        let start = support::Work::start();
        let command = format!("cat {}; git -C {} push; echo x > {}; rm -rf src", names.join(" "), names[0], names[1]);
        let found = findings(&command);
        assert!(found.iter().any(|f| f.kind == "rm -r") && found.iter().any(|f| f.level == RiskLevel::RedZone && f.category == RiskCategory::ScopeEscape), "{found:?}");
        assert!(start.elapsed() < Duration::from_secs(1), "{prefix}: {:?}", start.elapsed());
    }
    red_cat("echo x > /home/me/.zshrc", RiskCategory::ScopeEscape);
}

#[test]
fn a_command_built_to_cost_time_is_judged_in_time_that_follows_its_length() {
    // Each makes some check compare every word, call or folder with every other one.
    let n = 200_000;
    let list = |f: &dyn Fn(usize) -> String, each: usize| (0..n / each).map(f).collect::<Vec<_>>().join(" ");
    let cases = [
        ("the same file many times", format!("touch {}", "a ".repeat(n / 2))),
        ("many files", format!("touch {}", list(&|i| format!("/x{i}"), 8))),
        ("many globs", format!("cat {}", list(&|i| format!("a{i}*"), 8))),
        ("many quoted globs", format!("cat {}", list(&|i| format!("'a{i}*'"), 10))),
        ("many variables", format!("echo {}", list(&|i| format!("$T{i}_TOKEN"), 14))),
        ("awk calls in calls", format!("awk '{}'", "system(".repeat(n / 7))),
        ("python calls in calls", format!("python3 -c \"{}\"", "open(".repeat(n / 5))),
        ("node calls in calls", format!("node -e \"{}\"", "rm(".repeat(n / 3))),
        ("folders in folders", "cd a;".repeat(n / 5)),
        ("lists never closed", format!("perl -e 'system {}'", "qw(a b ".repeat(n / 7))),
        ("a subcommand many times", format!("docker {}", "-x compose ".repeat(n / 11))),
        ("a container command many times", format!("docker {}", "-x exec ".repeat(n / 8))),
        ("a git folder many times", format!("git {}log --output=x", "-C a ".repeat(n / 5))),
        ("many git folders", format!("git -C src status; {}", "git -C a/b/c log; ".repeat(n / 18))),
        ("a runner many times", format!("pnpm {}", "-x exec ".repeat(n / 8))),
        ("commands in many blocks", format!("{}{}", "{ ".repeat(n / 4), "cd a;".repeat(n / 10))),
        ("ends that close nothing", format!("{}{}", "( ".repeat(n / 4), "} ; ".repeat(n / 8))),
    ];
    for (name, command) in cases {
        let start = support::Work::start();
        assert!(level(&command) >= RiskLevel::Safe);
        assert!(start.elapsed() < SLOW, "{name}: {:?}", start.elapsed());
    }
}

#[test]
fn a_limit_on_work_never_hides_what_a_command_does() {
    for (command, kind) in [
        (format!("touch {} && rm -r src", (0..500).map(|i| format!("/x{i}")).collect::<Vec<_>>().join(" ")), "rm -r"),
        (format!("awk 'BEGIN{{{}system(\"rm -r x\")}}'", "system(\"ls\");".repeat(500)), "rm -r"),
        (format!("python3 -c \"{}open('/etc/x','w')\"", "f(".repeat(3) + &"open(".repeat(40_000)), "unknown write destination"),
        (format!("{} echo x > .zshrc", "cd aaaaaaaaaaaaaaaaaaa;".repeat(400)), "too large to inspect"),
    ] {
        red_kind(&command, kind);
    }
    // Many plain calls are no reason to stop.
    not_red(&format!("python3 -c \"{}\"", "open('a.txt').read();".repeat(5_000)));
}

/// Everyday commands whose text only looks like a path, or whose name only holds `ward`.
#[test]
fn text_that_looks_like_a_path_or_like_ward_is_not_a_risk() {
    for c in [
        "sed -i '' '/TODO fix/d' README.md",
        "sed -i '' '/DEBUG/d' README.md",
        "sed -E -i '' '/a b/d' README.md",
        "sed -Ei '' '/a b/d' README.md",
        "printf 'a/b c\\n' | tr '/ ' '__'",
        "printf 'a/b\\n' | tr -d '/'",
        "touch '~$Budget.xlsx'",
    ] {
        assert_eq!(level(c), RiskLevel::Safe, "{c}: {:?}", findings(c));
    }
    not_red("cargo run --example forward_args -- policy allow");
    not_red("cargo run -p steward -- init --force");
    // The same shapes still stop where they do reach out.
    for c in [
        "sed -i '' '/a b/d' /etc/hosts",
        "sed -i '' -e '/a b/d' '/Users/x/a b/f'",
        "sed -i '/a b/d' /etc/hosts",
        "tr a b < in > /etc/hosts",
    ] {
        red_cat(c, RiskCategory::ScopeEscape);
    }
    for c in ["cargo run -pward-cli -- policy allow x", "cargo run --package=ward-cli -- policy allow x", "cargo run --bin ward -- policy allow x", "cargo run --manifest-path ~/code/ward/Cargo.toml -- policy allow x", "cargo run -p ward-cli@0.3.0 -- policy allow x", "open -naWard --args policy allow x", "open /Applications/Ward.app --args policy allow x"] {
        red_kind(c, "ward policy allow");
    }
}
