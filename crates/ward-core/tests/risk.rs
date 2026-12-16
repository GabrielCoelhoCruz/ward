//! What `risk::analyze_shell` tells the user about a command, for the decisions of Batch A: writes
//! through interpreters and patches, git commands that rewrite history or config, implicit push
//! destinations, payloads run by other programs, SQL comments, quoted globs, environment dumps and
//! the bound on work per analysis. Each case asserts the level and the reason a person reads.

use std::time::{Duration, Instant};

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

#[test]
fn a_command_too_large_to_inspect_is_red_zone_and_quick() {
    let command = "cat a.txt b.txt ../x ~/y ".repeat(16_000);
    assert!(command.len() >= 400_000);
    let start = Instant::now();
    red_kind(&command, "too large to inspect");
    assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    assert!(matches!(verdict(&command), Verdict::Escalate { level: RiskLevel::RedZone, .. }), "a truncated prefix is never approved");
}

#[test]
fn many_distinct_paths_exhaust_the_budget_and_are_red_zone() {
    let command: String = (0..6_000).map(|i| format!("touch d{i}/f{i}.txt\n")).collect();
    assert!(command.len() < 256 * 1024);
    let start = Instant::now();
    let f = findings(&command);
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    assert!(f.iter().any(|f| f.level == RiskLevel::RedZone && f.kind == "too large to inspect" && f.detail == "command too large to inspect"), "{f:?}");
}

#[test]
fn the_same_path_repeated_is_resolved_once_and_stays_quiet() {
    let command = "cat src/lib.rs && echo hi > out.txt\n".repeat(3_000);
    let start = Instant::now();
    not_red(&command);
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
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
