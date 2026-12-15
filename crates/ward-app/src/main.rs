//! ward: a menu bar HUD, or a screen-edge rail, that shows which coding agents need you.
//!
//! ```sh
//! cargo run -p ward-app --release                      # the live rail, as the menu chose
//! cargo run -p ward-app --release -- --edge left        # the edge rail, left, for this run
//! cargo run -p ward-app --release -- --feeds opencode,rex # only these feeds
//! cargo run -p ward-app -- --scene open --snap out.png # headless render of a demo board
//! ```

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune::{
    Align, App, AppSpec, Cx, DisplayTarget, El, KeyPolicy, OverlayHandle, OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement,
    OverlaySpec, PresentedOutcome, ScreenEdge, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec, el,
};
use ward_app::settings::{self, Edge, LayoutMode, Settings};
use ward_app::{alert, claude_hook, context_feed, demo, feeds, gfx, jump, policy_io, ui};
use ward_core::{Health, Key, Outgoing, PromptTo, Reply, Tool, WaitLog, checkpoint, policy, problem, runner};
use ui::Rail;

use ui::{FAMILIES, FONTS};

/// Args that ask Rune's headless tooling to render instead of opening the live rail.
const HEADLESS: &[&str] = &["--snap", "--tree", "--script", "--list-scenes", "--trace", "--strip", "--video", "--html"];

fn main() {
    let start = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["hook", "claude"] => return hook_claude(),
        ["hook", "claude", "--pre-tool"] => return hook_claude_pre_tool(),
        ["hook", "codex"] => return hook_codex(),
        ["hook", "codex", "--pre-tool"] => return hook_codex_pre_tool(),
        ["run", rest @ ..] => return ward_run(rest),
        ["init", rest @ ..] => return ward_init(rest),
        ["policy", rest @ ..] => return ward_policy(rest),
        ["checkpoint", rest @ ..] => return ward_checkpoint(rest),
        ["checkpoints", rest @ ..] => return ward_checkpoints(rest),
        ["undo", rest @ ..] => return ward_undo(rest),
        ["diff", rest @ ..] => return ward_diff(rest),
        ["claude-hook", action, rest @ ..] => return claude_hook_settings(action, rest),
        ["codex-hook", action, rest @ ..] => return codex_hook_settings(action, rest),
        ["doctor", rest @ ..] => return ward_app::doctor::run(rest),
        ["audit", rest @ ..] => return ward_app::audit::run(rest),
        ["try"] => return ward_try(),
        ["login-item", action @ ("on" | "off")] => return login_item(*action == "on"),
        ["--version" | "-V"] => return println!("ward {}", env!("CARGO_PKG_VERSION")),
        ["--help" | "-h" | "help"] => return print!("{USAGE}"),
        _ => {}
    }
    if std::env::args().any(|a| HEADLESS.contains(&a.as_str())) {
        if !cfg!(any(debug_assertions, feature = "tooling")) {
            eprintln!("ward: headless renders need a debug build or `--features tooling`: cargo run -p ward-app -- {}", args.join(" "));
            std::process::exit(2);
        }
        preview();
    } else {
        live(start);
    }
}

const USAGE: &str = "\
ward: a local firewall, shadow checkpoint engine, and menu bar HUD for coding agents.

usage:
  ward [--edge left|right] [--feeds opencode,claude,rex,t3]   run the HUD (--edge: screen-edge rail)
  ward audit [--days N] [--json] [--examples]   measure approval friction and silent risks
  ward run [--strict] claude|codex [args...]    guard one session with zero config edits
  ward init [--force]                  write a starter .ward.toml in this repo
  ward policy show|test <cmd>|allow <pattern>   inspect, test, or update .ward.toml policy
  ward checkpoints [--limit N]         list shadow git checkpoints for this repo
  ward checkpoint [summary]            take a manual shadow checkpoint now
  ward undo [checkpoint-id]            restore the working tree from a shadow checkpoint
  ward diff [checkpoint-id]            show unified diff since a shadow checkpoint
  ward try                             show a demo ask on the running HUD; it runs nothing
  ward doctor                          what ward sees, and how to fix each gap
  ward claude-hook install|uninstall [--config DIR]   install PreToolUse + PermissionRequest hooks
  ward codex-hook install|uninstall [--config DIR]    install Codex PreToolUse + PermissionRequest hooks
  ward login-item on|off               open ward at login (a LaunchAgent)
  ward hook claude|codex [--pre-tool]  what Claude Code and Codex run; not for you
  ward --version
";

/// `ward try`: one demo ask on the running rail. Its answer goes to no tool.
fn ward_try() {
    match claude_hook::try_demo(&claude_hook::socket_path()) {
        Ok(()) => println!("A demo ask is open on the rail. Answer it there. It runs nothing."),
        Err(e) => {
            eprintln!("ward: {e}");
            std::process::exit(1);
        }
    }
}

/// `ward login-item on|off`.
fn login_item(on: bool) {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let result = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("cannot find this binary: {e}"))
        .and_then(|bin| ward_app::login_item::set(&home, on, &bin));
    match result {
        Ok(changes) => changes.iter().for_each(|c| println!("{c}")),
        Err(e) => {
            eprintln!("ward: {e}");
            std::process::exit(1);
        }
    }
}

/// `ward hook claude`, which Claude Code runs on each permission request: prints the
/// rail's answer, or nothing so Claude's own dialog decides. Always exits 0.
fn hook_claude() {
    use std::io::Read;
    let mut stdin = String::new();
    if std::io::stdin().read_to_string(&mut stdin).is_ok()
        && let Some(out) = claude_hook::hook(&stdin, &claude_hook::HookEnv::from_env(), &claude_hook::socket_path())
    {
        println!("{out}");
    }
}

/// `ward hook codex`, which Codex runs on each permission request: prints the rail's answer, or
/// nothing so Codex's own prompt decides. Always exits 0.
fn hook_codex() {
    use std::io::Read;
    let mut stdin = String::new();
    if std::io::stdin().read_to_string(&mut stdin).is_ok()
        && let Some(out) = claude_hook::hook_codex(&stdin, &claude_hook::socket_path(), Some(std::os::unix::process::parent_id()), claude_hook::HOLD)
    {
        println!("{out}");
    }
}

/// `ward hook claude --pre-tool`: evaluates Claude Code's `PreToolUse` event against policy,
/// checkpoints mutating calls, escalates boundary hits to the HUD, and blocks RedZone calls in
/// autonomous mode when no HUD answers. Always exits 0.
fn hook_claude_pre_tool() {
    use std::io::Read;
    let mut stdin = String::new();
    if std::io::stdin().read_to_string(&mut stdin).is_ok()
        && let Some(out) = policy_io::hook_claude_pre_tool(&stdin, &claude_hook::HookEnv::from_env(), &claude_hook::socket_path())
    {
        println!("{out}");
    }
}

/// `ward hook codex --pre-tool`: evaluates Codex's `PreToolUse` event against policy. Always exits 0.
fn hook_codex_pre_tool() {
    use std::io::Read;
    let mut stdin = String::new();
    if std::io::stdin().read_to_string(&mut stdin).is_ok()
        && let Some(out) = policy_io::hook_codex_pre_tool(&stdin, &claude_hook::socket_path(), Some(std::os::unix::process::parent_id()), claude_hook::HOLD)
    {
        println!("{out}");
    }
}

