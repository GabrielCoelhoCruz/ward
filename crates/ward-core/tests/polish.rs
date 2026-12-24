//! Failure modes of the one-line summary on a finished OpenCode session and of the daily wait
//! log: a summary that shows markdown or a whole report, one from a tool-call turn, one that
//! stays when the session works again; a wait counted for an ask whose start the rail never saw,
//! or for an ask that went away unanswered; yesterday's waits counted today; a wrong median.

use ward_core::opencode::{self, brief, last_brief};
use ward_core::{Board, Key, State, Tool, WaitLog};
use serde_json::json;

const SES: &str = "ses_test1";

fn key() -> Key {
    Key::new(Tool::OpenCode, SES)
}

fn ev(kind: &str, data: serde_json::Value) -> String {
    format!("data: {}", json!({ "id": "evt_x", "type": kind, "created": 1, "data": data }))
}

fn feed(b: &mut Board, lines: &[String], now: u64) {
    for l in lines {
        opencode::apply_line(b, l, now);
    }
}

// ---------------------------------------------------------------- brief

#[test]
fn a_report_gives_its_first_sentence() {
    let text = "The report is complete at 1,423 words, with every claim backed by a file path.\n\n## Result\n\n**File:** `/tmp/reports/security.md`";
    assert_eq!(brief(text).as_deref(), Some("The report is complete at 1,423 words, with every claim backed by a file path."));
}

#[test]
fn the_sentence_ends_at_the_first_stop_and_keeps_its_mark() {
    assert_eq!(brief("Bumped wgpu to 27; all rune-render tests pass. Then I cleaned up.").as_deref(), Some("Bumped wgpu to 27; all rune-render tests pass."));
    assert_eq!(brief("Is it done? Yes.").as_deref(), Some("Is it done?"));
    assert_eq!(brief("Done! Next I would add a test.").as_deref(), Some("Done!"));
    // A dot inside a number or a path is no sentence end.
    assert_eq!(brief("Moved to v2.4.4 in opencode.rs").as_deref(), Some("Moved to v2.4.4 in opencode.rs"));
}

#[test]
fn a_label_heading_gives_way_to_the_text_under_it() {
    let text = "## Summary\n\nFixed the **flaky** reconnect test in `feeds.rs`. It now waits for the stream.";
    assert_eq!(brief(text).as_deref(), Some("Fixed the flaky reconnect test in feeds.rs."));
    // A heading with nothing under it is all there is.
    assert_eq!(brief("# Release notes drafted").as_deref(), Some("Release notes drafted"));
}

#[test]
fn a_list_gives_its_first_item_without_the_marker() {
    assert_eq!(brief("- Added `WaitLog` with a median\n- Wrote tests").as_deref(), Some("Added WaitLog with a median"));
    assert_eq!(brief("1. Ran __cargo test__\n2. Fixed clippy").as_deref(), Some("Ran cargo test"));
    assert_eq!(brief("* Linked [the PR](https://example.com/pr/1) in the README").as_deref(), Some("Linked the PR in the README"));
}

#[test]
fn text_with_no_sentence_end_is_cut_at_the_line_and_at_the_length_limit() {
    assert_eq!(brief("Bumped wgpu to 27\nall tests pass").as_deref(), Some("Bumped wgpu to 27"));
    assert_eq!(brief("   spaced    out\ttext   ").as_deref(), Some("spaced out text"));
    let long = "word ".repeat(60);
    let cut = brief(&long).expect("a brief");
    assert!(cut.chars().count() <= 110, "{cut}");
    assert!(cut.ends_with('…') && !cut.ends_with(" …"), "{cut}");
    assert!(cut.starts_with("word word"), "{cut}");
}

#[test]
fn empty_or_blank_text_has_no_brief() {
    assert_eq!(brief(""), None);
    assert_eq!(brief("  \n\n  "), None);
    assert_eq!(brief("## \n``"), None);
}

