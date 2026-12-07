//! Codex CLI control through the rail's `PermissionRequest` hook (`ward hook codex`). Codex shows
//! its own prompt only after the hook returns, so every ask the rail cannot answer must pass at
//! once. Failure modes: Codex's hook input does not parse, or a Claude hook line reads as Codex;
//! a Codex ask lands on a Claude row; a tool the rail cannot show (an MCP call) is held, which
//! blocks Codex's prompt; a patch that touches several files, moves or deletes one gets buttons;
//! a patch's diff shows other lines or counts than it changes; a diff the row cannot show whole is
//! held; Always reaches Codex; a deny with no reason sends an empty message; a row stays on the
//! rail after its last ask ends; the agent's last words come from Codex's injected context.

use ward_core::claude_hook::{self, Agent, Arrival, HookReply, HookRequest};
use ward_core::codex_hook;
use ward_core::context::{self, DiffLine};
use ward_core::{Answer, AskKind, Board, Jump, Key, Reply, Route, Shape, State, Tool};
use serde_json::{Value, json};

/// Codex's hook input as Codex 0.174 sends it (codex-spike.md), plus what `ward hook codex` adds.
fn codex(session: &str, tool: &str, input: Value) -> HookRequest {
    let line = json!({ "session_id": session, "turn_id": "t1", "transcript_path": "/tmp/codex/sessions/rollout-s.jsonl",
        "cwd": "/work/app", "hook_event_name": "PermissionRequest", "model": "gpt-6.2-sol", "permission_mode": "default",
        "tool_name": tool, "tool_input": input });
    let mut req: HookRequest = serde_json::from_value(line).expect("Codex's input parses");
    req.agent = Agent::Codex;
    req.pid = Some(51);
    req
}

fn bash(session: &str, command: &str) -> HookRequest {
    codex(session, "Bash", json!({ "command": command, "description": "Allow it outside the sandbox?" }))
}

fn patch(session: &str, text: &str) -> HookRequest {
    codex(session, "apply_patch", json!({ "command": text }))
}

fn key(id: &str) -> Key {
    Key::new(Tool::Codex, id)
}

fn arrive(b: &mut Board, req: &HookRequest, id: &str) -> Arrival {
    codex_hook::arrive(b, req, id, 1_000, &|_| true)
}

fn reply(b: &Board, id: &str) -> Reply {
    b.get(&key(id)).unwrap().top_ask().unwrap().reply.clone().unwrap()
}

const UPDATE: &str = "*** Begin Patch\n*** Update File: src/a.rs\n@@ fn main\n fn main() {\n-    old();\n+    new();\n+    more();\n }\n@@\n-x\n+y\n*** End Patch";

#[test]
fn a_claude_hook_line_without_an_agent_stays_claude_and_a_codex_line_round_trips() {
    let old = json!({ "session_id": "s1", "cwd": "/w", "tool_name": "Bash", "tool_input": { "command": "ls" }, "config": null, "pid": 4 });
    assert_eq!(serde_json::from_value::<HookRequest>(old).unwrap().agent, Agent::Claude, "a hook from before Codex support");
    let req = bash("s1", "ls");
    let line = serde_json::to_string(&req).unwrap();
    assert!(!line.contains('\n'));
    assert_eq!(serde_json::from_str::<HookRequest>(&line).unwrap(), req);
    assert_eq!(req.transcript_path.as_deref(), Some("/tmp/codex/sessions/rollout-s.jsonl"));
}

#[test]
fn a_command_shows_on_a_codex_row_with_allow_and_deny_and_no_always() {
    let mut b = Board::default();
    assert_eq!(arrive(&mut b, &bash("s1", "touch b.txt"), "a1"), Arrival::Shown);
    let s = b.get(&key("s1")).expect("a Codex row");
    assert!(b.get(&Key::new(Tool::Claude, "s1")).is_none());
    assert_eq!(Tool::Codex.label(), "Codex");
    assert_eq!(s.state(), State::NeedsApproval);
    assert_eq!(s.title, "app");
    assert_eq!(s.jump, Jump::Codex { pid: Some(51) });
    assert_eq!(s.pid, Some(51), "a Rex block that runs this Codex shows once");
    assert_eq!(s.transcript.as_deref(), Some("/tmp/codex/sessions/rollout-s.jsonl"));
    let ask = s.top_ask().unwrap();
    assert_eq!((ask.kind, ask.summary.as_str(), ask.live), (AskKind::Approval, "shell: touch b.txt", true));
    assert_eq!(ask.reply, Some(Reply { route: Route::Codex { session: "s1".into(), ask: "a1".into() }, shape: Shape::Permission { always: vec![] } }));
}

