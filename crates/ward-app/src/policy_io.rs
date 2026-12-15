//! File I/O and live hook integration for [`ward_core::policy`], [`ward_core::pre_tool`] and
//! [`ward_core::checkpoint`].
//!
//! Loads `~/.config/ward/policy.toml` merged with `<repo>/.ward.toml`, evaluates `PreToolUse`
//! hooks for Claude Code and Codex CLI (auto-allowing safe in-repo work, taking shadow git
//! checkpoints before mutations/red-zone ops, escalating boundary hits to the running rail, and
//! hard-blocking RedZone ops in autonomous/bypass mode when the rail is closed).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ward_core::claude_hook::{Agent, HookReply, HookRequest};
use ward_core::policy::{PolicyConfig, PolicyMode, ToolCall, Verdict, add_repo_allow_command};
use ward_core::pre_tool::{self, PreToolReply, PreToolRequest};
use ward_core::risk::RiskLevel;
use ward_core::{checkpoint, runner};

use crate::claude_hook::{self, HookEnv};
use crate::feeds;

/// The user's global policy file: `~/.config/ward/policy.toml` (or `$XDG_CONFIG_HOME/ward/policy.toml`).
pub fn global_policy_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("ward/policy.toml");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".config/ward/policy.toml")
}

/// Loads the effective policy for `cwd`: global `~/.config/ward/policy.toml` merged with
/// `<repo_root>/.ward.toml`, with optional `WARD_POLICY_MODE` (`guard` | `strict`) override.
/// Returns `(policy, repo_root)`.
pub fn load_effective_policy(cwd: &Path, mode_override: Option<&str>) -> (PolicyConfig, Option<PathBuf>) {
    let repo_root = checkpoint::repo_root(cwd).ok();
    let global = load_policy_file(&global_policy_path());
    let repo = repo_root.as_deref().map(|r| load_policy_file(&r.join(".ward.toml")));
    let mut effective = match repo {
        Some(repo) => PolicyConfig::merge(&global, &repo),
        None => global,
    };
    if let Some(mode) = mode_override {
        if mode.eq_ignore_ascii_case("strict") {
            effective.mode = PolicyMode::Strict;
        } else if mode.eq_ignore_ascii_case("guard") {
            effective.mode = PolicyMode::Guard;
        }
    }
    (effective, repo_root)
}

fn load_policy_file(path: &Path) -> PolicyConfig {
    let Ok(text) = std::fs::read_to_string(path) else {
        return PolicyConfig::default();
    };
    match PolicyConfig::parse_toml(&text) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("ward: ignoring invalid policy {}: {e}", path.display());
            PolicyConfig::default()
        }
    }
}

