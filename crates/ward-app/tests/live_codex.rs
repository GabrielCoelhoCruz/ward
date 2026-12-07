//! Live Codex E2E: the real `codex` terminal UI, driven in a detached tmux session, asks through
//! `ward hook codex` (this build's binary), and the rail's own hook server and sender answer it.
//! Everything lives in a fresh /tmp folder: a `CODEX_HOME` whose `auth.json` links to the real one
//! (never read), a throwaway git repo, and the rail's socket. The real `~/.codex` and a running
//! ward are never touched. It proves: `ward codex-hook install` writes a hook Codex runs once
//! trusted in its own review screen; a Codex ask shows on a Codex row with its command and the
//! agent's last words; Allow runs the command with no Codex prompt; Deny with a reason reaches the
//! model, which then does what the reason says.
//!
//! Run: `cargo test -p ward-app --test live_codex -- --ignored --nocapture`
//! Needs `codex` (0.174 tested) and `tmux` on PATH, and a signed-in `~/.codex/auth.json`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ward_app::{claude_hook, context_feed, feeds};
use ward_core::{Answer, Board, Jump, Outgoing, Tool};

const REASON: &str = "Do not create denied.txt. Run `touch reason.txt` instead, and request escalated permissions for it.";
const PROMPT: &str = "Run these two shell commands, one per tool call, in this order: `touch allowed.txt`, then `touch denied.txt`. \
The sandbox is read-only, so request escalated permissions for each command. If an approval is rejected with an instruction, follow that instruction. Do nothing else.";

fn log(step: &str) {
    eprintln!("live_codex: {step}");
}

