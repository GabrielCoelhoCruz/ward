//! Claude Code feed failure modes. The shape is the documented `claude agents --json --all`
//! output (https://code.claude.com/docs/en/agent-view, "List sessions as JSON").

use ward_core::{Board, Health, Jump, Key, State, Tool, claude};
use serde_json::json;

fn snap(b: &mut Board, v: serde_json::Value, now: u64) {
    claude::apply_snapshot(b, &v.to_string(), now).expect("valid snapshot");
}

fn interactive(session: &str, status: &str, waiting_for: Option<&str>) -> serde_json::Value {
    let mut v = json!({ "kind": "interactive", "cwd": "/work/app", "startedAt": 1, "pid": 42, "sessionId": session, "name": "auth refactor", "status": status });
    if let Some(w) = waiting_for {
        v["waitingFor"] = json!(w);
    }
    v
}

fn background(id: &str, state: &str, waiting_for: Option<&str>) -> serde_json::Value {
    let mut v = json!({ "kind": "background", "cwd": "/work/api", "startedAt": 1, "id": format!("short-{id}"), "sessionId": id, "state": state });
    if let Some(w) = waiting_for {
        v["waitingFor"] = json!(w);
        v["status"] = json!("waiting");
    }
    v
}

fn state_of(b: &Board, id: &str) -> Option<State> {
    b.get(&Key::new(Tool::Claude, id)).map(|s| s.state())
}

#[test]
fn background_states_map_to_rail_states() {
    let cases = [
        ("working", None, State::Running),
        ("blocked", Some("permission prompt"), State::NeedsApproval),
        ("blocked", Some("sandbox request"), State::NeedsApproval),
        ("blocked", Some("input needed"), State::NeedsInput),
        ("blocked", None, State::NeedsInput),
        ("done", None, State::Done),
        ("failed", None, State::Error),
        ("stopped", None, State::Idle),
    ];
    for (state, waiting, want) in cases {
        let mut b = Board::default();
        snap(&mut b, json!([background("bg1", state, waiting)]), 1);
        assert_eq!(state_of(&b, "bg1"), Some(want), "{state} {waiting:?}");
    }
}

#[test]
fn interactive_status_maps_to_rail_states() {
    let cases = [
        ("busy", None, State::Running),
        ("waiting", Some("permission prompt"), State::NeedsApproval),
        ("waiting", Some("input needed"), State::NeedsInput),
        ("waiting", Some("dialog open"), State::NeedsInput),
        ("waiting", Some("some future reason"), State::NeedsInput),
    ];
    for (status, waiting, want) in cases {
        let mut b = Board::default();
        snap(&mut b, json!([interactive("s1", status, waiting)]), 1);
        assert_eq!(state_of(&b, "s1"), Some(want), "{status} {waiting:?}");
    }
}

#[test]
fn an_idle_session_is_done_only_after_it_was_seen_working() {
    let mut b = Board::default();
    snap(&mut b, json!([interactive("s1", "idle", None)]), 1);
    assert_eq!(state_of(&b, "s1"), Some(State::Idle));
    snap(&mut b, json!([interactive("s1", "busy", None)]), 2);
    snap(&mut b, json!([interactive("s1", "idle", None)]), 3);
    assert_eq!(state_of(&b, "s1"), Some(State::Done));
}

#[test]
fn a_session_missing_from_the_snapshot_is_removed() {
    let mut b = Board::default();
    snap(&mut b, json!([interactive("s1", "busy", None), interactive("s2", "busy", None)]), 1);
    snap(&mut b, json!([interactive("s2", "busy", None)]), 2);
    assert!(state_of(&b, "s1").is_none());
    assert!(state_of(&b, "s2").is_some());
}

#[test]
fn a_bad_snapshot_is_an_error_and_keeps_the_board() {
    let mut b = Board::default();
    snap(&mut b, json!([interactive("s1", "busy", None)]), 1);
    assert!(claude::apply_snapshot(&mut b, "claude: command failed", 2).is_err());
    assert!(claude::apply_snapshot(&mut b, "{\"not\":\"a list\"}", 2).is_err());
    assert_eq!(state_of(&b, "s1"), Some(State::Running));
}

#[test]
fn entries_without_an_identity_are_skipped() {
    let mut b = Board::default();
    snap(&mut b, json!([{ "kind": "interactive", "cwd": "/x", "startedAt": 1, "status": "busy" }]), 1);
    assert!(b.rows(1).is_empty());
}

