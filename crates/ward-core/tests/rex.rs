//! Rex feed failure modes: a status report shows the wrong state or ask, a removed or exited
//! record stays on the rail, a closed block or session leaves rows behind, a resync keeps rows
//! that are gone or resets a wait's start, the folder is missing, a Claude Code session shows
//! twice, and a pid maps to the wrong block. Fixtures are real captures from Rex 1.0.1-preview.1.

use ward_core::{AskKind, Base, Board, Health, Jump, Key, Session, State, Tool, rex};
use serde_json::{Value, json};

const EVENTS: &str = include_str!("fixtures/rex-events.jsonl");
const PROCESS: &str = include_str!("fixtures/rex-process.json");
const STATUS: &str = include_str!("fixtures/rex-program-status.json");

const SESSION: &str = "session:01a242cc-59ed-7dcf-bc0e-3cb0ce92681f";
const BLOCK: &str = "block:01a242cd-940b-757a-9991-5b73ff63c07b";

fn key(block: &str, id: &str) -> Key {
    Key::new(Tool::Rex, rex::record_key(block, id))
}

fn session_event(session: &str, event: Value) -> String {
    json!({ "type": "session_event", "payload": { "session_id": session, "event": event } }).to_string()
}

fn block_event(block: &str, name: &str, payload: Value) -> String {
    session_event(SESSION, json!({ "type": "block_event", "payload": { "block_id": block, "name": name, "payload": payload } }))
}

fn report(block: &str, id: &str, record: Value) -> String {
    block_event(block, "program_status_changed", json!({ "id": id, "record": record, "reason": "report" }))
}

fn apply(b: &mut Board, lines: &[String], now: u64) {
    for line in lines {
        rex::apply_line(b, line, now);
    }
}

fn state_of(b: &Board, block: &str, id: &str) -> Option<State> {
    b.get(&key(block, id)).map(Session::state)
}

#[test]
fn the_real_event_capture_ends_as_a_waiting_permission_with_the_block_folder() {
    let mut b = Board::default();
    for (i, line) in EVENTS.lines().enumerate() {
        rex::apply_line(&mut b, line, 1_000 + i as u64);
    }
    let rows = b.rows(2_000);
    assert_eq!(rows.len(), 1);
    let s = rows[0];
    assert_eq!(s.key, key(BLOCK, ""));
    assert_eq!(s.state(), State::NeedsApproval);
    assert_eq!(s.top_ask().map(|a| a.summary.as_str()), Some("shell: pnpm build"));
    // The blocked report has no title, so the row falls back to the app.
    assert_eq!(s.title, "probe");
    assert_eq!(s.app.as_deref(), Some("probe"));
    assert_eq!(s.dir, "/private/tmp/rail-rex-test");
    assert_eq!(s.pid, Some(8256));
    assert_eq!(s.jump, Jump::Rex { session: SESSION.into(), block: BLOCK.into() });
}

#[test]
fn a_working_report_runs_with_its_title() {
    let mut b = Board::default();
    let line = EVENTS.lines().find(|l| l.contains("\"state\":\"working\"")).unwrap();
    rex::apply_line(&mut b, line, 1);
    let s = b.get(&key(BLOCK, "")).unwrap();
    assert_eq!(s.state(), State::Running);
    assert_eq!(s.title, "rail probe");
}

#[test]
fn states_and_kinds_map_to_rail_states() {
    let cases = [
        (json!({ "state": "blocked", "kind": "permission", "msg": "rm -rf build" }), State::NeedsApproval, Some("rm -rf build")),
        (json!({ "state": "blocked", "kind": "question", "msg": "Which branch?" }), State::NeedsInput, Some("Which branch?")),
        (json!({ "state": "blocked", "kind": "auth", "msg": "GitHub token" }), State::NeedsInput, Some("GitHub token")),
        (json!({ "state": "blocked" }), State::NeedsInput, Some("needs you")),
        (json!({ "state": "blocked", "kind": "permission" }), State::NeedsApproval, Some("permission")),
        (json!({ "state": "working" }), State::Running, None),
        (json!({ "state": "done", "msg": "built" }), State::Done, None),
        (json!({ "state": "error", "msg": "exit 2" }), State::Error, None),
        (json!({ "state": "idle" }), State::Idle, None),
        (json!({ "state": "sleeping" }), State::Idle, None),
    ];
    for (record, want, summary) in cases {
        let mut b = Board::default();
        let mut record = record;
        record["app"] = json!("cargo");
        rex::apply_line(&mut b, &report(BLOCK, "", record.clone()), 1);
        let s = b.get(&key(BLOCK, "")).unwrap();
        assert_eq!(s.state(), want, "{record}");
        assert_eq!(s.top_ask().map(|a| a.summary.as_str()), summary, "{record}");
    }
}

