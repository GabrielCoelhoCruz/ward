//! Why a feed is empty or broken, and the fix the rail shows for it.
//!
//! Ways each feed fails:
//! - OpenCode: no service file (the service never ran); a file that is not JSON or has no url;
//!   the url refuses the connection; it does not answer in time; it rejects the password (401,
//!   403); it answers another HTTP error; the event stream closes (a reconnect, no fix).
//! - Claude Code: `claude` is not on PATH; `claude agents` fails, hangs or prints no JSON.
//! - Rex: not installed; its server not running (normal: hidden); any other failure (stale).

use ward_core::problem::{self, Unreachable};
use ward_core::{Board, Health, Problem, Tool};

#[test]
fn a_missing_opencode_service_names_the_command_that_starts_it() {
    let p = problem::opencode_no_service();
    assert_eq!(p.what, "OpenCode's background service is not running");
    assert_eq!(p.fix.as_deref(), Some("Run opencode service start, or open the OpenCode TUI (v2.4+)"));
}

#[test]
fn an_unreachable_service_says_how_and_where_and_how_to_restart_it() {
    let at = "http://127.0.0.1:4096";
    let cases = [
        (Unreachable::Refused, "OpenCode's service at 127.0.0.1:4096 refused the connection"),
        (Unreachable::TimedOut, "OpenCode's service at 127.0.0.1:4096 did not answer"),
        (Unreachable::Unauthorized, "OpenCode's service at 127.0.0.1:4096 rejected the rail's password"),
        (Unreachable::Status(500), "OpenCode's service at 127.0.0.1:4096 answered HTTP 500"),
    ];
    for (why, what) in cases {
        let p = problem::opencode_unreachable(at, why);
        assert_eq!(p.what, what);
        assert_eq!(p.fix.as_deref(), Some("Run opencode service restart"));
    }
}

#[test]
fn the_service_address_never_carries_credentials_or_a_path() {
    let p = problem::opencode_unreachable("http://opencode:secret@127.0.0.1:4096/api", Unreachable::Refused);
    assert!(!p.what.contains("secret") && !p.what.contains("opencode:"), "{}", p.what);
    assert!(p.what.contains("127.0.0.1:4096 "), "{}", p.what);
}

#[test]
fn a_broken_service_file_asks_for_a_restart() {
    let p = problem::opencode_bad_service_file();
    assert_eq!(p.what, "OpenCode's service file cannot be read");
    assert_eq!(p.fix.as_deref(), Some("Run opencode service restart"));
}

#[test]
fn a_missing_claude_or_rex_names_how_to_install_it_or_turn_the_feed_off() {
    let claude = problem::claude_missing();
    assert_eq!(claude.what, "claude is not on PATH");
    assert_eq!(claude.fix.as_deref(), Some("Install Claude Code, or start the rail with --feeds opencode,rex"));
    let rex = problem::rex_missing();
    assert_eq!(rex.what, "Rex is not installed");
    assert_eq!(rex.fix.as_deref(), Some("Install Rex (superlogical.com/rex), or start the rail with --feeds opencode,claude"));
}

#[test]
fn a_plain_reason_has_no_fix() {
    let p: Problem = "event stream closed".into();
    assert_eq!((p.what.as_str(), p.fix), ("event stream closed", None));
    assert_eq!(Problem::from(String::from("x")).to_string(), "x");
}

#[test]
fn the_board_lists_only_feed_problems_the_user_can_fix() {
    let mut b = Board::default();
    b.set_health(Tool::OpenCode, Health::Down { since: 1, reason: problem::opencode_no_service() });
    b.set_health(Tool::Claude, Health::Off { reason: "turned off with --feeds".into() });
    b.set_health(Tool::Rex, Health::Off { reason: problem::rex_missing() });
    let tools: Vec<Tool> = b.problems().into_iter().map(|(t, _)| t).collect();
    assert_eq!(tools, [Tool::OpenCode, Tool::Rex]);
    b.set_health(Tool::OpenCode, Health::Down { since: 1, reason: "event stream closed".into() });
    b.set_health(Tool::Rex, Health::Live { since: 2 });
    assert!(b.problems().is_empty(), "a reconnect and a live feed need nothing from the user");
}
