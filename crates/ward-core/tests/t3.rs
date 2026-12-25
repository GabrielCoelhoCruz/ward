//! The T3 Code feed's rows and commands. How it fails: the stream's frames are misread (a pending
//! command never shows, or never clears); a project-refresh snapshot with no threads wipes every
//! row; thousands of idle, old or subagent threads flood the rail; a thread deleted or archived
//! keeps its row; a request kind the rail does not know gets buttons that send the wrong answer;
//! an answer that raced T3 Code's own UI reads as a failure; "Always" sends `acceptAlways`, which
//! Claude Code reads as a deny; a message to a busy thread interrupts it.

use ward_core::opencode::Refused;
use ward_core::t3::{self, Failure, Frame, Item, Thread};
use ward_core::{Answer, AskKind, Board, Choice, Delivery, Jump, Key, Millis, Outgoing, PromptTo, Reply, Route, Shape, State, Tool};
use serde_json::{Value, json};

const STREAM: &str = include_str!("fixtures/t3-shell-stream.jsonl");
const CARDS: &str = include_str!("fixtures/t3-cards.json");
const THREAD: &str = "ward-probe-t1";
/// 2026-12-06T06:00:00Z.
const BASE: Millis = 1_796_536_800_000;
/// 2026-12-06T06:12:00Z, just after the recording.
const NOW: Millis = BASE + 12 * MIN;
const MIN: Millis = 60_000;

fn key(id: &str) -> Key {
    Key::new(Tool::T3, id)
}

/// The recorded stream's frames, in order, as the feed reads them.
fn recorded() -> Vec<Frame> {
    STREAM.lines().flat_map(|l| t3::parse_message(l).expect("a recorded frame parses")).collect()
}

fn items_of(frame: Frame) -> Vec<Item> {
    match frame {
        Frame::Chunk { items, .. } => items,
        _ => vec![],
    }
}

/// 2026-12-06T06:00:00Z plus `m` minutes, as T3 Code writes times.
fn at(m: i64) -> String {
    let ms = BASE as i64 + m * MIN as i64;
    let (s, rest) = (ms / 1000, ms % 1000);
    let (h, mi, sec) = ((s / 3600) % 24, (s / 60) % 60, s % 60);
    assert!((0..24).contains(&h));
    format!("2026-12-06T{h:02}:{mi:02}:{sec:02}.{rest:03}Z")
}

fn thread(id: &str, status: &str) -> Thread {
    Thread { id: id.into(), project_id: "p1".into(), title: format!("Thread {id}"), status: status.into(), updated_at: Some(at(10)), ..Thread::default() }
}

fn pending(mut t: Thread, request: &str, kind: &str) -> Thread {
    t.pending_runtime_request = Some(t3::Pending { id: request.into(), kind: kind.into(), created_at: Some(at(11)) });
    t
}

fn snapshot(threads: Vec<Thread>) -> Item {
    let projects = vec![t3::Project { id: "p1".into(), title: "Rail".into(), workspace_root: "/Users/me/code/ward".into() }];
    Item::Snapshot { sequence: 1, projects, threads, authoritative: true }
}

fn row_keys(b: &Board) -> Vec<String> {
    let mut ids: Vec<String> = b.rows(NOW).iter().filter(|s| s.key.tool == Tool::T3).map(|s| s.key.id.clone()).collect();
    ids.sort();
    ids
}

#[test]
fn the_recorded_stream_shows_the_pending_command_live_then_clears_it_then_drops_the_removed_thread() {
    let mut b = Board::default();
    let mut states = Vec::new();
    for frame in recorded() {
        let items = items_of(frame);
        if items.is_empty() {
            continue;
        }
        t3::apply(&mut b, items, NOW);
        states.push(b.get(&key(THREAD)).map(|s| (s.state(), s.asks.first().map(|a| (a.kind, a.live, a.summary.clone())))));
    }
    // Done at the snapshot (its last run ended two minutes before), running, asking, running,
    // done, then removed.
    assert_eq!(states.first(), Some(&Some((State::Done, None))), "a run that just ended shows as done");
    let asked = states.iter().flatten().find(|(state, _)| *state == State::NeedsApproval).expect("the pending command shows");
    assert_eq!(asked.1, Some((AskKind::Approval, true, "command".to_owned())), "a delta's ask is live; its card fills the summary later");
    let after = states.iter().rposition(|s| matches!(s, Some((State::NeedsApproval, _)))).unwrap();
    assert!(matches!(states[after + 1], Some((State::Running, None))), "the next delta clears it: {:?}", states[after + 1]);
    assert!(states.iter().flatten().any(|(state, _)| *state == State::Done));
    assert_eq!(states.last(), Some(&None), "thread.removed drops the row");
}

