//! Live T3 Code ask context: a throwaway project and thread (Claude Haiku, approval required) is
//! asked to say one sentence and then edit a file. When the edit waits on the user, the rail's own
//! loader (`context_feed::load`, the same call the open panel makes) must return the prompt and
//! the agent's sentence. The ask is denied, then the thread, the project and the folder are
//! removed and the token revoked, passed or not.
//!
//! Run: `cargo test -p ward-app --test live_t3_context -- --ignored --nocapture`

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ward_app::{context_feed, feeds, t3_feed};
use ward_core::{Answer, Board, Health, Key, Outgoing, PromptTo, Tool};
use serde_json::json;

fn t3() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap()).join(".t3/bin/t3")
}

fn log(step: &str) {
    eprintln!("live_t3_context: {step}");
}

struct Cleanup {
    thread: Option<String>,
    project: Option<String>,
    dir: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(thread) = &self.thread {
            let r = t3_feed::command(json!({ "type": "thread.delete", "commandId": format!("{thread}-del"), "threadId": thread }));
            log(&format!("cleanup: thread.delete {thread}: {}", if r.is_ok() { "ok" } else { "failed" }));
        }
        if let Some(project) = &self.project {
            let out = Command::new(t3()).args(["project", "remove", "--force", project]).output();
            log(&format!("cleanup: t3 project remove: {:?}", out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        t3_feed::revoke();
        log("cleanup: token revoked");
    }
}

#[test]
#[ignore = "drives the running T3 Code server and a Haiku model in a throwaway /tmp project"]
fn live_t3_context() {
    let model = std::env::var("T3_E2E_MODEL").unwrap_or_else(|_| "claudeAgent_proxy_lh_3_accounts/claude-haiku-5-5".into());
    let (instance, model) = model.split_once('/').unwrap();
    let dir = PathBuf::from(format!("/tmp/ward-t3-ctx-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("README.md"), "hello world\nsecond line\n").unwrap();
    let mut cleanup = Cleanup { thread: None, project: None, dir: dir.clone() };

    let board = Arc::new(Mutex::new(Board::default()));
    let b = board.clone();
    let sink: feeds::Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), feeds::now_ms()));
    std::thread::spawn(move || t3_feed::run(sink, false));
    let start = Instant::now();
    while !matches!(board.lock().unwrap().health(Tool::T3), Health::Live { .. }) {
        assert!(start.elapsed() < Duration::from_secs(60), "feed live");
        std::thread::sleep(Duration::from_millis(100));
    }
    log(&format!("feed live after {:.1} s", start.elapsed().as_secs_f32()));

    let out = Command::new(t3()).args(["project", "add", &dir.to_string_lossy(), "--title", "ward ctx e2e (throwaway)"]).output().unwrap();
    let project = String::from_utf8_lossy(&out.stdout).split_whitespace().nth(2).expect("project id").to_owned();
    cleanup.project = Some(project.clone());
    let thread = format!("ward-ctx-e2e-{}", std::process::id());
    t3_feed::command(json!({
        "type": "thread.create", "commandId": format!("{thread}-create"), "threadId": thread, "projectId": project,
        "title": "ward ctx e2e", "modelSelection": { "instanceId": instance, "model": model },
        "runtimeMode": "approval-required", "interactionMode": "default", "branch": null, "worktreePath": null,
        "createdBy": "user", "creationSource": "web",
    }))
    .expect("thread.create");
    cleanup.thread = Some(thread.clone());
    log(&format!("project {project}, thread {thread}"));

    let prompt = "First write exactly this sentence: I am switching the greeting to hi. Then use the Edit tool on README.md to replace 'hello world' with 'hi world'.";
    feeds::send(&Outgoing::Prompt { to: PromptTo::T3 { thread: thread.clone() }, text: prompt.into(), delivery: ward_core::Delivery::Queue }).expect("prompt");

    let start = Instant::now();
    let session = loop {
        if let Some(s) = board.lock().unwrap().get(&Key::new(Tool::T3, &thread)).filter(|s| s.top_ask().is_some_and(|a| a.reply.is_some() || a.summary.contains("file change"))) {
            break s.clone();
        }
        assert!(start.elapsed() < Duration::from_secs(120), "a pending ask on the row");
        std::thread::sleep(Duration::from_millis(100));
    };
    let ask = session.top_ask().unwrap().clone();
    log(&format!("pending ask after {:.1} s: \"{}\"", start.elapsed().as_secs_f32(), ask.summary));

    let t = Instant::now();
    let context = context_feed::load(&session).expect("the ask's context");
    log(&format!("context loaded in {} ms", t.elapsed().as_millis()));
    log(&format!("  asked: {:?}\n  said: {:?}\n  change: {:?}", context.asked, context.said, context.change.as_ref().map(|c| (&c.path, c.added, c.removed))));
    assert!(context.asked.as_deref().is_some_and(|a| a.starts_with("First write exactly this sentence")));
    assert!(context.said.as_deref().is_some_and(|s| s.contains("switching the greeting")), "the agent's words before the ask");

    if let Some(reply) = ask.reply {
        feeds::send(&Outgoing::Answer { to: reply, answer: Answer::Deny { reason: Some("test over".into()) } }).ok();
        log("denied the ask");
    }
    log("PASS");
}
