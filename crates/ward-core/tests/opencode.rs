//! OpenCode feed failure modes. Event shapes come from OpenCode v2.4.4 (`/api/event`, captured
//! in `fixtures/opencode-run-succeeded.sse`, and the `permission.*` / `form.*` schemas in its
//! OpenAPI document).

use ward_core::{Board, Choice, Jump, Key, PromptTo, Reply, Route, Shape, State, Tool, opencode};
use serde_json::json;

const SES: &str = "ses_test1";

fn key() -> Key {
    Key::new(Tool::OpenCode, SES)
}

fn line(event: serde_json::Value) -> String {
    format!("data: {event}")
}

fn ev(kind: &str, data: serde_json::Value) -> String {
    line(json!({ "id": "evt_x", "type": kind, "created": 1, "data": data }))
}

fn feed(b: &mut Board, lines: &[String], now: u64) {
    for l in lines {
        opencode::apply_line(b, l, now);
    }
}

fn created() -> String {
    ev("session.created", json!({ "sessionID": SES, "slug": "kind-falcon", "location": { "directory": "/work/app" } }))
}

fn state(b: &Board) -> Option<State> {
    b.get(&key()).map(|s| s.state())
}

#[test]
fn a_real_run_ends_done_with_its_title_dir_and_jump() {
    let mut b = Board::default();
    for l in include_str!("fixtures/opencode-run-succeeded.sse").lines() {
        opencode::apply_line(&mut b, l, 100);
    }
    let rows = b.rows(100);
    assert_eq!(rows.len(), 1);
    let s = rows[0];
    assert_eq!(s.state(), State::Done);
    assert_eq!(s.title, "dockprobe");
    assert_eq!(s.dir, "/private/tmp/ocprobe/work");
    assert_eq!(s.jump, Jump::OpenCode { session: s.key.id.clone(), dir: s.dir.clone() });
}

#[test]
fn comments_blank_lines_and_broken_json_are_skipped() {
    let mut b = Board::default();
    for l in [": heartbeat", "", "data: {not json", "event: message", "data: 42"] {
        opencode::apply_line(&mut b, l, 1);
    }
    assert!(b.rows(1).is_empty());
}

#[test]
fn unknown_event_types_change_nothing() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("session.text.delta", json!({ "sessionID": SES, "delta": "hi" }))], 1);
    assert_eq!(state(&b), Some(State::Idle));
}

#[test]
fn events_for_an_unseen_session_create_it() {
    let mut b = Board::default();
    feed(&mut b, &[ev("session.execution.started", json!({ "sessionID": SES }))], 1);
    assert_eq!(state(&b), Some(State::Running));
}

#[test]
fn a_permission_waits_until_it_is_replied() {
    let mut b = Board::default();
    let asked = ev("permission.asked", json!({ "id": "per_1", "sessionID": SES, "action": "bash", "resources": ["rm -rf build"] }));
    feed(&mut b, &[created(), ev("session.execution.started", json!({ "sessionID": SES })), asked], 5);
    let s = b.get(&key()).unwrap();
    assert_eq!(s.state(), State::NeedsApproval);
    assert_eq!(s.asks[0].summary, "bash: rm -rf build");
    feed(&mut b, &[ev("permission.replied", json!({ "sessionID": SES, "requestID": "per_1", "reply": "once" }))], 6);
    assert_eq!(state(&b), Some(State::Running));
}

#[test]
fn two_permissions_need_two_replies() {
    let mut b = Board::default();
    let ask = |id: &str| ev("permission.asked", json!({ "id": id, "sessionID": SES, "action": "edit", "resources": [] }));
    let reply = |id: &str| ev("permission.replied", json!({ "sessionID": SES, "requestID": id, "reply": "once" }));
    feed(&mut b, &[created(), ask("per_1"), ask("per_2"), reply("per_1")], 1);
    assert_eq!(state(&b), Some(State::NeedsApproval));
    feed(&mut b, &[reply("per_2")], 2);
    assert_ne!(state(&b), Some(State::NeedsApproval));
}