#[test]
fn jump_targets_attach_background_and_resume_interactive() {
    let mut b = Board::default();
    snap(&mut b, json!([background("bg1", "working", None), interactive("s1", "busy", None)]), 1);
    assert_eq!(b.get(&Key::new(Tool::Claude, "bg1")).unwrap().jump, Jump::ClaudeAttach { id: "short-bg1".into(), config: None });
    assert_eq!(
        b.get(&Key::new(Tool::Claude, "s1")).unwrap().jump,
        Jump::ClaudeSession { session: "s1".into(), cwd: "/work/app".into(), pid: Some(42), config: None }
    );
}

#[test]
fn titles_use_the_name_then_the_folder() {
    let mut b = Board::default();
    let mut unnamed = interactive("s2", "busy", None);
    unnamed.as_object_mut().unwrap().remove("name");
    snap(&mut b, json!([interactive("s1", "busy", None), unnamed]), 1);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().title, "auth refactor");
    assert_eq!(b.get(&Key::new(Tool::Claude, "s2")).unwrap().title, "app");
}

#[test]
fn the_wait_start_survives_repeated_snapshots() {
    let mut b = Board::default();
    let waiting = json!([interactive("s1", "waiting", Some("permission prompt"))]);
    snap(&mut b, waiting.clone(), 10);
    snap(&mut b, waiting, 99);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().waiting_since(), Some(10));
}

#[test]
fn an_interactive_session_carries_its_pid_so_a_rex_twin_can_find_it() {
    let mut b = Board::default();
    snap(&mut b, json!([interactive("s1", "busy", None)]), 1);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().pid, Some(42));
}

fn shown(b: &Board, id: &str, now: u64) -> bool {
    b.rows(now).iter().any(|s| s.key.id == id)
}

#[test]
fn a_dismissed_done_row_stays_hidden_until_the_session_works_again() {
    let mut b = Board::default();
    snap(&mut b, json!([background("b1", "done", None)]), 1_000);
    b.dismiss(&Key::new(Tool::Claude, "b1"));
    assert!(!shown(&b, "b1", 1_000));
    // The next polls still say done: nothing changed, so the row stays hidden.
    snap(&mut b, json!([background("b1", "done", None)]), 3_000);
    snap(&mut b, json!([background("b1", "done", None)]), 9_000);
    assert!(!shown(&b, "b1", 9_000));
    snap(&mut b, json!([background("b1", "working", None)]), 11_000);
    assert_eq!(b.rows(11_000).iter().find(|s| s.key.id == "b1").map(|s| s.state()), Some(State::Running));
    snap(&mut b, json!([background("b1", "done", None)]), 13_000);
    let row = b.rows(13_000).into_iter().find(|s| s.key.id == "b1").expect("done again shows");
    assert_eq!((row.state(), row.since), (State::Done, 13_000));
}

#[test]
fn a_dismissed_row_comes_back_for_a_different_outcome_or_a_new_ask() {
    let mut b = Board::default();
    snap(&mut b, json!([background("b1", "done", None)]), 1_000);
    b.dismiss(&Key::new(Tool::Claude, "b1"));
    snap(&mut b, json!([background("b1", "failed", None)]), 3_000);
    assert_eq!(state_of(&b, "b1"), Some(State::Error));
    assert!(shown(&b, "b1", 3_000));

    let mut b = Board::default();
    snap(&mut b, json!([interactive("s1", "busy", None)]), 1_000);
    snap(&mut b, json!([interactive("s1", "idle", None)]), 2_000);
    b.dismiss(&Key::new(Tool::Claude, "s1"));
    snap(&mut b, json!([interactive("s1", "idle", None)]), 3_000);
    assert!(!shown(&b, "s1", 3_000), "idle after done stays dismissed");
    snap(&mut b, json!([interactive("s1", "waiting", Some("permission prompt"))]), 4_000);
    assert!(shown(&b, "s1", 4_000), "a new ask shows");
}

#[test]
fn a_permission_seen_only_by_a_poll_has_no_reply_target() {
    let mut b = Board::default();
    snap(&mut b, json!([background("b1", "blocked", Some("permission prompt"))]), 1);
    let s = b.get(&Key::new(Tool::Claude, "b1")).unwrap();
    assert_eq!(s.state(), State::NeedsApproval);
    assert_eq!(s.top_ask().unwrap().reply, None, "only an ask from the hook can be answered (tests/claude_hook.rs)");
}

const DAY: u64 = 24 * 60 * 60 * 1000;

fn started(mut v: serde_json::Value, at: u64) -> serde_json::Value {
    v["startedAt"] = json!(at);
    v
}