#[test]
fn a_command_shows_exactly_as_it_will_run_or_passes() {
    // verify-v2 #1: Codex runs the command it sent, so the rail must show that text.
    let mut b = Board::default();
    let quoted = "printf 'a\n  b' > out.txt";
    assert_eq!(arrive(&mut b, &bash("s1", quoted), "a1"), Arrival::Shown);
    assert_eq!(b.get(&key("s1")).unwrap().top_ask().unwrap().summary, format!("shell: {quoted}"));
    assert_eq!(arrive(&mut b, &bash("s2", "echo safe\rrm -rf target"), "a2"), Arrival::Pass, "Codex's own prompt shows it");
    assert!(b.get(&key("s2")).is_none());
}

#[test]
fn a_destructive_command_is_marked_so_it_needs_confirm() {
    let mut b = Board::default();
    arrive(&mut b, &bash("s1", "rm -rf target"), "a1");
    assert!(b.get(&key("s1")).unwrap().top_ask().unwrap().destructive());
}

#[test]
fn a_tool_the_rail_cannot_show_passes_at_once() {
    let mut b = Board::default();
    for (tool, input) in [("mcp__github__create_issue", json!({ "title": "x" })), ("Bash", json!({})), ("Bash", json!({ "command": "  " })), ("apply_patch", json!({}))] {
        assert_eq!(arrive(&mut b, &codex("s1", tool, input.clone()), "a1"), Arrival::Pass, "{tool} {input}");
    }
    assert!(b.get(&key("s1")).is_none(), "no row for an ask Codex's own prompt takes");
}

#[test]
fn a_patch_shows_its_own_diff_and_counts() {
    let mut b = Board::default();
    assert_eq!(arrive(&mut b, &patch("s1", UPDATE), "a1"), Arrival::Shown);
    let ask = b.get(&key("s1")).unwrap().top_ask().unwrap().clone();
    assert_eq!(ask.summary, "apply_patch: /work/app/src/a.rs", "the file from the request's own folder");
    assert!(ask.edits_file());
    let change = claude_hook::change(&b, "a1").expect("the patch's diff");
    assert_eq!(change.path, "/work/app/src/a.rs");
    assert_eq!((change.added, change.removed), (3, 2));
    assert_eq!(
        change.lines,
        [
            DiffLine::Hunk("fn main".into()),
            DiffLine::Same("fn main() {".into()),
            DiffLine::Del("    old();".into()),
            DiffLine::Add("    new();".into()),
            DiffLine::Add("    more();".into()),
            DiffLine::Same("}".into()),
            DiffLine::Gap,
            DiffLine::Del("x".into()),
            DiffLine::Add("y".into()),
        ]
    );
}

#[test]
fn two_patches_that_differ_only_in_their_hunk_header_show_apart() {
    // verify-v2 #3: `@@ fn alpha` and `@@ fn beta` gave the same diff, so the rail could not tell
    // which function a patch edits.
    let edit = |selector: &str| format!("*** Begin Patch\n*** Update File: src/a.rs\n@@ {selector}\n-    x();\n+    y();\n*** End Patch");
    let mut b = Board::default();
    arrive(&mut b, &patch("s1", &edit("fn alpha")), "a1");
    arrive(&mut b, &patch("s2", &edit("fn beta")), "a2");
    let (alpha, beta) = (claude_hook::change(&b, "a1").unwrap(), claude_hook::change(&b, "a2").unwrap());
    assert_eq!(alpha.lines, [DiffLine::Hunk("fn alpha".into()), DiffLine::Del("    x();".into()), DiffLine::Add("    y();".into())]);
    assert_eq!(beta.lines[0], DiffLine::Hunk("fn beta".into()));
    // A bare `@@` between hunks is still a gap.
    let two = "*** Begin Patch\n*** Update File: a.rs\n@@\n-a\n+b\n@@\n-c\n+d\n@@ fn gamma\n-e\n+f\n*** End Patch";
    arrive(&mut b, &patch("s3", two), "a3");
    let lines = &claude_hook::change(&b, "a3").unwrap().lines;
    assert_eq!(lines[2], DiffLine::Gap);
    assert_eq!(lines[5], DiffLine::Hunk("fn gamma".into()));
}