#[test]
fn a_repeated_permission_event_is_counted_once() {
    let mut b = Board::default();
    let asked = ev("permission.asked", json!({ "id": "per_1", "sessionID": SES, "action": "bash", "resources": [] }));
    feed(&mut b, &[created(), asked.clone(), asked], 1);
    assert_eq!(b.get(&key()).unwrap().asks.len(), 1);
}

#[test]
fn a_form_needs_input_until_replied_or_cancelled() {
    let mut b = Board::default();
    let form = |id: &str| ev("form.created", json!({ "form": { "id": id, "sessionID": SES, "title": "Pick a db", "fields": [] } }));
    feed(&mut b, &[created(), form("frm_1")], 1);
    assert_eq!(state(&b), Some(State::NeedsInput));
    assert_eq!(b.get(&key()).unwrap().asks[0].summary, "Pick a db");
    feed(&mut b, &[ev("form.cancelled", json!({ "id": "frm_1", "sessionID": SES }))], 2);
    assert_eq!(state(&b), Some(State::Idle));
    feed(&mut b, &[form("frm_2"), ev("form.replied", json!({ "id": "frm_2", "sessionID": SES, "answer": {} }))], 3);
    assert_eq!(state(&b), Some(State::Idle));
}

#[test]
fn a_failed_execution_is_an_error_with_its_message() {
    let mut b = Board::default();
    let failed = ev("session.execution.failed", json!({ "sessionID": SES, "error": { "type": "provider", "message": "rate limited" } }));
    feed(&mut b, &[created(), failed], 1);
    let s = b.get(&key()).unwrap();
    assert_eq!(s.state(), State::Error);
    assert_eq!(s.detail.as_deref(), Some("rate limited"));
}

#[test]
fn an_interrupted_execution_goes_quiet() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("session.execution.interrupted", json!({ "sessionID": SES, "reason": "user" }))], 1);
    assert_eq!(state(&b), Some(State::Idle));
}

#[test]
fn a_retry_status_shows_its_message_while_running() {
    let mut b = Board::default();
    let retry = ev("session.status", json!({ "sessionID": SES, "status": { "type": "retry", "attempt": 2, "message": "overloaded", "next": 5 } }));
    feed(&mut b, &[created(), ev("session.execution.started", json!({ "sessionID": SES })), retry], 1);
    let s = b.get(&key()).unwrap();
    assert_eq!(s.state(), State::Running);
    assert_eq!(s.detail.as_deref(), Some("retry 2: overloaded"));
}

#[test]
fn archived_and_deleted_sessions_disappear_and_stay_gone_until_unarchived() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("session.archived", json!({ "sessionID": SES })), ev("session.execution.started", json!({ "sessionID": SES }))], 1);
    assert!(b.get(&key()).is_none());
    feed(&mut b, &[ev("session.unarchived", json!({ "sessionID": SES })), ev("session.execution.started", json!({ "sessionID": SES }))], 2);
    assert_eq!(state(&b), Some(State::Running));
    feed(&mut b, &[ev("session.deleted", json!({ "sessionID": SES })), ev("session.execution.succeeded", json!({ "sessionID": SES }))], 3);
    assert!(b.get(&key()).is_none());
}

