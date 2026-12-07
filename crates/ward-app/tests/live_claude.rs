//! Claude Code control, end to end: a real `claude` (haiku, manual permission mode) in a private
//! tmux server, whose `PermissionRequest` hook runs this build's `ward hook claude`
//! against the rail's own hook server (`claude_hook::Server`) on a temp socket. A poll thread
//! applies `claude agents --json --all` and passes dropped asks, as the rail's Claude feed does.
//! The prompt test runs a second `claude` in a throwaway Rex session.
//!
//! ```sh
//! cargo build -p ward-app
//! cargo test -p ward-app --test live_claude -- --ignored --nocapture
//! ```
//!
//! It writes the terminal captures to proof/control/w2/. Every process and folder it makes goes
//! away at the end, passed or not.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ward_app::claude_hook::{self, Server};
use ward_app::feeds::{self, ReplyError, Sink};
use ward_core::{Answer, Board, Key, PromptTo, Reply, Shape, State, Tool, claude};
use serde_json::{Value, json};

const TMUX: &str = "ar-e2e";
const UNSET: &[&str] = &[
    "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_AGENT_SDK_VERSION", "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
    "CLAUDE_PID", "CLAUDE_CODE_CHILD_NOTES_DIR", "CLAUDE_EFFORT", "CLAUDE_CODE_EXECPATH",
];

fn proof() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proof/control/w2")
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap())
}

fn rex() -> PathBuf {
    home().join("Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex")
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.stdin(Stdio::null()).output().expect("runs");
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn tmux(args: &[&str]) -> String {
    run(Command::new("tmux").arg("-L").arg(TMUX).args(args))
}

fn pane(target: &str) -> String {
    tmux(&["capture-pane", "-p", "-J", "-t", target, "-S", "-300"])
}

fn wait<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out after {secs} s waiting for {what}");
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The `claude` command line: haiku, manual mode, the hook settings, the hook pointed at `socket`.
fn claude_cmd(settings: &Path, socket: &Path) -> Vec<String> {
    let mut cmd = vec!["env".to_owned()];
    for v in UNSET {
        cmd.extend(["-u".to_owned(), (*v).to_owned()]);
    }
    cmd.push(format!("CLAUDE_CONFIG_DIR={}", home().join(".claude").display()));
    cmd.push(format!("{}={}", claude_hook::SOCKET_ENV, socket.display()));
    cmd.extend(["claude", "--model", "haiku", "--permission-mode", "manual", "--settings"].map(str::to_owned));
    cmd.push(settings.display().to_string());
    cmd
}

/// Everything the test starts, torn down when it ends.
struct Lab {
    root: PathBuf,
    rex_sessions: Mutex<Vec<String>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = Command::new("tmux").args(["-L", TMUX, "kill-server"]).status();
        // claude outlives tmux's hangup; each one this test started names its settings file.
        let _ = Command::new("pkill").arg("-f").arg(self.root.join("settings.json")).status();
        for id in self.rex_sessions.lock().unwrap().iter() {
            let _ = Command::new(rex()).args(["kill", id]).status();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn board_sink() -> (Sink, Arc<Mutex<Board>>) {
    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    let sink: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), feeds::now_ms()));
    (sink, board)
}

/// The hook's live ask on the row of a session in `dir`, with its session id.
fn ask_in(board: &Mutex<Board>, dir: &Path) -> Option<(String, Reply, String)> {
    let b = board.lock().unwrap();
    let dir = dir.to_string_lossy();
    b.keys(Tool::Claude).into_iter().find_map(|k| {
        let s = b.get(&k)?;
        (s.dir.trim_start_matches("/private") == dir.trim_start_matches("/private")).then_some(())?;
        let a = s.top_ask()?;
        Some((k.id.clone(), a.reply.clone()?, a.summary.clone()))
    })
}

