//! The launch clip's end card, rendered headless with the measured numbers (proof/numbers.md).
//!
//! ```sh
//! cargo run -p ward-app --example end_card -- --theme dark --scale 2 --snap proof/end-card.png
//! ```
//!
//! It goes in the reply to the clip (proof/POST.md). Launch time is left out: the first, cold
//! launch took 772 ms, and a card next to OpenCode's 78 ms cold start would invite the comparison.

use ward_app::fx;
use rune::{AppSpec, Color, Cx, El, TextStyle, col, el, row, text};

const FONTS: &[&[u8]] = &[
    rune_theme_opencode::FONTS[0],
    include_bytes!("../../../assets/fonts/openmono/OpenMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/openmono/OpenMono-Medium.ttf"),
];

const SIZE: (f32, f32) = (1280.0, 720.0);
/// Three equal columns across the 72 pt margins, 48 pt apart.
const COLUMN: f32 = (SIZE.0 - 2.0 * 72.0 - 2.0 * 48.0) / 3.0;
const BIG: TextStyle = TextStyle::new(96.0, 500.0).mono().lh(100.0).tracking(-2.0).features("'tnum' 1");
const UNIT: TextStyle = TextStyle::new(28.0, 400.0).mono().lh(32.0);
const LABEL: TextStyle = TextStyle::new(18.0, 530.0).lh(24.0).tracking(-0.1);
const NOTE: TextStyle = TextStyle::new(14.0, 440.0).lh(20.0);
const FOOT: TextStyle = TextStyle::new(12.0, 400.0).mono().lh(18.0);

struct Card;

/// One number: the label above, the figure with its unit, and what it measures under it.
fn stat(figure: &str, unit: &str, label: &str, note: &str, ink: Color, k: &rune_kit::Kit) -> El {
    col()
        .w(COLUMN)
        .gap(10.0)
        .child(text(label.to_owned()).font(LABEL).color(k.c.text_base))
        .child(
            row()
                .gap(6.0)
                .items_end()
                .child(text(figure.to_owned()).font(BIG).color(ink))
                // The unit sits on the figure's baseline: lift it by the figure's descent.
                .child(text(unit.to_owned()).font(UNIT).color(k.c.text_muted).mb(18.0)),
        )
        .child(text(note.to_owned()).font(NOTE).color(k.c.text_muted).max_lines(3).w_full())
}

fn view(_: &Card, cx: &mut Cx<Card>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());
    col()
        .w_full()
        .h_full()
        .fill(k.c.bg_deep)
        // The dot grid sits on its own layer behind the content, so it never lands on the text.
        .child(el().absolute(0.0, 0.0).size(SIZE.0, SIZE.1).fill(k.c.bg_deep).shader(fx::dots(k.c.text_faint, 0.6)))
        .px(72.0)
        .py(64.0)
        .child(
            col()
                .gap(8.0)
                .child(text("ward").font(TextStyle::new(40.0, 600.0).lh(46.0).tracking(-0.8)).color(k.c.text_base))
                .child(
                    text("Which OpenCode session needs you, on the edge of your Mac. Built with Rune.")
                        .font(TextStyle::new(20.0, 440.0).lh(28.0))
                        .color(k.c.text_muted),
                ),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .w_full()
                .gap(48.0)
                .child(stat("0", "frames", "Drawn while closed", "Headless trace: 10 s closed, sessions waiting, no feed updates. Rune draws only on change", k.c.text_base, k))
                .child(stat("137", "MB", "Memory after 10 min", "Physical footprint of the live rail: 23 MB before the panel first opens, 106 MB after", k.c.text_base, k))
                .child(
                    col()
                        .w(COLUMN)
                        .gap(10.0)
                        .child(text("How it works").font(LABEL).color(k.c.text_base))
                        .child(
                            text("Reads OpenCode's /api/event stream. Allow once posts to the same permission API the TUI uses.")
                                .font(TextStyle::new(20.0, 440.0).lh(28.0))
                                .color(k.c.text_muted)
                                .max_lines(4)
                                .w_full(),
                        ),
                ),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .w_full()
                .pt(16.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_muted)
                .child(
                    text("Measured on one Mac, 2026-12-04 and 05. Idle frames: Rune headless trace on a 60 Hz clock. Commands in proof/numbers.md.")
                        .font(FOOT)
                        .color(k.c.text_faint),
                ),
        )
}

fn card() -> Card {
    Card
}

fn main() {
    rune::run(AppSpec {
        fonts: FONTS,
        families: (rune_theme_opencode::FAMILIES.0, "OpenMono"),
        ..AppSpec::new("ward end card", SIZE, card, view)
    });
}