#[test]
fn reconcile_after_a_reconnect_rebuilds_running_and_pending_state() {
    let mut b = Board::default();
    // Before the disconnect: "gone" was running, "kept" had an approval that has since been answered.
    let other = |id: &str| ev("session.execution.started", json!({ "sessionID": id }));
    feed(&mut b, &[other("ses_gone"), other("ses_kept")], 1);
    feed(&mut b, &[ev("permission.asked", json!({ "id": "per_old", "sessionID": "ses_kept", "action": "bash", "resources": [] }))], 1);

    let active = json!({ "data": { "ses_kept": { "type": "running" }, "ses_new": { "type": "running" } } });
    let details = vec![
        opencode::Detail {
            info: json!({ "data": { "id": "ses_kept", "title": "kept", "location": { "directory": "/k" } } }),
            permissions: json!({ "data": [] }),
            forms: json!({ "data": [] }),
        },
        opencode::Detail {
            info: json!({ "data": { "id": "ses_new", "title": "fresh", "location": { "directory": "/n" } } }),
            permissions: json!({ "data": [{ "id": "per_new", "sessionID": "ses_new", "action": "edit", "resources": ["src/a.rs"] }] }),
            forms: json!({ "data": [] }),
        },
    ];
    opencode::reconcile(&mut b, &active, &details, 9);

    let get = |id: &str| b.get(&Key::new(Tool::OpenCode, id)).unwrap();
    assert_eq!(get("ses_gone").state(), State::Done);
    assert_eq!(get("ses_kept").state(), State::Running);
    assert_eq!(get("ses_kept").title, "kept");
    assert_eq!(get("ses_new").state(), State::NeedsApproval);
    assert_eq!(get("ses_new").dir, "/n");
    assert_eq!(get("ses_new").asks[0].summary, "edit: src/a.rs");
}

#[test]
fn a_dismissed_row_stays_hidden_through_repeats_and_a_resync_until_the_next_run() {
    let mut b = Board::default();
    let done = ev("session.execution.succeeded", json!({ "sessionID": SES }));
    feed(&mut b, &[created(), ev("session.execution.started", json!({ "sessionID": SES })), done.clone()], 1_000);
    b.dismiss(&key());
    feed(&mut b, std::slice::from_ref(&done), 2_000);
    opencode::reconcile(&mut b, &json!({ "data": {} }), &[], 3_000);
    assert!(b.rows(3_000).is_empty());
    feed(&mut b, &[ev("session.execution.started", json!({ "sessionID": SES }))], 4_000);
    assert_eq!(b.rows(4_000).len(), 1);
    feed(&mut b, &[done], 5_000);
    assert_eq!(b.rows(5_000).first().map(|s| (s.state(), s.since)), Some((State::Done, 5_000)));
}

fn reply_to(b: &Board, sid: &str) -> Vec<Option<Reply>> {
    b.get(&Key::new(Tool::OpenCode, sid)).unwrap().asks.iter().map(|a| a.reply.clone()).collect()
}

#[test]
fn a_permission_carries_where_its_reply_goes_and_a_form_does_not() {
    let mut b = Board::default();
    let asked = ev("permission.asked", json!({ "id": "per_1", "sessionID": SES, "action": "bash", "resources": ["ls"] }));
    let form = ev("form.created", json!({ "form": { "id": "frm_1", "sessionID": SES, "title": "Pick a db", "fields": [] } }));
    feed(&mut b, &[created(), asked, form], 1);
    assert_eq!(reply_to(&b, SES), [Some(Reply::opencode_permission(SES, "per_1", vec![])), None]);
}

#[test]
fn a_permission_carries_the_patterns_always_would_save() {
    // The real request of proof/control-probe/opencode-always.out: `save` is `["echo *"]`.
    let mut b = Board::default();
    let asked = ev("permission.asked", json!({ "id": "per_1", "sessionID": SES, "action": "shell", "resources": ["echo rail-always-1"], "save": ["echo *"] }));
    feed(&mut b, &[created(), asked], 1);
    assert_eq!(reply_to(&b, SES), [Some(Reply::opencode_permission(SES, "per_1", vec!["echo *".into()]))]);

    // The resync's pending list gives the same patterns.
    let mut b = Board::default();
    let details = vec![opencode::Detail {
        info: json!({ "data": { "id": SES, "title": "t", "location": { "directory": "/n" } } }),
        permissions: json!({ "data": [{ "id": "per_1", "sessionID": SES, "action": "shell", "resources": ["echo a"], "save": ["echo *", "", 3] }] }),
        forms: json!({ "data": [] }),
    }];
    opencode::reconcile(&mut b, &json!({ "data": { SES: {} } }), &details, 2);
    assert_eq!(reply_to(&b, SES), [Some(Reply::opencode_permission(SES, "per_1", vec!["echo *".into()]))], "blank and non-text patterns are dropped");
}

