//! The reference for the Blood port in `blood/`: reads one JSON case per line and prints what this
//! crate decides, one JSON line each, so `scripts/blood-parity` can compare the two.
//!
//! Case: `{"command", "other"?, "cwd"?, "root"?, "protected"?: [..], "policy"?: "<toml>", "tool"?, "input"?}`.

use std::io::{BufRead, Write};

use serde_json::{Value, json};
use ward_core::policy::{PolicyConfig, ToolCall, Verdict};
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

fn answer(case: &Value) -> Value {
    let text = |k: &str| case.get(k).and_then(Value::as_str);
    let (cwd, root) = (text("cwd"), text("root"));
    let protected: Vec<String> = case.get("protected").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let command = text("command").unwrap_or_default();
    let config = PolicyConfig::parse_toml(text("policy").unwrap_or_default());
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
