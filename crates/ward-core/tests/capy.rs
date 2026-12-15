//! The Capy feed's rows and replies. How it fails: a field name differs from Capy's API and every
//! thread is dropped; every idle thread the key can see floods the rail; a thread you already read,
//! or a teammate's run, shows as yours; an archived thread keeps its row; a reply interrupts the
//! agent instead of queueing; the row comes back right after a reply because the thread still
//! reads `idle` for a moment; the API key shows in a Debug print or an error.

use std::collections::{BTreeMap, BTreeSet};

use ward_core::capy::{self, ApiKey, Fetched, KeyError, Status};
use ward_core::opencode::Refused;
use ward_core::{Answer, AskKind, Base, Board, Jump, Key, Millis, Outgoing, Reply, Route, Shape, State, Tool};

const PAGE1: &str = include_str!("fixtures/capy-threads-page1.json");
const PAGE2: &str = include_str!("fixtures/capy-threads-page2.json");
const MESSAGES: &str = include_str!("fixtures/capy-messages.json");
const PROJECTS: &str = include_str!("fixtures/capy-projects.json");
const ERRORS: &str = include_str!("fixtures/capy-errors.json");

/// 2026-12-14T10:10:00Z, a few minutes after the fixtures' last activity.
const NOW: Millis = 1_797_243_000_000;

fn key(id: &str) -> Key {
    Key::new(Tool::Capy, id)
}

/// Both pages as the feed reads them, the idle unread thread with its last reply.
fn fetched() -> Vec<Fetched> {
    let (mut threads, cursor) = capy::parse_threads(PAGE1).expect("page 1 parses");
    assert_eq!(cursor.as_deref(), Some("1765706400000:jam_05archived"));
    let (more, end) = capy::parse_threads(PAGE2).expect("page 2 parses");
    assert_eq!(end, None, "the last page has no cursor");
    threads.extend(more);
    let (messages, _) = capy::parse_messages(MESSAGES).expect("messages parse");
    threads
        .into_iter()
        .map(|t| {
            let reply = (t.id == "jam_01idleunread").then(|| capy::last_reply(&messages).cloned()).flatten();
            Fetched { thread: t, reply }
        })
        .collect()
}

fn projects() -> BTreeMap<String, String> {
    capy::parse_projects(PROJECTS).expect("projects parse")
}

fn board() -> Board {
    let mut b = Board::default();
    capy::apply(&mut b, fetched(), &projects(), &BTreeSet::new(), false, NOW);
    b
}

#[test]
fn every_documented_thread_parses_with_its_status() {
    let (threads, _) = capy::parse_threads(PAGE1).unwrap();
    let statuses: Vec<(&str, Status)> = threads.iter().map(|t| (t.id.as_str(), t.status)).collect();
    assert_eq!(
        statuses,
        [("jam_01idleunread", Status::Idle), ("jam_02idleread", Status::Idle), ("jam_03failed", Status::Failed), ("jam_04working", Status::Working), ("jam_05archived", Status::Archived)]
    );
    assert!(threads[0].has_unreads && !threads[1].has_unreads);
    assert_eq!(threads[0].title.as_deref(), Some("Fix the flaky retry test"));
}

#[test]
fn one_odd_thread_does_not_drop_the_page() {
    let page = r#"{"items":[{"id":"jam_x","status":"idle"},{"id":"jam_y","projectId":null,"title":null,"status":"some-new-status","archived":false,"hasUnreads":true,"member":true,"lastActivityAt":null}],"cursor":null}"#;
    let (threads, _) = capy::parse_threads(page).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1].status, Status::Other, "a status Capy adds later is not misread");
    assert!(capy::parse_threads("<html>").is_err());
}

#[test]
fn the_last_reply_is_the_newest_assistant_message() {
    let (messages, cursor) = capy::parse_messages(MESSAGES).unwrap();
    assert_eq!(cursor.as_deref(), Some("evt_0000000000004"));
    let reply = capy::last_reply(&messages).unwrap();
    assert_eq!(reply.id, "evt_0000000000003");
    assert!(reply.text.ends_with("Should I also bump the timeout to 5 s?"), "tool lines are skipped");
}