#[test]
fn an_opencode_row_takes_a_message() {
    let mut b = Board::default();
    feed(&mut b, &[created()], 1);
    assert_eq!(b.get(&key()).unwrap().prompt, Some(PromptTo::OpenCode { session: SES.into() }));
}

#[test]
fn a_permission_seen_first_in_a_resync_carries_its_reply_target() {
    let mut b = Board::default();
    let active = json!({ "data": { "ses_new": { "type": "running" } } });
    let details = vec![opencode::Detail {
        info: json!({ "data": { "id": "ses_new", "title": "fresh", "location": { "directory": "/n" } } }),
        permissions: json!({ "data": [{ "id": "per_new", "sessionID": "ses_new", "action": "edit", "resources": ["src/a.rs"] }] }),
        forms: json!({ "data": [{ "id": "frm_new", "title": "Which?" }] }),
    }];
    opencode::reconcile(&mut b, &active, &details, 9);
    assert_eq!(reply_to(&b, "ses_new"), [Some(Reply::opencode_permission("ses_new", "per_new", vec![])), None]);
}

/// The question tool's form, as OpenCode v2.4.4 sends it: the form title is the generic
/// "Questions", and the question itself is the first field's description.
fn question_form(id: &str) -> serde_json::Value {
    json!({
        "id": id, "sessionID": SES, "title": "Questions",
        "metadata": { "kind": "question" },
        "fields": [{
            "key": "q0", "title": "Start edge",
            "description": "Should ward start on the left or the right screen edge?",
            "type": "string",
            "options": [{ "value": "Left", "label": "Left" }, { "value": "Right", "label": "Right" }]
        }]
    })
}

#[test]
fn a_question_form_shows_its_first_question_not_the_generic_title() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("form.created", json!({ "form": question_form("frm_1") }))], 1);
    assert_eq!(b.get(&key()).unwrap().asks[0].summary, "Should ward start on the left or the right screen edge?");

    let mut b = Board::default();
    let active = json!({ "data": { SES: { "type": "running" } } });
    let details = vec![opencode::Detail {
        info: json!({ "data": { "id": SES, "title": "edge", "location": { "directory": "/n" } } }),
        permissions: json!({ "data": [] }),
        forms: json!({ "data": [question_form("frm_2")] }),
    }];
    opencode::reconcile(&mut b, &active, &details, 9);
    assert_eq!(b.get(&key()).unwrap().asks[0].summary, "Should ward start on the left or the right screen edge?");
}

#[test]
fn a_form_field_without_a_description_falls_back_to_its_title_then_the_form_title() {
    let mut b = Board::default();
    let field_title = json!({ "id": "frm_1", "sessionID": SES, "title": "Questions", "fields": [{ "key": "q0", "title": "Start edge" }] });
    feed(&mut b, &[created(), ev("form.created", json!({ "form": field_title }))], 1);
    assert_eq!(b.get(&key()).unwrap().asks[0].summary, "Start edge");
}

/// What the rail shows as the question of a form with `fields`.
fn asked(fields: serde_json::Value) -> String {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("form.created", json!({ "form": { "id": "frm_1", "sessionID": SES, "title": "Sign in", "fields": fields } }))], 1);
    b.get(&key()).unwrap().asks[0].summary.clone()
}

