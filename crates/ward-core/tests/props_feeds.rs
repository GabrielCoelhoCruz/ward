//! Property tests (tear-pbt) for the feed parsers: whatever a tool sends, the rail does not panic,
//! never offers Allow on a permission whose command it could not read, and sends each answer to
//! the request it was built for.

use serde_json::{Map, Value, json};
use tear_pbt::prelude::*;
use ward_core::audit::{self, ClaudeFile, Tally};
use ward_core::WaitLog;
use ward_core::{Answer, Board, Key, Outgoing, Reply, Route, Shape, Tool, claude, opencode, problem, rex, t3};

/// Text a tool may send: any Unicode, plus ids, times and characters that draw as something else.
fn text() -> Gen<String> {
    gens::one_of([
        gens::string(),
        gens::constant_from(vec![
            "", " ", "s1", "ses_1", "per_1", "r1", "t1", "rm -rf target", "a\rb", "a\u{202E}b", "é", "#", "## h", "1. x", "[a](b)",
            "2026-12-04T17:45:00.814922-03:00", "2026-12-04T17:45:00Z", "9999-99-99T99:99:99+99:99", "blocked", "working", "permission",
        ])
        .map(str::to_owned),
    ])
}

fn number() -> Gen<Value> {
    gens::one_of([
        gens::i64_range(i64::MIN..=i64::MAX).map(Value::from),
        gens::u64_range(0..=u64::MAX).map(Value::from),
        gens::f64().allow_nan(false).allow_infinity(false).map(|f| json!(f)),
    ])
}

/// Keys the parsers read, so that nested shapes get hit.
const KEYS: &[&str] = &[
    "type", "data", "id", "sessionID", "sessionId", "requestID", "form", "fields", "options", "action", "resources", "save", "message", "status",
    "state", "kind", "pid", "startedAt", "cwd", "name", "location", "directory", "title", "slug", "record", "records", "payload", "event",
    "session_id", "block_id", "ids", "owner", "updated_at", "msg", "item", "questions", "question", "prompt", "requestKind", "turnItems",
    "requestId", "ordinal", "text", "parentItemId", "fileName", "oldStr", "newStr", "content", "finish", "hidden", "key", "value", "label",
];

fn json() -> Gen<Value> {
    let leaf = gens::one_of([gens::constant(Value::Null), gens::bool().map(Value::from), number(), text().map(Value::from)]);
    let key = gens::frequency([(4, gens::constant_from(KEYS.to_vec()).map(str::to_owned)), (1, gens::string())]);
    gens::recursive(leaf, move |inner| {
        gens::one_of([
            gens::vec(inner.clone(), 0..=4).map(Value::from),
            gens::vec(gens::tuple((key.clone(), inner)), 0..=5).map(|kv| Value::Object(kv.into_iter().collect::<Map<_, _>>())),
        ])
    })
}

fn now() -> Gen<u64> {
    gens::u64_range(0..=4_000_000_000_000)
}

#[tear_pbt::test(runs = 500)]
fn no_feed_input_panics() {
    property(gens::tuple((gens::vec(json(), 1..=6), now())), |_cx, (values, now)| {
        let mut board = Board::default();
        for v in &values {
            let line = v.to_string();
            opencode::apply_event(&mut board, v, now);
            opencode::apply_line(&mut board, &format!("data: {line}"), now);
            opencode::reconcile(&mut board, v, &[opencode::Detail { info: v.clone(), permissions: v.clone(), forms: v.clone() }], now);
            let _ = opencode::last_brief(v);
            rex::apply_line(&mut board, &line, now);
            rex::reconcile(&mut board, &[rex::BlockSnapshot { session: "s".into(), block: "b".into(), process: v.clone(), status: v.clone() }], now);
            let _ = (rex::sessions(v), rex::blocks(v), rex::process_pids(v));
            let _ = claude::apply_snapshot(&mut board, &line, now);
            let _ = claude::session_file(&line);
            if let Ok(frames) = t3::parse_message(&line) {
                for frame in frames {
                    if let t3::Frame::Chunk { items, .. } = frame {
                        let _ = (t3::last_sequence(&items), t3::pending_requests(&items));
                        t3::apply(&mut board, items, now);
                    }
                }
            }
            t3::apply_detail(&mut board, "t1", "r1", v);
            let _ = t3::context(v, "r1");
            let mut tally = Tally::new("Claude Code");
            let mut file = ClaudeFile::new(&mut tally, 0);
            file.line(&line);
            file.finish();
            let _ = audit::opencode_rows(&line, &mut Tally::new("OpenCode"));
            let _ = WaitLog::from_json(&line);
        }
    })
    .check();
}

