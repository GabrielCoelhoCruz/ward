//! The new-ask and finished-run alerts. Run from `Ward.app`, the rail posts a notification
//! through rune-notify. Run as a bare binary, macOS lets it post none (`rune_notify::available`
//! is false), so it plays the system's "Glass" sound instead.

use ward_core::{Key, Session, Tool};

/// From the .app, asks macOS for the notification permission at launch, so the prompt shows on
/// first run rather than on the first ask. Does nothing once the user has answered, or outside
/// an .app.
pub fn prepare() {
    if rune_notify::available() {
        rune_notify::request_permission(|_| {});
    }
}

/// Alerts once for `asks`, each `title: request` ([`crate::ui::Rail::take_alerts`]).
pub fn ring(asks: &[String]) {
    let Some(first) = asks.first() else { return };
    let body = match asks.len() {
        1 => first.clone(),
        n => format!("{first} (+{} more)", n - 1),
    };
    let note = rune_notify::Notification::new(format!("ward-ask-{}", crate::feeds::now_ms()), "Needs you").body(body).sound(true);
    if !rune_notify::post(&note) {
        play_sound();
    }
}

/// The user-info keys that name a finished run's session, so a click on its alert opens it.
const INFO_TOOL: &str = "ward-tool";
const INFO_SESSION: &str = "ward-session";

/// The longest body of a finished-run alert, in characters, with its `…`.
pub const WORDS_CHARS: usize = 140;

/// Alerts that `s`, a long run, finished ([`crate::ui::Rail::take_finished`]): `<title>
/// finished`, with what the agent `said` last. A click opens the session ([`clicked`]).
pub fn finished(s: &Session, said: Option<&str>) {
    let mut note = rune_notify::Notification::new(format!("ward-done-{}-{}", s.key.id, crate::feeds::now_ms()), format!("{} finished", s.title))
        .body(finished_body(said, &s.dir))
        .sound(true);
    for (key, value) in info(&s.key) {
        note = note.info(key, value);
    }
    if !rune_notify::post(&note) {
        play_sound();
    }
}

/// The agent's last paragraph on one line, cut at a word past [`WORDS_CHARS`]; the session's
/// place when it said nothing.
pub fn finished_body(said: Option<&str>, dir: &str) -> String {
    let last = said.and_then(|s| s.rsplit("\n\n").map(str::trim).find(|p| !p.is_empty()));
    let words = last.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() {
        return format!("In {}", ward_core::place_name(dir));
    }
    if words.chars().count() <= WORDS_CHARS {
        return words;
    }
    let fits: String = words.chars().take(WORDS_CHARS - 1).collect();
    let cut = fits.rfind(' ').filter(|&i| i > 0).map_or(fits.as_str(), |i| &fits[..i]);
    format!("{}…", cut.trim_end_matches([',', ';', ':', '.']))
}

/// What a finished-run alert carries to name its session.
fn info(key: &Key) -> [(&'static str, String); 2] {
    [(INFO_TOOL, key.tool.label().to_owned()), (INFO_SESSION, key.id.clone())]
}

/// The session a click on a finished-run alert names, read through `get` from the click's user
/// info. `None` for a new-ask alert, which names none.
pub fn clicked<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Option<Key> {
    let tool = Tool::ALL.into_iter().find(|t| Some(t.label()) == get(INFO_TOOL))?;
    Some(Key::new(tool, get(INFO_SESSION)?))
}

#[cfg(target_os = "macos")]
fn play_sound() {
    use objc2_app_kit::NSSound;
    use objc2_foundation::NSString;
    // A named system sound stays cached by AppKit, so it plays on after this handle drops.
    if let Some(sound) = NSSound::soundNamed(&NSString::from_str("Glass")) {
        sound.play();
    }
}

#[cfg(not(target_os = "macos"))]
fn play_sound() {}

#[cfg(test)]
mod tests {
    //! Finished-alert failure modes: the body is empty, runs past a notification's lines or cuts
    //! a word; a click opens another session, or a new-ask alert's click opens one.

    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn the_body_is_the_agent_s_last_paragraph_on_one_line() {
        let said = "I read the feed.\n\nAll 212 tests pass and\nthe reconnect path now retries.";
        assert_eq!(finished_body(Some(said), "~/code/ward"), "All 212 tests pass and the reconnect path now retries.");
        assert_eq!(finished_body(Some("Done.\n\n"), "~/code/ward"), "Done.");
    }

    #[test]
    fn a_long_last_paragraph_is_cut_at_a_word() {
        let said = "word ".repeat(60);
        let body = finished_body(Some(&said), "~/code/ward");
        assert!(body.chars().count() <= WORDS_CHARS, "{body}");
        assert!(body.ends_with("word…"), "{body}");
    }

    #[test]
    fn with_no_words_the_body_names_the_place() {
        assert_eq!(finished_body(None, "/Users/me/code/ward"), "In ward");
        assert_eq!(finished_body(Some("  \n\n "), "/Users/me/code/ward"), "In ward");
    }

    #[test]
    fn a_click_names_the_session_the_alert_was_for_and_a_new_ask_alert_names_none() {
        for key in [Key::new(Tool::Claude, "cc-1"), Key::new(Tool::T3, "t3-a"), Key::new(Tool::OpenCode, "ses_1")] {
            let carried: BTreeMap<&str, String> = info(&key).into_iter().collect();
            assert_eq!(clicked(|k| carried.get(k).map(String::as_str)), Some(key));
        }
        assert_eq!(clicked(|_| None), None);
    }
}
