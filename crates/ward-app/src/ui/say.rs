//! What the rail says for each state, once. `ui.rs`, `ui/card.rs` and the tray draw these
//! words, and the tests read them from here, so a label changes in this file and nowhere else.
//!
//! Rule for the next editor: a word that names a state or a button lives here, and so does a
//! string that a test reads or that two places draw. Move a string here when you next change it.
//! This file has no `El`, no `Palette` and no `Rail`: it turns model state into words. It reads
//! `ReplyStep` and `AllowGate` and writes no state, so no arming condition lives here.

use ward_core::{Answer, Board, Health, Millis, Tool};

use super::{AllowGate, ReplyStep, age};

// ---- Owner switches: each is one line ------------------------------------------------

/// Allow while part of the ask has not shown. A tall ask takes several presses, so it says
/// "Review", not "Show all".
pub const REVIEW: &str = "Review";
/// A destructive command's armed Allow: says what the second press does.
pub const CONFIRM_ONCE: &str = "Yes, allow";
/// `true`: today's stats are the header count's tooltip. `false`: not shown.
pub const WAIT_STAT_TOOLTIP: bool = true;

/// The Allow button's width: it fits the longest of its faces, so the buttons after it stay put
/// when it arms. Raise it with a longer label above;
/// `the_buttons_after_allow_stay_put_for_every_face` fails until it fits.
pub const ALLOW_W: f32 = 84.0;
/// The Always button's width: it fits the longest of its faces (Always sends on one press).
pub const ALWAYS_W: f32 = 86.0;

// ---- Buttons --------------------------------------------------------------------------

pub const ALLOW_ONCE: &str = "Allow once";
pub const OPEN_SESSION: &str = "Open session";
/// The help on an Allow that opens the session, on the row and on the card.
pub const OPEN_SESSION_HELP: &str = "The rail cannot show this change whole. Answer it in the session.";
pub const ALWAYS: &str = "Always";
/// Allows this ask, and saves a rule for its repo so the next one like it never asks: on an ask
/// whose Allow sends at once.
pub const ALLOW_REPO: &str = "Allow repo";

/// Allow repo's help: the exact rule it saves.
pub fn allow_repo_help(rule: &str) -> String {
    format!("Allow this, and add `{rule}` to allow_commands in this repo's .ward.toml")
}

/// The row's line once Allow repo's rule is saved, or why it was not.
pub fn repo_saved(saved: &Result<String, String>) -> String {
    match saved {
        Ok(rule) => format!("Saved `{rule}` to this repo's .ward.toml"),
        Err(why) => format!("Could not save the repo rule: {why}"),
    }
}
/// A finished row's Undo, which rolls its session back to its checkpoint, and its armed face.
pub const UNDO: &str = "Undo";
pub const CONFIRM_UNDO: &str = "Yes, undo";
/// A row's line while its Undo runs.
pub const UNDOING: &str = "Undoing…";
pub const DENY: &str = "Deny";
/// Deny with a reason: the card's button text, and the row's speech-bubble label and tooltip.
pub const DENY_REASON: &str = "Deny with reason…";
pub const SENDING: &str = "Sending…";
pub const MORE: &str = "More…";
pub const ANSWER: &str = "Answer…";
/// The empty panel's button and the tray's item.
pub const DEMO: &str = "Show a demo ask";

// ---- A message to a session ------------------------------------------------------------

/// The two ways a working T3 Code thread takes a message, over its box: into the run now, or
/// after it. A box opens on Queue for later; Steer now is a press of its own.
pub const STEER_NOW: &str = "Steer now";
pub const QUEUE_LATER: &str = "Queue for later";
pub const PLACEHOLDER_STEER: &str = "Tell it what to change now";
pub const PLACEHOLDER_QUEUE: &str = "A message to send after this run";
/// A T3 Code thread with no run to steer: a busy one still takes the message as its next turn.
pub const PLACEHOLDER_THREAD: &str = "Message this thread (queued if busy)";
pub const PLACEHOLDER_SESSION: &str = "Message this session";
/// A steer whose run ended or changed before Enter: nothing went, and the box keeps the text.
pub const NOTE_STEER_STALE: &str = "That run ended or changed. Nothing was sent. Pick Steer now or Queue for later.";