#[tear_pbt::test(runs = 1000)]
fn free_text_parses_without_a_panic() {
    property(gens::tuple((text(), now())), |_cx, (t, now)| {
        let mut board = Board::default();
        opencode::apply_line(&mut board, &t, now);
        rex::apply_line(&mut board, &t, now);
        let _ = claude::apply_snapshot(&mut board, &t, now);
        let _ = t3::parse_message(&t);
        let _ = opencode::brief(&t);
        let _ = (t3::link(&t, &t), rex::session_label(&t, &t), WaitLog::from_json(&t));
        let _ = problem::opencode_unreachable(&t, problem::Unreachable::Refused);
    })
    .check();
}

#[tear_pbt::test(runs = 300)]
fn a_wait_log_reads_back_what_it_wrote() {
    property(gens::tuple((gens::u32_range(0..=u32::MAX), gens::vec(gens::u64_range(0..=u64::MAX), 0..=8))), |_cx, (day, waits)| {
        let log = WaitLog { day, waits };
        prop_assert_eq!(WaitLog::from_json(&log.to_json()), log);
    })
    .check();
}

#[tear_pbt::test(runs = 500)]
fn the_unreachable_message_never_shows_a_user_or_password() {
    let part = || gens::alphanumeric().filter(|s| !s.is_empty());
    // A password of digits can equal the start of the port, and `user:pass` would then match the
    // `host:port` the message shows.
    let pass = part().map(|p| format!("p{p}"));
    property(gens::tuple((part(), pass, part(), gens::u16_range(1..=u16::MAX), text())), |_cx, (user, pass, host, port, path)| {
        let url = format!("http://{user}:{pass}@{host}:{port}/{path}");
        let what = problem::opencode_unreachable(&url, problem::Unreachable::TimedOut).what;
        prop_assert!(what.contains(&format!("{host}:{port}")), "{what}");
        prop_assert!(!what.contains(&format!("{pass}@")) && !what.contains(&format!("{user}:{pass}")), "{what}");
    })
    .check();
}

/// A permission's `resources` as OpenCode 2.4 sends them: one string or more, at least one with
/// text (a shell permission carries each command, or the whole line when its scanner fails).
fn resources() -> Gen<Value> {
    let resource = gens::one_of([text(), gens::constant(" ".to_owned())]);
    gens::vec(resource, 1..=3).filter(|rs| rs.iter().any(|r| !r.trim().is_empty())).map(Value::from)
}

/// Every Allow the rail offers for an OpenCode permission shows each resource it allows.
#[tear_pbt::test(runs = 1000)]
fn an_opencode_permission_offers_allow_only_on_what_it_shows() {
    let action = gens::constant_from(vec!["shell", "bash", "edit", "webfetch", "external_directory"]).map(str::to_owned);
    property(gens::tuple((action, resources(), gens::option(text()), gens::bool())), |_cx, (action, resources, message, resync)| {
        let mut p = json!({ "id": "per_1", "sessionID": "ses_1", "action": action, "resources": resources });
        if let Some(m) = message {
            p["message"] = json!(m);
        }
        let mut board = Board::default();
        if resync {
            let active = json!({ "data": { "ses_1": { "type": "running" } } });
            let detail = opencode::Detail { info: json!({ "id": "ses_1" }), permissions: json!({ "data": [p.clone()] }), forms: json!({ "data": [] }) };
            opencode::reconcile(&mut board, &active, &[detail], 1_000);
        } else {
            opencode::apply_event(&mut board, &json!({ "type": "permission.asked", "data": p }), 1_000);
        }
        let ask = board.get(&Key::new(Tool::OpenCode, "ses_1")).and_then(|s| s.asks.first()).expect("the permission shows").clone();
        let Some(reply) = ask.reply else { return };
        prop_assert_eq!(reply.route.clone(), Route::OpenCode { session: "ses_1".into(), request: "per_1".into() });
        let shown = p["resources"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|r| !r.trim().is_empty());
        for r in shown {
            prop_assert!(ask.summary.contains(r), "{:?} hides {r:?}", ask.summary);
        }
    })
    .check();
}

