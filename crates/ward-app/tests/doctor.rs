//! `ward doctor` on a Mac with no agent tool set up: an empty HOME and a PATH with only the
//! system folders. How it fails: a tool the user does not use reads as something to fix, so a
//! one-tool user never sees "Nothing to fix." and the command exits 1.
//!
//! macOS only: the terminals check looks for Mac apps (Ghostty, Rex), so it is always a fix
//! elsewhere.
#![cfg(target_os = "macos")]

use std::process::Command;

fn doctor(home: &std::path::Path) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ward"))
        .arg("doctor")
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("WARD_CLAUDE_SOCKET", home.join("no.sock"))
        .output()
        .unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The OpenCode CLI where the rail looks for it beyond PATH (a GUI app gets a short PATH).
fn opencode_installed() -> bool {
    ["/opt/homebrew/bin/opencode", "/usr/local/bin/opencode"].iter().any(|p| std::path::Path::new(p).is_file())
}

#[test]
fn a_mac_with_no_agent_tool_set_up_has_nothing_to_fix_and_exits_0() {
    let home = std::env::temp_dir().join(format!("ward-doctor-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let (code, out) = doctor(&home);
    eprintln!("{out}");
    assert!(out.contains("--   Claude hook"), "Claude Code is not set up: a note: {out}");
    assert!(!out.contains("FIX  Claude") && !out.contains("FIX  T3") && !out.contains("FIX  terminals"), "{out}");
    if opencode_installed() {
        // This Mac has the OpenCode CLI, so its stopped service stays a fix.
        assert!(out.contains("FIX  OpenCode") && out.ends_with("1 thing to fix.\n"), "{out}");
        assert_eq!(code, 1);
    } else {
        assert!(out.ends_with("Nothing to fix.\n"), "{out}");
        assert_eq!(code, 0);
    }

    // A user of Claude Code (its config folder exists) still gets the hook's fix.
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let (code, out) = doctor(&home);
    assert!(out.contains("FIX  Claude hook"), "{out}");
    assert_eq!(code, 1);
    let _ = std::fs::remove_dir_all(&home);
}