#[test]
fn an_error_carries_its_message() {
    let mut b = Board::default();
    rex::apply_line(&mut b, &report(BLOCK, "", json!({ "state": "error", "app": "cargo", "msg": "exit status 101" })), 1);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().detail.as_deref(), Some("exit status 101"));
}

#[test]
fn the_title_falls_back_from_title_to_app_to_owner() {
    let mut b = Board::default();
    let owner = json!({ "pid": 7, "name": "make" });
    apply(
        &mut b,
        &[
            report(BLOCK, "a", json!({ "state": "working", "app": "cargo", "title": "build api", "owner": owner })),
            report(BLOCK, "b", json!({ "state": "working", "app": "cargo", "owner": owner })),
            report(BLOCK, "c", json!({ "state": "working", "owner": owner })),
        ],
        1,
    );
    let title = |id| b.get(&key(BLOCK, id)).unwrap().title.clone();
    assert_eq!([title("a"), title("b"), title("c")], ["build api", "cargo", "make"]);
}

#[test]
fn root_and_child_records_are_separate_rows() {
    let mut b = Board::default();
    apply(
        &mut b,
        &[
            report(BLOCK, "", json!({ "state": "idle", "app": "agent" })),
            report(BLOCK, "worker/1", json!({ "state": "blocked", "kind": "question", "app": "agent", "msg": "which db?" })),
        ],
        1,
    );
    assert_eq!(state_of(&b, BLOCK, ""), Some(State::Idle));
    assert_eq!(state_of(&b, BLOCK, "worker/1"), Some(State::NeedsInput));
    assert_eq!(b.rows(2).len(), 1);
}

#[test]
fn a_removed_record_leaves_the_rail() {
    let mut b = Board::default();
    apply(
        &mut b,
        &[
            report(BLOCK, "", json!({ "state": "done", "app": "cargo" })),
            report(BLOCK, "x", json!({ "state": "working", "app": "cargo" })),
            block_event(BLOCK, "program_status_removed", json!({ "ids": [""], "reason": "clear" })),
        ],
        1,
    );
    assert_eq!(state_of(&b, BLOCK, ""), None);
    assert_eq!(state_of(&b, BLOCK, "x"), Some(State::Running));
}

#[test]
fn an_exited_program_drops_working_and_blocked_but_keeps_done_and_error() {
    let mut b = Board::default();
    apply(
        &mut b,
        &[
            report(BLOCK, "w", json!({ "state": "working" })),
            report(BLOCK, "b", json!({ "state": "blocked", "kind": "permission" })),
            report(BLOCK, "d", json!({ "state": "done" })),
            report(BLOCK, "e", json!({ "state": "error" })),
            report("block:other", "w", json!({ "state": "working" })),
            block_event(BLOCK, "child_exited", json!({ "exit_code": 0 })),
        ],
        1,
    );
    assert_eq!(state_of(&b, BLOCK, "w"), None);
    assert_eq!(state_of(&b, BLOCK, "b"), None);
    assert_eq!(state_of(&b, BLOCK, "d"), Some(State::Done));
    assert_eq!(state_of(&b, BLOCK, "e"), Some(State::Error));
    assert_eq!(state_of(&b, "block:other", "w"), Some(State::Running), "another block keeps its rows");
}

#[test]
fn a_closed_block_and_a_destroyed_session_take_their_rows_away() {
    let mut b = Board::default();
    apply(
        &mut b,
        &[
            report(BLOCK, "", json!({ "state": "done" })),
            report("block:b2", "", json!({ "state": "error" })),
            session_event(SESSION, json!({ "type": "block_closed", "payload": { "block_id": BLOCK } })),
        ],
        1,
    );
    assert_eq!(state_of(&b, BLOCK, ""), None);
    assert_eq!(state_of(&b, "block:b2", ""), Some(State::Error));
    rex::apply_line(&mut b, &json!({ "type": "session_destroyed", "payload": { "session_id": SESSION } }).to_string(), 2);
    assert!(b.keys(Tool::Rex).is_empty());
}

#[test]
fn the_folder_follows_the_blocks_process_even_when_it_arrives_first() {
    let mut b = Board::default();
    let cwd = |dir: &str| json!({ "generation": 2, "foreground": { "pid": 9, "user_id": 501, "name": "zsh", "cwd": dir } });
    rex::apply_line(&mut b, &block_event(BLOCK, "process_changed", cwd("/code/api")), 1);
    rex::apply_line(&mut b, &report(BLOCK, "", json!({ "state": "working" })), 2);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().dir, "/code/api");
    rex::apply_line(&mut b, &block_event(BLOCK, "process_changed", cwd("/code/web")), 3);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().dir, "/code/web");
    // The foreground process left: keep the last known folder.
    rex::apply_line(&mut b, &block_event(BLOCK, "process_changed", json!({ "generation": 4, "foreground": null })), 4);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().dir, "/code/web");
}

