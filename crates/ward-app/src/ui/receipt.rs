//! The burn receipt: after a Deny on a destructive command, the row offers "Copy receipt" for
//! [`RECEIPT_S`]. A press renders one 1200x630 PNG off screen in the rail's own look, fire
//! included, and puts it on the clipboard. Nothing is written to disk and nothing leaves the Mac:
//! the user pastes it where they choose.
//!
//! The image shows only what the row showed: the command and the reason, home written as `~`,
//! the tool, the project's name (never its path) and the local time.

use std::sync::Arc;

use rune::{Cx, El, Env, LocalTime, Runtime, TextStyle, Tx, col, el, row, text};
use rune_kit::Kit;
use ward_core::{Denied, Millis, Session, Tool};

use super::{APPROVAL, FAMILIES, FONTS, Palette, fill, pixel_glyph, whole_tokens};
use crate::{fx, gfx};

/// How long a row offers its receipt after the deny went through.
pub const RECEIPT_S: f64 = 10.0;
/// The image's size in pixels: an X or Reddit post shows it with no crop.
pub const RECEIPT_SIZE: (f32, f32) = (1200.0, 630.0);
pub const REPO: &str = "github.com/GabrielCoelhoCruz/ward";

/// One denied destructive command, as the image shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub command: String,
    pub reason: Option<String>,
    pub tool: Tool,
    /// The project's name: the session folder's last part, or `~` for home itself.
    pub project: String,
    /// When the deny went through.
    pub at: Millis,
}

impl Receipt {
    /// The receipt of `denied` on `s`, with `home` written as `~` and no folder path.
    pub fn of(s: &Session, denied: &Denied, at: Millis, home: &str) -> Self {
        let dir = tilde(&s.dir, home);
        let project = if dir.trim_end_matches('/') == "~" { "~".to_owned() } else { ward_core::place_name(&dir) };
        Receipt { command: tilde(&denied.command, home), reason: denied.reason.as_deref().map(|r| tilde(r, home)), tool: s.key.tool, project, at }
    }

    /// `Claude Code · ward · Dec 7, 2026 · 14:32`, in local time.
    pub fn byline(&self) -> String {
        format!("{} · {} · {}", self.tool.label(), self.project, when(LocalTime::at(self.at as i64)))
    }
}

/// `text` with each `home` path (`/Users/me`, `/Users/me/…`) written as `~`. A longer name that
/// starts the same (`/Users/meg`) stays.
pub fn tilde(text: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(home) {
        let after = &rest[i + home.len()..];
        out.push_str(&rest[..i]);
        if after.chars().next().is_none_or(|c| c == '/' || c.is_whitespace() || "'\"`;)&|".contains(c)) {
            out.push('~');
        } else {
            out.push_str(home);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `Dec 7, 2026 · 14:32`.
fn when(t: LocalTime) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.get(t.month.saturating_sub(1) as usize).unwrap_or(&"");
    format!("{month} {}, {} · {:02}:{:02}", t.day, t.year, t.hour, t.minute)
}

/// What a row's receipt button is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiptStep {
    Offered,
    Copying,
    Copied,
    Failed(String),
}

/// A row's receipt, offered until `until` on the Rune clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub receipt: Receipt,
    pub until: f64,
    pub step: ReceiptStep,
}

/// Renders session `.0`'s receipt in the dark (`.2`) or light theme and hands it to the
/// clipboard, off the UI thread. Tests swap in a recorder.
pub type ReceiptMaker = Arc<dyn Fn(&str, &Receipt, bool) + Send + Sync>;

/// Puts `png` on the clipboard as an image, in `tx`'s write.
pub fn to_clipboard(tx: &mut Tx, png: Vec<u8>) -> Result<(), String> {
    let image = rune::ClipboardImage::from_png(png).ok_or("the receipt is not a PNG the clipboard takes")?;
    tx.copy_rich(rune::ClipboardContent::default().with_image(image));
    Ok(())
}

const HEAD: TextStyle = TextStyle::new(40.0, 600.0).lh(48.0).tracking(-0.04);
const BYLINE: TextStyle = TextStyle::new(22.0, 440.0).lh(30.0);
const COMMAND: TextStyle = TextStyle::new(36.0, 500.0).mono().lh(48.0).features("'calt' 0");
const DENIED: TextStyle = TextStyle::new(28.0, 600.0).lh(44.0);
const REASON: TextStyle = TextStyle::new(34.0, 500.0).lh(44.0).tracking(-0.02);
const BRAND: TextStyle = TextStyle::new(26.0, 600.0).lh(32.0).tracking(-0.02);
const LINK: TextStyle = TextStyle::new(22.0, 500.0).mono().lh(30.0);
const BADGE: TextStyle = TextStyle::new(18.0, 700.0).mono().lh(24.0).tracking(0.08);

/// The page's side padding, and the command card's.
const PAD: f32 = 64.0;
const CARD_PAD: f32 = 30.0;
/// The width the command's text gets.
const COMMAND_W: f32 = RECEIPT_SIZE.0 - 2.0 * PAD - 2.0 * CARD_PAD;