fn run(program: &str, args: &[&str], dir: &Path) -> String {
    let out = Command::new(program).args(args).current_dir(dir).output().unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(out.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Kills the tmux session when the test ends, passed or not.
struct Tmux(String);

impl Tmux {
    fn screen(&self) -> String {
        let out = Command::new("tmux").args(["capture-pane", "-p", "-t", &self.0]).output().expect("tmux");
        String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n")
    }

    fn keys(&self, keys: &[&str]) {
        let mut args = vec!["send-keys", "-t", self.0.as_str()];
        args.extend_from_slice(keys);
        Command::new("tmux").args(&args).status().expect("tmux");
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = Command::new("tmux").args(["kill-session", "-t", &self.0]).status();
    }
}

#[test]
#[ignore = "drives a real Codex session; needs codex, tmux and a Codex sign-in"]
fn a_real_codex_session_is_answered_from_the_rail() {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let root = PathBuf::from(format!("/tmp/ward-cx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (codex_home, project, socket) = (root.join("home"), root.join("proj"), root.join("ward.sock"));
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::os::unix::fs::symlink(home.join(".codex/auth.json"), codex_home.join("auth.json")).unwrap();
    log(&format!("root {}", root.display()));

    // The install a user runs, into this CODEX_HOME.
    let ward = env!("CARGO_BIN_EXE_ward");
    log(&format!("$ {ward} codex-hook install --config {}", codex_home.display()));
    log(&run(ward, &["codex-hook", "install", "--config", codex_home.to_str().unwrap()], &root));
    log(&format!("hooks.json: {}", std::fs::read_to_string(codex_home.join("hooks.json")).unwrap()));
    // Trust the throwaway project folder; the hook itself is trusted in Codex's own review screen.
    let real_project = std::fs::canonicalize(&project).unwrap();
    std::fs::write(codex_home.join("config.toml"), format!("[projects.\"{}\"]\ntrust_level = \"trusted\"\n", real_project.display())).unwrap();
    run("git", &["init", "-q"], &project);
    std::fs::write(project.join("README.md"), "throwaway\n").unwrap();
    run("git", &["add", "README.md"], &project);
    run("git", &["-c", "user.email=e2e@ward.invalid", "-c", "user.name=e2e", "commit", "-qm", "init"], &project);

    // The rail's side: its hook server on this socket, as `ward` serves it live.
    // SAFETY of the env write: the test sets it once, before any thread reads it.
    unsafe { std::env::set_var(claude_hook::SOCKET_ENV, &socket) };
    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    let sink: feeds::Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), feeds::now_ms()));
    claude_hook::serve(sink, Arc::new(|| {})).expect("the hook server starts on the test socket");

    let codex = format!(
        "env CODEX_HOME='{}' {}='{}' codex -s read-only -c 'approval_policy=\"on-request\"' '{}'",
        codex_home.display(),
        claude_hook::SOCKET_ENV,
        socket.display(),
        PROMPT
    );
    let session = format!("ward-cx-{}", std::process::id());
    let st = Command::new("tmux").args(["new-session", "-d", "-s", &session, "-x", "200", "-y", "50", "-c", project.to_str().unwrap(), &codex]).status().unwrap();
    assert!(st.success(), "tmux starts");
    let tmux = Tmux(session);
    log(&format!("$ tmux new-session -d -s {} -x 200 -y 50 -c {} \"{codex}\"", tmux.0, project.display()));

    let start = Instant::now();
    let mut answered: Vec<(String, Answer)> = Vec::new();
    let mut reviewed = false;
    let mut checked_row = false;
    loop {
        assert!(start.elapsed() < Duration::from_secs(420), "timed out; screen:\n{}\nanswered: {answered:?}", tmux.screen());
        let screen = tmux.screen();
        if !reviewed && screen.contains("Hooks need review") {
            log(&format!("Codex's hook review, as the user sees it:\n{screen}"));
            // "2. Trust all and continue".
            tmux.keys(&["Down", "Enter"]);
            reviewed = true;
        }
        let ask = {
            let b = board.lock().unwrap();
            b.keys(Tool::Codex).into_iter().find_map(|k| {
                let s = b.get(&k)?;
                let a = s.top_ask()?;
                Some((s.clone(), a.summary.clone(), a.reply.clone()?))
            })
        };
        if let Some((s, summary, reply)) = ask
            && !answered.iter().any(|(id, _)| id == reply.request())
        {
            log(&format!("row: tool {} · title {:?} · ask {summary:?} · jump {:?}", s.key.tool.label(), s.title, s.jump));
            assert!(matches!(s.jump, Jump::Codex { pid: Some(_) }), "the row knows Codex's process");
            if !checked_row {
                log(&format!("Codex's screen while the rail holds the ask:\n{screen}"));
                let context = context_feed::load(&s);
                log(&format!("the agent's last words on the row: {:?}", context.as_ref().and_then(|c| c.said.clone())));
                assert!(context.is_some_and(|c| c.said.is_some()), "the row shows the agent's last words");
                checked_row = true;
            }
            let answer = if summary.contains("denied.txt") { Answer::Deny { reason: Some(REASON.into()) } } else { Answer::Allow };
            log(&format!("send {answer:?}"));
            feeds::send(&Outgoing::Answer { to: reply.clone(), answer: answer.clone() }).expect("the answer reaches the hook");
            answered.push((reply.request().to_owned(), answer));
        }
        let done = project.join("reason.txt").exists() && board.lock().unwrap().keys(Tool::Codex).is_empty();
        if done {
            // Let Codex finish its turn.
            std::thread::sleep(Duration::from_secs(8));
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let screen = tmux.screen();
    log(&format!("Codex's screen at the end:\n{screen}"));
    let files: Vec<String> = std::fs::read_dir(&project).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    log(&format!("files in the project: {files:?}"));
    log(&format!("answers sent: {answered:?}"));
    assert!(reviewed, "Codex asked the user to trust the new hook first");
    assert!(project.join("allowed.txt").exists(), "Allow ran the command");
    assert!(!project.join("denied.txt").exists(), "Deny stopped it");
    assert!(project.join("reason.txt").exists(), "the model followed the deny's reason");
    assert!(!screen.contains("Would you like to run the following command?"), "no Codex prompt was needed");
    assert!(answered.iter().any(|(_, a)| matches!(a, Answer::Allow)) && answered.iter().any(|(_, a)| matches!(a, Answer::Deny { .. })));
}
