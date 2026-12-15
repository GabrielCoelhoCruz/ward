//! The README hero: ward on a whole desktop, with asks from Claude Code, Codex, OpenCode and T3
//! Code. The panel is a transparent, borderless window placed as the live overlay is (the HUD
//! under the menu bar's right end, the rail on the right edge), so `--desktop` composites it over
//! a backdrop. Headless only; it never opens a window on the screen.
//!
//! ```sh
//! scripts/media/backdrop.py dark 2880 1800 /tmp/backdrop-dark.png
//! cargo run -p ward-app --example hero -- --scene hud --desktop /tmp/backdrop-dark.png --theme dark --snap hero.png
//! ```
//!
//! Scenes: `hud` (the HUD panel open), `open` (the edge rail's panel) and `closed` (the strip).

use rune::{App, AppSpec, MacWindowOptions, WindowOptions, WindowSpec};
use ward_app::{demo, gfx, ui};

/// How far below the screen's top the live HUD hangs (`HUD_INSET` in `main.rs`).
const HUD_INSET: f64 = 38.0;

fn main() {
    if !rune::is_headless() || !std::env::args().any(|a| a == "--desktop") {
        eprintln!("hero: renders headless only; pass --desktop BACKDROP.png and --snap OUT.png");
        std::process::exit(2);
    }
    let hud = std::env::args().skip_while(|a| a != "--scene").nth(1).as_deref() == Some("hud");
    rune::run_windows(move |displays| {
        let d = displays.iter().find(|d| d.primary).or_else(|| displays.first()).expect("a display");
        let (w, h) = (d.size.0 as f64 / d.scale, d.size.1 as f64 / d.scale);
        let top = if hud { HUD_INSET } else { 0.0 };
        let size = (ui::SIZE.0, (h - top) as f32);
        let spec = AppSpec::<ui::Rail> {
            scenes: &[("hud", |r| *r = demo::hud_rail(true)), ("open", |r| *r = demo::hero_rail(true)), ("closed", |r| *r = demo::hero_rail(false))],
            fonts: ui::FONTS,
            families: ui::FAMILIES,
            poll: Some(demo::preview_poll),
            ..AppSpec::new("ward hero", size, || demo::hero_rail(true), ui::view)
        };
        let x = d.position.0 + ((w - f64::from(size.0)) * d.scale) as i32;
        let at = WindowOptions { borderless: true, transparent: true, resizable: false, position: Some((x, d.position.1 + (top * d.scale) as i32)), ..Default::default() };
        let rail = App::new(spec).compositor(gfx::Gfx::default());
        vec![WindowSpec::from_app("rail", rail).configured_options(at.macos(MacWindowOptions::default().shadow(false))).into()] as Vec<rune::AnyWindowSpec>
    });
}