#[test]
fn a_background_session_already_blocked_for_days_does_not_need_you() {
    // Found live: 18 background sessions left blocked 63 to 103 days ago filled the rail with
    // "needs you" rows aged 0s. Nothing says when the block began, so an old session the rail
    // never saw working is left out of the asks.
    let now = 100 * DAY;
    let mut b = Board::default();
    snap(&mut b, json!([started(background("old", "blocked", Some("permission prompt")), now - 2 * DAY)]), now);
    assert_eq!(state_of(&b, "old"), Some(State::Idle));
    assert_eq!(b.attention(), 0);
}

#[test]
fn an_old_background_session_that_blocks_while_the_rail_watches_needs_you() {
    let now = 100 * DAY;
    let mut b = Board::default();
    snap(&mut b, json!([started(background("long", "working", None), now - 2 * DAY)]), now);
    snap(&mut b, json!([started(background("long", "blocked", Some("permission prompt")), now - 2 * DAY)]), now + 1000);
    assert_eq!(state_of(&b, "long"), Some(State::NeedsApproval));
    snap(&mut b, json!([started(background("long", "blocked", Some("permission prompt")), now - 2 * DAY)]), now + 9000);
    assert_eq!(state_of(&b, "long"), Some(State::NeedsApproval), "the ask stays on later polls");
}

#[test]
fn a_recent_blocked_background_session_needs_you_at_startup() {
    let now = 100 * DAY;
    let mut b = Board::default();
    snap(&mut b, json!([started(background("fresh", "blocked", Some("permission prompt")), now - 60 * 60 * 1000)]), now);
    assert_eq!(state_of(&b, "fresh"), Some(State::NeedsApproval));
}

#[test]
fn an_old_interactive_session_that_waits_still_needs_you() {
    // An interactive session is a terminal that is open now, so its wait is current.
    let now = 100 * DAY;
    let mut b = Board::default();
    snap(&mut b, json!([started(interactive("s1", "waiting", Some("permission prompt")), now - 2 * DAY)]), now);
    assert_eq!(state_of(&b, "s1"), Some(State::NeedsApproval));
}

#[test]
fn a_background_session_that_ended_days_ago_is_not_news() {
    // Found live too: `--all` lists background sessions that failed weeks ago, and each one
    // counted as an error that needs you.
    let now = 100 * DAY;
    let mut b = Board::default();
    snap(&mut b, json!([started(background("f", "failed", None), now - 2 * DAY), started(background("d", "done", None), now - 2 * DAY)]), now);
    assert_eq!(state_of(&b, "f"), Some(State::Idle));
    assert_eq!(state_of(&b, "d"), Some(State::Idle));
    assert_eq!(b.attention(), 0);
}

#[test]
fn an_old_background_session_that_fails_while_the_rail_watches_is_an_error() {
    let now = 100 * DAY;
    let mut b = Board::default();
    snap(&mut b, json!([started(background("f", "working", None), now - 2 * DAY)]), now);
    snap(&mut b, json!([started(background("f", "failed", None), now - 2 * DAY)]), now + 1000);
    assert_eq!(state_of(&b, "f"), Some(State::Error));
}

// ---------------------------------------------------------------- every config dir
//
// Failure modes: sessions under another `CLAUDE_CONFIG_DIR` never show; a backup folder or a
// file named like a config dir gets polled; the dir from the rail's environment is missed or
// polled twice; a session found in two dirs shows twice; a click opens a session with the wrong
// dir, so `claude --resume` cannot find it; one broken dir drops every other dir's rows.

const HOME: &str = "/Users/me";

fn dir(name: &str, sessions: bool) -> (String, bool) {
    (name.to_owned(), sessions)
}

#[test]
fn the_default_dir_comes_first_then_each_claude_dir_with_sessions() {
    let found = [dir(".claude", true), dir(".claude-t3", true), dir(".claude-work", true)];
    assert_eq!(claude::config_dirs(HOME, None, &found), [None, Some("/Users/me/.claude-t3".into()), Some("/Users/me/.claude-work".into())]);
}

#[test]
fn backups_files_and_other_names_are_not_config_dirs() {
    let found = [dir(".claude-swap-backup", false), dir(".claude.json", false), dir(".clauderc", true), dir(".config", true), dir(".claude-old", false)];
    assert_eq!(claude::config_dirs(HOME, None, &found), [None], "only dirs that hold running sessions count");
}

