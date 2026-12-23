//! The commands `ward` (the app) and `ward-cli` share. Each prints what it did and exits non-zero
//! on failure: 2 for a usage error, 1 for anything else.

use std::io::Read;
use std::path::{Path, PathBuf};

use ward_core::checkpoint;
use ward_core::policy::{ToolCall, Verdict};
use ward_core::risk::RiskLevel;
use ward_core::pre_tool::PreToolAgent;
use ward_core::runner;

use crate::policy_eval::{self, Escalate, HookEnv};

fn fail(message: impl std::fmt::Display, code: i32) -> ! {
    eprintln!("{message}");
    std::process::exit(code)
}

fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|e| fail(format!("ward: {e}"), 1))
}

/// Codex's config folder: `$CODEX_HOME`, else `~/.codex`.
pub fn codex_home() -> PathBuf {
    match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => dir.into(),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".codex"),
    }
}

/// `ward hook claude|codex --pre-tool`: reads the hook's input on stdin and prints the decision
/// ([`policy_eval::evaluate_claude_pre_tool`]). `escalate` reaches the rail; `ward-cli` has none.
/// Always exits 0.
pub fn hook_pre_tool(agent: PreToolAgent, escalate: Option<Escalate>) {
    // Input cut short or not UTF-8 is judged as it reads: silence would let the call run unseen.
    let mut bytes = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut bytes);
    let stdin = String::from_utf8_lossy(&bytes);
    let mut env = HookEnv::from_env();
    let out = match agent {
        PreToolAgent::Claude => policy_eval::evaluate_claude_pre_tool(&stdin, &env, escalate),
        PreToolAgent::Codex => {
            env.pid = parent_pid();
            policy_eval::evaluate_codex_pre_tool(&stdin, &env, escalate)
        }
    };
    if let Some(out) = out {
        println!("{out}");
    }
}

/// The process that ran this one: Codex, for its hooks.
pub fn parent_pid() -> Option<u32> {
    #[cfg(unix)]
    return Some(std::os::unix::process::parent_id());
    #[cfg(not(unix))]
    None
}

/// `ward run [--strict] claude|codex [args...]`: one session under ward's hooks, with no edit to
/// the user's settings. `socket`: the rail's, when one listens.
pub fn run(args: &[&str], socket: Option<&Path>) {
    let parsed = runner::parse_run_args(args).unwrap_or_else(|e| fail(e, 2));
    let bin = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_else(|e| fail(format!("ward run: cannot find this binary: {e}"), 1));
    let scratch = runner::unique_scratch_dir(&std::env::temp_dir());
    let plan = match parsed.target {
        runner::RunTarget::Claude => runner::plan_claude_run(&bin, &parsed.args, &scratch, socket, parsed.mode()),
        runner::RunTarget::Codex => runner::plan_codex_run(&bin, &parsed.args, &codex_home(), &scratch, socket, parsed.mode()),
    }
    .unwrap_or_else(|e| fail(e, 1));
    match runner::execute(&plan) {
        Ok(code) => std::process::exit(code),
        Err(e) => fail(e, 1),
    }
}

/// `ward init [--force]`: a starter `.ward.toml` at the repo root (or here).
pub fn init(args: &[&str]) {
    let force = match args {
        [] => false,
        ["--force"] => true,
        _ => fail("usage: ward init [--force]", 2),
    };
    let cwd = cwd();
    let root = checkpoint::repo_root(&cwd).unwrap_or(cwd);
    let path = root.join(".ward.toml");
    if path.exists() && !force {
        fail(format!("ward init: {} already exists (use --force to overwrite)", path.display()), 1);
    }
    let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    if let Err(e) = std::fs::write(&path, runner::default_repo_policy_toml(name)) {
        fail(format!("ward init: {}: {e}", path.display()), 1);
    }
    println!("Wrote {}", path.display());
}