#[test]
fn a_row_has_its_title_its_project_folder_its_jump_and_where_a_message_goes() {
    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(vec![thread("t1", "running")])], NOW);
    let s = b.get(&key("t1")).expect("a running thread's row");
    assert_eq!((s.title.as_str(), s.dir.as_str()), ("Thread t1", "/Users/me/code/ward"));
    assert_eq!(s.jump, Jump::T3 { thread: "t1".into() });
    assert_eq!(s.prompt, Some(PromptTo::T3 { thread: "t1".into() }));
    let mut wt = thread("t2", "running");
    wt.worktree_path = Some("/Users/me/.t3/worktrees/ward/t3-b7179871".into());
    t3::apply(&mut b, vec![Item::Thread { sequence: 2, thread: Box::new(wt) }], NOW);
    assert_eq!(b.get(&key("t2")).map(|s| s.dir.as_str()), Some("/Users/me/.t3/worktrees/ward/t3-b7179871"), "a worktree thread works there");
}

#[test]
fn a_snapshot_that_only_refreshes_projects_keeps_every_row() {
    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(vec![thread("t1", "running")])], NOW);
    let refresh = Item::Snapshot { sequence: 9, projects: vec![], threads: vec![], authoritative: false };
    t3::apply(&mut b, vec![refresh], NOW);
    assert_eq!(row_keys(&b), ["t1"]);
    // And the recorded refresh items parse as that kind.
    let refreshes = recorded().into_iter().flat_map(items_of).filter(|i| matches!(i, Item::Snapshot { authoritative: false, .. })).count();
    assert!(refreshes >= 2, "{refreshes}");
}

#[test]
fn only_threads_that_ask_work_or_just_finished_get_rows_out_of_thousands() {
    let mut threads: Vec<Thread> = (0..3000).map(|i| thread(&format!("idle{i}"), if i % 3 == 0 { "idle" } else { "completed" })).collect();
    for t in threads.iter_mut().filter(|t| t.status == "completed") {
        t.latest_run_completed_at = Some(at(-300)); // five hours ago
    }
    let mut recent = thread("done", "completed");
    recent.latest_run_completed_at = Some(at(10));
    let mut failed = thread("failed", "failed");
    failed.latest_run_completed_at = Some(at(5));
    failed.last_error = Some("provider error: 529 overloaded".into());
    let mut old_failure = thread("old-failed", "failed");
    old_failure.latest_run_completed_at = Some(at(-200));
    let mut sub = thread("sub", "running");
    sub.lineage = Some(t3::Lineage { relationship_to_parent: Some("subagent".into()) });
    let sub_asks = pending(sub.clone(), "r-sub", "command");
    let sub_asks = Thread { id: "sub-asks".into(), ..sub_asks };
    let mut archived = thread("archived", "running");
    archived.archived_at = Some(at(1));
    let asks_while_idle = pending(thread("asks", "idle"), "r1", "user_input");
    threads.extend([recent, failed, old_failure, sub, sub_asks, archived, asks_while_idle, thread("works", "running"), thread("queued", "queued")]);

    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(threads)], NOW);
    assert_eq!(row_keys(&b), ["asks", "done", "failed", "queued", "sub-asks", "works"]);
    assert_eq!(b.get(&key("failed")).and_then(|s| s.detail.clone()).as_deref(), Some("provider error: 529 overloaded"));
    assert_eq!(b.get(&key("asks")).map(|s| s.state()), Some(State::NeedsInput));
    assert!(b.get(&key("asks")).unwrap().asks.iter().all(|a| !a.live), "an ask first seen in a snapshot is not live");
}

