//! The `rex` command line, the rail's only way to reach Rex. Every call passes
//! `--autostart=false`, so the rail never starts a Rex server by itself.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use ward_core::rex::{self, BlockPids, BlockSnapshot};
use ward_core::{Problem, problem};
use serde_json::Value;

use crate::feeds::{OUTPUT_CAP, find_on_path, run_within};

/// Where Rex 1.0 keeps its CLI when it is not on PATH, under the home folder.
const APP_CLI: &str = "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex";

pub enum Status {
    Up,
    /// Rex is not installed or its server is not running: nothing to show, nothing stale.
    Off(Problem),
    Down(String),
}

pub fn bin() -> Option<PathBuf> {
    find_on_path("rex").or_else(|| {
        let p = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(APP_CLI);
        p.is_file().then_some(p)
    })
}

/// `rex --autostart=false ARGS…`, with no stdin.
pub fn command(args: &[&str]) -> Option<Command> {
    let mut cmd = Command::new(bin()?);
    cmd.arg("--autostart=false").args(args).stdin(Stdio::null());
    Some(cmd)
}

/// A `rex` call that runs longer fails, so a hung Rex never stalls the feed or a jump.
const REX_DEADLINE: Duration = Duration::from_secs(10);

pub fn output(args: &[&str]) -> Result<String, String> {
    let cmd = command(args).ok_or("Rex is not installed")?;
    output_of(cmd, args.first().copied().unwrap_or_default(), REX_DEADLINE)
}

/// Runs a `rex` command whose first argument is `what`: its stdout, or its first error line.
fn output_of(cmd: Command, what: &str, deadline: Duration) -> Result<String, String> {
    let done = run_within(cmd, deadline, OUTPUT_CAP).map_err(|e| format!("rex {what}: {e}"))?;
    if done.status.success() {
        Ok(done.stdout)
    } else {
        let line = done.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim_start_matches("Error: ").to_owned();
        Err(format!("rex {what}: {line}"))
    }
}

pub fn json(args: &[&str]) -> Result<Value, String> {
    let text = output(args)?;
    serde_json::from_str(&text).map_err(|e| format!("rex {}: not JSON: {e}", args.first().copied().unwrap_or_default()))
}

pub fn status() -> Status {
    if bin().is_none() {
        return Status::Off(problem::rex_missing());
    }
    match output(&["server", "status"]) {
        Ok(_) => Status::Up,
        Err(e) if e.contains("not running") => Status::Off("Rex server is not running".into()),
        Err(e) => Status::Down(e),
    }
}

/// Every block, with its session, in the sessions `keep` accepts (by id and label).
fn each_block(keep: impl Fn(&str, &str) -> bool) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (session, label) in rex::sessions(&json(&["ls", "--json"])?) {
        if !keep(&session, &label) {
            continue;
        }
        for block in rex::blocks(&json(&["block", "ls", "-s", &session, "--json"])?) {
            out.push((session.clone(), block));
        }
    }
    Ok(out)
}

fn call(session: &str, block: &str, method: &str) -> Result<Value, String> {
    json(&["block", "call", method, "-s", session, "-b", block])
}

/// Every block's records and process, for a resync.
pub fn snapshot() -> Result<Vec<BlockSnapshot>, String> {
    each_block(|_, _| true)?
        .into_iter()
        .map(|(session, block)| {
            Ok(BlockSnapshot {
                process: call(&session, &block, "process")?,
                status: call(&session, &block, "program_status")?,
                session,
                block,
            })
        })
        .collect()
}

/// The processes each block runs, in the sessions `keep` accepts. A block whose process
/// cannot be read (it is closing) is skipped.
pub fn block_pids(keep: impl Fn(&str, &str) -> bool) -> Result<Vec<BlockPids>, String> {
    Ok(each_block(keep)?
        .into_iter()
        .filter_map(|(session, block)| {
            let pids = rex::process_pids(&call(&session, &block, "process").ok()?);
            Some(BlockPids { session, block, pids })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn a_rex_call_that_hangs_fails_at_its_deadline() {
        let start = Instant::now();
        let out = super::output_of(sh("sleep 5"), "server", Duration::from_millis(300));
        assert!(out.is_err(), "without the deadline, sleep ends well: {out:?}");
        assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    }

    #[test]
    fn a_failed_rex_call_names_its_command_and_the_first_error_line() {
        let out = super::output_of(sh("echo 'Error: server is not running' >&2; exit 1"), "server", Duration::from_secs(5));
        assert_eq!(out, Err("rex server: server is not running".into()));
    }
}
