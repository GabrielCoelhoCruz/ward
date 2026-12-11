//! The demo ask (`ward try`, the tray's "Show a demo ask", the empty panel's button): one row,
//! labelled `ward demo`, with a destructive command, so a new user sees Review, Allow once,
//! `Yes, allow`, the fire, Deny and Deny with a reason before any agent asks. Its answer goes to no
//! tool and runs nothing: the rail answers it here, on the board, and the row says what a real
//! agent would have done.

use crate::context::Context;
use crate::{Answer, Ask, AskKind, Base, Board, Jump, Key, Millis, Reply, Route, Session, Shape, Tool};

pub const ID: &str = "demo";
pub const TITLE: &str = "Try ward: prep the release";
pub const DIR: &str = "~/code/my-app";
pub const COMMAND: &str = "rm -rf target && git reset --hard";
/// The agent's last words before it asked.
const SAID: &str = "The release build failed on a stale cache. I'll clear target and reset the tree to the last commit, then build again.";
const ASKED: &str = "Prep the 1.4 release";

/// The demo row's key.
pub fn key() -> Key {
    Key::new(Tool::Demo, ID)
}

/// Puts a fresh demo ask on the board, in place of any earlier demo row. The ask is not live, so
/// it rings no alert and its wait is not one of today's asks.
pub fn show(board: &mut Board, now: Millis) {
    let key = key();
    board.restore(&key);
    let mut s = Session::new(key, TITLE, DIR, Base::Running, now, Jump::None);
    let id = format!("{ID}-{now}");
    let reply = Reply { route: Route::Demo { ask: id.clone() }, shape: Shape::Permission { always: vec![] } };
    s.asks.push(Ask { id, kind: AskKind::Approval, summary: format!("shell: {COMMAND}"), since: now, live: false, reply: Some(reply) });
    board.upsert(s);
}

/// Why the demo agent asks.
pub fn context() -> Context {
    Context { asked: Some(ASKED.into()), said: Some(SAID.into()), change: None }
}

/// Answers the demo ask `ask`: it leaves the row, which turns done and says what a real agent
/// would have done. False when `ask` is not the demo's ask now.
pub fn answer(board: &mut Board, ask: &str, answer: &Answer, now: Millis) -> bool {
    let Some(s) = board.get_mut(&key()) else { return false };
    if !s.asks.iter().any(|a| a.id == ask) {
        return false;
    }
    s.asks.clear();
    s.set_base(Base::Done, now);
    s.summary = Some(outcome(answer).to_owned());
    true
}

/// What a real agent would have done with `answer`.
pub fn outcome(answer: &Answer) -> &'static str {
    match answer {
        Answer::Deny { reason: Some(r) } if !r.trim().is_empty() => "Demo: denied with your reason. A real agent would read it.",
        Answer::Deny { .. } => "Demo: denied. A real agent would stop and try another way.",
        _ => "Demo: allowed once. A real agent would run the command now.",
    }
}