/// `ward policy show | test <command> | allow <pattern>`.
pub fn policy(args: &[&str]) {
    let cwd = cwd();
    let mode = std::env::var("WARD_POLICY_MODE").ok();
    let global = policy_eval::global_policy_path();
    let load = || policy_eval::load_effective_policy(&global, &cwd, mode.as_deref());
    let cwd_str = cwd.to_string_lossy();
    // The verdict for `command` under `cfg`.
    let judge = |cfg: &ward_core::policy::PolicyConfig, root: Option<&Path>, command: &str| {
        let input = serde_json::json!({ "command": command });
        cfg.evaluate(&ToolCall { tool_name: "Bash", tool_input: &input, cwd: &cwd_str, repo_root: root.and_then(Path::to_str) })
    };
    // Whether a repo rule `rule` would let `command` run unasked.
    let would_allow = |rule: &str, command: &str| {
        let (cfg, root) = policy_eval::load_with_repo_rule(&global, &cwd, mode.as_deref(), rule);
        matches!(judge(&cfg, root.as_deref(), command), Verdict::Allow { .. })
    };
    // Where an exception to a Red Zone command can go, if anywhere.
    let exception = |possible: bool| {
        if possible {
            format!("To allow exactly this command, add it to allow_commands in {}.", global.display())
        } else {
            "No policy rule can allow it; approve it once from Ward when it comes up.".to_owned()
        }
    };
    // Neither shows a policy that is not the one in force.
    let usable = || {
        let (cfg, root) = load();
        if let Some(why) = &cfg.broken {
            fail(format!("ward policy: {why}"), 1);
        }
        (cfg, root)
    };
    match args {
        ["show"] | [] => {
            let (cfg, root) = usable();
            println!("mode: {:?}", cfg.mode);
            println!("checkpoint: {}", cfg.checkpoint);
            println!("repo_root: {}", root.as_deref().map_or_else(|| "(none)".to_owned(), |p| p.display().to_string()));
            println!("protected_branches: {:?}", cfg.protected_branches);
            println!("allow_commands: {:?}", cfg.allow_commands);
            println!("repo_allow_commands: {:?} (never a Red Zone command)", cfg.repo_allow_commands);
            println!("deny_commands: {:?}", cfg.deny_commands);
            println!("allow_paths: {:?}", cfg.allow_paths);
            println!("deny_paths: {:?}", cfg.deny_paths);
            for w in &cfg.warnings {
                println!("warning: {w}");
            }
        }
        ["test", rest @ ..] if !rest.is_empty() => {
            let (cfg, root) = usable();
            let command = rest.join(" ");
            match judge(&cfg, root.as_deref(), &command) {
                Verdict::Allow { reason } => println!("ALLOW: {reason}"),
                Verdict::Deny { category, reason } => {
                    println!("DENY ({category:?}): {reason}");
                    std::process::exit(1);
                }
                Verdict::Escalate { level, category, reason, rule_suggestion, should_checkpoint } => {
                    println!("ESCALATE ({level:?} · {category:?}): {reason}");
                    if should_checkpoint {
                        println!("  checkpoint: yes");
                    }
                    if level == RiskLevel::RedZone {
                        println!("  {}", exception(rule_suggestion.is_some()));
                    } else if let Some(rule) = rule_suggestion.filter(|r| would_allow(r, &command)) {
                        println!("  allow rule suggestion: ward policy allow '{rule}'");
                    }
                }
            }
        }
        ["allow", rest @ ..] if !rest.is_empty() => {
            let pattern = rest.join(" ");
            // Refuse before writing a rule that could never take effect.
            let (cfg, root) = usable();
            match judge(&cfg, root.as_deref(), &pattern) {
                Verdict::Escalate { level: RiskLevel::RedZone, reason, rule_suggestion, .. } => {
                    fail(format!("ward policy allow: `{pattern}` is Red Zone ({reason}), and a rule in .ward.toml never allows it. {}", exception(rule_suggestion.is_some())), 1)
                }
                Verdict::Deny { reason, .. } => fail(format!("ward policy allow: {reason}, and a deny rule always wins over an allow rule"), 1),
                Verdict::Allow { .. } | Verdict::Escalate { .. } => {}
            }
            match policy_eval::save_repo_allow_command(&cwd, &pattern) {
                Ok(path) => println!("Added `{pattern}` to {}", path.display()),
                Err(e) => fail(format!("ward policy allow: {e}"), 1),
            }
            if let (cfg, root) = load()
                && let Verdict::Escalate { reason, .. } = judge(&cfg, root.as_deref(), &pattern)
            {
                println!("Note: `{pattern}` still asks: {reason}");
            }
        }
        _ => fail("usage: ward policy show | test <command> | allow <pattern>", 2),
    }
}

