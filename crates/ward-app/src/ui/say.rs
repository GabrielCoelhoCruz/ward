//! What the rail says for each state, once. `ui.rs`, `ui/card.rs` and the tray draw these
//! words, and the tests read them from here, so a label changes in this file and nowhere else.
//!
//! Rule for the next editor: a word that names a state or a button lives here, and so does a
//! string that a test reads or that two places draw. Move a string here when you next change it.
//! This file has no `El`, no `Palette` and no `Rail`: it turns model state into words. It reads
//! `ReplyStep` and `AllowGate` and writes no state, so no arming condition lives here.

use ward_core::Answer;

use super::{AllowGate, ReplyStep};

// ---- Owner switches: each is one line ------------------------------------------------

/// OWNER DECIDES. Allow while part of the ask has not shown: "Review" or "Show all".
pub const REVIEW: &str = "Review";
/// OWNER DECIDES. An armed Allow once: "Confirm?" or "Yes, allow".
pub const CONFIRM_ONCE: &str = "Confirm?";
/// OWNER DECIDES. An armed Always: "Confirm?" or "Yes, always".
pub const CONFIRM_ALWAYS: &str = "Confirm?";

/// The Allow button's width: it fits the longest of its faces, so the buttons after it stay put
/// when it arms. Raise it with a longer label above;
/// `the_buttons_after_allow_stay_put_for_every_face` fails until it fits.
pub const ALLOW_W: f32 = 84.0;
/// The Always button's width: it fits the longest of its faces.
pub const ALWAYS_W: f32 = 75.0;

// ---- Buttons --------------------------------------------------------------------------

pub const ALLOW_ONCE: &str = "Allow once";
pub const OPEN_SESSION: &str = "Open session";
/// The help on an Allow that opens the session, on the row and on the card.
pub const OPEN_SESSION_HELP: &str = "The rail cannot show this change whole. Answer it in the session.";
pub const ALWAYS: &str = "Always";
pub const DENY: &str = "Deny";
/// Deny with a reason: the card's button text, and the row's speech-bubble label and tooltip.
pub const DENY_REASON: &str = "Deny with reason…";
pub const SENDING: &str = "Sending…";
pub const MORE: &str = "More…";
pub const ANSWER: &str = "Answer…";
/// The empty panel's button and the tray's item.
pub const DEMO: &str = "Show a demo ask";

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

/// `Always allow cargo test *`: what an armed Always saves, and the Always button's help.
pub fn always_rule(patterns: &[String]) -> String {
    format!("Always allow {}", patterns.join(", "))
}

/// A button's face for `answer`: armed (the next press commits), sending, or `rest`. `held`: the
/// answer whose armed face a Deny keeps while the Deny is on its way.
pub(super) fn face(step: Option<&ReplyStep>, held: Option<&Answer>, answer: Answer, rest: &'static str) -> (&'static str, bool) {
    match step {
        Some(ReplyStep::Confirm { answer: armed, .. }) if *armed == answer => (confirm(&answer), true),
        Some(ReplyStep::Sending(sent)) if *sent == answer => (SENDING, false),
        _ if held == Some(&answer) => (confirm(&answer), true),
        _ => (rest, false),
    }
}

/// The armed face of an allow button.
fn confirm(answer: &Answer) -> &'static str {
    match answer {
        Answer::AllowAlways => CONFIRM_ALWAYS,
        _ => CONFIRM_ONCE,
    }
}

/// At rest, Allow says what its click does: unfold the ask first, open the session, or allow.
pub(super) fn allow_rest(gate: AllowGate) -> &'static str {
    match gate {
        AllowGate::Arm => ALLOW_ONCE,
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
        distinct(&[ALWAYS, CONFIRM_ALWAYS, SENDING]);
        distinct(&[DENY, DENY_REASON, SENDING]);
    }

    /// Phrases built from parts keep their spelling in this one test; other tests call them.
    #[test]
    fn the_phrases_read_right() {
        assert_eq!(not_sent(ANSWER_NOT_SENT, "already answered"), "Answer not sent: already answered");
        assert_eq!(always_rule(&["cargo test *".into(), "git status".into()]), "Always allow cargo test *, git status");
    }
}
