//! What the rail sends to OpenCode. Failure modes: an answer goes to the wrong path, a body has
//! the wrong shape (OpenCode answers 400), an answer that does not fit its request is sent
//! anyway (Allow on a question, a value the form never offered), an empty message goes out, or
//! an id with `/` or `?` changes the path.

use ward_core::opencode::{self, Refused};
use ward_core::{Answer, Choice, Outgoing, PromptTo, Reply, Route, Shape};
use serde_json::json;

fn permission() -> Reply {
    Reply::opencode_permission("ses_1", "per_2", vec!["echo *".into()])
}

/// An OpenCode form with one string field.
fn question(session: &str, form: &str, field: &str, choices: Vec<Choice>, custom: bool) -> Reply {
    let shape = Shape::Question { question: "Which edge?".into(), field: field.into(), choices, custom };
    Reply { route: Route::OpenCode { session: session.into(), request: form.into() }, shape }
}

fn form(custom: bool) -> Reply {
    let choices = vec![Choice { value: "left".into(), label: "Left".into() }, Choice { value: "right".into(), label: "Right".into() }];
    question("ses_1", "frm_3", "edge", choices, custom)
}

fn prompt(session: &str, text: &str) -> Outgoing {
    Outgoing::Prompt { to: PromptTo::OpenCode { session: session.into() }, text: text.into(), delivery: ward_core::Delivery::Queue }
}

fn answer(to: Reply, answer: Answer) -> Result<(String, serde_json::Value), Refused> {
    opencode::request(&Outgoing::Answer { to, answer }).map(|r| (r.path, r.body))
}

#[test]
fn allow_and_deny_go_to_the_permission_reply() {
    let path = "/api/session/ses_1/permission/per_2/reply".to_owned();
    assert_eq!(answer(permission(), Answer::Allow), Ok((path.clone(), json!({ "decision": "once" }))));
    assert_eq!(answer(permission(), Answer::Deny { reason: None }), Ok((path.clone(), json!({ "decision": "reject" }))));
}

#[test]
fn allow_always_saves_the_rule_with_the_always_decision() {
    // The body proven against OpenCode v2.4.4 in proof/control-probe/opencode-always.out.
    let path = "/api/session/ses_1/permission/per_2/reply".to_owned();
    assert_eq!(answer(permission(), Answer::AllowAlways), Ok((path, json!({ "decision": "always" }))));
}

#[test]
fn allow_always_without_patterns_is_refused() {
    // The row names the patterns it saves; with none there is nothing to name.
    let bare = Reply::opencode_permission("ses_1", "per_2", vec![]);
    assert_eq!(answer(bare, Answer::AllowAlways), Err(Refused::DoesNotFit));
    assert_eq!(answer(form(true), Answer::AllowAlways), Err(Refused::DoesNotFit));
}

#[test]
fn an_answer_or_message_for_another_tool_is_not_an_opencode_call() {
    let claude = Reply { route: Route::Claude { session: "c1".into(), ask: "a1".into() }, shape: Shape::Permission { always: vec![] } };
    assert_eq!(answer(claude, Answer::Allow), Err(Refused::OtherTool));
    let t3 = Outgoing::Prompt { to: PromptTo::T3 { thread: "t1".into() }, text: "hi".into(), delivery: ward_core::Delivery::Queue };
    assert_eq!(opencode::request(&t3).map(|r| r.path), Err(Refused::OtherTool));
}

#[test]
fn a_deny_reason_goes_to_the_agent_as_the_message() {
    let path = "/api/session/ses_1/permission/per_2/reply".to_owned();
    let deny = |reason: &str| answer(permission(), Answer::Deny { reason: Some(reason.into()) });
    assert_eq!(deny("use cargo clean instead"), Ok((path.clone(), json!({ "decision": "reject", "message": "use cargo clean instead" }))));
    // A blank reason is a plain deny, not an empty message.
    assert_eq!(deny("  "), Ok((path, json!({ "decision": "reject" }))));
}