/// `ward run [--strict] claude|codex [args...]`: guard one session with zero global config edits.
fn ward_run(args: &[&str]) {
    let parsed = runner::parse_run_args(args).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let bin = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_else(|e| {
        eprintln!("ward run: cannot find this binary: {e}");
        std::process::exit(1);
    });
    let scratch = runner::unique_scratch_dir(&std::env::temp_dir());
    let socket = claude_hook::socket_path();
    let socket_opt = socket.exists().then_some(socket.as_path());
    let plan = match parsed.target {
        runner::RunTarget::Claude => runner::plan_claude_run(&bin, &parsed.args, &scratch, socket_opt, parsed.mode()),
        runner::RunTarget::Codex => runner::plan_codex_run(&bin, &parsed.args, &codex_home(), &scratch, socket_opt, parsed.mode()),
    }
    .unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    match runner::execute(&plan) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// `ward init [--force]`: write a starter `.ward.toml` in the repo root (or cwd).
fn ward_init(args: &[&str]) {
    let force = match args {
        [] => false,
        ["--force"] => true,
        _ => {
            eprintln!("usage: ward init [--force]");
            std::process::exit(2);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|e| {
        eprintln!("ward init: {e}");
        std::process::exit(1);
    });
    let root = checkpoint::repo_root(&cwd).unwrap_or(cwd);
    let path = root.join(".ward.toml");
    if path.exists() && !force {
        eprintln!("ward init: {} already exists (use --force to overwrite)", path.display());
        std::process::exit(1);
    }
    let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    let text = runner::default_repo_policy_toml(name);
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!("ward init: {}: {e}", path.display());
        std::process::exit(1);
    }
    println!("Wrote {}", path.display());
}

/// `ward policy show|test <cmd>|allow <pattern>`.
fn ward_policy(args: &[&str]) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mode_override = std::env::var("WARD_POLICY_MODE").ok();
    match args {
        ["show"] | [] => {
            let (cfg, root) = policy_io::load_effective_policy(&cwd, mode_override.as_deref());
            println!("mode: {:?}", cfg.mode);
            println!("checkpoint: {}", cfg.checkpoint);
            println!("repo_root: {}", root.as_deref().map_or_else(|| "(none)".to_owned(), |p| p.display().to_string()));
            println!("protected_branches: {:?}", cfg.protected_branches);
            println!("allow_commands: {:?}", cfg.allow_commands);
            println!("deny_commands: {:?}", cfg.deny_commands);
            println!("allow_paths: {:?}", cfg.allow_paths);
            println!("deny_paths: {:?}", cfg.deny_paths);
        }
        ["test", rest @ ..] if !rest.is_empty() => {
            let cmd = rest.join(" ");
            let (cfg, root) = policy_io::load_effective_policy(&cwd, mode_override.as_deref());
            let cwd_str = cwd.to_string_lossy();
            let root_str = root.as_deref().and_then(|p| p.to_str());
            let input = serde_json::json!({ "command": cmd });
            let call = policy::ToolCall { tool_name: "Bash", tool_input: &input, cwd: &cwd_str, repo_root: root_str };
            match cfg.evaluate(&call) {
                policy::Verdict::Allow { reason } => println!("ALLOW: {reason}"),
                policy::Verdict::Deny { category, reason } => {
                    println!("DENY ({category:?}): {reason}");
                    std::process::exit(1);
                }
                policy::Verdict::Escalate { level, category, reason, rule_suggestion, should_checkpoint } => {
                    println!("ESCALATE ({level:?} · {category:?}): {reason}");
                    if should_checkpoint {
                        println!("  checkpoint: yes");
                    }
                    if let Some(rule) = rule_suggestion {
                        println!("  allow rule suggestion: ward policy allow '{rule}'");
                    }
                }
            }
        }
        ["allow", rest @ ..] if !rest.is_empty() => {
            let pattern = rest.join(" ");
            match policy_io::save_repo_allow_command(&cwd, &pattern) {
                Ok(path) => println!("Added `{pattern}` to {}", path.display()),
                Err(e) => {
                    eprintln!("ward policy allow: {e}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("usage: ward policy show | test <command> | allow <pattern>");
            std::process::exit(2);
        }
    }
}

/// `ward checkpoint [summary]`: take a manual shadow git checkpoint.
fn ward_checkpoint(args: &[&str]) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let summary = if args.is_empty() { "manual checkpoint".to_owned() } else { args.join(" ") };
    match checkpoint::create(&cwd, "cli", "manual", &summary, feeds::now_ms()) {
        Ok(Some(cp)) => println!("Created checkpoint {} ({})", cp.id, cp.summary),
        Ok(None) => println!("Working tree matches the latest checkpoint; nothing new saved."),
        Err(e) => {
            eprintln!("ward checkpoint: {e}");
            std::process::exit(1);
        }
    }
}

/// `ward checkpoints [--limit N]`: list shadow git checkpoints newest-first.
fn ward_checkpoints(args: &[&str]) {
    let limit = match args {
        [] => 20,
        ["--limit", n] => n.parse::<usize>().unwrap_or_else(|_| {
            eprintln!("usage: ward checkpoints [--limit N]");
            std::process::exit(2);
        }),
        _ => {
            eprintln!("usage: ward checkpoints [--limit N]");
            std::process::exit(2);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    match checkpoint::list(&cwd, limit) {
        Ok(list) if list.is_empty() => println!("No checkpoints in this repo yet."),
        Ok(list) => {
            for cp in list {
                println!("{}  {:<10} {}", cp.id, cp.tool, cp.summary);
            }
        }
        Err(e) => {
            eprintln!("ward checkpoints: {e}");
            std::process::exit(1);
        }
    }
}

/// `ward undo [checkpoint-id]`: restore working tree from a shadow checkpoint.
fn ward_undo(args: &[&str]) {
    let id = match args {
        [] => None,
        [id] => Some(*id),
        _ => {
            eprintln!("usage: ward undo [checkpoint-id]");
            std::process::exit(2);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    match checkpoint::restore(&cwd, id, feeds::now_ms()) {
        Ok(res) => {
            println!("Restored checkpoint {} ({} files changed): {}", res.restored.id, res.files_restored, res.restored.summary);
            if let Some(safety) = res.safety_checkpoint {
                println!("Pre-undo state saved as checkpoint {} (run `ward undo {}` to revert this undo).", safety.id, safety.id);
            }
        }
        Err(e) => {
            eprintln!("ward undo: {e}");
            std::process::exit(1);
        }
    }
}

/// `ward diff [checkpoint-id]`: unified diff between a checkpoint (default latest) and working tree.
fn ward_diff(args: &[&str]) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let id = match args {
        [] => match checkpoint::list(&cwd, 1) {
            Ok(list) if !list.is_empty() => list[0].id.clone(),
            Ok(_) => {
                eprintln!("ward diff: no checkpoints in this repo");
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("ward diff: {e}");
                std::process::exit(1);
            }
        },
        [id] => (*id).to_owned(),
        _ => {
            eprintln!("usage: ward diff [checkpoint-id]");
            std::process::exit(2);
        }
    };
    match checkpoint::diff_against_worktree(&cwd, &id) {
        Ok(diff) => print!("{diff}"),
        Err(e) => {
            eprintln!("ward diff: {e}");
            std::process::exit(1);
        }
    }
}

/// `ward codex-hook install|uninstall [--config DIR]`: adds or removes the rail's hook in
/// `DIR/hooks.json` (default `$CODEX_HOME`, else `~/.codex`).
fn codex_hook_settings(action: &str, rest: &[&str]) {
    let usage = "usage: ward codex-hook install|uninstall [--config DIR]";
    let dir = match rest {
        [] => codex_home(),
        ["--config", dir] => std::path::PathBuf::from(dir),
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    let result = match action {
        "install" => std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(|e| format!("cannot find this binary: {e}"))
            .and_then(|bin| claude_hook::codex_install(&dir, &claude_hook::codex_hook_command(&bin))),
        "uninstall" => claude_hook::codex_uninstall(&dir),
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    match result {
        Ok(changes) => changes.iter().for_each(|c| println!("{c}")),
        Err(e) => {
            eprintln!("ward: {e}");
            std::process::exit(1);
        }
    }
}

/// Codex's config folder: `$CODEX_HOME`, else `~/.codex`.
fn codex_home() -> std::path::PathBuf {
    match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => dir.into(),
        None => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".codex"),
    }
}

/// `ward claude-hook install|uninstall [--config DIR]`: adds or removes the rail's hook in
/// `DIR/settings.json` (default `~/.claude`).
fn claude_hook_settings(action: &str, rest: &[&str]) {
    let usage = "usage: ward claude-hook install|uninstall [--config DIR]";
    let config = match rest {
        [] => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude"),
        ["--config", dir] => std::path::PathBuf::from(dir),
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    let result = match action {
        "install" => std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(|e| format!("cannot find this binary: {e}"))
            .and_then(|bin| claude_hook::install(&config, &claude_hook::hook_command(&bin))),
        "uninstall" => claude_hook::uninstall(&config),
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    match result {
        Ok(changes) => changes.iter().for_each(|c| println!("{c}")),
        Err(e) => {
            eprintln!("ward: {e}");
            std::process::exit(1);
        }
    }
}

/// The rail view in an ordinary window with demo data, for headless renders. It draws through
/// the live overlay's compositor (`gfx::Gfx`), so the effects render as they do live.
fn preview() {
    let spec = AppSpec::<Rail> {
        scenes: &[
            ("open", |r| *r = demo::launch_rail(true)),
            ("closed", |r| *r = demo::launch_rail(false)),
            // The board the view tests use, with Claude Code rows.
            ("tests", |r| *r = demo::rail(true)),
            ("idle-strip", |r| *r = demo::idle_strip()),
            // The closed strip with its oldest ask waiting 30 s, then 7 min (past 5 min: warning).
            ("wait-30s", |r| *r = demo::wait_strip(30)),
            ("wait-7m", |r| *r = demo::wait_strip(7 * 60)),
            ("full-panel", |r| *r = demo::full_panel()),
            // Twelve rows; `--script scripts/proof/scroll-next-out.json --at 1.2` scrolls to the last
            // one, so the next decision is out of view.
            ("twelve", |r| *r = demo::rows(12)),
            // The first click on the destructive command's Allow armed it: it asks to confirm.
            ("confirm", |r| {
                *r = demo::stakes_rail();
                demo::armed(r);
            }),
            // `confirm`, then a feed's reconnect gives rm1 another command under the same
            // request: the arm and what showed were for the old one, so Allow starts over.
            ("confirm-new-command", |r| {
                *r = demo::stakes_rail();
                demo::armed(r);
                if let Some(ask) = r.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "rm1")).and_then(|s| s.asks.last_mut()) {
                    ask.summary = "shell: rm -rf dist && git clean -fdx".into();
                }
            }),
            ("signal-loss", |r| {
                *r = demo::launch_rail(false);
                demo::feed_loss(r, demo::NOW);
            }),
            ("stale", |r| {
                *r = demo::launch_rail(true);
                demo::stale(r);
            }),
            ("rex", |r| {
                *r = demo::rail(true);
                demo::rex(r);
            }),
            ("empty", |r| {
                *r = demo::launch_rail(true);
                r.board = demo::launch_health();
            }),
            // A new user's empty panel: how to connect a tool, and the demo ask.
            ("first-run", |r| *r = demo::first_run()),
            // The demo ask (`ward try`); `--script` arms it to show the fire.
            ("demo", |r| {
                *r = demo::first_run();
                r.show_demo(demo::NOW);
            }),
            // The demo after Deny with a reason: what a real agent would do.
            ("demo-denied", |r| {
                *r = demo::first_run();
                demo::demo_denied(r);
            }),
            // Why an empty rail is empty: each feed that cannot work, with its fix.
            ("no-opencode", |r| *r = demo::broken(true, Tool::OpenCode, Health::Down { since: demo::NOW, reason: problem::opencode_no_service() })),
            ("no-opencode-closed", |r| *r = demo::broken(false, Tool::OpenCode, Health::Down { since: demo::NOW - 5_000, reason: problem::opencode_no_service() })),
            ("opencode-refused", |r| {
                let reason = problem::opencode_unreachable("http://127.0.0.1:4096", problem::Unreachable::Refused);
                *r = demo::broken(true, Tool::OpenCode, Health::Down { since: demo::NOW, reason });
            }),
            ("opencode-401", |r| {
                let reason = problem::opencode_unreachable("http://127.0.0.1:4096", problem::Unreachable::Unauthorized);
                *r = demo::broken(true, Tool::OpenCode, Health::Down { since: demo::NOW, reason });
            }),
            ("no-claude", |r| *r = demo::broken(true, Tool::Claude, Health::Down { since: demo::NOW, reason: problem::claude_missing() })),
            ("no-rex", |r| *r = demo::broken(true, Tool::Rex, Health::Off { reason: problem::rex_missing() })),
            // The S-pack's header states: no feed listed, one, three, three with one offline,
            // and two feeds still connecting.
            ("feeds-none", |r| {
                *r = demo::first_run();
                for tool in Tool::ALL {
                    r.board.set_health(tool, Health::Off { reason: "turned off with --feeds".into() });
                }
            }),
            ("feeds-one", |r| {
                *r = demo::launch_rail(true);
                r.board.set_health(Tool::Claude, Health::Off { reason: "turned off with --feeds".into() });
            }),
            ("feeds-three", |r| *r = demo::feeds_three()),
            ("feeds-three-offline", |r| {
                *r = demo::feeds_three();
                demo::stale(r);
            }),
            ("connecting", |r| {
                *r = demo::first_run();
                r.board.set_health(Tool::OpenCode, Health::Unknown);
                r.board.set_health(Tool::Claude, Health::Unknown);
            }),
            // OpenCode refused the token and it is the only feed: its problem card alone.
            ("opencode-only-401", |r| {
                let reason = problem::opencode_unreachable("http://127.0.0.1:4096", problem::Unreachable::Unauthorized);
                *r = demo::broken(true, Tool::OpenCode, Health::Down { since: demo::NOW, reason });
                r.board.set_health(Tool::Claude, Health::Off { reason: "turned off with --feeds".into() });
            }),
            // A send that failed, on the row and on the card.
            ("not-sent", |r| {
                *r = demo::launch_rail(true);
                demo::not_sent(r, "oc1-a");
            }),
            ("answer-not-sent", |r| {
                *r = demo::stakes_rail();
                r.open = false;
                r.answer_oldest();
                demo::not_sent(r, "oc1-a");
            }),
            // Finished and failed runs with their diff stat and Undo, over a routine ask's Allow
            // repo.
            ("finished-diff", |r| *r = demo::finished_diff_rail()),
            // The red zone: the destructive command armed, the only Allow that takes two presses.
            ("red-zone", |r| *r = demo::red_zone_rail()),
            // The destructive row armed: Deny beside the armed Allow, in each theme.
            ("armed-rm", |r| {
                *r = demo::stakes_rail();
                r.arm("rm1-a", ward_core::Answer::Allow, f64::MAX);
            }),
            // Real data from this Mac's OpenCode service and Claude Code, read once.
            ("live", |r| {
                *r = demo::rail(true);
                r.board = feeds::snapshot();
                r.now = feeds::now_ms();
            }),
            // The same real data with Claude Code off, as `--feeds opencode,rex` runs the rail.
            ("real", |r| {
                *r = demo::rail(true);
                r.board = feeds::snapshot();
                r.now = feeds::now_ms();
                for key in r.board.keys(Tool::Claude) {
                    r.board.forget(key);
                }
                r.board.set_health(Tool::Claude, Health::Off { reason: "turned off with --feeds".into() });
            }),
            ("live-left", |r| {
                *r = demo::rail(true);
                r.board = feeds::snapshot();
                r.now = feeds::now_ms();
                r.left = true;
            }),
            // The shot list of proof/RECORDING.md on the Rune clock, for a preview video.
            ("clip", |r| *r = demo::clip_rail()),
            // Control from the rail: a question with Left and Right, one with more options than
            // fit and one that takes typed text.
            ("question", |r| {
                *r = demo::control_rail();
                demo::questions(r);
            }),
            // A message typed under the working session, before Enter.
            ("prompt-draft", |r| {
                *r = demo::control_rail();
                demo::draft(r, ui::DraftTarget::Prompt { to: PromptTo::OpenCode { session: "oc3".into() } }, "Run the tests again, then stop");
            }),
            // A deny reason typed under the permission, before Enter.
            ("reason-draft", |r| {
                *r = demo::control_rail();
                let to = Reply::opencode_permission("oc1", "oc1-a", vec![]);
                demo::draft(r, ui::DraftTarget::Reason { to }, "Use cargo clean instead");
            }),
            // The control board, closed, for the scripted videos.
            ("control", |r| {
                *r = demo::control_rail();
                r.open = false;
            }),
            // The control board under Reduce Motion: an answered glyph goes with no dots.
            ("control-reduced", |r| {
                *r = demo::control_rail();
                r.open = false;
                r.reduce_motion = true;
            }),
            // A routine permission over a destructive one, for the stakes video: arming the
            // destructive one burns, Deny quenches it, a routine send ripples.
            ("stakes", |r| {
                *r = demo::stakes_rail();
                r.open = false;
            }),
            ("stakes-open", |r| *r = demo::stakes_rail()),
            // The answer card on the oldest ask the rail can answer, as ⌥⇧↩ opens it: oc1's
            // `cargo test`; then rm1 alone, the destructive one; a file edit with its diff; a
            // question; and the card with nothing to answer. Keys in `--script` drive it.
            ("answer", |r| {
                *r = demo::stakes_rail();
                r.open = false;
                r.answer_oldest();
            }),
            // The card after oc1's Allow went through: it stepped to rm1, the next oldest ask.
            ("answer-next", |r| {
                *r = demo::stakes_rail();
                r.open = false;
                r.answer_oldest();
                // oc1's short command shows whole in the card's view, as its first layout reports.
                let request = Some("oc1-a".to_owned());
                let body = r.card().and_then(|c| c.seen).map_or(0, |s| s.body());
                let showed = ui::CardPress::Showed { top: 0, bottom: 1, height: 1, body };
                r.press_card(ui::CardAction { request: request.clone(), press: showed }, 0.0);
                r.count_seen(1.0);
                for clock in [1.0, 1.1] {
                    r.press_card(ui::CardAction { request: request.clone(), press: ui::CardPress::Allow }, clock);
                }
                if let Some(s) = r.board.get_mut(&ward_core::Key::new(Tool::OpenCode, "oc1")) {
                    s.asks.clear();
                }
            }),
            ("answer-rm", |r| {
                *r = demo::stakes_rail();
                r.open = false;
                r.board.remove(&ward_core::Key::new(Tool::OpenCode, "oc1"));
                r.answer_oldest();
            }),
            ("answer-edit", |r| {
                *r = demo::edits_rail();
                r.open = false;
                r.unfolded.clear();
                r.board.remove(&ward_core::Key::new(Tool::Claude, "ce-none"));
                r.answer_oldest();
            }),
            // A Codex patch whose wrapped lines run past the card's view: Allow reviews first.
            ("answer-wrapped", |r| {
                *r = demo::wrapped_patch_rail();
                r.answer_oldest();
            }),
            // The same patch, and a 41-line command, on their rows: unfolded, each is taller than
            // the panel's view, so Allow says Review until all of it has shown there.
            ("row-wrapped", |r| {
                *r = demo::wrapped_patch_rail();
                r.open = true;
            }),
            ("row-command", |r| {
                *r = demo::long_command_rail();
                r.open = true;
            }),
            ("answer-question", |r| {
                *r = demo::control_rail();
                r.open = false;
                r.board.remove(&ward_core::Key::new(Tool::OpenCode, "oc1"));
                r.answer_oldest();
            }),
            ("answer-none", |r| {
                *r = demo::launch_rail(false);
                r.board = demo::launch_health();
                r.answer_oldest();
            }),
            // Why each agent asks: its last words at rest, the whole turn and a diff unfolded.
            ("context", |r| *r = demo::context_rail()),
            // The README's review flow: the Claude Code edit alone, so its unfolded diff and its
            // buttons fit above the footer.
            ("review", |r| {
                *r = demo::context_rail();
                for id in ["oc1", "rm1", "long1", "oc5"] {
                    r.board.remove(&ward_core::Key::new(Tool::OpenCode, id));
                }
            }),
            // File edits the rail can and cannot show, an ask with no buttons, a failed jump.
            ("edits", |r| *r = demo::edits_rail()),
            // Writes over files on disk: one shows the lines it deletes, one opens the session.
            ("overwrite", |r| *r = demo::overwrite_rail()),
            // A file edit with a changed line past the rows its diff shows: Open session, not Allow.
            ("long-edit", |r| *r = demo::long_edit_rail()),
            // Worst-case data, every ask unfolded (`break-ui`).
            ("worst", |r| *r = demo::worst_rail()),
            // Claude Code asks through the rail's hook: Allow once and Deny with no Always, a
            // destructive command, a one-question choice, and a busy session that refused a prompt.
            ("claude", |r| *r = demo::claude_rail()),
            // Codex CLI asks from its hook, and the patch unfolded to its diff.
            ("codex", |r| *r = demo::codex_rail()),
            ("codex-review", |r| {
                *r = demo::codex_rail();
                for (tool, id) in [(Tool::Claude, "cc-a"), (Tool::Codex, "cx-a"), (Tool::Codex, "cx-b")] {
                    r.board.remove(&ward_core::Key::new(tool, id));
                }
                r.toggle_context("cx-3");
            }),
            // The README hero: asks from Claude Code, Codex, OpenCode and T3 Code at once.
            ("hero", |r| *r = demo::hero_rail(true)),
            ("hero-closed", |r| *r = demo::hero_rail(false)),
            // The default layout: the hero board in the HUD under the menu bar, and the closed
            // HUD, which draws nothing.
            ("hud", |r| *r = demo::hud_rail(true)),
            ("hud-closed", |r| *r = demo::hud_rail(false)),
            // T3 Code threads: a command to approve, a one-question choice, a file change with no
            // buttons, a working thread and a finished one.
            ("t3", |r| *r = demo::t3_rail()),
            // A deny reason typed under the T3 Code command.
            ("t3-reason", |r| {
                *r = demo::t3_rail();
                let to = r.board.get(&ward_core::Key::new(Tool::T3, "t3-a")).and_then(|s| s.top_ask()).and_then(|a| a.reply.clone()).expect("the command's reply");
                demo::draft(r, ui::DraftTarget::Reason { to }, "Delete only target/debug instead");
            }),
            // The message box under the working T3 Code thread, empty: it says a busy thread
            // gets the message as its next turn.
            ("t3-prompt", |r| {
                *r = demo::t3_rail();
                demo::draft(r, ui::DraftTarget::Prompt { to: PromptTo::T3 { thread: "t3-d".into() } }, "");
            }),
            // A deny reason typed under the Claude Code permission.
            ("claude-reason", |r| {
                *r = demo::claude_rail();
                let to = r.board.get(&ward_core::Key::new(Tool::Claude, "cc-a")).and_then(|s| s.top_ask()).and_then(|a| a.reply.clone()).expect("the hook's ask");
                demo::draft(r, ui::DraftTarget::Reason { to }, "Run only the claude_hook tests");
            }),
            // OpenCode offers "always" on the routine permissions, not on the destructive one.
            ("always", |r| *r = demo::always_rail()),
            // Rows come and go above rm1 while the pointer rests on its Deny
            // (`--script proof/scripts/shift.json`).
            ("shift", |r| *r = demo::shift_rail()),
            ("stakes-reduced", |r| {
                *r = demo::stakes_rail();
                r.open = false;
                r.reduce_motion = true;
            }),
            ("reduced", |r| {
                *r = demo::launch_rail(true);
                r.reduce_motion = true;
            }),
            // Close-ups of the full demo take (proof/video-full).
            ("take-panel", |r| *r = demo::take_rail("panel")),
            ("take-edit", |r| *r = demo::take_rail("edit")),
            ("take-fire", |r| *r = demo::take_rail("fire")),
            ("take-card", |r| *r = demo::take_rail("card")),
            ("reduced-closed", |r| {
                *r = demo::launch_rail(false);
                r.reduce_motion = true;
            }),
        ],
        fonts: FONTS,
        families: FAMILIES,
        poll: Some(demo::preview_poll),
        ..AppSpec::new("ward preview", ui::SIZE, || demo::launch_rail(true), ui::view)
    };
    rune::run_with(spec, gfx::Gfx::default());
}

/// The app's own state: it owns no window, only the overlay and the tray.
struct Main {
    rail: Option<OverlayHandle<Rail>>,
}

fn nothing(_: &Main, _: &mut Cx<Main>) -> El {
    el()
}

/// The feeds that `--feeds opencode,claude,rex,t3` names, in that order. All of them without it.
fn feeds_arg(args: &[String]) -> Result<Vec<Tool>, String> {
    let Some(i) = args.iter().position(|a| a == "--feeds") else { return Ok(Tool::ALL.to_vec()) };
    let list = args.get(i + 1).filter(|v| !v.is_empty()).ok_or("--feeds needs a list: opencode,claude,rex,t3")?;
    let mut tools = Vec::new();
    for name in list.split(',') {
        let tool = match name.trim() {
            "opencode" => Tool::OpenCode,
            "claude" => Tool::Claude,
            "rex" => Tool::Rex,
            "t3" => Tool::T3,
            other => return Err(format!("--feeds: unknown feed `{other}`; use opencode, claude, rex or t3")),
        };
        tools.push(tool);
    }
    Ok(Tool::ALL.into_iter().filter(|t| tools.contains(t)).collect())
}

fn live(start: Instant) {
    let args: Vec<String> = std::env::args().collect();
    let tools = feeds_arg(&args).unwrap_or_else(|e| {
        eprintln!("ward: {e}");
        std::process::exit(2);
    });
    let spec = AppSpec {
        // Overlays take the app's fonts.
        fonts: FONTS,
        families: FAMILIES,
        ..AppSpec::new("ward", (1.0, 1.0), || Main { rail: None }, nothing)
    };
    let mut app = App::new(spec)
        .windowless()
        .accessory()
        .keep_running()
        .global_shortcut(SPACE_SHORTCUT, |m, _| {
            if let Some(rail) = &m.rail {
                rail.update(|r, tx| {
                    r.space_shortcut();
                    tx.unclipped_flights();
                });
            }
        })
        .global_shortcut(ANSWER_SHORTCUT, |m, _| {
            if let Some(rail) = &m.rail {
                rail.update(|r, _| r.answer_oldest());
            }
        });

    if let Some(home) = std::env::var_os("HOME") {
        settings::adopt_old_folder(&std::path::PathBuf::from(home).join("Library/Application Support"));
    }
    // The menu's choice, unless `--edge` names one for this run.
    let settings_path = settings::path();
    let chosen = settings::for_run(&args, settings_path.as_deref().map(Settings::load).unwrap_or_default());
    let place = Place::of(&chosen);
    if chosen.alert {
        alert::prepare();
    }
    let spec = OverlaySpec::new("ward", ui::SIZE, ui::view).options(rail_options(place)).srgb_blend(true).poll(ui::poll).compositor(gfx::Gfx::default());
    let mut state = Rail::new(jump::open);
    state.left = place.left;
    state.layout = place.layout;
    state.alert = chosen.alert;
    state.waits = load_waits();
    let rail = app.overlay(spec, state);
    // A click on a row that cannot open its session says why on that row for a moment.
    let jump_rail = rail.clone();
    jump::on_failure(move |jump, why| {
        let jump = jump.clone();
        jump_rail.update(move |r, tx| {
            let until = r.jump_failed(&jump, why, tx.clock());
            tx.wake_at(until);
        });
    });
    let handle = rail.clone();
    app.handle().update(move |m, _| m.rail = Some(handle));
    // A click on a finished-run alert opens that session, as a click on its row does.
    let click_rail = rail.clone();
    rune_notify::on_click(move |click| {
        if let Some(key) = alert::clicked(|k| click.get(k)) {
            click_rail.update(move |r, _| r.open_session(&key));
        }
    });

    // The composer: the one window that takes the keyboard, made after the rail and a level
    // above it. It shows only while a text box is open; hiding it gives the keys back.
    let done_rail = rail.clone();
    let done: ui::Done = Arc::new(move |target: &ui::DraftTarget, out: Option<Outgoing>| {
        let target = target.clone();
        done_rail.update(move |r, tx| r.finish(&target, out, tx.clock()));
    });
    // The answer card's presses go to the rail, through the calls a click makes.
    let press_rail = rail.clone();
    let presser: ui::CardPresser = Arc::new(move |action: ui::CardAction| {
        press_rail.update(move |r, tx| {
            if let Some(until) = r.press_card(action, tx.clock()) {
                tx.wake_at(until);
            }
        });
    });
    let mut composing = ui::Composer::new(done);
    composing.press = presser;
    composing.left = place.left;
    composing.layout = place.layout;
    let spec = OverlaySpec::new("ward-composer", ui::SIZE, ui::composer_view).options(composer_options(place)).srgb_blend(true);
    let composer = app.overlay(spec, composing);
    let edge_composer = composer.clone();
    // The answer card shows in the composer, which takes the keyboard while it shows; hiding it
    // gives the keys back to the app that had them.
    let card_composer = composer.clone();
    let card_shown = std::sync::atomic::AtomicBool::new(false);
    let card_link: ui::CardLink = Arc::new(move |card: Option<ui::Card>| {
        use std::sync::atomic::Ordering::SeqCst;
        let shown = card.is_some();
        card_composer.update(move |c, tx| c.set_card(card, tx));
        if shown && !card_shown.swap(true, SeqCst) {
            card_composer.show();
            card_composer.request_keys();
        } else if !shown && card_shown.swap(false, SeqCst) {
            card_composer.hide();
        }
    });
    let link: ui::ComposerLink = Arc::new(move |open: Option<ui::Open>| {
        let shown = open.is_some();
        composer.update(move |c, _| c.set(open));
        if shown {
            composer.show();
            composer.request_keys();
        } else {
            composer.hide();
        }
    });

    // What the rail sends goes out on its own thread; the result comes back to its row.
    let send_rail = rail.clone();
    let replier: ui::Replier = Arc::new(move |out: &Outgoing| {
        let (out, rail) = (out.clone(), send_rail.clone());
        std::thread::spawn(move || {
            let result = feeds::send(&out).map_err(|e| e.to_string());
            rail.update(move |r, tx| {
                if let Some(due) = r.sent(&out, result, tx.clock()) {
                    tx.wake_at(due);
                }
            });
        });
    });
    // Why an ask was made: read once per ask on its own thread, then shown on its row.
    let context_rail = rail.clone();
    let loader: ui::ContextLoader = Arc::new(move |s: &ward_core::Session, ask: &str| {
        let (s, ask, rail) = (s.clone(), ask.to_owned(), context_rail.clone());
        std::thread::spawn(move || {
            let context = context_feed::load(&s);
            rail.update(move |r, _| r.context_loaded(&ask, context));
        });
    });
    // Allow-for-repo: appends the command rule into `<repo>/.ward.toml` off the UI thread.
    let allow_rail = rail.clone();
    let repo_allower: ui::RepoAllower = Arc::new(move |key: &Key, command: &str| {
        let (key, command, rail) = (key.clone(), command.to_owned(), allow_rail.clone());
        rail.update(move |r, _| {
            let Some(cwd) = r.board.get(&key).map(|s| s.dir.clone()).filter(|d| !d.is_empty()) else { return };
            std::thread::spawn(move || {
                if let Err(e) = policy_io::save_repo_allow_command(std::path::Path::new(&cwd), &command) {
                    eprintln!("ward: could not save repo allow rule: {e}");
                }
            });
        });
    });
    // Undo: restores the latest shadow git checkpoint for that session's repo off the UI thread,
    // then refreshes its diff-stat badge.
    let undo_rail = rail.clone();
    let undoer: ui::Undoer = Arc::new(move |key: &Key, _stat: &str| {
        let (key, rail) = (key.clone(), undo_rail.clone());
        let refresh_rail = rail.clone();
        rail.update(move |r, _| {
            let Some(cwd) = r.board.get(&key).map(|s| s.dir.clone()).filter(|d| !d.is_empty()) else { return };
            let key = key.clone();
            std::thread::spawn(move || {
                let path = std::path::Path::new(&cwd);
                match checkpoint::restore(path, None, feeds::now_ms()) {
                    Ok(_) => {
                        let stat = checkpoint::diff_stats(path).ok().map(|d| d.compact()).filter(|s| s != "clean");
                        refresh_rail.update(move |r, _| match stat {
                            Some(s) => {
                                r.diff_stats.insert(key, s);
                            }
                            None => {
                                r.diff_stats.remove(&key);
                            }
                        });
                    }
                    Err(e) => eprintln!("ward: undo failed: {e}"),
                }
            });
        });
    });
    rail.update(move |r, _| {
        r.replier = replier;
        r.composer = Some(link);
        r.card_link = Some(card_link);
        r.context_loader = loader;
        r.repo_allower = repo_allower;
        r.undoer = undoer;
    });
    rail.show();
    if std::env::var_os("WARD_TIMING").is_some_and(|v| v == "1") {
        report_first_frame(&rail, start);
    }

    let tray_slot: Arc<Mutex<Option<Tray>>> = Arc::new(Mutex::new(None));
    // The menu bar shows how many sessions need you, next to the icon, whatever the layout.
    let count_tray = tray_slot.clone();
    let counted = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    let sink_rail = rail.clone();
    let sink: feeds::Sink = Arc::new(move |change| {
        let (count_tray, counted, diff_handle) = (count_tray.clone(), counted.clone(), sink_rail.clone());
        sink_rail.update(move |r, _| {
            let now = feeds::now_ms();
            r.now = now;
            change(&mut r.board, now);
            let count = r.board.attention();
            if counted.swap(count, std::sync::atomic::Ordering::SeqCst) != count
                && let Ok(guard) = count_tray.lock()
                && let Some(tray) = guard.as_ref()
            {
                tray.set_title(tray_title(count));
            }
            let asks = r.take_alerts();
            if !asks.is_empty() {
                alert::ring(&asks);
            }
            // The agent's last words and git diff stats come from disk, read off the UI thread.
            for s in r.take_finished() {
                let diff_rail = diff_handle.clone();
                std::thread::spawn(move || {
                    if !s.dir.is_empty()
                        && let Ok(stats) = checkpoint::diff_stats(std::path::Path::new(&s.dir))
                        && stats.compact() != "clean"
                    {
                        let key = s.key.clone();
                        let compact = stats.compact();
                        diff_rail.update(move |r, _| {
                            r.diff_stats.insert(key, compact);
                        });
                    }
                    let said = context_feed::load(&s).and_then(|c| c.said).or_else(|| s.summary.clone());
                    alert::finished(&s, said.as_deref());
                });
            }
            let answered = r.board.take_answered();
            if !answered.is_empty() {
                let day = ui::local_day(now);
                for wait in answered {
                    r.waits.record(day, wait);
                }
                save_waits(&r.waits);
            }
        });
    });
    let trace_rail = rail.clone();
    let sink = feeds::traced(sink, Arc::new(move |f| trace_rail.after_presented(move |r, outcome, _| f(&r.board, r.now, r.open, outcome))));
    for tool in Tool::ALL.into_iter().filter(|t| !tools.contains(t)) {
        rail.update(move |r, _| r.board.set_health(tool, Health::Off { reason: "turned off with --feeds".into() }));
    }
    let rex_optional = !args.iter().any(|a| a == "--feeds");
    let demo_rail = rail.clone();
    let demo: claude_hook::Demo = Arc::new(move || demo_rail.update(|r, _| r.show_demo(feeds::now_ms())));
    if tools.contains(&Tool::Claude)
        && let Err(e) = claude_hook::serve(sink.clone(), demo)
    {
        // Claude Code rows still show; their asks are answered in the terminal.
        eprintln!("ward: Claude Code hook server not started: {e}");
    }
    feeds::start(sink, &tools, rex_optional);

    // Ages tick once a second while the panel is open. Closed, a tick redraws only when the
    // strip's oldest-wait age changes (`Rail::tick`), so a strip at rest draws no frames.
    let clock = rail.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        clock.update_if(|r, _| r.tick(feeds::now_ms()));
    });

    let tray_rail = rail.clone();
    let tray_app = app.handle();
    let menu_tray = tray_slot.clone();
    // What the menu chose; each change saves every choice.
    let chosen = Mutex::new(chosen);
    let spec = TraySpec::new("dev.ward", "ward", tray_icon()).tooltip(TRAY_TOOLTIP).menu(tray_menu(&chosen.lock().expect("not poisoned")));
    let tray = Tray::new(spec, move |event| match tray_action(&event) {
        Some(TrayAction::TogglePanel) => tray_rail.update(|r, tx| {
            r.toggle();
            tx.unclipped_flights();
        }),
        Some(TrayAction::Next) => tray_rail.update(|r, _| r.jump_next()),
        Some(TrayAction::Answer) => tray_rail.update(|r, _| r.answer_oldest()),
        Some(TrayAction::Demo) => tray_rail.update(|r, tx| {
            r.show_demo(feeds::now_ms());
            tx.unclipped_flights();
        }),
        Some(TrayAction::Quit) => {
            ward_app::t3_feed::revoke();
            tray_app.quit()
        }
        Some(TrayAction::Place { layout, edge }) => {
            // Moves the rail and the composer live, and keeps the choice for the next launch.
            if let Ok(mut chosen) = chosen.lock() {
                chosen.layout = layout;
                chosen.edge = edge.unwrap_or(chosen.edge);
                let place = Place::of(&chosen);
                tray_rail.set_placement(rail_options(place).placement);
                edge_composer.set_placement(composer_options(place).placement);
                edge_composer.update(move |c, _| {
                    c.left = place.left;
                    c.layout = place.layout;
                });
                tray_rail.update(move |r, _| {
                    r.close_draft();
                    r.close_card();
                    r.open = false;
                    r.left = place.left;
                    r.layout = place.layout;
                });
                keep(&chosen, settings_path.as_deref(), &menu_tray);
            }
        }
        Some(TrayAction::ToggleAlert) => {
            if let Ok(mut chosen) = chosen.lock() {
                chosen.alert = !chosen.alert;
                let on = chosen.alert;
                tray_rail.update(move |r, _| r.alert = on);
                keep(&chosen, settings_path.as_deref(), &menu_tray);
            }
        }
        None => {}
    });
    match tray {
        Ok(tray) => *tray_slot.lock().expect("not poisoned") = Some(tray),
        Err(e) => eprintln!("ward: tray unavailable: {e}"),
    }

    app.run();
    tray_slot.lock().expect("not poisoned").take();
}

/// Saves the menu's choices to `path` and checks them in the menu.
fn keep(chosen: &Settings, path: Option<&std::path::Path>, tray: &Mutex<Option<Tray>>) {
    if let Some(path) = path
        && let Err(e) = chosen.save(path)
    {
        eprintln!("ward: cannot save {}: {e}", path.display());
    }
    if let Ok(guard) = tray.lock()
        && let Some(tray) = guard.as_ref()
    {
        tray.set_menu(tray_menu(chosen));
    }
}

/// Rune opens the menu on a right-click or Control-click and reports a left click as
/// `Activate`; it has no call that opens the menu from code, so a left click opens the panel.
const TRAY_TOOLTIP: &str = "ward: click to open the rail. Right-click for the menu.";

/// What the menu bar shows beside the icon: how many sessions need you, or nothing.
fn tray_title(attention: usize) -> String {
    if attention == 0 { String::new() } else { attention.to_string() }
}

#[derive(Debug, PartialEq, Eq)]
enum TrayAction {
    TogglePanel,
    Next,
    Answer,
    Quit,
    /// A layout from the menu, and the edge when it names one.
    Place { layout: LayoutMode, edge: Option<Edge> },
    ToggleAlert,
    Demo,
}

fn tray_action(event: &TrayEvent) -> Option<TrayAction> {
    match event {
        TrayEvent::Activate { .. } => Some(TrayAction::TogglePanel),
        TrayEvent::Menu(id) => match id.as_str() {
            "panel" => Some(TrayAction::TogglePanel),
            "next" => Some(TrayAction::Next),
            "answer" => Some(TrayAction::Answer),
            "quit" => Some(TrayAction::Quit),
            "layout-hud" => Some(TrayAction::Place { layout: LayoutMode::Hud, edge: None }),
            "edge-left" => Some(TrayAction::Place { layout: LayoutMode::EdgeRail, edge: Some(Edge::Left) }),
            "edge-right" => Some(TrayAction::Place { layout: LayoutMode::EdgeRail, edge: Some(Edge::Right) }),
            "alert" => Some(TrayAction::ToggleAlert),
            "demo" => Some(TrayAction::Demo),
            _ => None,
        },
        _ => None,
    }
}

/// In the HUD, shows or hides the panel; on the edge, opens the next decision: Option-Shift-Space.
const SPACE_SHORTCUT: &str = "alt+shift+space";
/// Opens the answer card from any app: Option-Shift-Return.
const ANSWER_SHORTCUT: &str = "alt+shift+enter";

/// The menu bar menu, with the layout checked, and the alert when it is on. Option-Shift-Space
/// shows the HUD, or opens the next decision on the edge, so the menu puts it beside that item.
fn tray_menu(chosen: &Settings) -> Vec<TrayItem> {
    use ui::say::{ANSWER_KEYS, NEXT_KEYS, OPEN_NEXT};
    let place = Place::of(chosen);
    let hud = place.layout == LayoutMode::Hud;
    let mut menu = vec![TrayItem::action("answer", format!("Answer oldest request  {ANSWER_KEYS}"))];
    if hud {
        menu.push(TrayItem::action("panel", format!("Show panel  {NEXT_KEYS}")));
        menu.push(TrayItem::action("next", OPEN_NEXT));
    } else {
        menu.push(TrayItem::action("next", format!("{OPEN_NEXT}  {NEXT_KEYS}")));
    }
    menu.extend([
        TrayItem::check("alert", "Alert on new ask or finished run", chosen.alert),
        TrayItem::action("demo", ui::say::DEMO),
        TrayItem::Separator,
        TrayItem::check("layout-hud", "Floating HUD (menu bar + hotkey)", hud),
        TrayItem::check("edge-right", "Screen-edge rail: right", !hud && !place.left),
        TrayItem::check("edge-left", "Screen-edge rail: left", !hud && place.left),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit ward"),
    ]);
    menu
}

/// Where the rail's windows go: the HUD under the menu bar, or the strip on the left or right
/// edge. The HUD hangs on the right, under the menu bar's status icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    layout: LayoutMode,
    left: bool,
}

impl Place {
    fn of(chosen: &Settings) -> Place {
        Place { layout: chosen.layout, left: chosen.layout == LayoutMode::EdgeRail && chosen.edge == Edge::Left }
    }
}

/// How far below the top of the screen the HUD's window starts: clear of the menu bar, notch
/// included.
const HUD_INSET: f32 = 38.0;

/// Today's wait log: `~/Library/Application Support/ward/waits.json`. Only the live rail
/// reads and writes it; headless scenes never do.
fn waits_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::PathBuf::from(home).join("Library/Application Support/ward/waits.json"))
}

