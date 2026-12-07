//! Board failure modes: wrong order, idle clutter, done rows that never leave, stale data that
//! looks live, and a "next decision" that lands on the wrong session.

use ward_core::{Ask, AskKind, Base, Board, DONE_TTL_MS, Health, Jump, Key, Session, State, Tool};

fn session(tool: Tool, id: &str, base: Base, since: u64) -> Session {
    Session::new(Key::new(tool, id), id, "/repo", base, since, Jump::None)
}

fn with_ask(mut s: Session, kind: AskKind, since: u64) -> Session {
    s.asks.push(Ask { id: format!("{}-ask", s.key.id), kind, summary: "bash: ls".into(), since, live: false, reply: None });
    s
}

fn ids(board: &Board, now: u64) -> Vec<String> {
    board.rows(now).iter().map(|s| s.key.id.clone()).collect()
}

#[test]
fn rows_put_waiting_oldest_first_then_errors_running_and_newest_done() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "done-old", Base::Done, 10));
    b.upsert(session(Tool::OpenCode, "done-new", Base::Done, 50));
    b.upsert(session(Tool::Claude, "run", Base::Running, 20));
    b.upsert(session(Tool::Claude, "err", Base::Error, 30));
    b.upsert(with_ask(session(Tool::OpenCode, "ask-new", Base::Running, 5), AskKind::Approval, 40));
    b.upsert(with_ask(session(Tool::Claude, "ask-old", Base::Running, 5), AskKind::Input, 15));
    assert_eq!(ids(&b, 60), ["ask-old", "ask-new", "err", "run", "done-new", "done-old"]);
}

#[test]
fn idle_sessions_are_hidden_and_not_counted() {
    let mut b = Board::default();
    b.upsert(session(Tool::Claude, "idle", Base::Idle, 1));
    assert!(b.rows(2).is_empty());
    assert_eq!(b.attention(), 0);
}

#[test]
fn done_rows_leave_after_the_ttl() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "d", Base::Done, 1_000));
    assert_eq!(ids(&b, 1_000 + DONE_TTL_MS - 1), ["d"]);
    assert!(ids(&b, 1_000 + DONE_TTL_MS).is_empty());
}

#[test]
fn dismiss_clears_done_and_error_but_never_a_waiting_session() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "d", Base::Done, 1));
    b.upsert(session(Tool::OpenCode, "e", Base::Error, 1));
    b.upsert(with_ask(session(Tool::OpenCode, "w", Base::Running, 1), AskKind::Approval, 1));
    for id in ["d", "e", "w"] {
        b.dismiss(&Key::new(Tool::OpenCode, id));
    }
    assert_eq!(ids(&b, 2), ["w"]);
}

#[test]
fn a_down_feed_marks_only_its_own_sessions_stale() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "oc", Base::Running, 1));
    b.upsert(session(Tool::Claude, "cc", Base::Running, 1));
    b.set_health(Tool::OpenCode, Health::Down { since: 5, reason: "connection refused".into() });
    let stale: Vec<_> = b.rows(6).iter().map(|s| (s.key.id.clone(), s.stale)).collect();
    assert!(stale.contains(&("oc".to_string(), true)));
    assert!(stale.contains(&("cc".to_string(), false)));
}

#[test]
fn a_session_added_while_its_feed_is_down_is_stale_and_recovery_clears_it() {
    let mut b = Board::default();
    b.set_health(Tool::Claude, Health::Down { since: 1, reason: "x".into() });
    b.upsert(session(Tool::Claude, "cc", Base::Running, 2));
    assert!(b.rows(3)[0].stale);
    b.set_health(Tool::Claude, Health::Live { since: 4 });
    assert!(!b.rows(5)[0].stale);
}

#[test]
fn next_decision_is_the_oldest_waiting_session() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "err", Base::Error, 1));
    b.upsert(with_ask(session(Tool::OpenCode, "new", Base::Running, 1), AskKind::Approval, 30));
    b.upsert(with_ask(session(Tool::Claude, "old", Base::Running, 1), AskKind::Input, 10));
    assert_eq!(b.next_decision().map(|s| s.key.id.as_str()), Some("old"));
}

#[test]
fn next_decision_is_none_when_nothing_waits() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "err", Base::Error, 1));
    assert!(b.next_decision().is_none());
}

