//! The Claude Code feed with several config folders, through its real loop and a fake `claude`.
//! The feed finds both through `HOME` and `PATH`, so the test runs itself again in a process with
//! a throwaway home.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use ward_app::feeds;
use ward_core::{Board, Key, Tool};

/// Answers with the folder's `agents.json`. While the folder has a `hang` file it says it started
/// (`hung`), then waits for the file to go.
const FAKE: &str = r#"#!/bin/sh
d="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
[ -e "$d/hang" ] && : > "$d/hung"
while [ -e "$d/hang" ]; do /bin/sleep 0.05; done
exec /bin/cat "$d/agents.json"
"#;

const CHILD: &str = "WARD_TEST_CLAUDE_DIRS_HOME";

/// Puts one session in `dir`, waiting for `ask` when there is one.
fn session(dir: &Path, id: &str, ask: Option<&str>) {
    std::fs::create_dir_all(dir.join("sessions")).unwrap();
    let status = if ask.is_some() { "waiting" } else { "busy" };
    let listed = json!([{ "sessionId": id, "cwd": "/w", "kind": "interactive", "pid": 1, "status": status, "waitingFor": ask }]);
    std::fs::write(dir.join("agents.json"), listed.to_string()).unwrap();
    std::fs::write(dir.join("sessions/1.json"), json!({ "sessionId": id, "status": status, "entrypoint": "cli" }).to_string()).unwrap();
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "waited 60 s for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_ask_shows_while_another_folder_s_read_still_hangs() {
    let Some(home) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let home = std::env::temp_dir().join(format!("ward-claude-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin/claude"), FAKE).unwrap();
        std::fs::set_permissions(home.join("bin/claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "an_ask_shows_while_another_folder_s_read_still_hangs", "--nocapture"])
            .env(CHILD, &home)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", home.join("bin").display()))
            .env_remove("CLAUDE_CONFIG_DIR")
            .output()
            .unwrap();
        std::fs::remove_dir_all(&home).ok();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    };
    let (hangs, healthy) = (home.join(".claude"), home.join(".claude-work"));
    session(&hangs, "s1", None);
    session(&healthy, "s2", None);

    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    // Whether the other folder had failed when the ask first showed: past its deadline, a read
    // that hangs fails, and the feed says so.
    let failed_then = Arc::new(Mutex::new(None));
    let seen = failed_then.clone();
    let sink: feeds::Sink = Arc::new(move |change| {
        let mut b = b.lock().unwrap();
        change(&mut b, feeds::now_ms());
        if b.get(&Key::new(Tool::Claude, "s2")).is_some_and(|s| s.top_ask().is_some()) {
            seen.lock().unwrap().get_or_insert(b.partial(Tool::Claude).is_some());
        }
    });
    feeds::start(sink, &[Tool::Claude], false);
    let has = |id: &str| board.lock().unwrap().get(&Key::new(Tool::Claude, id)).is_some();
    wait_for("both folders' sessions", || has("s1") && has("s2"));

    std::fs::write(hangs.join("hang"), "").unwrap();
    session(&hangs, "s1", Some("permission prompt"));
    wait_for("the read that hangs to start", || hangs.join("hung").exists());
    session(&healthy, "s2", Some("permission prompt"));
    wait_for("the healthy folder's ask", || failed_then.lock().unwrap().is_some());
    assert_eq!(*failed_then.lock().unwrap(), Some(false), "the ask came while the other read still ran, not after it passed its deadline");
    assert!(has("s1"), "the hanging folder keeps its row");

    // It recovers: its own ask shows too.
    std::fs::remove_file(hangs.join("hang")).unwrap();
    wait_for("the recovered folder's ask", || board.lock().unwrap().get(&Key::new(Tool::Claude, "s1")).is_some_and(|s| s.top_ask().is_some()));
}
