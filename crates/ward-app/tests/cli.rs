//! The `ward` command line. How it fails: a help flag or a typo after a command falls through
//! to the live rail, so the terminal hangs with the rail open instead of printing help.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `ward args…`'s exit code, stdout and stderr, or `None` if it still ran after 10 seconds (the
/// rail opened).
fn ward(args: &[&str]) -> Option<(i32, String, String)> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ward"))
        .args(args)
        .env("WARD_CLAUDE_SOCKET", std::env::temp_dir().join("ward-cli-test-no.sock"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    Some((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned()))
}

#[test]
fn help_after_any_command_prints_the_usage() {
    for args in [&["--help"][..], &["-h"], &["help"], &["try", "--help"], &["login-item", "--help"], &["audit", "--help"], &["doctor", "-h"], &["claude-hook", "--help"]] {
        let (code, out, _) = ward(args).unwrap_or_else(|| panic!("{args:?} opened the rail"));
        assert_eq!(code, 0, "{args:?}");
        assert!(out.contains("usage:") && out.contains("ward doctor"), "{args:?}: {out}");
    }
}

#[test]
fn an_unknown_command_says_so_and_exits_2() {
    for args in [&["tyr"][..], &["try", "now"], &["login-item"], &["login-item", "maybe"], &["hook", "opencode"]] {
        let (code, _, err) = ward(args).unwrap_or_else(|| panic!("{args:?} opened the rail"));
        assert_eq!(code, 2, "{args:?}");
        assert!(err.contains("usage:"), "{args:?}: {err}");
    }
}