/// `Destructive · rm -r, git reset --hard`: over a destructive command, on the row and the card.
pub fn destructive(kinds: &[impl AsRef<str>]) -> String {
    let kinds: Vec<&str> = kinds.iter().map(AsRef::as_ref).collect();
    format!("Destructive · {}", kinds.join(", "))
}

/// The answer card's last line: how its keys work.
pub const CARD_KEYS: &str = "Tab moves · Return presses · Esc closes";
/// The last line of a card with nothing to press.
pub const CARD_KEYS_CLOSE: &str = "Esc closes";

// ---- Footer and tray ---------------------------------------------------------------------

/// What Option-Shift-Space does (`Rail::jump_next`): it opens the next decision's session.
pub const OPEN_NEXT: &str = "Open next";
pub const NEXT_KEYS: &str = "⌥⇧Space";
/// What Option-Shift-Return does: it opens the answer card on the oldest ask, from any app.
pub const ANSWER_OLDEST: &str = "Answer";
pub const ANSWER_KEYS: &str = "⌥⇧↩";

/// `Open next`, or `Open next · {title}`: the footer names the row when it cannot be seen.
pub fn open_next(title: Option<&str>) -> String {
    match title {
        Some(title) => format!("{OPEN_NEXT} · {title}"),
        None => OPEN_NEXT.to_owned(),
    }
}

/// `+3 below`: rows under the list's view, at the footer's end.
pub fn below(n: usize) -> String {
    format!("+{n} below")
}


// ---- Sent and not sent ---------------------------------------------------------------

/// The heading over a reply that failed to send, on the row and on the card.
pub const ANSWER_NOT_SENT: &str = "Answer not sent";
/// The heading over a message to a session that failed to send.
pub const MESSAGE_NOT_SENT: &str = "Message not sent";

/// `Answer not sent: already answered`: a failure's accessibility label, the heading and the
/// message it shows, as one.
pub fn not_sent(heading: &str, message: &str) -> String {
    format!("{heading}: {message}")
}

// ---- Feeds and the header ---------------------------------------------------------------

pub const CONNECTING: &str = "connecting";
pub const OFFLINE: &str = "offline";
pub const PARTLY_OFFLINE: &str = "partly offline";
/// Nothing needs you and every feed of the setup is live.
pub const ALL_CLEAR: &str = "All clear";
/// Nothing live needs you, and a feed is not live: the rail cannot claim more.
pub const NO_LIVE_ASKS: &str = "No live asks";
/// No feed is part of the setup.
pub const NO_TOOL_LIVE: &str = "No tool is live";

/// A feed that is part of the setup, in the rail's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
    Live,
    Connecting,
    /// Down for `age` (`30s`): its rows are old and have no buttons.
    Offline { age: String },
    /// Live, and it could not read part of its sources: rows from that part are offline.
    PartlyOffline,
    /// Down for a reason that waiting will not fix, in its words (`password rejected`).
    Stopped(&'static str),
}

/// A feed that is not live: the header's second line draws one chip for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedNote {
    pub tool: Tool,
    pub feed: Feed,
    /// Why, for the chip's tooltip.
    pub why: String,
}

impl FeedNote {
    /// `offline 30s`, `partly offline`, `connecting`: drawn after the tool's name.
    pub fn words(&self) -> String {
        match &self.feed {
            Feed::Live => String::new(),
            Feed::Connecting => CONNECTING.to_owned(),
            Feed::Offline { age } => format!("{OFFLINE} {age}"),
            Feed::PartlyOffline => PARTLY_OFFLINE.to_owned(),
            Feed::Stopped(state) => (*state).to_owned(),
        }
    }

