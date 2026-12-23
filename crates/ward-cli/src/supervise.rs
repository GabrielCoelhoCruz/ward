//! The `PreToolUse` hook as two processes. A hook that dies or runs past its time makes no decision,
//! and in a session that asks nothing the call then runs. So the steps that read what an agent or a
//! repo wrote (parsing the call, judging it, the checkpoint) run in a child, and this process, which
//! only waits, answers for it when it panics, aborts, overflows its stack, stalls or says something
//! else: as for input it cannot read ([`pre_tool::unreadable_may_run_unseen`]). The wait for a
//! person's answer is in this process, under no such limit.
//!
//! The child is this same program with `--judge` after the hook's own arguments. It reads the length
//! of the hook's input on one line and then the input, and prints one line of JSON: the
//! [`Judged`] call, or `null` for input that is no tool call. On a line that says `save` it takes the
//! checkpoint and prints a second one: `{"saved":null}`, or why not.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use ward_core::pre_tool::{self, PreToolAgent, PreToolReply};

use crate::policy_eval::{self, Escalate, Here, HookEnv, Judged, Steps, Stopped};

/// How long judging a call may take. It takes a few hundredths of a second; its own limits on work
/// end it within about one.
const JUDGE: Duration = Duration::from_secs(5);
/// How long a checkpoint may take. The first one of a large repo reads every file in it.
const SAVE: Duration = Duration::from_secs(300);
/// When the hook must have answered, after any wait on the rail and the terminal: Codex stops it at
/// 660 s.
const HOOK: Duration = Duration::from_secs(655);

/// The argument that makes the hook's command its own child.
pub const JUDGE_FLAG: &str = "--judge";

fn agent_name(agent: PreToolAgent) -> &'static str {
    match agent {
        PreToolAgent::Claude => "claude",
        PreToolAgent::Codex => "codex",
    }
}

/// What the hook prints for its input `stdin`, `None` for nothing.
pub fn answer(agent: PreToolAgent, stdin: &str, env: &HookEnv, escalate: Option<Escalate>) -> Option<String> {
    let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut judge = Judge { started: Instant::now(), child: Running::start(agent, stdin) };
        policy_eval::answer(agent, stdin, env, escalate, &mut judge)
    }))
    .unwrap_or_else(|_| unfinished(agent, stdin, "judging this call"));
    policy_eval::output(agent, &reply)
}

/// The reply when `step` did not come to its end.
pub(crate) fn unfinished(agent: PreToolAgent, stdin: &str, step: &str) -> PreToolReply {
    // This reads the same input the child may have died of, so it may fail in turn.
    let (tx, rx) = mpsc::channel();
    let text = stdin.to_owned();
    std::thread::spawn(move || tx.send(pre_tool::unreadable_may_run_unseen(&text, agent)));
    if rx.recv_timeout(Duration::from_secs(1)).unwrap_or(true) {
        PreToolReply::Deny { reason: format!("ward blocked: it could not finish {step}, and the call could run unseen.") }
    } else {
        PreToolReply::Pass
    }
}

/// The hook's steps, run in a child.
struct Judge {
    started: Instant,
    child: Option<Running>,
}

impl Steps for Judge {
    fn judge(&mut self) -> Result<Option<Judged>, Stopped> {
        let said = self.child.as_mut().and_then(|c| c.hear(JUDGE)).ok_or(Stopped)?;
        if said.is_null() { Ok(None) } else { Judged::from_json(&said).map(Some).ok_or(Stopped) }
    }

    fn save(&mut self) -> Result<Result<(), String>, Stopped> {
        let left = HOOK.saturating_sub(self.started.elapsed()).max(JUDGE);
        let child = self.child.as_mut().ok_or(Stopped)?;
        child.say(b"save\n".to_vec());
        match child.hear(save_limit().min(left)).ok_or(Stopped)?.get("saved") {
            Some(Value::Null) => Ok(Ok(())),
            Some(Value::String(why)) => Ok(Err(why.clone())),
            _ => Err(Stopped),
        }
    }
}

/// A child at work. One thread writes to it and one reads from it, so neither can hold the hook.
/// Dropped, it is stopped and reaped.
struct Running {
    child: Child,
    /// It was told something and has not answered, so it may have started programs of its own (git).
    busy: bool,
    tell: Sender<Vec<u8>>,
    told: Receiver<Value>,
}

impl Running {
    fn start(agent: PreToolAgent, stdin: &str) -> Option<Self> {
        let mut cmd = Command::new(std::env::current_exe().ok()?);
        cmd.args(["hook", agent_name(agent), "--pre-tool", JUDGE_FLAG]);
        Self::spawn(cmd, stdin)
    }

