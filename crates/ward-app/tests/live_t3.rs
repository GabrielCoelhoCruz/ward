//! Live T3 Code E2E: the rail's own T3 Code feed and sender against the running T3 Code server.
//! It makes a throwaway project in a fresh /tmp folder and one thread in it (Claude Haiku,
//! approval required), and touches nothing else. It proves: the row shows a pending command that
//! arrived as a live delta, Allow runs it, Deny with a reason reaches the model, a question is
//! answered, a message from the rail starts a turn, Steer now reaches a running turn by its run
//! id, and Queue for later reaches an idle thread. It deletes the thread and the project and
//! revokes the rail's token at the end, passed or not.
//!
//! Run: `cargo test -p ward-app --test live_t3 -- --ignored --nocapture`
//! Model: set `T3_E2E_MODEL` as `<provider instance>/<model>`; the default is this Mac's Haiku.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ward_app::{feeds, t3_feed};
use ward_core::{Answer, AskKind, Board, Delivery, Health, Key, Outgoing, PromptTo, Reply, Shape, State, Tool};
use serde_json::json;

fn t3() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap()).join(".t3/bin/t3")
}

fn log(step: &str) {
    eprintln!("live_t3: {step}");
}

/// Removes the thread, the project and the folder, and revokes the token, when the test ends.
struct Cleanup {
    thread: Option<String>,
    project: Option<String>,
    dir: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(thread) = &self.thread {
            let r = t3_feed::command(json!({ "type": "thread.delete", "commandId": format!("ward-e2e-del-{}", std::process::id()), "threadId": thread }));
            log(&format!("cleanup: thread.delete {thread}: {r:?}"));
        }
        if let Some(project) = &self.project {
            let out = Command::new(t3()).args(["project", "remove", "--force", project]).output();
            log(&format!("cleanup: t3 project remove --force {project}: {:?}", out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        t3_feed::revoke();
        log("cleanup: token revoked");
    }
}

/// The row of `thread`, as one line for the log.
fn row_line(b: &Board, thread: &str) -> String {
    match b.get(&Key::new(Tool::T3, thread)) {
        None => "no row".into(),
        Some(s) => {
            let ask = s.top_ask().map(|a| {
                let buttons = match a.reply.as_ref().map(|r| &r.shape) {
                    Some(Shape::Permission { always }) => format!("[Allow once] [Deny]{}", if always.is_empty() { "" } else { " [Always]" }),
                    Some(Shape::Question { choices, .. }) => choices.iter().map(|c| format!("[{}]", c.label)).collect::<Vec<_>>().join(" "),
                    None => "(no buttons)".into(),
                };
                format!(" | ask {:?} live={} \"{}\" {buttons}", a.kind, a.live, a.summary)
            });
            format!("{:?} \"{}\" in {} | jump {:?} | prompt {:?}{}", s.state(), s.title, ward_core::place_name(&s.dir), s.jump, s.prompt, ask.unwrap_or_default())
        }
    }
}

fn wait<T>(board: &Arc<Mutex<Board>>, what: &str, secs: u64, mut get: impl FnMut(&Board) -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = get(&board.lock().unwrap()) {
            log(&format!("{what}: after {:.1} s", start.elapsed().as_secs_f32()));
            return v;
        }
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out after {secs} s waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The reply of `thread`'s pending ask once its card is read.
fn pending_reply(board: &Arc<Mutex<Board>>, thread: &str, what: &str) -> Reply {
    let reply = wait(board, what, 120, |b| b.get(&Key::new(Tool::T3, thread))?.top_ask()?.reply.clone());
    log(&format!("row: {}", row_line(&board.lock().unwrap(), thread)));
    reply
}

fn ask_cleared(board: &Arc<Mutex<Board>>, thread: &str, request: &str, what: &str) {
    wait(board, what, 60, |b| b.get(&Key::new(Tool::T3, thread)).is_none_or(|s| s.asks.iter().all(|a| a.id != request)).then_some(()));
    log(&format!("row: {}", row_line(&board.lock().unwrap(), thread)));
}

fn turn_done(board: &Arc<Mutex<Board>>, thread: &str, what: &str) {
    wait(board, what, 120, |b| b.get(&Key::new(Tool::T3, thread)).is_some_and(|s| s.state() == State::Done).then_some(()));
}

fn prompt(thread: &str, text: &str) {
    deliver(thread, text, Delivery::Queue).expect("the rail's message");
}

fn deliver(thread: &str, text: &str, delivery: Delivery) -> Result<(), feeds::ReplyError> {
    let out = Outgoing::Prompt { to: PromptTo::T3 { thread: thread.into() }, text: text.into(), delivery: delivery.clone() };
    let sent = feeds::send(&out);
    log(&format!("sent from the rail as {delivery:?}: {text:?} -> {sent:?}"));
    sent
}

fn transcript(thread: &str) -> String {
    let out = Command::new(t3()).args(["thread", "show", thread, "--messages", "4"]).output().expect("t3 thread show");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
#[ignore = "drives the running T3 Code server and a Haiku model in a throwaway /tmp project"]
fn live_t3() {
    let model = std::env::var("T3_E2E_MODEL").unwrap_or_else(|_| "claudeAgent_proxy_lh_3_accounts/claude-haiku-5-5".into());
    let (instance, model) = model.split_once('/').expect("T3_E2E_MODEL is <instance>/<model>");
    let dir = PathBuf::from(format!("/tmp/ward-t3-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cleanup = Cleanup { thread: None, project: None, dir: dir.clone() };

    // 1. The rail's feed, started before the project and the thread exist: every row below
    // reaches the board as a live delta.
    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    let sink: feeds::Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), feeds::now_ms()));
    let start = Instant::now();
    std::thread::spawn(move || t3_feed::run(sink, false));
    wait(&board, "feed live (token issued, first snapshot parsed and applied)", 60, |b| matches!(b.health(Tool::T3), Health::Live { .. }).then_some(()));
    log(&format!("first snapshot: {} T3 Code rows on the board after {:.1} s", board.lock().unwrap().keys(Tool::T3).len(), start.elapsed().as_secs_f32()));

    // 2. A throwaway project and thread.
    let out = Command::new(t3()).args(["project", "add", &dir.to_string_lossy(), "--title", "ward e2e (throwaway)"]).output().unwrap();
    let added = String::from_utf8_lossy(&out.stdout).into_owned();
    let project = added.split_whitespace().nth(2).expect("t3 project add prints the id").to_owned();
    cleanup.project = Some(project.clone());
    log(&format!("project: {}", added.trim()));
    let thread = format!("ward-e2e-{}", std::process::id());
    t3_feed::command(json!({
        "type": "thread.create", "commandId": format!("{thread}-create"), "threadId": thread, "projectId": project,
        "title": "ward e2e", "modelSelection": { "instanceId": instance, "model": model },
        "runtimeMode": "approval-required", "interactionMode": "default", "branch": null, "worktreePath": null,
        "createdBy": "user", "creationSource": "web",
    }))
    .expect("thread.create");
    cleanup.thread = Some(thread.clone());
    log(&format!("thread: {thread} ({instance}/{model}, approval-required)"));

    // 3. A message from the rail starts a turn, and the command it asks for shows as a live ask.
    prompt(&thread, "Use the Bash tool to run exactly: touch rail-a.txt");
    wait(&board, "the prompt started a turn (row Working or asking)", 60, |b| b.get(&Key::new(Tool::T3, &thread)).map(|s| s.state()).filter(|s| matches!(s, State::Running | State::NeedsApproval)));
    let reply = pending_reply(&board, &thread, "pending command on the row (live delta, card read)");
    {
        let b = board.lock().unwrap();
        let ask = b.get(&Key::new(Tool::T3, &thread)).unwrap().top_ask().unwrap();
        assert_eq!((ask.kind, ask.live, ask.summary.as_str()), (AskKind::Approval, true, "command: touch rail-a.txt"));
        assert!(matches!(&reply.shape, Shape::Permission { always } if always.is_empty()));
    }

    // 4. Allow runs it.
    let request = reply.request().to_owned();
    feeds::send(&Outgoing::Answer { to: reply, answer: Answer::Allow }).expect("Allow");
    log("Allow sent from the rail");
    ask_cleared(&board, &thread, &request, "the ask cleared after Allow");
    turn_done(&board, &thread, "turn done after Allow");
    assert!(dir.join("rail-a.txt").exists(), "Allow ran the command");
    log("rail-a.txt exists: the allowed command ran");

    // 5. Deny with a reason: the command does not run and the model reads the reason.
    prompt(&thread, "Use the Bash tool to run exactly: touch rail-b.txt");
    let reply = pending_reply(&board, &thread, "second pending command");
    let request = reply.request().to_owned();
    let reason = "Rail says no. Run nothing else; reply only with the word RAIL-DENIED-OK.";
    feeds::send(&Outgoing::Answer { to: reply, answer: Answer::Deny { reason: Some(reason.into()) } }).expect("Deny");
    log(&format!("Deny sent from the rail with reason {reason:?}"));
    ask_cleared(&board, &thread, &request, "the ask cleared after Deny");
    turn_done(&board, &thread, "turn done after Deny");
    assert!(!dir.join("rail-b.txt").exists(), "the denied command did not run");
    let shown = transcript(&thread);
    log(&format!("transcript after Deny:\n{shown}"));
    assert!(shown.contains("RAIL-DENIED-OK"), "the model read the reason");

    // 6. A one-question choice, answered from the rail.
    prompt(&thread, "Use the AskUserQuestion tool to ask me one question: which edge, with options Left and Right. Then tell me my answer.");
    let reply = pending_reply(&board, &thread, "pending question");
    let Shape::Question { choices, .. } = &reply.shape else { panic!("a question: {reply:?}") };
    let right = choices.iter().find(|c| c.label == "Right").expect("a Right option").value.clone();
    let request = reply.request().to_owned();
    feeds::send(&Outgoing::Answer { to: reply, answer: Answer::Choose(right) }).expect("the choice");
    log("Right chosen from the rail");
    ask_cleared(&board, &thread, &request, "the question cleared");
    turn_done(&board, &thread, "turn done after the answer");
    let shown = transcript(&thread);
    log(&format!("transcript after the answer:\n{shown}"));
    assert!(shown.contains("Right"), "the model got the answer");

    // 7. An answer to the question already answered: T3 Code says resolved, the rail says so.
    let again = Reply { route: ward_core::Route::T3 { thread: thread.clone(), request }, shape: Shape::Permission { always: vec![] } };
    assert_eq!(feeds::send(&Outgoing::Answer { to: again, answer: Answer::Allow }).map_err(|e| e.to_string()), Err("already answered".into()));
    log("a second answer reads \"already answered\"");

    // 8. Steer now: a running turn takes a message into its run, by the run id the row carries.
    prompt(&thread, "Without using any tools, write a numbered list of 60 short facts about lighthouses, one per line.");
    let run: String = wait(&board, "the running turn's active run id", 60, |b| b.get(&Key::new(Tool::T3, &thread)).filter(|s| s.state() == State::Running).and_then(|s| s.run.clone()));
    log(&format!("row: {} | run {run}", row_line(&board.lock().unwrap(), &thread)));
    deliver(&thread, "Stop the list now. Reply only with the word RAIL-STEERED-OK.", Delivery::Steer { run: run.clone() }).expect("the steer");
    turn_done(&board, &thread, "turn done after the steer");
    assert_eq!(board.lock().unwrap().get(&Key::new(Tool::T3, &thread)).and_then(|s| s.run.clone()), None, "a finished thread has no run");
    let shown = transcript(&thread);
    log(&format!("transcript after the steer:\n{shown}"));
    assert!(shown.contains("RAIL-STEERED-OK"), "the steer reached the running turn");

    // 9. Queue for later: an idle thread takes the message as its next turn.
    deliver(&thread, "Reply only with the word RAIL-QUEUED-OK.", Delivery::Queue).expect("the queued message");
    wait(&board, "the queued message started a turn", 60, |b| b.get(&Key::new(Tool::T3, &thread)).filter(|s| s.state() != State::Done).map(|_| ()));
    turn_done(&board, &thread, "turn done after the queued message");
    let shown = transcript(&thread);
    log(&format!("transcript after the queued message:\n{shown}"));
    assert!(shown.contains("RAIL-QUEUED-OK"), "the queued message started a turn");

    // 10. The thread's deletion reaches the board as a delta.
    t3_feed::command(json!({ "type": "thread.delete", "commandId": format!("{thread}-delete"), "threadId": thread })).expect("thread.delete");
    cleanup.thread = None;
    wait(&board, "the deleted thread's row left the board", 30, |b| b.get(&Key::new(Tool::T3, &thread)).is_none().then_some(()));
    log("PASS");
}
