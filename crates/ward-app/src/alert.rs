//! The new-ask alert. Run from `Ward.app`, the rail posts a notification through
//! rune-notify. Run as a bare binary, macOS lets it post none (`rune_notify::available` is
//! false), so it plays the system's "Glass" sound instead.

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