#[test]
fn the_brief_comes_from_the_newest_finished_answer_not_a_tool_call_turn() {
    // Newest first, as `GET /api/session/{id}/message` returns them.
    let messages = json!({ "data": [
        { "type": "assistant", "finish": "tool-calls", "content": [{ "type": "reasoning", "text": "Let me check." }, { "type": "tool" }] },
        { "type": "assistant", "finish": "stop", "content": [{ "type": "reasoning", "text": "Thinking." }, { "type": "text", "text": "All 12 tests pass. Details below." }] },
        { "type": "assistant", "finish": "stop", "content": [{ "type": "text", "text": "An older answer." }] },
    ], "cursor": {} });
    assert_eq!(last_brief(&messages).as_deref(), Some("All 12 tests pass."));
    assert_eq!(last_brief(&json!({ "data": [{ "type": "assistant", "finish": "tool-calls", "content": [] }] })), None);
    assert_eq!(last_brief(&json!({ "error": "x" })), None);
}

#[test]
fn a_done_session_takes_its_summary_and_loses_it_when_it_works_again() {
    let mut b = Board::default();
    let messages = json!({ "data": [{ "type": "assistant", "finish": "stop", "content": [{ "type": "text", "text": "Fixed it. More text." }] }] });
    feed(&mut b, &[ev("session.execution.started", json!({ "sessionID": SES }))], 1);
    // A summary that lands while the session still runs is not shown.
    opencode::apply_summary(&mut b, SES, &messages);
    assert_eq!(b.get(&key()).unwrap().summary, None);

    feed(&mut b, &[ev("session.execution.succeeded", json!({ "sessionID": SES }))], 2);
    opencode::apply_summary(&mut b, SES, &messages);
    assert_eq!(b.get(&key()).unwrap().summary.as_deref(), Some("Fixed it."));

    feed(&mut b, &[ev("session.execution.started", json!({ "sessionID": SES }))], 3);
    assert_eq!(b.get(&key()).unwrap().state(), State::Running);
    assert_eq!(b.get(&key()).unwrap().summary, None);
}

#[test]
fn sessions_that_finished_while_the_feed_was_away_are_listed_for_a_summary() {
    let mut b = Board::default();
    let started = |id: &str| ev("session.execution.started", json!({ "sessionID": id }));
    feed(&mut b, &[started("ses_a"), started("ses_b")], 1);
    opencode::reconcile(&mut b, &json!({ "data": { "ses_b": { "type": "running" } } }), &[], 5);
    assert_eq!(opencode::done_without_summary(&b), vec!["ses_a".to_owned()]);
}

// ---------------------------------------------------------------- answered waits

fn asked(id: &str) -> String {
    ev("permission.asked", json!({ "id": id, "sessionID": SES, "action": "bash", "resources": ["ls"] }))
}

fn replied(id: &str) -> String {
    ev("permission.replied", json!({ "sessionID": SES, "requestID": id, "reply": "once" }))
}

#[test]
fn an_ask_seen_arriving_and_then_answered_reports_its_wait_once() {
    let mut b = Board::default();
    feed(&mut b, &[asked("per_1")], 1_000);
    let form = json!({ "id": "frm_1", "sessionID": SES, "title": "Questions", "fields": [] });
    feed(&mut b, &[ev("form.created", json!({ "form": form }))], 2_000);
    feed(&mut b, &[replied("per_1")], 39_000);
    feed(&mut b, &[ev("form.replied", json!({ "sessionID": SES, "id": "frm_1" }))], 7_000);
    assert_eq!(b.take_answered(), vec![38_000, 5_000]);
    assert_eq!(b.take_answered(), Vec::<u64>::new(), "taken once");
}