#[test]
fn the_rails_own_config_dir_counts_once_even_without_sessions_yet() {
    let found = [dir(".claude-t3", true)];
    assert_eq!(claude::config_dirs(HOME, Some("/Users/me/.claude-t3/"), &found), [None, Some("/Users/me/.claude-t3".into())]);
    assert_eq!(claude::config_dirs(HOME, Some("/elsewhere/claude"), &[]), [None, Some("/elsewhere/claude".into())]);
    assert_eq!(claude::config_dirs(HOME, Some("/Users/me/.claude"), &[]), [None], "the default dir by its path is still the default");
}

fn t3() -> Option<String> {
    Some("/Users/me/.claude-t3".into())
}

fn snaps(b: &mut Board, list: Vec<(Option<String>, Result<serde_json::Value, String>)>, now: u64) -> Result<(), String> {
    let list: Vec<(Option<String>, Result<String, String>)> = list.into_iter().map(|(d, r)| (d, r.map(|v| v.to_string()))).collect();
    claude::apply_snapshots(b, &list, now).map_err(|e| e.to_string())
}

#[test]
fn sessions_from_each_dir_merge_and_keep_their_dir_for_the_jump() {
    let mut b = Board::default();
    snaps(&mut b, vec![(None, Ok(json!([interactive("s1", "busy", None)]))), (t3(), Ok(json!([interactive("s2", "busy", None), background("bg1", "working", None)])))], 1).unwrap();
    let jump = |id: &str| b.get(&Key::new(Tool::Claude, id)).unwrap().jump.clone();
    assert!(matches!(jump("s1"), Jump::ClaudeSession { config: None, .. }));
    assert_eq!(jump("s2"), Jump::ClaudeSession { session: "s2".into(), cwd: "/work/app".into(), pid: Some(42), config: t3() });
    assert_eq!(jump("bg1"), Jump::ClaudeAttach { id: "short-bg1".into(), config: t3() });
    assert_eq!(b.rows(1).len(), 3);
}

#[test]
fn a_session_listed_by_two_dirs_shows_once() {
    let mut b = Board::default();
    snaps(&mut b, vec![(None, Ok(json!([interactive("s1", "busy", None)]))), (t3(), Ok(json!([interactive("s1", "busy", None)])))], 1).unwrap();
    assert_eq!(b.keys(Tool::Claude).len(), 1);
    assert!(matches!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().jump, Jump::ClaudeSession { config: None, .. }), "the first dir wins");
}

#[test]
fn a_dir_that_fails_keeps_its_rows_and_the_others_update() {
    let mut b = Board::default();
    snaps(&mut b, vec![(None, Ok(json!([interactive("s1", "busy", None)]))), (t3(), Ok(json!([interactive("s2", "busy", None)])))], 1).unwrap();
    snaps(&mut b, vec![(None, Ok(json!([]))), (t3(), Err("claude agents: exited with 1".into()))], 2).unwrap();
    assert!(b.get(&Key::new(Tool::Claude, "s1")).is_none(), "gone from its dir");
    assert!(b.get(&Key::new(Tool::Claude, "s2")).is_some(), "its dir failed, so it stays");
    let all_failed = snaps(&mut b, vec![(None, Err("no answer".into())), (t3(), Err("no answer".into()))], 3);
    assert!(all_failed.is_err(), "every dir failing is the feed failing");
    assert!(b.get(&Key::new(Tool::Claude, "s2")).is_some(), "and the board is unchanged");
}

#[test]
fn a_failed_dir_s_rows_go_stale_and_its_waits_no_longer_count() {
    let mut b = Board::default();
    b.set_health(Tool::Claude, ward_core::Health::Live { since: 0 });
    let both = vec![(None, Ok(json!([interactive("s1", "waiting", Some("permission prompt"))]))), (t3(), Ok(json!([interactive("s2", "waiting", Some("permission prompt"))])))];
    snaps(&mut b, both.clone(), 1).unwrap();
    assert_eq!(b.attention(), 2);
    assert!(b.partial(Tool::Claude).is_none());

    // The second dir's poll fails: its wait may be over, so it is no current wait.
    snaps(&mut b, vec![(None, Ok(json!([interactive("s1", "waiting", Some("permission prompt"))]))), (t3(), Err("claude agents: no answer in 10 s".into()))], 2).unwrap();
    let s2 = b.get(&Key::new(Tool::Claude, "s2")).expect("kept, marked");
    assert!(s2.stale, "a row from a failed dir is stale");
    assert!(!b.get(&Key::new(Tool::Claude, "s1")).unwrap().stale);
    assert_eq!((b.attention(), b.stale_waits()), (1, 1));
    let note = b.partial(Tool::Claude).expect("the feed says a dir failed");
    assert!(note.what.contains("/Users/me/.claude-t3") && note.what.contains("no answer in 10 s"), "{}", note.what);
    assert!(matches!(b.health(Tool::Claude), ward_core::Health::Live { .. }), "the dirs that work keep the feed live");

    // It answers again: current again, and the note goes.
    snaps(&mut b, both, 3).unwrap();
    assert!(!b.get(&Key::new(Tool::Claude, "s2")).unwrap().stale);
    assert_eq!(b.attention(), 2);
    assert!(b.partial(Tool::Claude).is_none());
}