/// Answers each other hook ask in `dir` with the same `summary` as one just answered: the user's own
/// settings may install the rail's hook too, and it follows `WARD_CLAUDE_SOCKET` here, so
/// one permission can bring two asks.
fn answer_twins(board: &Mutex<Board>, server: &Server, dir: &Path, summary: &str, answer: &Answer) {
    // The twin can arrive after the first answer; Claude holds the next call's hooks until it ends.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        let twins: Vec<Reply> = {
            let b = board.lock().unwrap();
            let dir = dir.to_string_lossy();
            b.keys(Tool::Claude).into_iter().filter_map(|k| b.get(&k)).filter(|s| s.dir.trim_start_matches("/private") == dir.trim_start_matches("/private")).flat_map(|s| s.asks.iter().filter(|a| a.summary == summary).filter_map(|a| a.reply.clone())).collect()
        };
        for twin in twins {
            let _ = server.answer(&twin, answer);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn hooks_running(bin: &Path) -> usize {
    let out = Command::new("pgrep").args(["-f", &format!("{} hook claude", bin.display())]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().count()
}

fn say(target: &str, text: &str) {
    tmux(&["send-keys", "-t", target, "-l", text]);
    std::thread::sleep(Duration::from_millis(300));
    tmux(&["send-keys", "-t", target, "Enter"]);
}

/// Waits for Claude's input box, accepting the folder trust question if it asks.
fn ready(target: &str) {
    wait("claude to start", 60, || {
        let p = pane(target);
        // The default is "No, exit".
        if p.contains("❯ Yes, I trust this folder") {
            tmux(&["send-keys", "-t", target, "Enter"]);
            std::thread::sleep(Duration::from_secs(1));
        } else if p.contains("Yes, I trust this folder") {
            tmux(&["send-keys", "-t", target, "Down"]);
        }
        p.contains("manual mode on").then_some(())
    });
}

fn save(name: &str, text: &str) {
    std::fs::write(proof().join(name), text).unwrap();
}

#[test]
#[ignore = "runs a real claude (haiku) in tmux and Rex; see the file's docs"]
fn live_claude_control() {
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/ward").canonicalize().expect("cargo build -p ward-app first");
    let root = PathBuf::from(format!("/tmp/rail-cc-probe/w2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in ["work", "down", "rex"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let lab = Lab { root: root.clone(), rex_sessions: Mutex::new(Vec::new()), stop: Arc::new(AtomicBool::new(false)) };
    let socket = root.join("claude.sock");
    let settings = root.join("settings.json");
    let hook = json!({ "hooks": { "PermissionRequest": [{ "matcher": "*", "hooks": [{ "type": "command", "command": claude_hook::hook_command(&bin), "timeout": 3600 }] }] } });
    std::fs::write(&settings, hook.to_string()).unwrap();
    let mut log = String::new();
    let mut note = |line: String| {
        println!("{line}");
        log.push_str(&line);
        log.push('\n');
    };

    let (sink, board) = board_sink();
    let server = Server::start(&socket, sink).unwrap();

    // The rail's Claude feed: a poll every 2 s, then the asks it cleared are passed.
    {
        let (board, server, stop) = (board.clone(), server.clone(), lab.stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let out = Command::new("claude").args(["agents", "--json", "--all"]).env("CLAUDE_CONFIG_DIR", home().join(".claude")).stdin(Stdio::null()).output();
                if let Some(out) = out.ok().filter(|o| o.status.success()) {
                    let mut b = board.lock().unwrap();
                    if claude::apply_snapshot(&mut b, &String::from_utf8_lossy(&out.stdout), feeds::now_ms()).is_ok() {
                        server.pass_dropped(&mut b);
                    }
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }

    let work = root.join("work");
    let mut argv = vec!["new-session", "-d", "-s", "work", "-x", "160", "-y", "50", "-c"];
    let work_s = work.to_string_lossy().into_owned();
    argv.push(&work_s);
    let cmd = claude_cmd(&settings, &socket);
    argv.extend(cmd.iter().map(String::as_str));
    tmux(&argv);
    // A pane whose program exits stays, so a failure can be read.
    tmux(&["set-option", "-g", "remain-on-exit", "on"]);
    ready("work");

    // 1. Allow from the rail: the command runs.
    say("work", "Use the Bash tool to run exactly: echo rail-allow > a.txt");
    let (session, reply, summary) = wait("the allow ask on the rail", 90, || ask_in(&board, &work));
    note(format!("allow: rail shows `{summary}` on session {session}, {:?}", board.lock().unwrap().get(&Key::new(Tool::Claude, session.clone())).unwrap().state()));
    assert_eq!(summary, "shell: echo rail-allow > a.txt");
    // `env` execs claude, so the pane's pid is claude's: the hook's CLAUDE_PID reached the row.
    let claude_pid: u32 = tmux(&["display-message", "-p", "-t", "work", "#{pane_pid}"]).trim().parse().unwrap();
    let jump = board.lock().unwrap().get(&Key::new(Tool::Claude, session.clone())).unwrap().jump.clone();
    assert!(matches!(jump, ward_core::Jump::ClaudeSession { pid: Some(p), .. } if p == claude_pid), "{jump:?} vs {claude_pid}");
    note(format!("allow: the hook sent CLAUDE_PID {claude_pid}, the pid of the claude in the pane"));
    assert!(matches!(reply.shape, Shape::Permission { ref always } if always.is_empty()));
    server.answer(&reply, &Answer::Allow).unwrap();
    answer_twins(&board, &server, &work, &summary, &Answer::Allow);
    wait("a.txt", 60, || std::fs::read_to_string(work.join("a.txt")).ok().filter(|t| t.trim() == "rail-allow"));
    wait("the reply", 60, || pane("work").contains("Allowed by PermissionRequest hook").then_some(()));
    note("allow: a.txt holds rail-allow; the pane says Allowed by PermissionRequest hook".into());
    save("e2e-1-allow.txt", &pane("work"));

    // 2. Deny with a reason: the model sees it.
    wait("idle", 60, || ask_in(&board, &work).is_none().then_some(()));
    say("work", "Use the Bash tool to run exactly: echo two > b.txt");
    let (_, reply, summary) = wait("the deny ask", 90, || ask_in(&board, &work).filter(|(_, _, s)| s.contains("b.txt")));
    assert_eq!(summary, "shell: echo two > b.txt");
    let deny = Answer::Deny { reason: Some("Rail says no: write c.txt instead".into()) };
    server.answer(&reply, &deny).unwrap();
    assert!(board.lock().unwrap().get(&Key::new(Tool::Claude, session.clone())).unwrap().denied.is_some(), "the row shows the deny");
    answer_twins(&board, &server, &work, &summary, &deny);
    wait("the deny in the pane", 60, || pane("work").contains("Rail says no: write c.txt instead").then_some(()));
    assert!(!work.join("b.txt").exists());
    note("deny: b.txt not written; the pane shows the reason `Rail says no: write c.txt instead`".into());
    std::thread::sleep(Duration::from_secs(8));
    save("e2e-2-deny.txt", &pane("work"));

    // 3. AskUserQuestion answered from the rail.
    say("work", "Use the AskUserQuestion tool to ask me one question: which edge, with options Left and Right. Then tell me my answer.");
    let (_, reply, summary) = wait("the question", 90, || ask_in(&board, &work).filter(|(_, r, _)| matches!(r.shape, Shape::Question { .. })));
    note(format!("question: rail shows `{summary}` with {:?}", reply.shape));
    server.answer(&reply, &Answer::Choose("Right".into())).unwrap();
    answer_twins(&board, &server, &work, &summary, &Answer::Choose("Right".into()));
    wait("the answer in the pane", 60, || pane("work").contains("→ Right").then_some(()));
    note("question: the pane says `Which edge? → Right`".into());
    std::thread::sleep(Duration::from_secs(6));
    save("e2e-3-question.txt", &pane("work"));

    // 4. An answer typed in the terminal clears the rail's ask, and the hook exits.
    say("work", "Use the Bash tool to run exactly: echo typed > t.txt");
    let asked = Instant::now();
    wait("the terminal-answer ask", 90, || ask_in(&board, &work).filter(|(_, _, s)| s.contains("t.txt")));
    // How soon `claude agents` shows the session waiting while the hook holds the ask.
    wait("claude agents to show the wait", 30, || {
        let out = run(Command::new("claude").args(["agents", "--json", "--all"]).env("CLAUDE_CONFIG_DIR", home().join(".claude")));
        let list: Value = serde_json::from_str(&out).ok()?;
        list.as_array()?.iter().any(|e| e["sessionId"] == session.as_str() && e["status"] == "waiting").then_some(())
    });
    note(format!("terminal: claude agents shows the session waiting {:.1} s after the prompt, while the hook holds the ask", asked.elapsed().as_secs_f64()));
    // Let the rail's own poll see it too.
    std::thread::sleep(Duration::from_secs(3));
    let before = hooks_running(&bin);
    assert_eq!(before, 1, "one hook waits");
    save("e2e-4a-dialog-while-hook-waits.txt", &pane("work"));
    tmux(&["send-keys", "-t", "work", "Enter"]);
    wait("t.txt", 60, || work.join("t.txt").exists().then_some(()));
    let start = Instant::now();
    wait("the rail's ask to clear", 30, || ask_in(&board, &work).is_none().then_some(()));
    wait("the hook to exit", 10, || (hooks_running(&bin) == 0).then_some(()));
    note(format!("terminal: answered with Enter in tmux; t.txt written; the rail's ask cleared and the hook exited {:.1} s later", start.elapsed().as_secs_f64()));
    save("e2e-4b-after-terminal-answer.txt", &pane("work"));

    // 5. Rail down: the hook prints nothing at once and Claude's dialog works.
    let down = root.join("down");
    let absent = root.join("absent.sock");
    let down_s = down.to_string_lossy().into_owned();
    let cmd = claude_cmd(&settings, &absent);
    let mut argv = vec!["new-session", "-d", "-s", "down", "-x", "160", "-y", "50", "-c", &down_s];
    argv.extend(cmd.iter().map(String::as_str));
    tmux(&argv);
    ready("down");
    say("down", "Use the Bash tool to run exactly: echo down > d.txt");
    wait("Claude's own dialog", 90, || {
        let p = pane("down");
        (p.contains("Do you want") || p.contains("Yes")).then_some(())
    });
    assert_eq!(hooks_running(&bin), 0, "with no rail the hook already exited");
    assert!(ask_in(&board, &down).filter(|(_, r, _)| matches!(r.route, ward_core::Route::Claude { .. })).is_none(), "nothing answerable on the rail");
    save("e2e-5a-rail-down-dialog.txt", &pane("down"));
    tmux(&["send-keys", "-t", "down", "Enter"]);
    wait("d.txt", 60, || work_file(&down, "d.txt"));
    note("rail down: no hook process left, Claude's dialog showed, Enter ran it: d.txt written".into());
    save("e2e-5b-rail-down-after.txt", &pane("down"));
    tmux(&["kill-session", "-t", "down"]);

    // 6. A prompt typed into an idle session in a Rex block, and a busy session that refuses.
    let rexdir = root.join("rex");
    let mut args: Vec<String> = vec!["new".into(), format!("ar-e2e-{}", std::process::id()), "-c".into(), rexdir.display().to_string(), "--json".into(), "--".into()];
    args.extend(claude_cmd(&settings, &socket));
    // Registered for the teardown first, by its label, in case the output does not parse.
    lab.rex_sessions.lock().unwrap().push(args[1].clone());
    let created: Value = serde_json::from_str(&run(Command::new(rex()).args(&args))).expect("rex new --json");
    let rex_id = created.get("session_id").and_then(Value::as_str).expect("a session id").to_owned();
    let capture = || run(Command::new(rex()).args(["capture", "-s", &rex_id]));
    wait("claude in Rex", 60, || {
        let c = capture();
        if c.contains("❯ Yes, I trust this folder") {
            let _ = Command::new(rex()).args(["send-key", "-s", &rex_id, "enter"]).status();
            std::thread::sleep(Duration::from_secs(1));
        } else if c.contains("Yes, I trust this folder") {
            let _ = Command::new(rex()).args(["send-key", "-s", &rex_id, "down"]).status();
        }
        c.contains("manual mode on").then_some(())
    });
    let to = wait("the Rex session on the board, idle, with a prompt target", 60, || {
        let b = board.lock().unwrap();
        b.keys(Tool::Claude).into_iter().filter_map(|k| b.get(&k)).find(|s| s.dir.trim_start_matches("/private") == rexdir.to_string_lossy().trim_start_matches("/private")).and_then(|s| s.prompt.clone())
    });
    let PromptTo::Claude { pid, .. } = &to else { unreachable!() };
    note(format!("prompt: the Rex session's row has {to:?}"));
    let home = home();
    // An unsent draft in the input box: the rail's text must not join it (finding 2).
    run(Command::new(rex()).args(["send", "-s", &rex_id, "--", "DRAFT-KEEP "]));
    wait("the draft in the box", 10, || capture().contains("DRAFT-KEEP").then_some(()));
    wait("idle", 30, || claude_hook::prompt(&home, &to, "Reply with exactly: rail-prompt-ok").ok());
    wait("the reply in Rex", 90, || (capture().matches("rail-prompt-ok").count() >= 2).then_some(()));
    let after = capture();
    assert!(!after.contains("DRAFT-KEEP Reply"), "the draft was not sent with the rail's text:\n{after}");
    wait("the draft back in the box", 10, || capture().contains("DRAFT-KEEP").then_some(()));
    note(format!("prompt: typed into the Rex block that runs pid {pid:?}; the session answered rail-prompt-ok; the unsent draft `DRAFT-KEEP` was stashed, not sent, and is back in the box"));
    save("e2e-6a-rex-prompt.txt", &capture());

    // Busy: a 25 s ping allowed from the rail keeps it working (the harness blocks a bare sleep).
    wait("idle again", 30, || claude_hook::prompt(&home, &to, "Use the Bash tool to run exactly: ping -c 25 127.0.0.1").ok());
    let (_, reply, summary) = wait("the ping ask", 90, || ask_in(&board, &rexdir).filter(|(_, _, s)| s.contains("ping")));
    server.answer(&reply, &Answer::Allow).unwrap();
    answer_twins(&board, &server, &rexdir, &summary, &Answer::Allow);
    let refused = wait("a refusal while busy", 20, || match claude_hook::prompt(&home, &to, "this must not be typed") {
        Err(ReplyError::Failed(m)) if m == claude_hook::BUSY => Some(m),
        _ => None,
    });
    let state = board.lock().unwrap().get(&to.key()).map(|s| s.state());
    assert!(!capture().contains("this must not be typed"));
    note(format!("busy: prompt refused with `{refused}` while the ping runs (row {state:?}); the text never reached the terminal"));
    assert_ne!(state, Some(State::Idle));
    save("e2e-6b-rex-busy.txt", &capture());

    save("e2e-steps.txt", &log);
    drop(lab);
    assert_eq!(hooks_running(&bin), 0, "no hook left behind");
}

fn work_file(dir: &Path, name: &str) -> Option<()> {
    dir.join(name).exists().then_some(())
}