/// OpenCode 2.4.4 marks a field it never asks with `hidden` (it sends the default), and one it asks
/// only after certain answers with `when`. An `external` field, a link to open, always shows.
#[test]
fn a_form_asks_what_its_first_field_the_user_can_see_says() {
    let hidden = json!({ "key": "flow", "type": "string", "description": "Internal flow id", "hidden": true, "default": "device" });
    let visible = json!({ "key": "org", "type": "string", "description": "Which organization?" });
    let when = |op: &str, value: &str| json!({ "key": "code", "type": "string", "description": "Paste the code", "when": [{ "key": "flow", "op": op, "value": value }] });
    assert_eq!(asked(json!([hidden, visible])), "Which organization?");
    assert_eq!(asked(json!([hidden, when("eq", "browser"), visible])), "Which organization?", "a condition the hidden default does not meet");
    assert_eq!(asked(json!([hidden, when("eq", "device"), visible])), "Paste the code", "a condition the hidden default meets");
    assert_eq!(asked(json!([hidden, when("neq", "browser"), visible])), "Paste the code");
    assert_eq!(asked(json!([{ "key": "url", "type": "external", "description": "Open the sign-in page", "hidden": true }, visible])), "Open the sign-in page");
    assert_eq!(asked(json!([hidden])), "Sign in", "nothing to ask: the form's title");
}

/// `session.created` carries only a slug; the title comes from `GET /api/session/{id}`.
#[test]
fn a_session_info_names_a_session_the_event_only_gave_a_slug() {
    let mut b = Board::default();
    feed(&mut b, &[created()], 1);
    let info = json!({ "data": { "id": SES, "title": "Verify the reconnect path", "location": { "directory": "/w/ward" } } });
    opencode::apply_info(&mut b, &info, 2);
    let s = b.get(&key()).unwrap();
    assert_eq!(s.title, "Verify the reconnect path");
    assert_eq!(s.dir, "/w/ward");
    // An info with no title keeps what the rail has.
    opencode::apply_info(&mut b, &json!({ "data": { "id": SES, "title": "" } }), 3);
    assert_eq!(b.get(&key()).unwrap().title, "Verify the reconnect path");
}

fn form_reply(form: serde_json::Value) -> Option<Reply> {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("form.created", json!({ "form": form }))], 1);
    b.get(&key()).unwrap().asks[0].reply.clone()
}

/// The reply target of an OpenCode form `form` whose question is `question`.
fn question(form: &str, question: &str, field: &str, choices: Vec<Choice>, custom: bool) -> Reply {
    Reply { route: Route::OpenCode { session: SES.into(), request: form.into() }, shape: Shape::Question { question: question.into(), field: field.into(), choices, custom } }
}

fn choices(pairs: &[(&str, &str)]) -> Vec<Choice> {
    pairs.iter().map(|(value, label)| Choice { value: (*value).into(), label: (*label).into() }).collect()
}

#[test]
fn a_one_question_form_carries_its_field_and_choices() {
    let want = question("frm_1", "Should ward start on the left or the right screen edge?", "q0", choices(&[("Left", "Left"), ("Right", "Right")]), false);
    assert_eq!(form_reply(question_form("frm_1")), Some(want.clone()));
    assert_eq!(want.request(), "frm_1");

    // The resync's `/form` list gives the same target.
    let mut b = Board::default();
    let active = json!({ "data": { SES: { "type": "running" } } });
    let details = vec![opencode::Detail {
        info: json!({ "data": { "id": SES, "title": "edge", "location": { "directory": "/n" } } }),
        permissions: json!({ "data": [] }),
        forms: json!({ "data": [question_form("frm_1")] }),
    }];
    opencode::reconcile(&mut b, &active, &details, 9);
    assert_eq!(b.get(&key()).unwrap().asks[0].reply, Some(want));
}

#[test]
fn a_custom_field_or_one_with_no_options_takes_typed_text() {
    let mut form = question_form("frm_1");
    form["fields"][0]["custom"] = json!(true);
    let Some(Reply { shape: Shape::Question { custom, choices, .. }, .. }) = form_reply(form) else { panic!("a form reply") };
    assert!(custom);
    assert_eq!(choices.len(), 2);

    let free = json!({ "id": "frm_2", "sessionID": SES, "title": "Name", "fields": [{ "key": "name", "type": "string" }] });
    assert_eq!(form_reply(free), Some(question("frm_2", "Name", "name", vec![], false)));
}

