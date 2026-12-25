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

/// Logs each start in the folder's `starts`, then answers with its `agents.json`, or hangs while
/// the folder has a `hang` file.
const FAKE: &str = r#"#!/bin/sh
d="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
echo x >> "$d/starts"
[ -e "$d/hang" ] && exec /bin/sleep 60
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
fn a_folder_that_keeps_hanging_is_not_read_again_at_once_when_its_files_change() {
    let Some(home) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let home = std::env::temp_dir().join(format!("ward-claude-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin/claude"), FAKE).unwrap();
        std::fs::set_permissions(home.join("bin/claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_folder_that_keeps_hanging_is_not_read_again_at_once_when_its_files_change", "--nocapture"])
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
    // Never the real sessions, nor the real `claude`.
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    assert!(home.starts_with(std::env::temp_dir()), "{home:?} is not a throwaway folder");
    assert_eq!(feeds::find_on_path("claude"), Some(home.join("bin/claude")));
    let (hangs, healthy) = (home.join(".claude"), home.join(".claude-work"));
    session(&hangs, "s1", None);
    session(&healthy, "s2", None);

    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    let sink: feeds::Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), feeds::now_ms()));
    feeds::start(sink, &[Tool::Claude], false);
    let row = |id: &str| board.lock().unwrap().get(&Key::new(Tool::Claude, id)).cloned();
    let starts = |dir: &Path| std::fs::read_to_string(dir.join("starts")).unwrap_or_default().lines().count();
    wait_for("both folders' sessions", || row("s1").is_some() && row("s2").is_some());

    std::fs::write(hangs.join("hang"), "").unwrap();
    session(&hangs, "s1", Some("permission prompt"));
    wait_for("the first hang to end", || board.lock().unwrap().partial(Tool::Claude).is_some());
    let hung = starts(&hangs);
    session(&hangs, "s1", None);
    wait_for("the second hang to start", || starts(&hangs) == hung + 1);

    // Both folders change; the feed sees it when this hang ends.
    session(&hangs, "s1", Some("input needed"));
    session(&healthy, "s2", Some("permission prompt"));
    wait_for("the healthy folder's ask", || row("s2").is_some_and(|s| s.top_ask().is_some()));
    assert_eq!(starts(&hangs), hung + 1, "its next read waits");
    assert!(row("s1").is_some_and(|s| s.stale), "its row stays, stale");
    assert!(board.lock().unwrap().partial(Tool::Claude).is_some(), "with the note");
}