#[test]
fn attention_counts_waiting_and_errors_only() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "run", Base::Running, 1));
    b.upsert(session(Tool::OpenCode, "done", Base::Done, 1));
    b.upsert(session(Tool::OpenCode, "err", Base::Error, 1));
    b.upsert(with_ask(session(Tool::Claude, "w", Base::Running, 1), AskKind::Input, 1));
    assert_eq!(b.attention(), 2);
}

#[test]
fn approval_outranks_input_in_the_derived_state() {
    let s = with_ask(with_ask(session(Tool::OpenCode, "s", Base::Running, 1), AskKind::Input, 1), AskKind::Approval, 2);
    assert_eq!(s.state(), State::NeedsApproval);
    assert_eq!(s.waiting_since(), Some(1));
}

/// oc-old waits longest but its feed is down; cc-new waits on a live feed.
fn board_with_a_down_feed() -> Board {
    let mut b = Board::default();
    b.upsert(with_ask(session(Tool::OpenCode, "oc-old", Base::Running, 1), AskKind::Approval, 5));
    b.upsert(session(Tool::OpenCode, "oc-err", Base::Error, 1));
    b.upsert(with_ask(session(Tool::Claude, "cc-new", Base::Running, 1), AskKind::Input, 40));
    b.upsert(session(Tool::Claude, "cc-err", Base::Error, 1));
    b.set_health(Tool::OpenCode, Health::Down { since: 50, reason: "x".into() });
    b
}

#[test]
fn attention_skips_rows_from_a_down_feed() {
    assert_eq!(board_with_a_down_feed().attention(), 2, "cc-new and cc-err only");
}

#[test]
fn stale_waits_counts_only_waiting_rows_from_a_down_feed() {
    let b = board_with_a_down_feed();
    assert_eq!(b.stale_waits(), 1, "oc-old; a stale error is not a wait");
    let mut b = b;
    b.set_health(Tool::OpenCode, Health::Live { since: 60 });
    assert_eq!(b.stale_waits(), 0);
    assert_eq!(b.attention(), 4);
}

#[test]
fn next_decision_prefers_a_live_wait_over_an_older_stale_one() {
    let b = board_with_a_down_feed();
    assert_eq!(b.next_decision().map(|s| s.key.id.as_str()), Some("cc-new"));
}

#[test]
fn next_decision_falls_back_to_the_oldest_stale_wait_when_none_is_live() {
    let mut b = board_with_a_down_feed();
    b.set_health(Tool::Claude, Health::Down { since: 50, reason: "x".into() });
    let next = b.next_decision().expect("a stale wait is still a decision");
    assert_eq!(next.key.id, "oc-old");
    assert!(next.stale);
}

#[test]
fn a_dismissed_failure_is_not_counted_and_a_new_ask_on_it_shows() {
    let mut b = Board::default();
    b.upsert(session(Tool::OpenCode, "e", Base::Error, 1));
    let key = Key::new(Tool::OpenCode, "e");
    b.dismiss(&key);
    assert_eq!(b.attention(), 0);
    b.get_mut(&key).unwrap().asks.push(Ask { id: "q".into(), kind: AskKind::Input, summary: "which?".into(), since: 2, live: false, reply: None });
    assert_eq!(ids(&b, 3), ["e"]);
    assert_eq!(b.attention(), 1);
}

/// OpenCode's TUI inside Rex reports through Rex's status protocol too. With the OpenCode feed
/// live, that Rex record is the same session seen twice; without it, the Rex record is all the
/// rail has.
#[test]
fn an_opencode_tui_reporting_through_rex_shows_once_while_the_opencode_feed_is_live() {
    let mut b = Board::default();
    b.set_health(Tool::OpenCode, Health::Live { since: 0 });
    b.set_health(Tool::Rex, Health::Live { since: 0 });
    b.upsert(with_ask(session(Tool::OpenCode, "ses_1", Base::Running, 0), AskKind::Approval, 1));
    let mut echo = with_ask(session(Tool::Rex, "block:a#", Base::Running, 0), AskKind::Input, 1);
    echo.app = Some("opencode".into());
    b.upsert(echo);
    let mut other = session(Tool::Rex, "block:b#", Base::Running, 0);
    other.app = Some("cargo".into());
    b.upsert(other);
    assert_eq!(ids(&b, 10), ["ses_1", "block:b#"]);

    b.set_health(Tool::OpenCode, Health::Off { reason: "turned off".into() });
    assert!(ids(&b, 10).contains(&"block:a#".to_owned()), "with no OpenCode feed, the Rex record shows");
}