#[test]
fn a_form_the_rail_cannot_answer_in_one_click_has_no_reply_target() {
    let mut two = question_form("frm_1");
    two["fields"] = json!([two["fields"][0].clone(), { "key": "q1", "type": "string", "description": "And the theme?" }]);
    assert_eq!(form_reply(two), None, "two questions open the session");

    let flag = json!({ "id": "frm_2", "sessionID": SES, "title": "Sure?", "fields": [{ "key": "ok", "type": "boolean" }] });
    assert_eq!(form_reply(flag), None, "only string fields");

    let many = json!({ "id": "frm_3", "sessionID": SES, "title": "Pick", "fields": [{ "key": "tags", "type": "multiselect", "options": [{ "value": "a", "label": "A" }] }] });
    assert_eq!(form_reply(many), None, "a multiselect needs more than one click");

    assert_eq!(form_reply(json!({ "id": "frm_4", "sessionID": SES, "title": "Empty", "fields": [] })), None);
}

#[test]
fn a_hidden_field_does_not_count() {
    let mut form = question_form("frm_1");
    form["fields"] = json!([{ "key": "token", "type": "string", "hidden": true, "description": "Session token" }, form["fields"][0].clone()]);
    let Some(Reply { shape: Shape::Question { question, field, .. }, .. }) = form_reply(form) else { panic!("a form reply") };
    assert_eq!((question.as_str(), field.as_str()), ("Should ward start on the left or the right screen edge?", "q0"));
}

// ---------------------------------------------------------------- after a deny
//
// Failure modes: a denied session moves to Working and reads as if the command ran; the note
// outlives the next run or a new ask; an allowed command says "Denied".

fn ask_rm() -> String {
    ev("permission.asked", json!({ "id": "per_1", "sessionID": SES, "action": "shell", "resources": ["rm -rf target"] }))
}

fn replied(reply: &str) -> String {
    ev("permission.replied", json!({ "sessionID": SES, "requestID": "per_1", "reply": reply }))
}

fn denied(b: &Board) -> Option<String> {
    b.get(&key()).and_then(|s| s.denied.as_ref()).map(ward_core::Denied::line)
}

#[test]
fn a_denied_command_is_named_on_its_session_while_it_keeps_working() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("session.execution.started", json!({ "sessionID": SES })), ask_rm(), replied("reject")], 1);
    assert_eq!(denied(&b).as_deref(), Some("Denied: rm -rf target"));
    feed(&mut b, &[ev("session.status", json!({ "sessionID": SES, "status": { "type": "busy" } }))], 2);
    assert_eq!(state(&b), Some(State::Running));
    assert_eq!(denied(&b).as_deref(), Some("Denied: rm -rf target"), "still there while it works on without it");
}

#[test]
fn the_deny_note_goes_with_the_next_state_change_or_a_new_ask() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("session.execution.started", json!({ "sessionID": SES })), ask_rm(), replied("reject")], 1);
    feed(&mut b, &[ev("session.execution.succeeded", json!({ "sessionID": SES }))], 2);
    assert_eq!(denied(&b), None, "the run ended");
    feed(&mut b, &[ev("session.execution.started", json!({ "sessionID": SES })), ask_rm(), replied("reject")], 3);
    let again = ev("permission.asked", json!({ "id": "per_2", "sessionID": SES, "action": "shell", "resources": ["ls"] }));
    feed(&mut b, &[again], 4);
    assert_eq!(denied(&b), None, "a new ask");
}

#[test]
fn an_allowed_command_leaves_no_note() {
    let mut b = Board::default();
    feed(&mut b, &[created(), ask_rm(), replied("once")], 1);
    assert_eq!(denied(&b), None);
}

#[test]
fn a_deny_reason_follows_the_command() {
    let d = ward_core::Denied { command: "rm -rf target".into(), reason: Some("Use cargo clean instead".into()) };
    assert_eq!(d.line(), "Denied: rm -rf target · “Use cargo clean instead”");
}