/// The saved log, or an empty one when the file is missing or broken.
fn load_waits() -> WaitLog {
    waits_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| WaitLog::from_json(&t)).unwrap_or_default()
}

fn save_waits(log: &WaitLog) {
    let Some(path) = waits_path() else { return };
    let saved = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, log.to_json()));
    if let Err(e) = saved {
        eprintln!("ward: cannot save {}: {e}", path.display());
    }
}

/// The rail: on the screen edge, or at the top right under the menu bar for the HUD, clicks
/// only on its own shapes, and never the keyboard, so a click on Allow leaves the keys with the
/// editor the user types in. A closed HUD draws no shapes, so every click passes through.
fn rail_options(place: Place) -> OverlayOptions {
    let (edge, align, inset) = match place {
        Place { layout: LayoutMode::Hud, .. } => (ScreenEdge::Right, Align::Start, HUD_INSET),
        Place { left: true, .. } => (ScreenEdge::Left, Align::Center, 0.0),
        Place { left: false, .. } => (ScreenEdge::Right, Align::Center, 0.0),
    };
    OverlayOptions {
        display: DisplayTarget::Primary,
        // The window touches the screen edge; `ui::EDGE_GAP` keeps the rail off it.
        placement: Some(OverlayPlacement::Edge { edge, margin: 0.0, align, inset }),
        input: OverlayInput::Regions,
        keys: KeyPolicy::None,
        prewarm: true,
        ..Default::default()
    }
}