    fn spawn(mut cmd: Command, stdin: &str) -> Option<Self> {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        // A group of its own, so what it started (git) stops with it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().ok()?;
        let (mut input, output) = (child.stdin.take()?, child.stdout.take()?);
        let (tell, lines) = mpsc::channel::<Vec<u8>>();
        let (tx, told) = mpsc::channel();
        let mut running = Self { child, busy: false, tell, told };
        std::thread::spawn(move || {
            for bytes in lines {
                if input.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let said = line.ok().and_then(|l| serde_json::from_str(&l).ok());
                if said.is_none_or(|v| tx.send(v).is_err()) {
                    break;
                }
            }
        });
        running.say([format!("{}\n", stdin.len()).as_bytes(), stdin.as_bytes()].concat());
        Some(running)
    }

    fn say(&mut self, bytes: Vec<u8>) {
        self.busy = true;
        let _ = self.tell.send(bytes);
    }

    /// The child's next line within `limit`. A child that gives none, or no JSON, is stopped.
    fn hear(&mut self, limit: Duration) -> Option<Value> {
        let said = self.told.recv_timeout(limit).ok();
        if said.is_some() {
            self.busy = false;
        } else {
            self.stop();
        }
        said
    }

    /// Stops the child and what it started, and reaps it.
    fn stop(&mut self) {
        #[cfg(unix)]
        if std::mem::take(&mut self.busy) {
            let _ = Command::new("/bin/kill").args(["-9", "--", &format!("-{}", self.child.id())]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The child's side: `hook claude|codex --pre-tool --judge`.
pub fn judge(agent: PreToolAgent) {
    let mut input = BufReader::new(std::io::stdin());
    let mut line = String::new();
    let _ = input.read_line(&mut line);
    let mut bytes = vec![0; line.trim().parse().unwrap_or_default()];
    if input.read_exact(&mut bytes).is_err() {
        return;
    }
    fault("judge");
    let say = |v: Value| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{v}").and_then(|()| out.flush());
    };
    let Some(req) = policy_eval::parse(agent, &String::from_utf8_lossy(&bytes)) else { return say(Value::Null) };
    let env = HookEnv::from_env();
    let mut here = Here::new(&req, &env);
    match here.judge() {
        Ok(Some(judged)) => say(judged.to_json()),
        _ => return,
    }
    line.clear();
    if input.read_line(&mut line).is_ok() && line == "save\n" {
        fault("save");
        if let Ok(saved) = here.save() {
            say(json!({ "saved": saved.err() }));
        }
    }
}

#[cfg(not(debug_assertions))]
fn fault(_: &str) {}

/// Dies as `WARD_TEST_FAULT` says (`judge:abort`), for the tests of a hook that must answer anyway.
/// A release build holds none of this.
#[cfg(debug_assertions)]
fn fault(step: &str) {
    fn deep(n: u64) -> u64 {
        let here = std::hint::black_box([n; 64]);
        if here[0] == u64::MAX { 0 } else { deep(n + 1) + here[7] }
    }
    let told = std::env::var("WARD_TEST_FAULT").unwrap_or_default();
    match told.split_once(':').filter(|(at, _)| *at == step).map(|(_, how)| how) {
        Some("panic") => panic!("told to"),
        Some("abort") => std::process::abort(),
        Some("overflow") => {
            deep(0);
        }
        Some("exit") => std::process::exit(0),
        Some("garbage") => {
            println!("no JSON");
            std::thread::sleep(Duration::from_secs(60));
        }
        Some("stall") => std::thread::sleep(Duration::from_secs(60)),
        _ => {}
    }
}

fn save_limit() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("WARD_TEST_SAVE_MS").ok().and_then(|v| v.parse().ok()) {
        return Duration::from_millis(ms);
    }
    SAVE
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn alive(pid: &Value) -> bool {
        Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// A child that says its process ID and that of a program it started, then runs on. A dead child
    /// nobody reaped still answers `kill -0`.
    fn child() -> (Running, Vec<Value>) {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 60 & echo $$; echo $!; wait"]);
        let mut running = Running::spawn(cmd, "").unwrap();
        let pids = (0..2).map(|_| running.hear(Duration::from_secs(20)).unwrap()).collect();
        (running, pids)
    }

    #[test]
    fn a_child_nobody_waits_for_any_more_is_stopped_and_reaped() {
        let (mut running, pids) = child();
        assert!(pids.iter().all(alive), "{pids:?}");
        running.say(b"save\n".to_vec());
        drop(running);
        // The program it started is reaped by the system, a moment later.
        let until = Instant::now() + Duration::from_secs(10);
        while alive(&pids[1]) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!pids.iter().any(alive), "{pids:?}");
    }

    #[test]
    fn a_panic_stops_the_child() {
        let (running, pids) = child();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _held = running;
            panic!("told to");
        }));
        assert!(!alive(&pids[0]), "{pids:?}");
        let _ = Command::new("/bin/kill").arg(pids[1].to_string()).status();
    }
}
