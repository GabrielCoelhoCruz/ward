//! The demo ask (`ward try`): what the user sees on its row, and that its answer reaches no tool
//! and counts no wait.

use ward_core::{Answer, AskKind, Base, Board, Route, Shape, State, Tool, demo};

const NOW: u64 = 1_000_000;

fn shown() -> Board {
    let mut b = Board::default();
    demo::show(&mut b, NOW);
    b
}

#[test]
fn the_demo_is_one_labelled_destructive_ask_with_allow_and_deny_only() {
    let b = shown();
    let rows = b.rows(NOW);
    assert_eq!(rows.len(), 1);
    let s = rows[0];
    assert_eq!((s.key.tool, s.key.tool.label()), (Tool::Demo, "ward demo"));
    assert_eq!(s.title, "Try ward: prep the release");
    assert_eq!(s.state(), State::NeedsApproval);
    let ask = s.top_ask().unwrap();
    assert_eq!(ask.summary, "shell: rm -rf target && git reset --hard");
    assert_eq!(ask.kind, AskKind::Approval);
    assert!(ask.destructive(), "it burns when armed");
    let reply = ask.reply.as_ref().expect("the rail can answer it");
    assert!(matches!(reply.route, Route::Demo { .. }), "its answer goes to no tool");
    assert_eq!(reply.shape, Shape::Permission { always: vec![] }, "no Always");
    assert!(!Tool::ALL.contains(&Tool::Demo), "no feed runs for it");
}

#[test]
fn a_second_demo_replaces_the_first_with_a_fresh_ask() {
    let mut b = shown();
    let first = b.rows(NOW)[0].top_ask().unwrap().id.clone();
    demo::show(&mut b, NOW + 5_000);
    let rows = b.rows(NOW + 5_000);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].asks.len(), 1);
    assert_ne!(rows[0].top_ask().unwrap().id, first, "a confirm armed on the old ask does not carry over");
}

#[test]
fn a_demo_answer_says_what_a_real_agent_would_do_and_counts_no_wait() {
    let cases = [
        (Answer::Deny { reason: Some("use cargo clean".into()) }, "Demo: denied with your reason. A real agent would read it."),
        (Answer::Deny { reason: None }, "Demo: denied. A real agent would stop and try another way."),
        (Answer::Allow, "Demo: allowed once. A real agent would run the command now."),
    ];
    for (answer, said) in cases {
        let mut b = shown();
        let ask = b.rows(NOW)[0].top_ask().unwrap().id.clone();
        assert!(demo::answer(&mut b, &ask, &answer, NOW + 9_000));
        let s = b.get(&demo::key()).unwrap();
        assert!(s.asks.is_empty());
        assert_eq!(s.base, Base::Done);
        assert_eq!(s.summary.as_deref(), Some(said));
        assert!(b.take_answered().is_empty(), "a demo is not one of today's asks");
    }
}

#[test]
fn an_answer_to_an_old_demo_ask_changes_nothing() {
    let mut b = shown();
    assert!(!demo::answer(&mut b, "demo-old", &Answer::Allow, NOW));
    assert_eq!(b.get(&demo::key()).unwrap().state(), State::NeedsApproval);
}

#[test]
fn the_demo_has_last_words_like_a_real_ask() {
    let c = demo::context();
    assert!(c.said.as_deref().is_some_and(|s| s.contains("reset")), "{c:?}");
}