#[test]
fn a_new_snapshot_drops_rows_whose_thread_left_and_an_archived_or_idle_update_drops_its_row() {
    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(vec![thread("a", "running"), thread("b", "running"), thread("c", "running")])], NOW);
    t3::apply(&mut b, vec![snapshot(vec![thread("a", "running")])], NOW);
    assert_eq!(row_keys(&b), ["a"]);
    let mut archived = thread("a", "running");
    archived.archived_at = Some(at(11));
    t3::apply(&mut b, vec![Item::Thread { sequence: 3, thread: Box::new(thread("d", "running")) }, Item::Thread { sequence: 4, thread: Box::new(archived) }], NOW);
    assert_eq!(row_keys(&b), ["d"]);
    t3::apply(&mut b, vec![Item::Thread { sequence: 5, thread: Box::new(thread("d", "interrupted")) }], NOW);
    assert!(row_keys(&b).is_empty());
}

#[test]
fn an_ask_waits_from_when_t3_code_raised_it_and_a_live_one_answered_counts_its_wait() {
    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(vec![thread("t1", "running")])], NOW);
    t3::apply(&mut b, vec![Item::Thread { sequence: 2, thread: Box::new(pending(thread("t1", "running"), "r1", "command")) }], NOW);
    let raised = BASE + 11 * MIN;
    assert_eq!(b.get(&key("t1")).and_then(|s| s.waiting_since()), Some(raised));
    t3::apply(&mut b, vec![Item::Thread { sequence: 3, thread: Box::new(thread("t1", "running")) }], NOW);
    assert_eq!(b.take_answered(), vec![NOW - raised], "a minute's wait, counted once");
    assert_eq!(b.get(&key("t1")).map(|s| s.state()), Some(State::Running));
}

#[test]
fn the_command_card_gives_allow_and_deny_with_no_always() {
    let cards: Value = serde_json::from_str(CARDS).unwrap();
    let mut b = Board::default();
    let request = cards.pointer("/command/item/requestId").and_then(Value::as_str).unwrap().to_owned();
    t3::apply(&mut b, vec![snapshot(vec![pending(thread("t1", "running"), &request, "command")])], NOW);
    t3::apply_detail(&mut b, "t1", &request, &cards["command"]);
    let ask = b.get(&key("t1")).and_then(|s| s.top_ask()).unwrap();
    assert_eq!(ask.summary, "command: touch rail-a.txt");
    let route = Route::T3 { thread: "t1".into(), request: request.clone() };
    assert_eq!(ask.reply, Some(Reply { route, shape: Shape::Permission { always: vec![] } }));
}

#[test]
fn a_one_question_card_gives_its_options_keyed_by_the_question() {
    let cards: Value = serde_json::from_str(CARDS).unwrap();
    let request = cards.pointer("/question/item/requestId").and_then(Value::as_str).unwrap().to_owned();
    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(vec![pending(thread("t1", "running"), &request, "user_input")])], NOW);
    t3::apply_detail(&mut b, "t1", &request, &cards["question"]);
    let ask = b.get(&key("t1")).and_then(|s| s.top_ask()).unwrap();
    assert_eq!(ask.summary, "Which edge?");
    let choices = vec![Choice { value: "Left".into(), label: "Left".into() }, Choice { value: "Right".into(), label: "Right".into() }];
    let shape = Shape::Question { question: "Which edge?".into(), field: "Which edge?".into(), choices, custom: false };
    assert_eq!(ask.reply.as_ref().map(|r| &r.shape), Some(&shape));
}