    /// `OpenCode offline 30s`: the chip's accessibility label, the words it shows.
    pub fn label(&self) -> String {
        format!("{} {}", self.tool.label(), self.words())
    }
}

/// The header, built once from the board. The view draws `count` and `words`; its accessibility
/// label is [`Header::label`], made of the same parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// Live sessions that need you ([`Board::attention`]). Drawn only when above 0.
    pub count: usize,
    /// After the count, `needs you` or `need you`; with no count, the whole line.
    pub words: &'static str,
    /// The feeds of the setup that are not live, in [`Tool::ALL`] order. Empty: one line.
    pub feeds: Vec<FeedNote>,
}

impl Header {
    pub fn of(board: &Board, now: Millis) -> Header {
        let listed = listed(board, now);
        let count = board.attention();
        let words = match count {
            1 => "needs you",
            2.. => "need you",
            0 if listed.is_empty() => NO_TOOL_LIVE,
            0 if listed.iter().all(|n| n.feed == Feed::Live) => ALL_CLEAR,
            0 => NO_LIVE_ASKS,
        };
        Header { count, words, feeds: listed.into_iter().filter(|n| n.feed != Feed::Live).collect() }
    }

    /// `3 need you`, `All clear`.
    pub fn label(&self) -> String {
        if self.count > 0 { format!("{} {}", self.count, self.words) } else { self.words.to_owned() }
    }

    /// Nothing needs you, and the rail cannot say all is clear.
    pub fn muted(&self) -> bool {
        self.count == 0 && self.words != ALL_CLEAR
    }
}

// ---- Empty panel ------------------------------------------------------------------------

pub const SETUP_HINT: &str = "To connect a tool, run";
pub const DOCTOR: &str = "ward doctor";
pub const ASKS_SHOW_HERE: &str = "An ask shows here when an agent needs you.";

/// What the panel shows in place of rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Empty {
    /// A feed is live: name the live tools and say what shows here. Nothing to set up.
    Live(Vec<Tool>),
    /// No feed is live, none is connecting and no problem card shows: how to connect a tool.
    Setup,
    /// No feed is live, and a problem card or a connecting feed's chip already says why.
    Quiet,
}

impl Empty {
    pub fn of(board: &Board, now: Millis) -> Empty {
        let listed = listed(board, now);
        let live: Vec<Tool> = listed.iter().filter(|n| matches!(n.feed, Feed::Live | Feed::PartlyOffline)).map(|n| n.tool).collect();
        if !live.is_empty() {
            Empty::Live(live)
        } else if !board.problems().is_empty() || listed.iter().any(|n| n.feed == Feed::Connecting) {
            Empty::Quiet
        } else {
            Empty::Setup
        }
    }

    /// `OpenCode is live.`, `OpenCode and Claude Code are live.`, `A, B and C are live.`
    pub fn live_line(tools: &[Tool]) -> String {
        let names: Vec<&str> = tools.iter().map(|t| t.label()).collect();
        match names.as_slice() {
            [] => String::new(),
            [one] => format!("{one} is live."),
            [rest @ .., last] => format!("{} and {last} are live.", rest.join(", ")),
        }
    }
}

/// The feeds that are part of the setup, in [`Tool::ALL`] order: the one place that reads
/// `Health` into the rail's feed words. A feed that is off is not part of the setup, and Rex and
/// T3 Code are optional, so each counts only once it has connected.
fn listed(board: &Board, now: Millis) -> Vec<FeedNote> {
    Tool::ALL
        .into_iter()
        .filter_map(|tool| {
            let (feed, why) = match (board.health(tool), board.partial(tool)) {
                (Health::Off { .. }, _) => return None,
                (Health::Unknown, _) if matches!(tool, Tool::Rex | Tool::T3 | Tool::Capy) => return None,
                (Health::Unknown, _) => (Feed::Connecting, CONNECTING.to_owned()),
                (Health::Down { since, reason }, _) => match reason.state {
                    Some(state) => (Feed::Stopped(state), reason.what),
                    None => (Feed::Offline { age: age(now, since) }, reason.what),
                },
                (Health::Live { .. }, Some(why)) => (Feed::PartlyOffline, why.what.clone()),
                (Health::Live { .. }, None) => (Feed::Live, String::new()),
            };
            Some(FeedNote { tool, feed, why })
        })
        .collect()
}

