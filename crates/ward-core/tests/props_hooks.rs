//! Property tests (tear-pbt) for the Claude Code and Codex hooks: any hook input is read without
//! a panic, an ask that shows names its own request and shows its command as it will run, a Codex
//! patch's diff is the diff it applies, and the hook prints a decision only for an answer that
//! fits the ask.

use serde_json::{Map, Value, json};
use tear_pbt::prelude::*;
use ward_core::claude_hook::{self, Agent, Arrival, HookReply, HookRequest};
use ward_core::codex_hook;
use ward_core::context::{DIFF_LINES, DiffLine};
use ward_core::{Answer, Board, Choice, Key, Reply, Route, Shape, Tool};

/// Text a tool may send: any Unicode, plus the characters that draw as something else.
fn text() -> Gen<String> {
    gens::one_of([
        gens::string(),
        gens::constant_from(vec!["", " ", "ls", "rm -rf target", "a\nb", "a\rb", "a\u{202E}b", "a\u{200B}", "\t", "é", "*** End Patch"]).map(str::to_owned),
    ])
}

/// Any JSON value, with keys the parsers read so that nested shapes get hit.
fn json() -> Gen<Value> {
    let leaf = gens::one_of([
        gens::constant(Value::Null),
        gens::bool().map(Value::from),
        gens::i64_range(i64::MIN..=i64::MAX).map(Value::from),
        gens::u64_range(0..=u64::MAX).map(Value::from),
        gens::f64().allow_nan(false).allow_infinity(false).map(|f| json!(f)),
        text().map(Value::from),
    ]);
    let key = gens::one_of([
        gens::constant_from(vec!["command", "questions", "question", "options", "label", "multiSelect", "file_path", "path", "url", "old_string", "new_string", "content", "edits"]).map(str::to_owned),
        gens::string(),
    ]);
    gens::recursive(leaf, move |inner| {
        gens::one_of([gens::vec(inner.clone(), 0..=4).map(Value::from), gens::vec(gens::tuple((key.clone(), inner)), 0..=4).map(|kv| Value::Object(kv.into_iter().collect::<Map<_, _>>()))])
    })
}

fn request() -> Gen<HookRequest> {
    let tool = gens::frequency([(3, gens::constant("Bash".to_owned())), (3, gens::constant_from(vec!["AskUserQuestion", "Edit", "Write", "apply_patch", "mcp__x__y"]).map(str::to_owned)), (1, gens::string())]);
    let input = gens::frequency([(1, json()), (2, text().map(|c| json!({ "command": c, "description": "x" })))]);
    gens::tuple((gens::bool(), text(), text(), tool, input, gens::option(gens::u32_range(0..=u32::MAX)))).map(|(codex, session_id, cwd, tool_name, tool_input, pid)| HookRequest {
        agent: if codex { Agent::Codex } else { Agent::Claude },
        session_id,
        cwd,
        tool_name,
        tool_input,
        pid,
        ..HookRequest::default()
    })
}

#[tear_pbt::test(runs = 1000)]
fn a_hook_ask_shows_its_own_request_and_its_command_as_it_will_run() {
    property(request(), |cx, req| {
        // Claude Code's and Codex's Bash schema requires a string `command`.
        assume!(req.tool_name != "Bash" || req.tool_input.get("command").is_some_and(Value::is_string));
        let mut board = Board::default();
        let (tool, arrival) = match req.agent {
            Agent::Claude => (Tool::Claude, claude_hook::arrive(&mut board, &req, "ask-1", 1_000)),
            Agent::Codex => (Tool::Codex, codex_hook::arrive(&mut board, &req, "ask-1", 1_000, &|_| true)),
        };
        cx.collect(format!("{:?} {} {arrival:?}", req.agent, if req.tool_name == "Bash" { "Bash" } else { "other" }));
        if arrival == Arrival::Pass {
            return;
        }
        let row = board.get(&Key::new(tool, req.session_id.clone())).expect("a shown ask has a row");
        let ask = row.asks.iter().find(|a| a.id == "ask-1").expect("the ask is on its row");
        let route = &ask.reply.as_ref().expect("a hook ask is answerable").route;
        let named = match route {
            Route::Claude { session, ask } | Route::Codex { session, ask } => (session.as_str(), ask.as_str()),
            other => panic!("a hook ask routed to {other:?}"),
        };
        prop_assert_eq!(named, (req.session_id.as_str(), "ask-1"));
        if req.tool_name == "Bash" {
            let command = req.tool_input.get("command").and_then(Value::as_str);
            prop_assert!(command.is_some_and(claude_hook::shows_as_is), "a Bash ask shows a command that does not read as it runs: {command:?}");
            prop_assert_eq!(ask.summary.clone(), format!("shell: {}", command.unwrap_or_default()));
        }
    })
    .check();
}