/// The composer: the rail's size and place, so the slot rects the rail reports are its own
/// coordinates, a level above it, and the keyboard on demand without activating the app.
fn composer_options(place: Place) -> OverlayOptions {
    OverlayOptions { keys: KeyPolicy::OnDemand, level: OverlayLevel::AboveStatus, ..rail_options(place) }
}

/// `WARD_TIMING=1`: one stderr line when the overlay's first frame reaches the screen.
/// `main_ms` runs from the start of `main()`; `epoch_ms` is the wall clock at that frame, so a
/// launcher that notes the time before it starts the process gets the whole cold start.
/// `clock=scanout` is the display's own timestamp; `clock=callback` is when Rune reported it.
fn report_first_frame(rail: &OverlayHandle<Rail>, start: Instant) {
    rail.after_presented(move |_, outcome, _| {
        let (at, clock) = match outcome {
            PresentedOutcome::Presented(Some(at)) => (at, "scanout"),
            PresentedOutcome::Presented(None) => (Instant::now(), "callback"),
            PresentedOutcome::Discarded => {
                eprintln!("ward timing: first_frame=discarded");
                return;
            }
        };
        let since_main = at.saturating_duration_since(start);
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().saturating_sub(Instant::now().saturating_duration_since(at));
        eprintln!(
            "ward timing: first_frame main_ms={:.1} epoch_ms={} clock={clock}",
            since_main.as_secs_f64() * 1000.0,
            epoch.as_millis()
        );
    });
}