#[test]
fn a_choice_answers_the_form_field_with_the_option_value() {
    let path = "/api/session/ses_1/form/frm_3/reply".to_owned();
    assert_eq!(answer(form(false), Answer::Choose("right".into())), Ok((path, json!({ "answer": { "edge": "right" } }))));
}

#[test]
fn typed_text_answers_a_custom_field() {
    let path = "/api/session/ses_1/form/frm_3/reply".to_owned();
    assert_eq!(answer(form(true), Answer::Text("top".into())), Ok((path.clone(), json!({ "answer": { "edge": "top" } }))));
    // A custom field takes any value, picked or typed.
    assert_eq!(answer(form(true), Answer::Choose("bottom".into())), Ok((path, json!({ "answer": { "edge": "bottom" } }))));
}

#[test]
fn typed_text_answers_a_field_with_no_options() {
    let free = question("s", "f", "name", vec![], false);
    assert_eq!(answer(free, Answer::Text("rail".into())), Ok(("/api/session/s/form/f/reply".to_owned(), json!({ "answer": { "name": "rail" } }))));
}

#[test]
fn a_prompt_goes_to_the_session() {
    let r = opencode::request(&prompt("ses_1", "run the tests again")).unwrap();
    assert_eq!((r.path.as_str(), r.body), ("/api/session/ses_1/prompt", json!({ "text": "run the tests again" })));
}

#[test]
fn an_answer_that_does_not_fit_its_request_is_refused() {
    assert_eq!(answer(permission(), Answer::Choose("left".into())), Err(Refused::DoesNotFit));
    assert_eq!(answer(permission(), Answer::Text("x".into())), Err(Refused::DoesNotFit));
    assert_eq!(answer(form(true), Answer::Allow), Err(Refused::DoesNotFit));
    assert_eq!(answer(form(true), Answer::Deny { reason: None }), Err(Refused::DoesNotFit));
}

#[test]
fn a_value_the_form_did_not_offer_is_refused_unless_the_field_is_custom() {
    assert_eq!(answer(form(false), Answer::Choose("top".into())), Err(Refused::NotAChoice));
    assert_eq!(answer(form(false), Answer::Text("top".into())), Err(Refused::NotAChoice));
    // A label is not a value.
    assert_eq!(answer(form(false), Answer::Choose("Left".into())), Err(Refused::NotAChoice));
}

#[test]
fn empty_text_is_refused() {
    assert_eq!(answer(form(true), Answer::Text(" \n".into())), Err(Refused::Empty));
    assert_eq!(opencode::request(&prompt("ses_1", "")).map(|r| r.path), Err(Refused::Empty));
}

#[test]
fn an_id_that_would_change_the_path_is_refused() {
    for (session, request) in [("ses_1/../x", "per_2"), ("ses_1", "per 2"), ("", "per_2"), ("ses_1", "per_2?x=1")] {
        let to = Reply::opencode_permission(session, request, vec![]);
        assert_eq!(answer(to, Answer::Allow), Err(Refused::BadId), "{session} {request}");
    }
    let to = question("s", "f/../g", "k", vec![], true);
    assert_eq!(answer(to, Answer::Text("x".into())), Err(Refused::BadId));
    assert_eq!(opencode::request(&prompt("ses_1#x", "hi")).map(|r| r.path), Err(Refused::BadId));
    // The row shows the reason.
    assert_eq!(Refused::BadId.to_string(), "bad request id");
}

#[test]
fn a_field_key_with_any_characters_stays_in_the_body() {
    // The field key goes into JSON, not the path, so it needs no check.
    let to = question("s", "f", "a b/\"c", vec![], true);
    assert_eq!(answer(to, Answer::Text("x".into())).map(|(_, b)| b), Ok(json!({ "answer": { "a b/\"c": "x" } })));
}
