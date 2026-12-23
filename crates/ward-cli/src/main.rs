//! `ward-cli`: ward's firewall, `ward run` and shadow checkpoints, with no app and no rail.

#![forbid(unsafe_code)]

use ward_cli::{audit, commands, supervise};
use ward_core::pre_tool::PreToolAgent;

const USAGE: &str = "\
ward-cli: a local firewall and shadow checkpoint engine for coding agents, without the HUD.

usage:
  ward-cli audit [--days N] [--json] [--examples]   measure approval friction and silent risks
  ward-cli run [--strict] claude|codex [args...]    guard one session with zero config edits
  ward-cli init [--force]                  write a starter .ward.toml in this repo
  ward-cli policy show|test <cmd>|allow <pattern>   inspect, test, or update .ward.toml policy
  ward-cli checkpoints [--limit N]         list shadow git checkpoints for this repo
  ward-cli checkpoint [summary]            take a manual shadow checkpoint now
  ward-cli undo [checkpoint-id]            restore the working tree from a shadow checkpoint
  ward-cli diff [checkpoint-id]            show unified diff since a shadow checkpoint
  ward-cli hook claude|codex --pre-tool    what Claude Code and Codex run; not for you
  ward-cli --version
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["hook", "claude", "--pre-tool"] => commands::hook_pre_tool(PreToolAgent::Claude, None),
        ["hook", "codex", "--pre-tool"] => commands::hook_pre_tool(PreToolAgent::Codex, None),
        ["hook", "claude", "--pre-tool", supervise::JUDGE_FLAG] => supervise::judge(PreToolAgent::Claude),
        ["hook", "codex", "--pre-tool", supervise::JUDGE_FLAG] => supervise::judge(PreToolAgent::Codex),
        // `ward run` also installs the `PermissionRequest` hook. With no rail to ask, it prints
        // nothing and the tool's own dialog decides.
        ["hook", "claude" | "codex"] => {}
        ["audit", rest @ ..] => audit::run(rest),
        ["run", rest @ ..] => commands::run(rest, None),
        ["init", rest @ ..] => commands::init(rest),
        ["policy", rest @ ..] => commands::policy(rest),
        ["checkpoint", rest @ ..] => commands::checkpoint(rest),
        ["checkpoints", rest @ ..] => commands::checkpoints(rest),
        ["undo", rest @ ..] => commands::undo(rest),
        ["diff", rest @ ..] => commands::diff(rest),
        ["--version" | "-V"] => println!("ward-cli {}", env!("CARGO_PKG_VERSION")),
        ["--help" | "-h" | "help"] => print!("{USAGE}"),
        _ => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
}