#[test]
fn a_thread_capy_says_needs_you_shows_its_ask() {
    let b = board();
    let s = b.get(&key("jam_01idleunread")).expect("a row");
    assert_eq!(s.state(), State::NeedsInput);
    assert_eq!(s.title, "Fix the flaky retry test");
    assert_eq!(s.dir, "ward", "the project's name is the subtitle");
    assert_eq!(s.jump, Jump::Capy { thread: "jam_01idleunread".into() });
    let ask = s.top_ask().unwrap();
    assert_eq!(ask.kind, AskKind::Input);
    // Capy's own ask says what the thread waits on; the reply is only its fallback.
    assert_eq!(ask.summary, "Should I also bump the timeout?");
    assert!(!ask.live, "a thread seen on the first poll did not just arrive");
    let reply = ask.reply.as_ref().expect("the rail can reply");
    assert_eq!(reply.route, Route::Capy { thread: "jam_01idleunread".into(), ask: "ask_1".into() });
    assert!(matches!(&reply.shape, Shape::Question { choices, custom: true, .. } if choices.is_empty()), "a typed reply, no options");
}

#[test]
fn a_failed_unread_thread_is_an_error_row() {
    let b = board();
    let s = b.get(&key("jam_03failed")).expect("a row");
    assert_eq!(s.state(), State::Error);
    assert!(s.asks.is_empty(), "nothing to answer");
    assert!(s.detail.is_some());
}

#[test]
fn running_threads_show_working_and_the_rest_stay_quiet() {
    let b = board();
    assert_eq!(b.get(&key("jam_04working")).map(|s| s.base), Some(Base::Running));
    assert_eq!(b.get(&key("jam_06waiting")).map(|s| s.base), Some(Base::Running), "waiting resumes by itself");
    for quiet in ["jam_02idleread", "jam_05archived", "jam_07teammate", "jam_08failedread"] {
        assert!(b.get(&key(quiet)).is_none(), "{quiet} gets no row");
    }
    assert_eq!(b.attention(), 2, "the unread idle and the unread failure");
}

#[test]
fn a_thread_that_leaves_the_list_or_is_read_loses_its_row() {
    let mut b = board();
    let mut next = fetched();
    next.retain(|f| f.thread.id != "jam_04working");
    for f in &mut next {
        if f.thread.id == "jam_01idleunread" {
            f.thread.needs_you = false;
        }
        if f.thread.id == "jam_03failed" {
            f.thread.status = Status::Archived;
        }
    }
    capy::apply(&mut b, next, &projects(), &BTreeSet::new(), true, NOW);
    for gone in ["jam_01idleunread", "jam_03failed", "jam_04working"] {
        assert!(b.get(&key(gone)).is_none(), "{gone} left the rail");
    }
}

#[test]
fn a_thread_that_goes_idle_while_the_rail_runs_is_a_live_ask() {
    let mut b = board();
    let mut next = fetched();
    for f in &mut next {
        if f.thread.id == "jam_04working" {
            f.thread.status = Status::Idle;
            f.thread.needs_you = true;
        }
    }
    capy::apply(&mut b, next, &projects(), &BTreeSet::new(), true, NOW);
    let ask = b.get(&key("jam_04working")).and_then(|s| s.top_ask()).expect("it needs you now");
    assert!(ask.live, "it alerts");
    assert_eq!(ask.summary, "Waiting for your reply", "no reply read yet");
}

#[test]
fn a_replied_ask_stays_gone_while_the_thread_still_reads_idle() {
    let mut b = board();
    let answered: BTreeSet<String> = ["ask_1".to_owned()].into();
    capy::apply(&mut b, fetched(), &projects(), &answered, true, NOW);
    assert!(b.get(&key("jam_01idleunread")).is_none(), "the reply went; the next poll shows it working");
}

fn reply_to(thread: &str) -> Reply {
    Reply { route: Route::Capy { thread: thread.into(), ask: "evt_0000000000003".into() }, shape: Shape::Question { question: String::new(), field: String::new(), choices: vec![], custom: true } }
}

#[test]
fn a_typed_reply_is_queued_on_the_thread() {
    let out = Outgoing::Answer { to: reply_to("jam_01idleunread"), answer: Answer::Text("  Yes, bump it.  ".into()) };
    let call = capy::message(&out, "ward-1").unwrap();
    assert_eq!(call.path, "/threads/jam_01idleunread/message");
    assert_eq!(call.body, serde_json::json!({ "text": "Yes, bump it.", "delivery": "queue", "clientKey": "ward-1" }));
}