#[test]
fn a_patch_names_its_file_from_its_own_request_s_folder() {
    // verify-v2 #3: two asks on one row from different folders read the same, and the row kept
    // the first ask's folder.
    let mut b = Board::default();
    let edit = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-a\n+b\n*** End Patch";
    let mut other = patch("s1", edit);
    other.cwd = "/work/other".into();
    arrive(&mut b, &patch("s1", edit), "a1");
    arrive(&mut b, &other, "a2");
    let s = b.get(&key("s1")).unwrap();
    let summaries: Vec<&str> = s.asks.iter().map(|a| a.summary.as_str()).collect();
    assert_eq!(summaries, ["apply_patch: /work/app/src/a.rs", "apply_patch: /work/other/src/a.rs"]);
    assert_eq!(claude_hook::change(&b, "a2").unwrap().path, "/work/other/src/a.rs");
    arrive(&mut b, &patch("s4", "*** Begin Patch\n*** Add File: /etc/x.conf\n+y\n*** End Patch"), "a4");
    assert_eq!(b.get(&key("s4")).unwrap().top_ask().unwrap().summary, "apply_patch: /etc/x.conf", "an absolute path stays as it is");
}

#[test]
fn a_new_file_shows_every_line_added() {
    let mut b = Board::default();
    arrive(&mut b, &patch("s1", "*** Begin Patch\n*** Add File: notes.md\n+# Notes\n+\n+done\n*** End Patch\n"), "a1");
    let change = claude_hook::change(&b, "a1").unwrap();
    assert_eq!((change.path.as_str(), change.added, change.removed), ("/work/app/notes.md", 3, 0));
    assert_eq!(change.lines, [DiffLine::Add("# Notes".into()), DiffLine::Add(String::new()), DiffLine::Add("done".into())]);
}

#[test]
fn a_patch_the_row_cannot_show_whole_passes_at_once() {
    let mut b = Board::default();
    let two = "*** Begin Patch\n*** Update File: a.rs\n@@\n-a\n+b\n*** Update File: b.rs\n@@\n-c\n+d\n*** End Patch";
    let moved = "*** Begin Patch\n*** Update File: a.rs\n*** Move to: c.rs\n@@\n-a\n+b\n*** End Patch";
    let deleted = "*** Begin Patch\n*** Delete File: a.rs\n*** End Patch";
    let garbled = "*** Begin Patch\n*** Update File: a.rs\n@@\n?what\n*** End Patch";
    let empty = "*** Begin Patch\n*** Update File: a.rs\n*** End Patch";
    for text in [two, moved, deleted, garbled, empty, "not a patch"] {
        assert_eq!(arrive(&mut b, &patch("s1", text), "a1"), Arrival::Pass, "{text}");
    }
    // A diff that is too long or too wide for the row, as the rail lays it out.
    assert_eq!(codex_hook::arrive(&mut b, &patch("s1", UPDATE), "a1", 1_000, &|_| false), Arrival::Pass);
    assert!(b.get(&key("s1")).is_none());
}

#[test]
fn a_session_the_user_removed_passes() {
    let mut b = Board::default();
    b.forget(key("s1"));
    assert_eq!(arrive(&mut b, &bash("s1", "ls"), "a1"), Arrival::Pass);
}

#[test]
fn answers_map_to_codex_s_decision_and_always_is_refused() {
    let mut b = Board::default();
    arrive(&mut b, &bash("s1", "ls"), "a1");
    let to = reply(&b, "s1");
    assert_eq!(claude_hook::hook_reply(&to, &Answer::Allow), Ok(HookReply::Allow));
    assert_eq!(claude_hook::hook_reply(&to, &Answer::Deny { reason: Some(" use cargo clean ".into()) }), Ok(HookReply::Deny { message: "use cargo clean".into() }));
    let HookReply::Deny { message } = claude_hook::hook_reply(&to, &Answer::Deny { reason: None }).unwrap() else { panic!() };
    assert!(!message.is_empty(), "Codex gets a reason even when none was typed");
    assert_eq!(claude_hook::hook_reply(&to, &Answer::AllowAlways), Err("Codex takes no Always from the rail".into()));
    let allow = claude_hook::decision(&json!({ "command": "ls" }), &HookReply::Allow).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&allow).unwrap(), json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "allow" } } }));
    let deny = claude_hook::decision(&json!({}), &HookReply::Deny { message: "no".into() }).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&deny).unwrap()["hookSpecificOutput"]["decision"], json!({ "behavior": "deny", "message": "no" }));
}