/// Appends a repo-scoped allow rule for `command_or_summary` into `<repo_root>/.ward.toml`,
/// creating a starter `.ward.toml` if none exists yet.
pub fn save_repo_allow_command(cwd: &Path, command_or_summary: &str) -> Result<PathBuf, String> {
    let cmd = strip_tool_prefix(command_or_summary).trim();
    if cmd.is_empty() {
        return Err("empty command".to_owned());
    }
    let root = checkpoint::repo_root(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let path = root.join(".ward.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
            runner::default_repo_policy_toml(name)
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let updated = add_repo_allow_command(&existing, cmd);
    std::fs::write(&path, updated).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

fn strip_tool_prefix(s: &str) -> &str {
    match s.split_once(": ") {
        Some(("shell" | "bash" | "Bash" | "command" | "local_shell", rest)) => rest,
        _ => s,
    }
}

/// True when a tool call can mutate files on disk and should trigger a lightweight shadow
/// checkpoint when `policy.checkpoint` is enabled.
fn is_mutating_tool(tool_name: &str) -> bool {
    matches!(tool_name, "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "edit" | "write" | "patch" | "apply_patch" | "multiedit" | "Bash" | "bash" | "shell" | "command" | "local_shell")
}

fn best_effort_checkpoint(cwd: &Path, session: &str, tool: &str, summary: &str) {
    let _ = checkpoint::create(cwd, session, tool, summary, feeds::now_ms());
}

fn to_hook_request(req: &PreToolRequest, agent: Agent) -> HookRequest {
    HookRequest {
        agent,
        session_id: req.session_id.clone(),
        cwd: req.cwd.clone(),
        tool_name: req.tool_name.clone(),
        tool_input: req.tool_input.clone(),
        config: req.config.clone(),
        pid: req.pid,
        transcript_path: req.transcript_path.clone(),
        title: req.title.clone(),
    }
}

/// `ward hook claude --pre-tool`: evaluates Claude Code's `PreToolUse` event against the
/// effective policy, takes shadow checkpoints before mutations, escalates boundary hits to the
/// running rail, and hard-blocks RedZone calls in autonomous/bypass mode when the rail is closed.
pub fn hook_claude_pre_tool(stdin: &str, env: &HookEnv, socket: &Path) -> Option<String> {
    let mut req = pre_tool::parse_claude(stdin)?;
    req.config = env.config.clone();
    req.pid = env.pid;

    let cwd_path = PathBuf::from(&req.cwd);
    let mode_override = std::env::var("WARD_POLICY_MODE").ok();
    let (policy, repo_root) = load_effective_policy(&cwd_path, mode_override.as_deref());
    let repo_str = repo_root.as_deref().and_then(|p| p.to_str());
    let call = ToolCall { tool_name: &req.tool_name, tool_input: &req.tool_input, cwd: &req.cwd, repo_root: repo_str };

    let reply = match policy.evaluate(&call) {
        Verdict::Allow { reason } => {
            if policy.checkpoint && is_mutating_tool(&req.tool_name) {
                best_effort_checkpoint(&cwd_path, &req.session_id, &req.tool_name, &req.summary());
            }
            PreToolReply::Allow { reason: Some(reason) }
        }
        Verdict::Deny { reason, .. } => PreToolReply::Deny { reason: format!("ward blocked: {reason}") },
        Verdict::Escalate { level, reason, should_checkpoint, .. } => {
            if (should_checkpoint || is_mutating_tool(&req.tool_name)) && policy.checkpoint {
                best_effort_checkpoint(&cwd_path, &req.session_id, &req.tool_name, &req.summary());
            }
            let interactive_cli = env.entrypoint.as_deref().is_none_or(|e| e == "cli");
            if interactive_cli
                && let Some(rail_reply) = claude_hook::ask_rail(&to_hook_request(&req, Agent::Claude), socket, None)
            {
                match rail_reply {
                    HookReply::Allow => PreToolReply::Allow { reason: Some("allowed from ward".to_owned()) },
                    HookReply::Deny { message } => PreToolReply::Deny { reason: message },
                    HookReply::Pass | HookReply::Answer { .. } => fallback_escalation(&req, level, &reason),
                }
            } else {
                fallback_escalation(&req, level, &reason)
            }
        }
    };
    pre_tool::claude_output(&reply)
}

fn fallback_escalation(req: &PreToolRequest, level: RiskLevel, reason: &str) -> PreToolReply {
    if req.is_autonomous() && level == RiskLevel::RedZone {
        PreToolReply::Deny { reason: format!("ward blocked ({reason}). Open Ward or add an allow rule in .ward.toml.") }
    } else if !req.is_autonomous() {
        PreToolReply::Ask { reason: Some(reason.to_owned()) }
    } else {
        PreToolReply::Pass
    }
}

/// `ward hook codex --pre-tool`: evaluates Codex CLI's `PreToolUse` event against the effective
/// policy, takes shadow checkpoints, escalates to the rail when running, and blocks RedZone calls
/// when denied or when no rail can answer.
pub fn hook_codex_pre_tool(stdin: &str, socket: &Path, parent: Option<u32>, hold: Duration) -> Option<String> {
    let mut req = pre_tool::parse_codex(stdin)?;
    req.pid = parent;

    let cwd_path = PathBuf::from(&req.cwd);
    let mode_override = std::env::var("WARD_POLICY_MODE").ok();
    let (policy, repo_root) = load_effective_policy(&cwd_path, mode_override.as_deref());
    let repo_str = repo_root.as_deref().and_then(|p| p.to_str());
    let call = ToolCall { tool_name: &req.tool_name, tool_input: &req.tool_input, cwd: &req.cwd, repo_root: repo_str };

    let reply = match policy.evaluate(&call) {
        Verdict::Allow { reason } => {
            if policy.checkpoint && is_mutating_tool(&req.tool_name) {
                best_effort_checkpoint(&cwd_path, &req.session_id, &req.tool_name, &req.summary());
            }
            PreToolReply::Allow { reason: Some(reason) }
        }
        Verdict::Deny { reason, .. } => PreToolReply::Deny { reason: format!("ward blocked: {reason}") },
        Verdict::Escalate { level, reason, should_checkpoint, .. } => {
            if (should_checkpoint || is_mutating_tool(&req.tool_name)) && policy.checkpoint {
                best_effort_checkpoint(&cwd_path, &req.session_id, &req.tool_name, &req.summary());
            }
            if let Some(rail_reply) = claude_hook::ask_rail(&to_hook_request(&req, Agent::Codex), socket, Some(hold)) {
                match rail_reply {
                    HookReply::Allow => PreToolReply::Allow { reason: Some("allowed from ward".to_owned()) },
                    HookReply::Deny { message } => PreToolReply::Deny { reason: message },
                    HookReply::Pass | HookReply::Answer { .. } => {
                        if level == RiskLevel::RedZone {
                            PreToolReply::Deny { reason: format!("ward blocked ({reason}). Open Ward or add an allow rule in .ward.toml.") }
                        } else {
                            PreToolReply::Pass
                        }
                    }
                }
            } else if level == RiskLevel::RedZone {
                PreToolReply::Deny { reason: format!("ward blocked ({reason}). Open Ward or add an allow rule in .ward.toml.") }
            } else {
                PreToolReply::Pass
            }
        }
    };
    pre_tool::codex_pre_tool_output(&reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bypass_mode_auto_allows_safe_in_repo_and_blocks_red_zone_without_a_rail() {
        let dir = std::env::temp_dir().join(format!("ward-policy-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let no_socket = dir.join("missing.sock");
        let env = HookEnv { entrypoint: Some("cli".into()), config: None, pid: None };

        let safe = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s1",
            "cwd": dir.to_str().unwrap(),
            "permission_mode": "bypassPermissions",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test -p ward-core" }
        })
        .to_string();
        let out = hook_claude_pre_tool(&safe, &env, &no_socket).expect("safe command prints allow");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow", "{out}");

        let danger = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s1",
            "cwd": dir.to_str().unwrap(),
            "permission_mode": "bypassPermissions",
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf src && git reset --hard" }
        })
        .to_string();
        let out = hook_claude_pre_tool(&danger, &env, &no_socket).expect("red-zone prints deny in bypass mode");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny", "{out}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_repo_allow_command_creates_and_appends_ward_toml() {
        let dir = std::env::temp_dir().join(format!("ward-policy-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let path = save_repo_allow_command(&dir, "shell: docker compose up").unwrap();
        assert_eq!(path, dir.join(".ward.toml"));
        let text = std::fs::read_to_string(&path).unwrap();
        let parsed = PolicyConfig::parse_toml(&text).expect("valid toml");
        assert_eq!(parsed.allow_commands, vec!["docker compose up"]);

        // Idempotent second call.
        save_repo_allow_command(&dir, "docker compose up").unwrap();
        let parsed2 = PolicyConfig::parse_toml(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed2.allow_commands, vec!["docker compose up"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