/// `Roll back +142 -38 · 4f`: what Undo throws away, its help.
pub fn undo_help(stat: &str) -> String {
    format!("Roll back {stat} to before this run")
}

/// `Undone · safety 1765800000000-0`: a row after its Undo, naming the checkpoint of the state
/// it replaced; `Undone` when that state was already saved.
pub fn undone(safety: Option<&str>) -> String {
    match safety {
        Some(id) => format!("Undone · safety {id}"),
        None => "Undone".to_owned(),
    }
}

/// The undone line's help: how to undo the undo.
pub fn undone_help(safety: Option<&str>) -> String {
    match safety {
        Some(id) => format!("Run `ward undo {id}` to put back what Undo replaced"),
        None => "Nothing had changed since the last checkpoint".to_owned(),
    }
}

/// `Undo failed: <why>`: a row whose Undo failed.
pub fn undo_failed(why: &str) -> String {
    format!("Undo failed: {why}")
}

/// `Always allow cargo test *`: what Always saves, the Always button's help.
pub fn always_rule(patterns: &[String]) -> String {
    format!("Always allow {}", patterns.join(", "))
}

/// A button's face for `answer`: armed (the next press commits), sending, or `rest`. `held`: the
/// answer whose armed face a Deny keeps while the Deny is on its way.
pub(super) fn face(step: Option<&ReplyStep>, held: Option<&Answer>, answer: Answer, rest: &'static str) -> (&'static str, bool) {
    match step {
        Some(ReplyStep::Confirm { answer: armed, .. }) if *armed == answer => (CONFIRM_ONCE, true),
        Some(ReplyStep::Sending(sent)) if *sent == answer => (SENDING, false),
        _ if held == Some(&answer) => (CONFIRM_ONCE, true),
        _ => (rest, false),
    }
}

/// At rest, Allow says what its click does: unfold the ask first, open the session, or allow.
pub(super) fn allow_rest(gate: AllowGate) -> &'static str {
    match gate {
        AllowGate::Send | AllowGate::Arm => ALLOW_ONCE,
        AllowGate::Review => REVIEW,
        AllowGate::Open => OPEN_SESSION,
    }
}