#[test]
fn other_request_kinds_and_multi_question_cards_show_with_no_buttons() {
    let mut b = Board::default();
    let file = pending(thread("t1", "running"), "r1", "file-change");
    let mcp = pending(thread("t2", "running"), "r2", "mcp-elicitation");
    let qs = pending(thread("t3", "running"), "r3", "user_input");
    let odd = pending(thread("t4", "running"), "r4", "teleport");
    t3::apply(&mut b, vec![snapshot(vec![file, mcp, qs, odd])], NOW);
    t3::apply_detail(&mut b, "t1", "r1", &json!({ "item": { "type": "approval_request", "requestKind": "file-change", "prompt": "src/lib.rs" } }));
    let two = json!({ "item": { "type": "user_input_request", "questions": [
        { "id": "a", "question": "First?", "options": [{ "label": "Yes", "description": "y" }] },
        { "id": "b", "question": "Second?", "options": [{ "label": "No", "description": "n" }] } ] } });
    t3::apply_detail(&mut b, "t3", "r3", &two);
    let ask = |id: &str| b.get(&key(id)).and_then(|s| s.top_ask()).cloned().unwrap();
    assert_eq!((ask("t1").summary.as_str(), ask("t1").kind, ask("t1").reply), ("file change: src/lib.rs", AskKind::Approval, None));
    assert_eq!((ask("t2").kind, ask("t2").reply), (AskKind::Input, None));
    assert_eq!((ask("t3").summary.as_str(), ask("t3").reply), ("First?", None));
    assert_eq!((ask("t4").summary.as_str(), ask("t4").reply), ("teleport", None));
}

fn respond(to: Reply, answer: Answer) -> Result<Value, Refused> {
    t3::command(&Outgoing::Answer { to, answer }, "ward-1")
}

fn permission() -> Reply {
    Reply { route: Route::T3 { thread: "t1".into(), request: "r1".into() }, shape: Shape::Permission { always: vec![] } }
}