#[test]
fn a_repeated_report_keeps_the_wait_start_and_a_new_ask_restarts_it() {
    let mut b = Board::default();
    let ask = |msg: &str| report(BLOCK, "", json!({ "state": "blocked", "kind": "permission", "msg": msg }));
    rex::apply_line(&mut b, &ask("rm a"), 100);
    rex::apply_line(&mut b, &ask("rm a"), 200);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().waiting_since(), Some(100));
    rex::apply_line(&mut b, &ask("rm b"), 300);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().waiting_since(), Some(300));
}

#[test]
fn broken_and_unrelated_lines_change_nothing() {
    let mut b = Board::default();
    for line in ["Error: interrupted", "", "{", r#"{"type":"client_left","payload":{"client_id":"c"}}"#] {
        rex::apply_line(&mut b, line, 1);
    }
    assert!(b.keys(Tool::Rex).is_empty());
}

fn snapshot_block(session: &str, block: &str, status: &str) -> rex::BlockSnapshot {
    rex::BlockSnapshot {
        session: session.into(),
        block: block.into(),
        process: serde_json::from_str(PROCESS).unwrap(),
        status: serde_json::from_str(status).unwrap(),
    }
}

#[test]
fn a_resync_from_the_real_snapshot_matches_the_event_stream() {
    let mut b = Board::default();
    rex::reconcile(&mut b, &[snapshot_block(SESSION, BLOCK, STATUS)], 5);
    let s = b.get(&key(BLOCK, "")).unwrap();
    assert_eq!(s.state(), State::NeedsApproval);
    assert_eq!(s.top_ask().map(|a| (a.kind, a.summary.as_str())), Some((AskKind::Approval, "shell: pnpm build")));
    assert_eq!(s.dir, "/private/tmp/rail-rex-test");
    assert_eq!(s.pid, Some(8256));
    assert_eq!(s.jump, Jump::Rex { session: SESSION.into(), block: BLOCK.into() });
}