/// Deny's face: `Sending…` while a Deny is on its way.
pub(super) fn deny(step: Option<&ReplyStep>) -> &'static str {
    if matches!(step, Some(ReplyStep::Sending(Answer::Deny { .. }))) { SENDING } else { DENY }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two faces of one button must read apart, or two presses look like one and the tests that
    /// press Allow until it stops saying Review pass without a press.
    #[test]
    fn the_faces_of_one_button_read_apart() {
        let distinct = |faces: &[&str]| {
            for (i, a) in faces.iter().enumerate() {
                assert!(!a.trim().is_empty(), "a face says nothing");
                for b in &faces[i + 1..] {
                    assert_ne!(a, b, "two faces of one button read the same");
                }
            }
        };
        distinct(&[ALLOW_ONCE, REVIEW, OPEN_SESSION, CONFIRM_ONCE, SENDING]);
        distinct(&[ALWAYS, SENDING]);
        distinct(&[UNDO, CONFIRM_UNDO]);
        distinct(&[ALLOW_ONCE, ALWAYS, ALLOW_REPO]);
        distinct(&[DENY, DENY_REASON, SENDING]);
        distinct(&[STEER_NOW, QUEUE_LATER]);
        distinct(&[PLACEHOLDER_STEER, PLACEHOLDER_QUEUE, PLACEHOLDER_THREAD, PLACEHOLDER_SESSION]);
    }

    /// Phrases built from parts keep their spelling in this one test; other tests call them.
    #[test]
    fn the_phrases_read_right() {
        assert_eq!(not_sent(ANSWER_NOT_SENT, "already answered"), "Answer not sent: already answered");
        assert_eq!(always_rule(&["cargo test *".into(), "git status".into()]), "Always allow cargo test *, git status");
        assert_eq!(undo_help("+142 -38 · 4f"), "Roll back +142 -38 · 4f to before this run");
        assert_eq!(Empty::live_line(&[Tool::OpenCode]), "OpenCode is live.");
        assert_eq!(Empty::live_line(&[Tool::OpenCode, Tool::Claude]), "OpenCode and Claude Code are live.");
        assert_eq!(Empty::live_line(&[Tool::OpenCode, Tool::Claude, Tool::Rex]), "OpenCode, Claude Code and Rex are live.");
        assert_eq!(open_next(None), "Open next");
        assert_eq!(open_next(Some("Fix the hook")), "Open next · Fix the hook");
        assert_eq!(below(3), "+3 below");
        assert_eq!(destructive(&["rm -r", "git reset --hard"]), "Destructive · rm -r, git reset --hard");
        let note = |feed| FeedNote { tool: Tool::OpenCode, feed, why: String::new() };
        assert_eq!(note(Feed::Offline { age: "30s".into() }).label(), "OpenCode offline 30s");
        assert_eq!(note(Feed::PartlyOffline).label(), "OpenCode partly offline");
        assert_eq!(note(Feed::Connecting).label(), "OpenCode connecting");
    }

    /// The header's first line for each board, and the feeds its second line names.
    #[test]
    fn the_header_reads_for_each_board_state() {
        let now = crate::demo::NOW;
        let read = |board: &Board| {
            let h = Header::of(board, now);
            (h.label(), h.feeds.iter().map(FeedNote::label).collect::<Vec<_>>())
        };
        let mut b = crate::demo::board();
        assert_eq!(read(&b), ("3 need you".to_owned(), vec![]));
        b.set_health(Tool::OpenCode, Health::Down { since: now - 30_000, reason: "service not running".into() });
        assert_eq!(read(&b), ("1 needs you".to_owned(), vec!["OpenCode offline 30s".to_owned()]), "an offline feed's waits are not counted");
        let rejected = ward_core::problem::opencode_unreachable("http://127.0.0.1:4096", ward_core::problem::Unreachable::Unauthorized);
        b.set_health(Tool::OpenCode, Health::Down { since: now, reason: rejected });
        assert_eq!(read(&b).1, vec!["OpenCode password rejected".to_owned()], "a rejected password is no wait away from working");

        let mut b = crate::demo::launch_health();
        assert_eq!(read(&b), (ALL_CLEAR.to_owned(), vec![]));
        b.set_health(Tool::Rex, Health::Unknown);
        assert_eq!(read(&b), (ALL_CLEAR.to_owned(), vec![]), "Rex is optional: not part of the setup until it connects");
        b.set_health(Tool::OpenCode, Health::Unknown);
        assert_eq!(read(&b), (NO_LIVE_ASKS.to_owned(), vec!["OpenCode connecting".to_owned()]));
        b.set_health(Tool::OpenCode, Health::Live { since: 0 });
        b.set_partial(Tool::Claude, Some("could not read ~/.claude-t3".into()));
        assert_eq!(read(&b), (NO_LIVE_ASKS.to_owned(), vec!["Claude Code partly offline".to_owned()]));
        for tool in Tool::ALL {
            b.set_health(tool, Health::Off { reason: "turned off with --feeds".into() });
        }
        assert_eq!(read(&b), (NO_TOOL_LIVE.to_owned(), vec![]));
    }
}