/// The receipt, burning: the rail's ground, its danger edge and fire on the command's card.
pub fn view(r: &Receipt, cx: &mut Cx<Receipt>) -> El {
    let k: &Kit = rune_theme_opencode::kit(cx.system_dark());
    let p = Palette::new(k);
    let burn = gfx::burn(0.0, None, !k.dark);

    let mut head = row().w_full().gap(18.0).center_y().child(pixel_glyph(&APPROVAL, 7.0, p.danger)).child(
        text("An agent tried to run this").font(HEAD).color(p.ink).grow(1.0).min_w(0.0),
    );
    if r.tool == Tool::Demo {
        head = head.child(row().px(10.0).py(3.0).radius(6.0).fill(p.raised).border(1.0, p.edge).child(text("DEMO").key("receipt-demo").font(BADGE).color(p.accent_ink)));
    }

    let shown = format!("$ {}", r.command);
    let fits = |t: &str| rune::text::measure(t, &[], COMMAND, None).0 <= COMMAND_W;
    let command = text(shown.clone()).key("receipt-command").font(COMMAND).color(p.ink).wrap_anywhere().no_wrap_ranges(whole_tokens(&shown, fits)).max_lines(4).w_full();
    let mut card = col().key("receipt-card").w_full().mt(40.0).px(CARD_PAD).pt(30.0).pb(70.0).radius(14.0).fill(p.raised).border(2.0, p.danger.alpha(0.7));
    if !k.dark {
        let ember = rune::Color { r: 0.35, g: 0.10, b: 0.03, a: 1.0 };
        card = card.child(el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(gfx::FLAME_H).radius(14.0).a11y_hidden().shader(fx::hearth(ember, 0.45, burn)));
    }
    card = card
        .child(fill(gfx::slot(gfx::GLOW, burn)).radius(14.0).effect_bleed(gfx::GLOW_REACH + 8.0))
        .child(gfx::slot(gfx::FIRE, burn).pin(Some(0.0), None, Some(0.0), Some(0.0)).h(2.0).effect_bleed(gfx::FLAME_H + 24.0))
        .child(col().w_full().child(command).child(fill(gfx::slot(gfx::HAZE, burn)).effect_backdrop(true).effect_bleed(4.0)));

    let mut denied = row().w_full().mt(40.0).gap(18.0).child(text("Denied").font(DENIED).color(p.danger));
    denied = match &r.reason {
        Some(reason) => denied.child(text(format!("“{reason}”")).key("receipt-reason").font(REASON).color(p.ink).max_lines(3).grow(1.0).min_w(0.0)),
        None => denied.child(text("in one click, before it ran").font(REASON).color(p.muted).grow(1.0).min_w(0.0)),
    };

    let foot = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(text("caught by ward").font(BRAND).color(p.accent_ink))
        .child(el().grow(1.0))
        .child(text(REPO).font(LINK).color(p.muted));

    col()
        .key("receipt")
        .w_full()
        .h_full()
        .px(PAD)
        .pt(54.0)
        .pb(48.0)
        .fill(p.strip)
        .child(head)
        .child(text(r.byline()).key("receipt-byline").font(BYLINE).color(p.muted).mt(10.0))
        .child(card)
        .child(denied)
        .child(el().grow(1.0))
        .child(foot)
}

/// The receipt as a PNG, rendered off screen on its own GPU device through the rail's
/// compositor, so the fire is the live rail's. Call it off the UI thread.
pub fn render_png(receipt: &Receipt, dark: bool) -> Result<Vec<u8>, String> {
    use rune::compose::{Compositor, Frame};
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let (w, h) = (RECEIPT_SIZE.0 as u32, RECEIPT_SIZE.1 as u32);
    let gpu = Gpu::try_new(Gpu::instance(), None)?;
    let mut rt = Runtime::new(receipt.clone(), view, RECEIPT_SIZE, Env::new(dark, 1.0));
    for font in FONTS {
        rt.add_font(*font);
    }
    rt.set_font_families(FAMILIES.0, FAMILIES.1);
    // Past the fire's catch (`gfx::WARM_S`), so it burns at full heat.
    rt.frame(0.0);
    rt.frame(1.0);
    let mut ui = Renderer::try_new(&gpu.device, OFFSCREEN_FORMAT)?;
    let target = Offscreen::new(&gpu.device, w, h);
    // Rune's own pass uploads the frame's images, glyphs and element shaders (the light theme's
    // hearth); the compositor then draws the frame again with the fire, as the live rail does.
    ui.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let mut compositor = gfx::Gfx::default();
    let mut frame = Frame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &target.view,
        format: target.format(),
        size: (w, h),
        dt: 0.0,
        update_ms: 0.0,
        rt: &mut rt,
        ui: &mut ui,
    };
    Compositor::render(&mut compositor, &mut frame);
    target.copy(&mut encoder);
    ui.submit(&gpu.queue, encoder);
    let rgba = target.read(&gpu.device);
    rune::FramePixels { width: w, height: h, scale: 1.0, rgba: Arc::from(rgba) }.to_png().ok_or_else(|| "could not encode the receipt".to_owned())
}