#[test]
fn a_resync_drops_records_that_are_gone_and_keeps_a_known_wait_start() {
    let mut b = Board::default();
    apply(&mut b, &[report("block:gone", "", json!({ "state": "working" }))], 1);
    rex::reconcile(&mut b, &[snapshot_block(SESSION, BLOCK, STATUS)], 5);
    rex::reconcile(&mut b, &[snapshot_block(SESSION, BLOCK, STATUS)], 9);
    assert_eq!(state_of(&b, "block:gone", ""), None);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().waiting_since(), Some(5));
    rex::reconcile(&mut b, &[snapshot_block(SESSION, BLOCK, r#"{"records":[]}"#)], 10);
    assert!(b.keys(Tool::Rex).is_empty());
}

fn claude(pid: u32) -> Session {
    let jump = Jump::ClaudeSession { session: "cc".into(), cwd: "/code".into(), pid: Some(pid), config: None };
    let mut s = Session::new(Key::new(Tool::Claude, "cc"), "auth refactor", "/code", Base::Running, 1, jump);
    s.pid = Some(pid);
    s
}

#[test]
fn a_record_from_a_claude_code_process_hides_behind_the_native_row_and_lends_it_the_block() {
    let mut b = Board::default();
    b.upsert(claude(8256));
    for line in EVENTS.lines() {
        rex::apply_line(&mut b, line, 1);
    }
    let rows = b.rows(2);
    assert_eq!(rows.iter().map(|s| s.key.tool).collect::<Vec<_>>(), [Tool::Claude]);
    assert_eq!(b.attention(), 0, "the Claude row runs; the hidden Rex ask is not counted");
    assert!(b.next_decision().is_none());
    assert_eq!(b.jump(rows[0]), Jump::Rex { session: SESSION.into(), block: BLOCK.into() });
}

#[test]
fn a_record_from_another_process_shows_beside_the_native_row() {
    let mut b = Board::default();
    b.upsert(claude(42));
    for line in EVENTS.lines() {
        rex::apply_line(&mut b, line, 1);
    }
    assert_eq!(b.rows(2).len(), 2);
    let cc = b.get(&Key::new(Tool::Claude, "cc")).unwrap();
    assert!(matches!(b.jump(cc), Jump::ClaudeSession { .. }));
}

#[test]
fn a_down_rex_feed_marks_its_rows_stale_and_off_removes_them() {
    let mut b = Board::default();
    for line in EVENTS.lines() {
        rex::apply_line(&mut b, line, 1);
    }
    b.set_health(Tool::Rex, Health::Down { since: 2, reason: "event stream closed".into() });
    assert!(b.get(&key(BLOCK, "")).unwrap().stale);
    b.set_health(Tool::Rex, Health::Off { reason: "Rex server is not running".into() });
    assert!(b.rows(3).is_empty());
    assert_eq!((b.attention(), b.stale_waits()), (0, 0));
}

#[test]
fn cli_listings_parse_into_sessions_blocks_and_pids() {
    let ls = json!({ "sessions": [{ "session_id": "session:a", "label": "work" }, { "session_id": "session:b", "label": "" }] });
    assert_eq!(rex::sessions(&ls), [("session:a".to_owned(), "work".to_owned()), ("session:b".to_owned(), String::new())]);
    let blocks = json!({ "blocks": [{ "block_id": "block:1", "label": "shell" }, { "block_id": "block:2" }] });
    assert_eq!(rex::blocks(&blocks), ["block:1", "block:2"]);
    let process: Value = serde_json::from_str(PROCESS).unwrap();
    assert_eq!(rex::process_pids(&process), [8256]);
    let split = json!({ "child": { "pid": 10, "name": "zsh" }, "foreground": { "pid": 11, "name": "claude" } });
    assert_eq!(rex::process_pids(&split), [11, 10]);
    assert!(rex::process_pids(&json!({ "child": null, "foreground": null })).is_empty());
}

#[test]
fn a_pid_maps_to_the_block_that_runs_it_or_its_nearest_ancestor() {
    let blocks = vec![
        rex::BlockPids { session: "session:a".into(), block: "block:shell".into(), pids: vec![500] },
        rex::BlockPids { session: "session:b".into(), block: "block:agent".into(), pids: vec![700, 600] },
    ];
    let target = |chain: &[u32]| rex::block_for_chain(chain, &blocks);
    // The agent itself is the foreground process of a block.
    assert_eq!(target(&[700, 600, 1]), Some(Jump::Rex { session: "session:b".into(), block: "block:agent".into() }));
    // The agent runs under a shell that is a block's child.
    assert_eq!(target(&[900, 500, 1]), Some(Jump::Rex { session: "session:a".into(), block: "block:shell".into() }));
    assert_eq!(target(&[900, 1]), None);
}

#[test]
fn a_new_session_label_is_one_short_line() {
    assert_eq!(rex::session_label("auth refactor", "/code/api"), "auth refactor");
    assert_eq!(rex::session_label("  ", "/code/api/"), "api");
    assert_eq!(rex::session_label("a\nb", "/x"), "ab");
    assert_eq!(rex::session_label(&"x".repeat(80), "/x").len(), 40);
}

#[test]
fn a_record_seen_first_in_a_resync_keeps_the_time_rex_got_it() {
    // 2026-12-04T17:45:00.814922-03:00 is 20:45:00.814 UTC.
    let at = 1_796_417_100_814;
    let mut b = Board::default();
    rex::reconcile(&mut b, &[snapshot_block(SESSION, BLOCK, STATUS)], at + 600_000);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().waiting_since(), Some(at));
    // A time from the future (clock skew) or a bad one falls back to now.
    let mut b = Board::default();
    rex::apply_line(&mut b, &report(BLOCK, "", json!({ "state": "blocked", "updated_at": "2099-01-01T00:00:00Z" })), 50);
    rex::apply_line(&mut b, &report(BLOCK, "x", json!({ "state": "blocked", "updated_at": "yesterday" })), 50);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().waiting_since(), Some(50));
    assert_eq!(b.get(&key(BLOCK, "x")).unwrap().waiting_since(), Some(50));
}

#[test]
fn a_dismissed_record_stays_hidden_through_repeated_reports_until_it_works_again() {
    let mut b = Board::default();
    let done = report(BLOCK, "", json!({ "state": "done", "app": "cargo" }));
    apply(&mut b, std::slice::from_ref(&done), 1_000);
    b.dismiss(&key(BLOCK, ""));
    apply(&mut b, std::slice::from_ref(&done), 2_000);
    rex::reconcile(&mut b, &[snapshot_block(SESSION, BLOCK, r#"{"records":[{"id":"","state":"done","app":"cargo"}]}"#)], 3_000);
    assert!(b.rows(3_000).is_empty());
    apply(&mut b, &[report(BLOCK, "", json!({ "state": "working", "app": "cargo" }))], 4_000);
    assert_eq!(state_of(&b, BLOCK, ""), Some(State::Running));
    assert_eq!(b.rows(4_000).len(), 1);
    apply(&mut b, &[done], 5_000);
    assert_eq!(b.rows(5_000).len(), 1);
}

#[test]
fn a_rex_permission_has_no_reply_target() {
    let mut b = Board::default();
    apply(&mut b, &[report(BLOCK, "", json!({ "state": "blocked", "kind": "permission", "msg": "rm -rf build", "app": "cargo" }))], 1);
    assert_eq!(b.get(&key(BLOCK, "")).unwrap().top_ask().unwrap().reply, None, "the protocol is one-way");
}