#[test]
fn a_session_first_seen_already_working_shows_how_long_it_has_run() {
    let mut b = Board::default();
    let mut working = interactive("s1", "busy", None);
    working["startedAt"] = json!(1_000_000 - 300_000);
    snap(&mut b, json!([working.clone()]), 1_000_000);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().since, 700_000, "five minutes, not 0 s");
    // Later polls keep it; a later change of state starts a new age.
    snap(&mut b, json!([working]), 1_010_000);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().since, 700_000);
    snap(&mut b, json!([interactive("s1", "idle", None)]), 1_020_000);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().since, 1_020_000);
    // A start time in the future (a clock skew) is not an age.
    let mut skewed = interactive("s2", "busy", None);
    skewed["startedAt"] = json!(2_000_000);
    snap(&mut b, json!([skewed]), 1_030_000);
    assert_eq!(b.get(&Key::new(Tool::Claude, "s2")).unwrap().since, 1_030_000);
}

#[test]
fn a_worktree_or_scratch_folder_reads_as_its_project() {
    let place = ward_core::place_name;
    assert_eq!(place("/Users/me/.t3/worktrees/Ritua/t3-b7179871-c457bb226a949b27"), "Ritua");
    assert_eq!(place("/Users/me/.herdr/worktrees/ward/review-landing-council-f0a82ae4f9e250dd"), "ward");
    assert_eq!(place("/Users/me/code/opencode/"), "opencode");
    assert_eq!(place("/Users/me/work/review-landing-council-f0a82ae4f9e250dd"), "review-landing-council", "a trailing hash goes");
    let long = place("/Users/me/.t3/scratch/2026-12-04-can-we-make-something-like-b2526a4a");
    assert_eq!(long, "2026-12-04-can-we-make…", "cut at a word, with an ellipsis");
    assert!(long.chars().count() <= ward_core::PLACE_CHARS);
    assert_eq!(place(""), "");
}

#[test]
fn a_dir_that_has_not_answered_yet_is_neither_empty_nor_failed() {
    let read = |dir, answer: Option<Result<serde_json::Value, String>>| claude::DirRead { dir, answer: answer.map(|r| r.map(|v| v.to_string())), taken: 1 };
    let apply = |b: &mut Board, reads: &[claude::DirRead]| claude::apply_reads(b, reads, &Default::default(), 1).map_err(|e| e.to_string());
    let mut b = Board::default();
    apply(&mut b, &[read(None, None), read(t3(), None)]).unwrap();
    assert_eq!(b.health(Tool::Claude), Health::Unknown, "no answer yet: not live with zero rows");
    apply(&mut b, &[read(None, Some(Err("exited".into()))), read(t3(), None)]).unwrap();
    assert_eq!(b.health(Tool::Claude), Health::Unknown, "the other may still answer");

    apply(&mut b, &[read(None, Some(Err("exited".into()))), read(t3(), Some(Ok(json!([interactive("s2", "busy", None)]))))]).unwrap();
    assert!(matches!(b.health(Tool::Claude), Health::Live { .. }));
    assert!(b.partial(Tool::Claude).is_some_and(|p| p.what.contains("~/.claude") && !p.what.contains("t3")), "{:?}", b.partial(Tool::Claude));

    // Down, then one dir answers: the rows of the one still being read stay stale until it does.
    apply(&mut b, &[read(None, Some(Err("exited".into()))), read(t3(), Some(Err("exited".into())))]).unwrap_err();
    b.set_health(Tool::Claude, Health::Down { since: 1, reason: "claude is missing".into() });
    apply(&mut b, &[read(None, Some(Ok(json!([])))), read(t3(), None)]).unwrap();
    assert!(b.get(&Key::new(Tool::Claude, "s2")).unwrap().stale);
    apply(&mut b, &[read(None, Some(Ok(json!([])))), read(t3(), Some(Ok(json!([interactive("s2", "busy", None)]))))]).unwrap();
    assert!(!b.get(&Key::new(Tool::Claude, "s2")).unwrap().stale);
}