/// Real events of sessions that existed before the rail started (OpenCode v2.4.4,
/// proof/council/neon/opencode-sse-full.json and opencode-sse-events.json): their data has no
/// folder, but the event's `location` names it.
#[test]
fn an_ask_from_a_session_the_rail_never_saw_takes_its_folder_from_the_event() {
    let permission = r#"data: {"id":"evt_24890e90d002dwBMA1hWh5iubt","created":1796513786125,"type":"permission.asked","location":{"directory":"/private/var/folders/l9/T/ward-neon-preexisting-fmnjbzr9"},"data":{"id":"per_24890e90d0015adiq23pjWAVRX","sessionID":"ses_db76f1ab4ffeI5e34Z4IJpjEJx","action":"shell","resources":["rm -rf dist"]}}"#;
    let form = r#"data: {"id":"evt_2488e532e001Ro6TIiBMA8fcXn","created":1796513616686,"type":"form.created","location":{"directory":"/private/var/folders/l9/T/ward-neon-projA-dwczlfpj"},"data":{"form":{"id":"frm_2488e532d001t9CT5yXscB3sCK","sessionID":"ses_db771aea1ffeEFGQyo2lEWLq1J","title":"Questions","fields":[{"key":"edge","description":"Left or right edge?","type":"string","options":[{"value":"left","label":"Left"},{"value":"right","label":"Right"}]}]}}}"#;
    let mut b = Board::default();
    for (line, sid, dir) in [
        (permission, "ses_db76f1ab4ffeI5e34Z4IJpjEJx", "/private/var/folders/l9/T/ward-neon-preexisting-fmnjbzr9"),
        (form, "ses_db771aea1ffeEFGQyo2lEWLq1J", "/private/var/folders/l9/T/ward-neon-projA-dwczlfpj"),
    ] {
        opencode::apply_line(&mut b, line, 1);
        let s = b.get(&Key::new(Tool::OpenCode, sid)).expect("a row");
        assert_eq!(s.dir, dir);
        assert_eq!(s.title, dir.rsplit('/').next().unwrap(), "the folder names it until the title comes");
        assert_eq!(s.jump, Jump::OpenCode { session: sid.into(), dir: dir.into() }, "a click opens it in its folder");
        assert!(s.state().needs_you());
    }
}

#[test]
fn a_chained_shell_command_shows_every_part_and_each_part_reaches_the_risk_check() {
    // OpenCode 2.4.4 splits `rm -rf target && git reset --hard` into one resource per command
    // (proof/video-r4/take3/take.log: ['rm -rf target', 'git reset --hard']). The row showed only
    // `rm -rf target`, so a Deny-worthy `git reset --hard` was hidden.
    let mut b = Board::default();
    let asked = ev("permission.asked", json!({ "id": "per_1", "sessionID": SES, "action": "shell",
        "resources": ["rm -rf target", "git reset --hard"], "save": ["rm *", "git reset *"],
        "source": { "type": "tool", "messageID": "msg_1", "id": "prt_1" } }));
    feed(&mut b, &[created(), asked], 5);
    let summary = b.get(&key()).unwrap().asks[0].summary.clone();
    assert_eq!(summary, "shell: rm -rf target && git reset --hard");
    let command = summary.split_once(": ").unwrap().1;
    assert!(ward_core::risk::destructive(command));
    // The second part alone is what makes it destructive when the first part is harmless.
    let mut b = Board::default();
    let asked = ev("permission.asked", json!({ "id": "per_2", "sessionID": SES, "action": "shell", "resources": ["cargo test", "git reset --hard"] }));
    feed(&mut b, &[created(), asked], 5);
    let summary = b.get(&key()).unwrap().asks[0].summary.clone();
    assert!(ward_core::risk::destructive(summary.split_once(": ").unwrap().1), "{summary}");

    // Several files of one edit are listed, not chained.
    let mut b = Board::default();
    feed(&mut b, &[created(), ev("permission.asked", json!({ "id": "per_3", "sessionID": SES, "action": "edit", "resources": ["src/a.rs", "src/b.rs"] }))], 5);
    assert_eq!(b.get(&key()).unwrap().asks[0].summary, "edit: src/a.rs, src/b.rs");
}
