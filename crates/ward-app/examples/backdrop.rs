//! A plain dark dot-grid window to put behind the windows of a screen recording, so no personal
//! window shows through. Not part of the rail.
//!
//! ```sh
//! cargo run --release -p ward-app --example backdrop
//! ```

use rune::{AppSpec, Cx, El, col};

use ward_app::fx;

struct Backdrop;

fn view(_: &Backdrop, cx: &mut Cx<Backdrop>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());
    col().w_full().h_full().fill(k.c.bg_deep).shader(fx::dots(k.c.text_faint, 0.35))
}

fn main() {
    rune::run(AppSpec::new("backdrop", (1920.0, 1080.0), || Backdrop, view));
}