#[test]
fn a_row_leaves_once_its_last_ask_is_answered_or_its_hook_ends() {
    let mut b = Board::default();
    arrive(&mut b, &bash("s1", "ls"), "a1");
    arrive(&mut b, &bash("s1", "pwd"), "a2");
    claude_hook::answered(&mut b, "a1", false, 2_000);
    assert_eq!(b.get(&key("s1")).unwrap().asks.len(), 1, "the other ask still waits");
    assert_eq!(b.take_answered(), [1_000]);
    claude_hook::closed(&mut b, "a2");
    assert!(b.get(&key("s1")).is_none(), "no Working row that no feed would ever clear");
    arrive(&mut b, &bash("s2", "ls"), "a3");
    claude_hook::answered(&mut b, "a3", true, 2_000);
    assert!(b.get(&key("s2")).is_none());
}

#[test]
fn the_last_words_come_from_the_turn_not_from_codex_s_injected_context() {
    let item = |kind: &str, part: &str, text: &str| json!({ "type": "event_msg", "payload": { "type": "item_completed", "item": { "type": kind, "content": [{ "type": part, "text": text }] } } }).to_string();
    let injected = json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "<environment_context>…" }] } }).to_string();
    let rollout = [
        json!({ "type": "session_meta", "payload": { "originator": "codex-tui" } }).to_string(),
        injected,
        item("UserMessage", "text", "old prompt"),
        item("AgentMessage", "Text", "Old answer."),
        item("UserMessage", "text", "Clean the build"),
        item("AgentMessage", "Text", "I'll remove target first."),
        "not json".to_owned(),
        item("AgentMessage", "Text", "Then rebuild."),
    ]
    .join("\n");
    let c = context::from_codex_rollout(&rollout).expect("a turn");
    assert_eq!(c.asked.as_deref(), Some("Clean the build"));
    assert_eq!(c.said.as_deref(), Some("I'll remove target first.\n\nThen rebuild."));
    assert_eq!(c.change, None, "the diff comes from the ask's own patch");
    assert_eq!(context::from_codex_rollout(&json!({ "type": "session_meta" }).to_string()), None);
}

#[test]
fn a_row_takes_codex_s_thread_name_and_keeps_its_folder_without_one() {
    let index = [
        json!({ "id": "s1", "thread_name": "Create b.txt", "updated_at": "1" }).to_string(),
        json!({ "id": "s2", "thread_name": "Other", "updated_at": "2" }).to_string(),
        "torn line".to_owned(),
        json!({ "id": "s1", "thread_name": "Fix the API tests", "updated_at": "3" }).to_string(),
        json!({ "id": "s3", "thread_name": "  ", "updated_at": "4" }).to_string(),
    ]
    .join("\n");
    assert_eq!(codex_hook::thread_name(&index, "s1").as_deref(), Some("Fix the API tests"), "the newest name");
    assert_eq!(codex_hook::thread_name(&index, "s3"), None);
    assert_eq!(codex_hook::thread_name(&index, "s9"), None);

    let mut b = Board::default();
    let mut named = bash("s1", "ls");
    named.title = Some("Fix the API tests".into());
    arrive(&mut b, &named, "a1");
    assert_eq!(b.get(&key("s1")).unwrap().title, "Fix the API tests");
    arrive(&mut b, &bash("s2", "ls"), "a2");
    assert_eq!(b.get(&key("s2")).unwrap().title, "app", "the folder, as for an unnamed Claude session");
}

#[test]
fn only_the_terminal_ui_is_answered_from_the_rail() {
    let meta = |originator: &str| json!({ "type": "session_meta", "payload": { "id": "s", "originator": originator } }).to_string();
    assert!(codex_hook::terminal_session(&meta("codex-tui")));
    for other in ["codex_exec", "t3code", "codex_vscode", ""] {
        assert!(!codex_hook::terminal_session(&meta(other)), "{other}");
    }
    assert!(!codex_hook::terminal_session("{\"type\":\"response_item\"}"));
    assert!(!codex_hook::terminal_session("garbage"));
}