#[test]
fn a_reply_that_does_not_fit_never_leaves() {
    let send = |thread: &str, answer: Answer| capy::message(&Outgoing::Answer { to: reply_to(thread), answer }, "k");
    assert_eq!(send("jam_1", Answer::Allow), Err(Refused::DoesNotFit), "Capy has no permissions");
    assert_eq!(send("jam_1", Answer::Text("   ".into())), Err(Refused::Empty));
    assert_eq!(send("../projects", Answer::Text("hi".into())), Err(Refused::BadId), "an id never changes the path");
    let other = Outgoing::Answer { to: Reply::opencode_permission("ses_1", "per_1", vec![]), answer: Answer::Allow };
    assert_eq!(capy::message(&other, "k"), Err(Refused::OtherTool));
}

#[test]
fn errors_read_as_the_feed_acts_on_them() {
    let v: serde_json::Value = serde_json::from_str(ERRORS).unwrap();
    assert_eq!(capy::error(&v["unauthorized"].to_string()), capy::ApiError::Unauthorized);
    assert_eq!(capy::error(&v["rateLimited"].to_string()), capy::ApiError::RateLimited { retry_after_s: Some(30) });
    assert_eq!(capy::error(&v["threadNotFound"].to_string()), capy::ApiError::Other("capy/ThreadNotFound".into()));
    assert_eq!(capy::error("not json"), capy::ApiError::Other("an answer the rail cannot read".into()));
}

#[test]
fn the_key_never_prints() {
    let secret = "capy_s3cr3tv4lue0123456789";
    let key = ApiKey::parse(&format!("  {secret}\n")).unwrap();
    assert_eq!(key.expose(), secret, "trimmed, as pasted");
    for shown in [format!("{key:?}"), format!("{:?}", Some(&key)), format!("{:#?}", (1, &key))] {
        assert!(!shown.contains("s3cr3t"), "{shown}");
    }
}

#[test]
fn only_a_capy_key_is_taken() {
    assert_eq!(ApiKey::parse("").unwrap_err(), KeyError::Empty);
    assert_eq!(ApiKey::parse("sk-ant-123").unwrap_err(), KeyError::NotCapy);
    // A line break would add a header to every request.
    assert_eq!(ApiKey::parse("capy_abc\r\nX-Evil: 1").unwrap_err(), KeyError::BadCharacter);
    assert_eq!(ApiKey::parse("capy_a b").unwrap_err(), KeyError::BadCharacter);
    assert!(!KeyError::NotCapy.to_string().contains("sk-ant"), "the error names no part of the key");
}

#[test]
fn a_row_click_opens_capy_threads_in_the_browser() {
    assert!(capy::link("jam_01").starts_with("https://capy.ai/"));
}

#[test]
fn an_unread_idle_thread_capy_does_not_flag_stays_quiet() {
    // Seen on a real account: 43 idle unread threads, 12 that Capy says need you.
    let mut next = fetched();
    for f in &mut next {
        if f.thread.id == "jam_01idleunread" {
            f.thread.needs_you = false;
            f.thread.has_unreads = true;
        }
    }
    let mut b = Board::default();
    capy::apply(&mut b, next, &projects(), &BTreeSet::new(), false, NOW);
    assert!(b.get(&key("jam_01idleunread")).is_none());
}

#[test]
fn an_ask_a_typed_reply_cannot_settle_opens_capy() {
    // `environment`: Capy waits for a secret or a setting in its own UI.
    let mut next = fetched();
    for f in &mut next {
        if let Some(ask) = f.thread.ask.as_mut() {
            ask.kind = Some("environment".into());
            ask.text = Some("Add POSTHOG_API_KEY".into());
        }
    }
    let mut b = Board::default();
    capy::apply(&mut b, next, &projects(), &BTreeSet::new(), false, NOW);
    let ask = b.get(&key("jam_01idleunread")).and_then(|s| s.top_ask()).expect("it still needs you");
    assert_eq!(ask.summary, "Add POSTHOG_API_KEY");
    assert!(ask.reply.is_none(), "no Answer button: the row opens Capy");
}

#[test]
fn an_ask_older_than_a_week_stays_in_capy() {
    let mut next = fetched();
    for f in &mut next {
        if f.thread.id == "jam_01idleunread" {
            f.thread.last_activity_at = Some("2026-12-06T10:00:00.000Z".into());
        }
    }
    let mut b = Board::default();
    capy::apply(&mut b, next, &projects(), &BTreeSet::new(), false, NOW);
    assert!(b.get(&key("jam_01idleunread")).is_none());
    assert!(capy::older_than_window("2026-12-06T10:00:00.000Z", NOW) && !capy::older_than_window("2026-12-13T10:00:00.000Z", NOW));
}