/// A small template ring with a dot, drawn in code.
fn tray_icon() -> TrayIcon {
    const SIZE: u32 = 36;
    let c = (SIZE as f32 - 1.0) / 2.0;
    let mut px = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let ring = (1.6 - (d - 13.0).abs()).clamp(0.0, 1.0);
            let dot = (5.0 - d).clamp(0.0, 1.0);
            let a = (ring.max(dot) * 255.0) as u8;
            let i = ((y * SIZE + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&[0, 0, 0, a]);
        }
    }
    TrayIcon::rgba(SIZE, SIZE, px).template(true)
}

#[cfg(test)]
mod tests {
    use super::{composer_options, feeds_arg, rail_options};
    use ward_core::Tool;
    use rune::{KeyPolicy, OverlayInput, OverlayLevel};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn every_feed_runs_without_the_flag() {
        assert_eq!(feeds_arg(&args(&["ward", "--edge", "left"])), Ok(Tool::ALL.to_vec()));
    }

    #[test]
    fn the_flag_keeps_only_the_named_feeds() {
        assert_eq!(feeds_arg(&args(&["ward", "--feeds", "opencode,rex"])), Ok(vec![Tool::OpenCode, Tool::Rex]));
        assert_eq!(feeds_arg(&args(&["ward", "--feeds", "claude"])), Ok(vec![Tool::Claude]));
        assert_eq!(feeds_arg(&args(&["ward", "--feeds", "t3,claude"])), Ok(vec![Tool::Claude, Tool::T3]));
    }

