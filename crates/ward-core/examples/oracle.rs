//! The reference for the Blood port in `blood/`: reads one JSON case per line and prints what this
//! crate decides, one JSON line each, so `scripts/blood-parity` can compare the two.
//!
//! Case: `{"command", "other"?, "cwd"?, "root"?, "protected"?: [..], "policy"?: "<toml>",
//! "repo_policy"?: "<toml>", "tool"?, "input"?}`. `command` also stands in as the rule that is saved
//! into `policy` and checked as a repo's rule.

use std::io::{BufRead, Write};

use serde_json::{Value, json};
use ward_core::policy::{PolicyConfig, PolicyMode, ToolCall, Verdict, add_repo_allow_command, repo_rule_problem};
use ward_core::risk::{RiskFinding, RiskLevel, analyze_shell, canonical, kinds, read_only, routine, same_command};

fn level(l: RiskLevel) -> &'static str {
    match l {
        RiskLevel::Safe => "safe",
        RiskLevel::Caution => "caution",
        RiskLevel::RedZone => "red",
    }
}

fn finding(f: &RiskFinding) -> Value {
    json!({ "level": level(f.level), "category": f.category.label(), "kind": f.kind, "detail": f.detail })
}

fn verdict(v: Verdict) -> Value {
    match v {
        Verdict::Allow { reason } => json!({ "verdict": "allow", "reason": reason }),
        Verdict::Escalate { level: l, category, reason, rule_suggestion, should_checkpoint } => {
            json!({ "verdict": "escalate", "level": level(l), "category": category.label(), "reason": reason, "rule": rule_suggestion, "checkpoint": should_checkpoint })
        }
        Verdict::Deny { category, reason } => json!({ "verdict": "deny", "category": category.label(), "reason": reason }),
    }
}

/// The policy `case` describes: the user's file, with the repo's on top when it gives one.
fn config(case: &Value) -> Result<PolicyConfig, String> {
    let text = |k: &str| case.get(k).and_then(Value::as_str);
    let own = PolicyConfig::parse_toml(text("policy").unwrap_or_default())?;
    let Some(repo) = text("repo_policy") else { return Ok(own) };
    Ok(PolicyConfig::merge(&own, &PolicyConfig::parse_toml(repo)?, text("root").unwrap_or("/")))
}

fn settings(c: &PolicyConfig) -> Value {
    json!({
        "strict": c.mode == PolicyMode::Strict, "checkpoint": c.checkpoint, "branches": c.protected_branches, "allow": c.allow_commands,
        "repo_allow": c.repo_allow_commands, "deny": c.deny_commands, "allow_paths": c.allow_paths, "deny_paths": c.deny_paths, "warnings": c.warnings,
    })
}

fn answer(case: &Value) -> Value {
    let text = |k: &str| case.get(k).and_then(Value::as_str);
    let (cwd, root) = (text("cwd"), text("root"));
    let protected: Vec<String> = case.get("protected").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let command = text("command").unwrap_or_default();
    let config = config(case);
    let input = case.get("input").cloned().unwrap_or_else(|| json!({ "command": command }));
    let judged = match &config {
        Ok(c) => verdict(c.evaluate(&ToolCall { tool_name: text("tool").unwrap_or("Bash"), tool_input: &input, cwd: cwd.unwrap_or("/"), repo_root: root })),
        Err(why) => json!({ "verdict": "bad policy", "reason": why }),
    };
    json!({
        "canonical": canonical(command),
        "same": same_command(command, text("other").unwrap_or_default()),
        "findings": analyze_shell(command, cwd, root, &protected).iter().map(finding).collect::<Vec<_>>(),
        "kinds": kinds(command),
        "routine": routine(command),
        "read_only": read_only(command),
        "policy": judged,
        "settings": config.as_ref().map(settings).unwrap_or(Value::Null),
        "saved": add_repo_allow_command(text("policy").unwrap_or_default(), command),
        "rule_problem": repo_rule_problem(command),
    })
}

fn main() {
    let (stdin, mut out) = (std::io::stdin().lock(), std::io::stdout().lock());
    for line in stdin.lines() {
        let line = line.expect("stdin is UTF-8");
        let case: Value = serde_json::from_str(&line).expect("one JSON case per line");
        writeln!(out, "{}", answer(&case)).expect("stdout is open");
    }
}