#[test]
fn an_ask_found_at_a_resync_or_cancelled_reports_no_wait() {
    let mut b = Board::default();
    let active = json!({ "data": { SES: { "type": "running" } } });
    let details = vec![opencode::Detail {
        info: json!({ "data": { "id": SES, "title": "t", "location": { "directory": "/w" } } }),
        permissions: json!({ "data": [{ "id": "per_old", "sessionID": SES, "action": "bash", "resources": [] }] }),
        forms: json!({ "data": [] }),
    }];
    opencode::reconcile(&mut b, &active, &details, 1_000);
    feed(&mut b, &[replied("per_old")], 9_000);

    let form = json!({ "id": "frm_1", "sessionID": SES, "title": "Questions", "fields": [] });
    feed(&mut b, &[ev("form.created", json!({ "form": form })), ev("form.cancelled", json!({ "sessionID": SES, "id": "frm_1" }))], 9_500);
    assert_eq!(b.take_answered(), Vec::<u64>::new());
}

#[test]
fn a_live_ask_keeps_its_start_through_a_resync() {
    let mut b = Board::default();
    feed(&mut b, &[asked("per_1")], 1_000);
    let active = json!({ "data": { SES: { "type": "running" } } });
    let details = vec![opencode::Detail {
        info: json!({ "data": { "id": SES, "title": "t", "location": { "directory": "/w" } } }),
        permissions: json!({ "data": [{ "id": "per_1", "sessionID": SES, "action": "bash", "resources": [] }] }),
        forms: json!({ "data": [] }),
    }];
    opencode::reconcile(&mut b, &active, &details, 5_000);
    feed(&mut b, &[replied("per_1")], 11_000);
    assert_eq!(b.take_answered(), vec![10_000]);
}

// ---------------------------------------------------------------- WaitLog

const DAY: u32 = 20261205;

#[test]
fn an_empty_log_has_no_count_and_no_median() {
    let log = WaitLog::default();
    assert_eq!(log.count(DAY), 0);
    assert_eq!(log.median(DAY), None);
}

#[test]
fn the_median_of_an_odd_count_is_the_middle_wait() {
    let mut log = WaitLog::default();
    for w in [40_000, 5_000, 12_000] {
        log.record(DAY, w);
    }
    assert_eq!(log.count(DAY), 3);
    assert_eq!(log.median(DAY), Some(12_000));
}

#[test]
fn the_median_of_an_even_count_is_the_mean_of_the_two_middle_waits() {
    let mut log = WaitLog::default();
    for w in [9_000, 1_000, 30_000, 4_000] {
        log.record(DAY, w);
    }
    assert_eq!(log.median(DAY), Some(6_500));
}

#[test]
fn the_median_of_two_huge_waits_does_not_overflow() {
    let mut log = WaitLog::default();
    for w in [u64::MAX, u64::MAX - 2] {
        log.record(DAY, w);
    }
    assert_eq!(log.median(DAY), Some(u64::MAX - 1));
}

#[test]
fn a_new_day_starts_a_new_log_and_yesterday_reads_empty_today() {
    let mut log = WaitLog::default();
    log.record(DAY, 3_000);
    log.record(DAY, 5_000);
    assert_eq!(log.count(DAY + 1), 0, "yesterday's log reads empty on the next day");
    assert_eq!(log.median(DAY + 1), None);
    log.record(DAY + 1, 60_000);
    assert_eq!(log.count(DAY + 1), 1);
    assert_eq!(log.median(DAY + 1), Some(60_000));
    assert_eq!(log.count(DAY), 0, "the old day is gone");
}

#[test]
fn the_log_survives_a_round_trip_and_a_broken_file_starts_fresh() {
    let mut log = WaitLog::default();
    log.record(DAY, 3_000);
    log.record(DAY, 8_000);
    let back = WaitLog::from_json(&log.to_json());
    assert_eq!(back, log);
    for broken in ["", "{", "[]", r#"{"day":"x","waits":[1]}"#, r#"{"day":20261205,"waits":["a"]}"#] {
        assert_eq!(WaitLog::from_json(broken), WaitLog::default(), "{broken}");
    }
}
