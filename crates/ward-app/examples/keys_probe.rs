//! Probe: does hiding a `KeyPolicy::OnDemand` overlay give the keyboard back to the app that
//! had it? Shows a small overlay at 1 s and takes the keys, hides it at 4 s, exits at 8 s.
//! Type into another app meanwhile and see where the letters land. Not part of the rail.
//!
//! ```sh
//! cargo run -p ward-app --example keys_probe
//! ```

use std::time::Duration;

use rune::{Align, App, AppSpec, Cx, El, KeyPolicy, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, el, text};

struct Main;
struct Probe;

fn nothing(_: &Main, _: &mut Cx<Main>) -> El {
    el()
}

fn view(_: &Probe, _: &mut Cx<Probe>) -> El {
    el().w_full().h_full().fill(rune_theme_opencode::kit(true).c.bg_deep).child(text("keys probe"))
}

fn main() {
    let mut app = App::new(AppSpec::new("keys-probe", (1.0, 1.0), || Main, nothing)).windowless().accessory().keep_running();
    let options = OverlayOptions {
        placement: Some(OverlayPlacement::Edge { edge: ScreenEdge::Top, margin: 40.0, align: Align::Center, inset: 0.0 }),
        keys: KeyPolicy::OnDemand,
        ..Default::default()
    };
    let probe = app.overlay(OverlaySpec::new("keys-probe", (240.0, 60.0), view).options(options), Probe);
    probe.hide();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        probe.show();
        std::thread::sleep(Duration::from_millis(300));
        probe.request_keys();
        eprintln!("probe: shown, keys requested");
        std::thread::sleep(Duration::from_secs(3));
        probe.hide();
        eprintln!("probe: hidden");
        std::thread::sleep(Duration::from_secs(4));
        std::process::exit(0);
    });
    app.run();
}
