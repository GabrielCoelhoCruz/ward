//! The app icon: the rail's padlock glyph (an ask that needs you) in the OpenCode accent, on the
//! dot grid of the empty panel, in the theme's deepest ground. `scripts/make-icon.sh` renders it
//! and makes `assets/icon/AppIcon.icns` from it.
//!
//! ```sh
//! cargo run -p ward-app --example app_icon -- --theme dark --snap assets/icon/AppIcon-1024.png
//! ```

use ward_app::fx;
use rune::{AppSpec, Cx, El, col, el};

const SIZE: f32 = 1024.0;
/// Apple's macOS icon grid: an 824 pt body centred in 1024, corner radius 185.
const BODY: f32 = 824.0;
const RADIUS: f32 = 185.0;
/// The padlock from `ui.rs` (`APPROVAL`), solid at the bottom.
const PADLOCK: [&str; 5] = [".###.", ".#.#.", "#####", "##.##", "#####"];
const PITCH: f32 = 84.0;
const CELL: f32 = 72.0;

struct Icon;

fn glyph(color: rune::Color) -> El {
    let side = 5.0 * PITCH - (PITCH - CELL);
    let mut m = el().size(side, side);
    for (y, line) in PADLOCK.iter().enumerate() {
        for (x, c) in line.bytes().enumerate() {
            if c == b'#' {
                m = m.child(el().absolute(x as f32 * PITCH, y as f32 * PITCH).size(CELL, CELL).radius(6.0).fill(color));
            }
        }
    }
    m
}

fn view(_: &Icon, cx: &mut Cx<Icon>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());
    let inset = (SIZE - BODY) / 2.0;
    el().size(SIZE, SIZE).child(
        col()
            .absolute(inset, inset)
            .size(BODY, BODY)
            .radius(RADIUS)
            .clip_rounded(RADIUS)
            .fill(k.c.bg_deep)
            .border(4.0, k.c.border_muted)
            .items_center()
            .justify_center()
            .child(el().absolute(0.0, 0.0).size(BODY, BODY).fill(k.c.bg_deep).shader(fx::dots(k.c.text_faint, 0.9)))
            .child(glyph(k.c.bg_accent)),
    )
}

fn main() {
    rune::run(AppSpec::new("ward icon", (SIZE, SIZE), || Icon, view));
}