#[test]
fn allow_accepts_deny_declines_with_its_reason_and_always_is_never_sent() {
    let base = json!({ "type": "runtime-request.respond", "commandId": "ward-1", "threadId": "t1", "requestId": "r1" });
    let with = |extra: Value| {
        let mut v = base.clone();
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    assert_eq!(respond(permission(), Answer::Allow), Ok(with(json!({ "decision": "accept" }))));
    assert_eq!(respond(permission(), Answer::Deny { reason: Some(" write b.txt instead ".into()) }), Ok(with(json!({ "decision": "decline", "feedback": "write b.txt instead" }))));
    assert_eq!(respond(permission(), Answer::Deny { reason: Some("  ".into()) }), Ok(with(json!({ "decision": "decline" }))));
    assert_eq!(respond(permission(), Answer::AllowAlways), Err(Refused::DoesNotFit));
    assert_eq!(respond(permission(), Answer::Choose("Left".into())), Err(Refused::DoesNotFit));
}

#[test]
fn a_question_answer_is_keyed_by_the_question_and_must_be_one_of_its_options() {
    let choices = vec![Choice { value: "Left".into(), label: "Left".into() }, Choice { value: "Right".into(), label: "Right".into() }];
    let shape = |custom| Shape::Question { question: "Which edge?".into(), field: "Which edge?".into(), choices: choices.clone(), custom };
    let to = |custom| Reply { route: Route::T3 { thread: "t1".into(), request: "r1".into() }, shape: shape(custom) };
    let sent = respond(to(false), Answer::Choose("Right".into())).unwrap();
    assert_eq!(sent["answers"], json!({ "Which edge?": "Right" }));
    assert!(sent.get("decision").is_none());
    assert_eq!(respond(to(false), Answer::Text("Top".into())), Err(Refused::NotAChoice));
    assert_eq!(respond(to(true), Answer::Text("Top".into())).map(|v| v["answers"].clone()), Ok(json!({ "Which edge?": "Top" })));
    assert_eq!(respond(to(false), Answer::Allow), Err(Refused::DoesNotFit));
}

#[test]
fn a_message_queues_behind_a_busy_run_as_the_user_and_blank_or_other_tools_are_refused() {
    let send = |to: PromptTo, text: &str| t3::command(&Outgoing::Prompt { to, text: text.into(), delivery: Delivery::Queue }, "ward-2");
    let sent = send(PromptTo::T3 { thread: "t1".into() }, " run the tests again ").unwrap();
    assert_eq!(sent["type"], "message.dispatch");
    assert_eq!((sent["threadId"].as_str(), sent["text"].as_str()), (Some("t1"), Some("run the tests again")));
    assert_eq!(sent["dispatchMode"], json!({ "type": "queue_after_active" }), "a busy thread takes it as its next turn; nothing is interrupted");
    assert_eq!((sent["createdBy"].as_str(), sent["attachments"].clone()), (Some("user"), json!([])));
    assert_eq!(send(PromptTo::T3 { thread: "t1".into() }, " "), Err(Refused::Empty));
    assert_eq!(send(PromptTo::OpenCode { session: "s".into() }, "hi"), Err(Refused::OtherTool));
    let claude = Reply { route: Route::Claude { session: "c".into(), ask: "a".into() }, shape: Shape::Permission { always: vec![] } };
    assert_eq!(respond(claude, Answer::Allow), Err(Refused::OtherTool));
}

#[test]
fn a_respond_that_raced_t3_code_reads_as_already_answered_and_a_deleted_thread_says_so() {
    // The real failures (T3 Code v0.1.14, proof/control/w3/premise-deltas.log steps), ids shortened.
    let exit = |message: &str| {
        json!({ "_tag": "Exit", "requestId": "7", "exit": { "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": {
            "_tag": "OrchestrationV2DispatchCommandError", "commandType": "runtime-request.respond", "message": message } }] } })
        .to_string()
    };
    let result = |text: String| match t3::parse_message(&text).unwrap().remove(0) {
        Frame::Exit { request, result } => {
            assert_eq!(request, "7");
            result
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(result(exit("Runtime request runtime-request:provider:claudeAgent:x is resolved.")), Err(Failure::AlreadyAnswered));
    assert_eq!(result(exit("No orchestration projection exists for thread no-such-thread-x.")), Err(Failure::NoThread));
    assert_eq!(result(exit("Provider session is gone")), Err(Failure::Other("Provider session is gone".into())));
    let ok = json!({ "_tag": "Exit", "requestId": "7", "exit": { "_tag": "Success", "value": { "sequence": 2247393 } } }).to_string();
    assert_eq!(result(ok), Ok(json!({ "sequence": 2247393 })));
}

#[test]
fn frames_and_items_the_rail_does_not_know_are_skipped_and_broken_json_is_an_error() {
    let frames = t3::parse_message(r#"{"_tag":"Pong"}
{"_tag":"Chunk","requestId":"1","values":[{"kind":"thread.teleported","x":1},{"kind":"thread.removed","sequence":5,"threadId":"t9"}]}
{"_tag":"Defect","defect":"x"}"#)
    .unwrap();
    assert_eq!(frames[0], Frame::Pong);
    assert_eq!(frames[1], Frame::Chunk { request: "1".into(), items: vec![Item::Other, Item::ThreadRemoved { sequence: 5, thread: "t9".into() }] });
    assert_eq!(frames[2], Frame::Other);
    assert!(t3::parse_message("{\"_tag\":").is_err());
}

#[test]
fn one_unreadable_thread_is_skipped_and_the_resume_point_still_moves_past_it() {
    // Finding 5: one thread the rail could not read failed its whole message before the resume
    // point moved, so every reconnect replayed it and T3 Code's rows went stale.
    let good = |id: &str, seq: u64| json!({ "kind": "thread.updated", "sequence": seq, "thread": { "id": id, "projectId": "p1", "status": "running", "title": "ok" } });
    let bad = |seq: u64| json!({ "kind": "thread.updated", "sequence": seq, "thread": { "id": "t-bad", "projectId": "p1", "status": 5 } });
    let snap = json!({ "kind": "snapshot", "snapshot": { "snapshotSequence": 10, "projects": [{ "id": "p1", "workspaceRoot": "/w" }, { "id": 7 }],
        "threads": [{ "id": "t-old", "projectId": "p1", "status": null }, { "id": "t-a", "projectId": "p1", "status": "running" }] } });
    let line = json!({ "_tag": "Chunk", "requestId": "1", "values": [snap, good("t-b", 11), bad(12), good("t-c", 13), bad(14)] }).to_string();
    let frames = t3::parse_message(&line).expect("one bad thread does not fail the message");
    let items = frames.into_iter().flat_map(items_of).collect::<Vec<_>>();
    assert_eq!(t3::last_sequence(&items), Some(14), "a reconnect resumes after the unreadable thread, not before it");
    let mut b = Board::default();
    t3::apply(&mut b, items, NOW);
    let mut ids: Vec<String> = b.keys(Tool::T3).into_iter().map(|k| k.id).collect();
    ids.sort();
    assert_eq!(ids, ["t-a", "t-b", "t-c"], "the readable threads all get their rows");
    assert_eq!(b.get(&key("t-a")).map(|s| s.dir.as_str()), Some("/w"), "the readable project gives the folder");
}

#[test]
fn a_reconnect_resumes_after_the_newest_sequence_and_the_feed_acks_each_chunk() {
    let items = recorded().into_iter().flat_map(items_of).collect::<Vec<_>>();
    assert_eq!(t3::last_sequence(&items), Some(2_248_116));
    let resume: Value = serde_json::from_str(&t3::subscribe(Some(2_248_116))).unwrap();
    assert_eq!((resume["tag"].as_str(), resume["id"].as_str(), resume["payload"].clone()), (Some("orchestration.subscribeShell"), Some("1"), json!({ "afterSequence": 2_248_116 })));
    assert_eq!(serde_json::from_str::<Value>(&t3::subscribe(None)).unwrap()["payload"], json!({}));
    assert_eq!(serde_json::from_str::<Value>(&t3::ack("1")).unwrap(), json!({ "_tag": "Ack", "requestId": "1" }));
}

#[test]
fn each_pending_request_is_read_from_its_card_by_the_id_t3_code_gives_it() {
    let items = recorded().into_iter().flat_map(items_of).collect::<Vec<_>>();
    let pending = t3::pending_requests(&items);
    assert_eq!(pending.len(), 1);
    let (thread, request) = &pending[0];
    let call: Value = serde_json::from_str(&t3::detail_request("2", thread, request)).unwrap();
    assert_eq!(call["tag"], "orchestration.getTurnItem");
    // The id T3 Code gave the recorded approval card.
    let cards: Value = serde_json::from_str(CARDS).unwrap();
    let card_request = cards.pointer("/command/item/requestId").and_then(Value::as_str).unwrap();
    let card_id = cards.pointer("/command/item/id").and_then(Value::as_str).unwrap();
    let expected: Value = serde_json::from_str(&t3::detail_request("2", "t", card_request)).unwrap();
    assert_eq!(expected["payload"]["itemId"], card_id);
}

#[test]
fn the_desktop_link_names_the_environment_and_the_thread() {
    assert_eq!(t3::link("dd889736-f41a\n", "mcp:launch:6fe4"), "t3code://threads/dd889736-f41a/mcp%3Alaunch%3A6fe4");
}

/// The first frame's cost on a real Mac. Capture one with `bun proof/control/w3/scripts/t3-frame.ts
/// /tmp/t3-first-frame.json` (it holds thread titles, so it stays out of the repo), then run
/// `T3_FRAME=/tmp/t3-first-frame.json cargo test -p ward-core --release --test all t3:: -- --ignored --nocapture`.
#[test]
#[ignore = "needs a captured first frame in T3_FRAME"]
fn measure_the_first_frame() {
    let path = std::env::var("T3_FRAME").expect("T3_FRAME");
    let text = std::fs::read_to_string(&path).unwrap();
    for _ in 0..3 {
        let start = std::time::Instant::now();
        let frames = t3::parse_message(&text).unwrap();
        let parsed = start.elapsed();
        let threads = frames.iter().map(|f| match f {
            Frame::Chunk { items, .. } => items.iter().map(|i| match i {
                Item::Snapshot { threads, .. } => threads.len(),
                _ => 0,
            }).sum(),
            _ => 0,
        }).sum::<usize>();
        let start = std::time::Instant::now();
        let mut b = Board::default();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as Millis;
        for f in frames {
            t3::apply(&mut b, items_of(f), now);
        }
        eprintln!("bytes={} threads={threads} parse={parsed:?} apply={:?} rows={}", text.len(), start.elapsed(), b.keys(Tool::T3).len());
    }
}

// ---------------------------------------------------------------- why a thread asks
// How it fails: the row shows no words, or the wrong turn's words (an older turn, the model's
// hidden reasoning, a subagent's text, or text written after the call); a file change shows a diff
// T3 Code did not send; an odd projection crashes the loader.

const PROJECTION: &str = include_str!("fixtures/t3-projection.json");

/// The recorded projection's pending request: a Claude Code `Edit` of README.md (file-change).
fn recorded_request(p: &Value) -> String {
    p["turnItems"].as_array().unwrap().iter().find(|i| i["type"] == "approval_request").unwrap()["requestId"].as_str().unwrap().to_owned()
}

#[test]
fn a_recorded_file_change_ask_shows_the_prompt_and_the_agent_s_words_but_no_diff_t3_code_did_not_send() {
    let p: Value = serde_json::from_str(PROJECTION).unwrap();
    let c = t3::context(&p, &recorded_request(&p)).expect("a context");
    assert_eq!(c.said.as_deref(), Some("I will greet the reader."), "the assistant message, not the reasoning");
    assert!(c.asked.as_deref().is_some_and(|a| a.starts_with("First write one short sentence")), "{:?}", c.asked);
    assert_eq!(c.change, None, "T3 Code sends only the file name while the change waits");
}

fn item(ordinal: u64, kind: &str, extra: Value) -> Value {
    let mut v = json!({ "id": format!("i{ordinal}"), "ordinal": ordinal, "type": kind, "parentItemId": null });
    v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    v
}

#[test]
fn only_the_turn_of_this_request_counts_not_an_older_turn_a_subagent_or_text_after_the_call() {
    let p = json!({ "turnItems": [
        item(1, "user_message", json!({ "text": "old prompt" })),
        item(2, "assistant_message", json!({ "text": "old words" })),
        item(3, "approval_request", json!({ "requestId": "r-old", "requestKind": "command" })),
        item(4, "user_message", json!({ "text": "  clean the build  " })),
        item(5, "assistant_message", json!({ "text": "Removing target first." })),
        item(6, "assistant_message", json!({ "text": "sub words", "parentItemId": "i5" })),
        item(7, "command_execution", json!({ "input": "rm -rf target" })),
        item(9, "assistant_message", json!({ "text": "after the call" })),
        item(8, "approval_request", json!({ "requestId": "r-new", "requestKind": "command" })),
    ]});
    let c = t3::context(&p, "r-new").unwrap();
    assert_eq!((c.asked.as_deref(), c.said.as_deref()), (Some("clean the build"), Some("Removing target first.")));
    let old = t3::context(&p, "r-old").unwrap();
    assert_eq!((old.asked.as_deref(), old.said.as_deref()), (Some("old prompt"), Some("old words")));
}

#[test]
fn a_file_change_that_carries_its_old_and_new_text_shows_its_diff() {
    let p = json!({ "turnItems": [
        item(1, "user_message", json!({ "text": "greet" })),
        item(2, "file_change", json!({ "fileName": "/w/README.md", "oldStr": "hello world", "newStr": "hi world" })),
        item(3, "approval_request", json!({ "requestId": "r1", "requestKind": "file-change" })),
    ]});
    let change = t3::context(&p, "r1").unwrap().change.expect("a diff");
    assert_eq!((change.path.as_str(), change.added, change.removed), ("/w/README.md", 1, 1));
}

#[test]
fn a_projection_with_no_words_or_an_odd_shape_has_no_context() {
    assert_eq!(t3::context(&json!({}), "r1"), None);
    assert_eq!(t3::context(&json!({ "turnItems": "x" }), "r1"), None);
    assert_eq!(t3::context(&json!({ "turnItems": [item(1, "approval_request", json!({ "requestId": "r1" }))] }), "r1"), None);
    // A request the projection does not hold yet: the newest turn so far still explains it.
    let p = json!({ "turnItems": [item(1, "user_message", json!({ "text": "go" })), item(2, "assistant_message", json!({ "text": "Going." }))] });
    assert_eq!(t3::context(&p, "r-unknown").and_then(|c| c.said), Some("Going.".into()));
}

#[test]
fn a_card_that_comes_before_its_ask_fills_the_ask_when_the_ask_shows() {
    // The card reply can beat the thread update that adds the ask; the card was dropped and the
    // ask showed "command" with no Allow until ward restarted.
    let cards: Value = serde_json::from_str(CARDS).unwrap();
    let request = cards.pointer("/command/item/requestId").and_then(Value::as_str).unwrap().to_owned();
    let mut b = Board::default();
    t3::apply(&mut b, vec![snapshot(vec![thread("t1", "running")])], NOW);
    t3::apply_detail(&mut b, "t1", &request, &cards["command"]);
    t3::apply(&mut b, vec![Item::Thread { sequence: 2, thread: Box::new(pending(thread("t1", "running"), &request, "command")) }], NOW);
    let ask = b.get(&key("t1")).and_then(|s| s.top_ask()).unwrap();
    assert_eq!(ask.summary, "command: touch rail-a.txt");
    assert!(ask.reply.is_some(), "the ask has Allow and Deny");
}

#[test]
fn an_ask_that_leaves_and_comes_back_keeps_its_card() {
    // An update without the request drops the ask; the feed reads each card once, so the ask
    // that comes back must get its command and buttons from what the rail already read.
    let cards: Value = serde_json::from_str(CARDS).unwrap();
    let request = cards.pointer("/command/item/requestId").and_then(Value::as_str).unwrap().to_owned();
    let mut b = Board::default();
    let asking = || Item::Thread { sequence: 2, thread: Box::new(pending(thread("t1", "running"), &request, "command")) };
    t3::apply(&mut b, vec![asking()], NOW);
    t3::apply_detail(&mut b, "t1", &request, &cards["command"]);
    t3::apply(&mut b, vec![Item::Thread { sequence: 3, thread: Box::new(thread("t1", "running")) }], NOW);
    assert!(b.get(&key("t1")).and_then(|s| s.top_ask()).is_none());
    t3::apply(&mut b, vec![asking()], NOW);
    let ask = b.get(&key("t1")).and_then(|s| s.top_ask()).unwrap();
    assert_eq!(ask.summary, "command: touch rail-a.txt");
    assert!(ask.reply.is_some(), "the ask has Allow and Deny");
}

#[test]
fn a_steer_names_the_run_it_targets_and_a_queue_keeps_its_exact_payload() {
    let to = || PromptTo::T3 { thread: "t1".into() };
    let queued = t3::command(&Outgoing::Prompt { to: to(), text: "go".into(), delivery: Delivery::Queue }, "ward-3").unwrap();
    assert_eq!(
        queued,
        json!({
            "type": "message.dispatch", "commandId": "ward-3", "threadId": "t1", "messageId": "ward-3", "text": "go",
            "attachments": [], "dispatchMode": { "type": "queue_after_active" }, "explicitQueue": true,
            "createdBy": "user", "creationSource": "web",
        })
    );
    let steer = Delivery::Steer { run: "run:1".into() };
    let steered = t3::command(&Outgoing::Prompt { to: to(), text: "go".into(), delivery: steer.clone() }, "ward-4").unwrap();
    assert_eq!(steered["dispatchMode"], json!({ "type": "steer_active", "targetRunId": "run:1" }));
    assert!(steered.get("explicitQueue").is_none(), "a steer is not a queued message");
    assert_eq!((steered["threadId"].as_str(), steered["text"].as_str()), (Some("t1"), Some("go")));
    let blank = Outgoing::Prompt { to: to(), text: "go".into(), delivery: Delivery::Steer { run: String::new() } };
    assert_eq!(t3::command(&blank, "ward-5"), Err(Refused::BadId), "a steer names its run");
    let other = Outgoing::Prompt { to: PromptTo::OpenCode { session: "s".into() }, text: "hi".into(), delivery: steer };
    assert_eq!(t3::command(&other, "ward-6"), Err(Refused::OtherTool));
}

#[test]
fn the_active_run_is_set_while_running_and_gone_after() {
    let mut b = Board::default();
    let mut runs = Vec::new();
    for frame in recorded() {
        let items = items_of(frame);
        if items.is_empty() {
            continue;
        }
        t3::apply(&mut b, items, NOW);
        runs.push(b.get(&key(THREAD)).map(|s| (s.state(), s.run.clone())));
    }
    assert!(runs.contains(&Some((State::Running, Some("run:thread:ward-probe-t1:ordinal:4".into())))), "a running thread carries its run id: {runs:?}");
    assert!(runs.contains(&Some((State::Done, None))), "a finished thread has no active run: {runs:?}");
}