    #[test]
    fn an_unknown_or_missing_feed_name_is_an_error() {
        assert!(feeds_arg(&args(&["ward", "--feeds", "opencode,codex"])).unwrap_err().contains("codex"));
        assert!(feeds_arg(&args(&["ward", "--feeds"])).is_err());
        assert!(feeds_arg(&args(&["ward", "--feeds", ""])).is_err());
    }

    /// The ids the menu checks for `chosen`.
    fn checked(chosen: &ward_app::settings::Settings) -> Vec<String> {
        super::tray_menu(chosen)
            .into_iter()
            .filter_map(|item| match item {
                rune::TrayItem::Check { id, checked: true, .. } => Some(id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_menu_checks_exactly_the_layout_and_alerts_when_on() {
        use ward_app::settings::{Edge, LayoutMode, Settings};
        for alert in [false, true] {
            for edge in [Edge::Left, Edge::Right] {
                let mut want = if alert { vec!["alert"] } else { vec![] };
                want.push("layout-hud");
                assert_eq!(checked(&Settings { layout: LayoutMode::Hud, edge, alert }), want, "the HUD hides the saved edge");
                want.pop();
                want.push(if edge == Edge::Left { "edge-left" } else { "edge-right" });
                assert_eq!(checked(&Settings { layout: LayoutMode::EdgeRail, edge, alert }), want);
            }
        }
        assert_eq!(checked(&Settings::default()), ["alert", "layout-hud"], "a new user: alerts on, the HUD");
        let labels: Vec<String> = super::tray_menu(&Settings::default())
            .into_iter()
            .filter_map(|i| match i {
                rune::TrayItem::Check { label, .. } => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Alert on new ask or finished run", "Floating HUD (menu bar + hotkey)", "Screen-edge rail: right", "Screen-edge rail: left"]);
    }

    #[test]
    fn a_left_click_on_the_tray_icon_toggles_the_panel_and_each_menu_item_does_its_job() {
        use super::{TrayAction, tray_action};
        use rune::TrayEvent;
        use ward_app::settings::{Edge, LayoutMode};
        // macOS sends a primary click as Activate; Rune opens the menu itself on a right-click.
        assert_eq!(tray_action(&TrayEvent::Activate { token: None }), Some(TrayAction::TogglePanel));
        let menu = |id: &str| tray_action(&TrayEvent::Menu(id.into()));
        assert_eq!(menu("panel"), Some(TrayAction::TogglePanel));
        assert_eq!(menu("next"), Some(TrayAction::Next));
        assert_eq!(menu("answer"), Some(TrayAction::Answer));
        assert_eq!(menu("one-click"), None, "the one-click setting is gone: one press is the rule");
        assert_eq!(menu("quit"), Some(TrayAction::Quit));
        assert_eq!(menu("layout-hud"), Some(TrayAction::Place { layout: LayoutMode::Hud, edge: None }), "the HUD keeps the saved edge");
        assert_eq!(menu("edge-left"), Some(TrayAction::Place { layout: LayoutMode::EdgeRail, edge: Some(Edge::Left) }));
        assert_eq!(menu("edge-right"), Some(TrayAction::Place { layout: LayoutMode::EdgeRail, edge: Some(Edge::Right) }));
        assert_eq!(menu("alert"), Some(TrayAction::ToggleAlert));
        assert_eq!(menu("demo"), Some(TrayAction::Demo));
        assert_eq!(menu("other"), None);
    }

    #[test]
    fn the_menu_bar_shows_how_many_need_you_and_nothing_when_none_do() {
        assert_eq!(super::tray_title(0), "");
        assert_eq!(super::tray_title(1), "1");
        assert_eq!(super::tray_title(12), "12");
    }

    #[test]
    fn the_menu_offers_the_demo_ask() {
        use rune::TrayItem;
        let demo = super::tray_menu(&ward_app::settings::Settings::default()).into_iter().find_map(|i| match i {
            TrayItem::Action { id, label, .. } if id == "demo" => Some(label),
            _ => None,
        });
        assert_eq!(demo.as_deref(), Some(ward_app::ui::say::DEMO));
    }

    #[test]
    fn the_menu_puts_option_shift_space_beside_what_it_does_in_each_layout() {
        use rune::TrayItem;
        use ward_app::settings::{LayoutMode, Settings};
        let action = |layout, id: &str| {
            super::tray_menu(&Settings { layout, ..Settings::default() }).into_iter().find_map(|i| match i {
                TrayItem::Action { id: at, label, .. } if at == id => Some(label),
                _ => None,
            })
        };
        assert_eq!(action(LayoutMode::EdgeRail, "next").as_deref(), Some("Open next  ⌥⇧Space"), "as the edge rail's footer says");
        assert_eq!(action(LayoutMode::EdgeRail, "panel"), None, "hover opens the edge rail");
        assert_eq!(action(LayoutMode::Hud, "panel").as_deref(), Some("Show panel  ⌥⇧Space"));
        assert_eq!(action(LayoutMode::Hud, "next").as_deref(), Some("Open next"));
        assert_eq!(action(LayoutMode::Hud, "answer").as_deref(), Some("Answer oldest request  ⌥⇧↩"));
    }

    #[test]
    fn both_shortcuts_parse() {
        for chord in [super::ANSWER_SHORTCUT, super::SPACE_SHORTCUT] {
            assert!(chord.parse::<rune::Chord>().is_ok(), "{chord}");
        }
    }

    #[test]
    fn the_tray_tooltip_says_where_the_menu_is() {
        assert!(super::TRAY_TOOLTIP.contains("Right-click"), "{}", super::TRAY_TOOLTIP);
    }

    #[test]
    fn the_rail_never_takes_the_keyboard_and_only_the_composer_does() {
        use ward_app::settings::LayoutMode;
        for place in [(LayoutMode::Hud, false), (LayoutMode::EdgeRail, false), (LayoutMode::EdgeRail, true)].map(|(layout, left)| super::Place { layout, left }) {
            let (rail, composer) = (rail_options(place), composer_options(place));
            assert_eq!(rail.keys, KeyPolicy::None, "a click on Allow must leave the keys with the editor");
            assert_eq!(composer.keys, KeyPolicy::OnDemand);
            assert_eq!(composer.input, OverlayInput::Regions, "clicks beside the box reach the rail");
            assert_eq!(composer.placement, rail.placement, "one origin, so the box lands on its slot");
            assert_eq!(composer.display, rail.display);
            assert_eq!((rail.level, composer.level), (OverlayLevel::Status, OverlayLevel::AboveStatus), "the composer draws above the rail");
        }
    }

    #[test]
    fn the_hud_hangs_top_right_under_the_menu_bar_and_the_edge_rail_centres_on_its_edge() {
        use rune::{Align, OverlayPlacement, ScreenEdge};
        use ward_app::settings::{Edge, LayoutMode, Settings};
        let placed = |layout, edge| rail_options(super::Place::of(&Settings { layout, edge, alert: true })).placement;
        for edge in [Edge::Left, Edge::Right] {
            assert_eq!(placed(LayoutMode::Hud, edge), Some(OverlayPlacement::Edge { edge: ScreenEdge::Right, margin: 0.0, align: Align::Start, inset: super::HUD_INSET }), "the HUD ignores the saved edge");
        }
        assert_eq!(placed(LayoutMode::EdgeRail, Edge::Left), Some(OverlayPlacement::Edge { edge: ScreenEdge::Left, margin: 0.0, align: Align::Center, inset: 0.0 }));
        assert_eq!(placed(LayoutMode::EdgeRail, Edge::Right), Some(OverlayPlacement::Edge { edge: ScreenEdge::Right, margin: 0.0, align: Align::Center, inset: 0.0 }));
        assert!(!super::Place::of(&Settings { layout: LayoutMode::Hud, edge: Edge::Left, alert: true }).left, "the HUD draws on the right");
    }
}