/// A T3 Code command card offers Allow only once the command it runs shows, as T3 Code sent it.
#[tear_pbt::test(runs = 1000)]
fn a_t3_command_offers_allow_only_on_the_command_it_shows() {
    let prompt = gens::option(gens::one_of([text().map(Value::from), number(), gens::constant(json!("  ls -la\t")), gens::constant(json!("rm -rf build\u{2028}"))]));
    property(prompt, |_cx, prompt| {
        let thread = json!({ "id": "t1", "projectId": "p1", "status": "running", "pendingRuntimeRequest": { "id": "r1", "kind": "command" } });
        let frame = json!({ "_tag": "Chunk", "requestId": "1", "values": [{ "kind": "thread.updated", "sequence": 1, "thread": thread }] });
        let Ok(frames) = t3::parse_message(&frame.to_string()) else { panic!("the frame reads") };
        let mut board = Board::default();
        for f in frames {
            if let t3::Frame::Chunk { items, .. } = f {
                t3::apply(&mut board, items, 1_000);
            }
        }
        let mut card = json!({ "type": "approval_request", "requestKind": "command" });
        if let Some(p) = &prompt {
            card["prompt"] = p.clone();
        }
        t3::apply_detail(&mut board, "t1", "r1", &json!({ "item": card }));
        let ask = board.get(&Key::new(Tool::T3, "t1")).and_then(|s| s.asks.first()).expect("the request shows").clone();
        let Some(reply) = ask.reply else { return };
        prop_assert_eq!(reply.route.clone(), Route::T3 { thread: "t1".into(), request: "r1".into() });
        let command = prompt.as_ref().and_then(Value::as_str);
        prop_assert!(command.is_some_and(|c| !c.trim().is_empty()), "Allow offered on {:?}, with no command ({prompt:?})", ask.summary);
        prop_assert_eq!(ask.summary, format!("command: {}", command.unwrap_or_default()));
    })
    .check();
}

/// A built answer goes to the thread and request it was built for, never another.
#[tear_pbt::test(runs = 500)]
fn an_answer_names_the_request_it_was_built_for() {
    let id = || gens::one_of([gens::alphanumeric(), text()]);
    let answer = gens::one_of([gens::constant(Answer::Allow), gens::option(text()).map(|reason| Answer::Deny { reason }), text().map(Answer::Choose), text().map(Answer::Text)]);
    property(gens::tuple((id(), id(), answer, gens::bool())), |_cx, (session, request, answer, question)| {
        let shape = if question { Shape::Question { question: "q".into(), field: "f".into(), choices: vec![], custom: true } } else { Shape::Permission { always: vec![] } };
        let t3_out = Outgoing::Answer { to: Reply { route: Route::T3 { thread: session.clone(), request: request.clone() }, shape: shape.clone() }, answer: answer.clone() };
        if let Ok(body) = t3::command(&t3_out, "ward-1") {
            prop_assert_eq!((body["threadId"].as_str(), body["requestId"].as_str()), (Some(session.as_str()), Some(request.as_str())));
        }
        let oc = Outgoing::Answer { to: Reply { route: Route::OpenCode { session: session.clone(), request: request.clone() }, shape }, answer };
        if let Ok(req) = opencode::request(&oc) {
            let segments: Vec<&str> = req.path.split('/').collect();
            prop_assert_eq!((segments[3], segments[5]), (session.as_str(), request.as_str()), "{}", req.path);
        }
    })
    .check();
}