/// One line of a hunk, as the patch writes it.
#[derive(Clone, Debug)]
enum Line {
    Same(String),
    Add(String),
    Del(String),
    Hunk(String),
}

/// A line's text: anything but a line break. Codex reads a CR before the newline as part of the
/// break, so a text never ends in one.
fn line_text() -> Gen<String> {
    text().map(|t| t.replace('\n', "").trim_end_matches('\r').to_owned())
}

fn line() -> Gen<Line> {
    gens::one_of([
        line_text().map(Line::Same),
        line_text().map(Line::Add),
        line_text().map(Line::Del),
        gens::alphanumeric().filter(|h| !h.is_empty()).map(Line::Hunk),
    ])
}

#[tear_pbt::test(runs = 1000)]
fn a_codex_patch_shows_the_lines_it_changes() {
    let path = gens::alphanumeric().filter(|p| !p.is_empty());
    property(gens::tuple((path, gens::vec(line(), 1..=12))), |_cx, (path, lines)| {
        assume!(lines.iter().any(|l| matches!(l, Line::Add(_) | Line::Del(_))));
        let mut patch = format!("*** Begin Patch\n*** Update File: {path}.rs\n");
        let mut want = Vec::new();
        for l in &lines {
            let (written, shown) = match l {
                Line::Same(t) => (format!(" {t}"), DiffLine::Same(t.clone())),
                Line::Add(t) => (format!("+{t}"), DiffLine::Add(t.clone())),
                Line::Del(t) => (format!("-{t}"), DiffLine::Del(t.clone())),
                Line::Hunk(h) => (format!("@@ {h}"), DiffLine::Hunk(h.clone())),
            };
            patch.push_str(&written);
            patch.push('\n');
            want.push(shown);
        }
        patch.push_str("*** End Patch\n");
        let added = lines.iter().filter(|l| matches!(l, Line::Add(_))).count();
        let removed = lines.iter().filter(|l| matches!(l, Line::Del(_))).count();
        want.truncate(DIFF_LINES);
        let change = codex_hook::patch_change(&patch, "/w").expect("a one-file update reads");
        prop_assert_eq!(change.path, format!("/w/{path}.rs"));
        prop_assert_eq!((change.added, change.removed), (added, removed));
        prop_assert_eq!(change.lines, want, "patch: {patch:?}");
    })
    .check();
}

fn answer() -> Gen<Answer> {
    gens::one_of([
        gens::constant(Answer::Allow),
        gens::constant(Answer::AllowAlways),
        gens::option(text()).map(|reason| Answer::Deny { reason }),
        text().map(Answer::Choose),
        text().map(Answer::Text),
    ])
}

fn shape() -> Gen<Shape> {
    gens::one_of([
        gens::constant(Shape::Permission { always: vec![] }),
        gens::tuple((text(), gens::vec(text(), 0..=3), gens::bool())).map(|(question, labels, custom)| Shape::Question {
            field: question.clone(),
            question,
            choices: labels.into_iter().map(|l| Choice { value: l.clone(), label: l }).collect(),
            custom,
        }),
    ])
}

#[tear_pbt::test(runs = 1000)]
fn the_hook_prints_a_decision_only_for_an_answer_that_fits() {
    property(gens::tuple((shape(), answer(), json())), |_cx, (shape, answer, input)| {
        let reply = Reply { route: Route::Claude { session: "s".into(), ask: "a".into() }, shape: shape.clone() };
        prop_assert_eq!(claude_hook::decision(&input, &HookReply::Pass), None);
        let Ok(hook) = claude_hook::hook_reply(&reply, &answer) else { return };
        let printed: Value = serde_json::from_str(&claude_hook::decision(&input, &hook).expect("an answer prints")).expect("JSON");
        let behavior = printed.pointer("/hookSpecificOutput/decision/behavior").and_then(Value::as_str);
        match (&shape, &answer) {
            (Shape::Permission { .. }, Answer::Allow) => prop_assert_eq!(behavior, Some("allow")),
            (Shape::Permission { .. }, Answer::Deny { .. }) => prop_assert_eq!(behavior, Some("deny")),
            (Shape::Question { question, choices, .. }, Answer::Choose(v)) => {
                prop_assert!(choices.iter().any(|c| &c.value == v), "sent {v:?}, not an option");
                prop_assert_eq!(printed.pointer("/hookSpecificOutput/decision/updatedInput/answers").and_then(|a| a.get(question)).and_then(Value::as_str), Some(v.as_str()));
            }
            (Shape::Question { custom: true, .. }, Answer::Text(t)) => prop_assert!(!t.trim().is_empty()),
            other => panic!("{other:?} printed {printed}"),
        }
    })
    .check();
}