/// `ward checkpoint [summary]`: a shadow checkpoint of the work tree now.
pub fn checkpoint(args: &[&str]) {
    let summary = if args.is_empty() { "manual checkpoint".to_owned() } else { args.join(" ") };
    match checkpoint::create(&cwd(), "cli", "manual", &summary, ward_core::now_ms()) {
        Ok(Some(cp)) => println!("Created checkpoint {} ({})", cp.id, cp.summary),
        Ok(None) => println!("Working tree matches the latest checkpoint; nothing new saved."),
        Err(e) => fail(format!("ward checkpoint: {e}"), 1),
    }
}

/// `ward checkpoints [--limit N]`: this worktree's checkpoints, newest first.
pub fn checkpoints(args: &[&str]) {
    let usage = "usage: ward checkpoints [--limit N]";
    let limit = match args {
        [] => 20,
        ["--limit", n] => n.parse::<usize>().unwrap_or_else(|_| fail(usage, 2)),
        _ => fail(usage, 2),
    };
    match checkpoint::list(&cwd(), limit) {
        Ok(list) if list.is_empty() => println!("No checkpoints in this worktree yet."),
        Ok(list) => list.iter().for_each(|cp| println!("{}  {:<10} {}", cp.id, cp.tool, cp.summary)),
        Err(e) => fail(format!("ward checkpoints: {e}"), 1),
    }
}

/// `ward undo [checkpoint-id]`: the work tree as a checkpoint saved it (this worktree's latest by
/// default; another worktree's only by its id), after a safety checkpoint of the tree as it is now.
pub fn undo(args: &[&str]) {
    let id = match args {
        [] => None,
        [id] => Some(*id),
        _ => fail("usage: ward undo [checkpoint-id]", 2),
    };
    match checkpoint::restore(&cwd(), id, ward_core::now_ms()) {
        Ok(res) => {
            println!("Restored checkpoint {} ({} files changed): {}", res.restored.id, res.files_restored, res.restored.summary);
            if let Some(safety) = res.safety_checkpoint {
                println!("Pre-undo state saved as checkpoint {} (run `ward undo {}` to revert this undo).", safety.id, safety.id);
            }
        }
        Err(e) => fail(format!("ward undo: {e}"), 1),
    }
}

/// `ward diff [checkpoint-id]`: a unified diff from a checkpoint (the latest by default) to the
/// work tree.
pub fn diff(args: &[&str]) {
    let cwd = cwd();
    let id = match args {
        [] => match checkpoint::list(&cwd, 1) {
            Ok(list) => list.into_iter().next().map(|cp| cp.id).unwrap_or_else(|| fail("ward diff: no checkpoints in this worktree", 1)),
            Err(e) => fail(format!("ward diff: {e}"), 1),
        },
        [id] => (*id).to_owned(),
        _ => fail("usage: ward diff [checkpoint-id]", 2),
    };
    match checkpoint::diff_against_worktree(&cwd, &id) {
        Ok(diff) => print!("{diff}"),
        Err(e) => fail(format!("ward diff: {e}"), 1),
    }
}
