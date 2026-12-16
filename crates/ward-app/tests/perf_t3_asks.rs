//! Raises `W13_T3_ASKS` (default 5) T3 Code command asks, one at a time, for a latency run of
//! another rail (proof/w13/scripts/ask_latency.py): a throwaway /tmp project and one Haiku thread,
//! approval required. Each ask prints `T3ASK <thread> <request> <createdAt ms>` once its own feed
//! sees it, then Allow runs it (`touch` in the throwaway folder). Deletes the thread and the project and revokes its token
//! at the end, passed or not.
//!
//! Run: `cargo test -p ward-app --release --test perf_t3_asks -- --ignored --nocapture`

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ward_app::{feeds, t3_feed};
use ward_core::{Answer, Board, Health, Key, Outgoing, PromptTo, State, Tool};
use serde_json::json;

fn t3() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap()).join(".t3/bin/t3")
}

struct Cleanup {
    thread: Option<String>,
    project: Option<String>,
    dir: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(thread) = &self.thread {
            let r = t3_feed::command(json!({ "type": "thread.delete", "commandId": format!("w13-perf-del-{}", std::process::id()), "threadId": thread }));
            eprintln!("cleanup: thread.delete {thread}: {r:?}");
        }
        if let Some(project) = &self.project {
            let out = Command::new(t3()).args(["project", "remove", "--force", project]).output();
            eprintln!("cleanup: t3 project remove --force {project}: {:?}", out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        t3_feed::revoke();
        eprintln!("cleanup: token revoked");
    }
}

fn wait<T>(board: &Arc<Mutex<Board>>, what: &str, secs: u64, mut get: impl FnMut(&Board) -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = get(&board.lock().unwrap()) {
            return v;
        }
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out after {secs} s waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "drives the running T3 Code server and a Haiku model in a throwaway /tmp project"]
fn raise_t3_asks() {
    let n: usize = std::env::var("W13_T3_ASKS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let model = std::env::var("T3_E2E_MODEL").unwrap_or_else(|_| "claudeAgent_proxy_lh_3_accounts/claude-haiku-5-5".into());
    let (instance, model) = model.split_once('/').expect("T3_E2E_MODEL is <instance>/<model>");
    let dir = PathBuf::from(format!("/tmp/w13-t3-perf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cleanup = Cleanup { thread: None, project: None, dir: dir.clone() };

    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    let sink: feeds::Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), feeds::now_ms()));
    std::thread::spawn(move || t3_feed::run(sink, false));
    wait(&board, "T3 Code feed live", 60, |b| matches!(b.health(Tool::T3), Health::Live { .. }).then_some(()));

    let out = Command::new(t3()).args(["project", "add", &dir.to_string_lossy(), "--title", "ward w13 perf (throwaway)"]).output().unwrap();
    let added = String::from_utf8_lossy(&out.stdout).into_owned();
    cleanup.project = Some(added.split_whitespace().nth(2).expect("t3 project add prints the id").to_owned());
    let thread = format!("w13-perf-{}", std::process::id());
    t3_feed::command(json!({
        "type": "thread.create", "commandId": format!("{thread}-create"), "threadId": thread, "projectId": cleanup.project,
        "title": "ward w13 perf", "modelSelection": { "instanceId": instance, "model": model },
        "runtimeMode": "approval-required", "interactionMode": "default", "branch": null, "worktreePath": null,
        "createdBy": "user", "creationSource": "web",
    }))
    .expect("thread.create");
    cleanup.thread = Some(thread.clone());
    eprintln!("thread {thread} ({instance}/{model}, approval-required)");

    let key = Key::new(Tool::T3, thread.clone());
    for i in 0..n {
        // `echo` is read-only, so the agent runs it without asking; `touch` asks.
        let text = format!("Use the Bash tool to run exactly: touch w13-{i}.txt");
        feeds::send(&Outgoing::Prompt { to: PromptTo::T3 { thread: thread.clone() }, text, delivery: ward_core::Delivery::Queue }).expect("prompt");
        let (reply, since) = wait(&board, "the pending command", 120, |b| {
            let ask = b.get(&key)?.top_ask()?;
            Some((ask.reply.clone()?, ask.since))
        });
        println!("T3ASK {thread} {} {since}", reply.request());
        // The other rail draws it meanwhile; a short pause keeps Allow off the row's first frames.
        std::thread::sleep(Duration::from_millis(1500));
        let request = reply.request().to_owned();
        feeds::send(&Outgoing::Answer { to: reply, answer: Answer::Allow }).expect("Allow");
        wait(&board, "the ask cleared", 60, |b| b.get(&key).is_none_or(|s| s.asks.iter().all(|a| a.id != request)).then_some(()));
        wait(&board, "the turn done", 120, |b| b.get(&key).is_some_and(|s| s.state() == State::Done).then_some(()));
    }
}
