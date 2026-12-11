//! The rail's compositor: three `rune-fx` effects, each tied to a real event, and nothing at
//! rest. Each `El::effect` slot is one layer: its mark says which effect, its `effect_data`
//! carries the times (on the Rune clock) and the point it starts from, and its presented rect
//! is the shape.
//!
//! - Ignition: an armed `Yes, allow` on a destructive command burns its row (fire, a warm glow,
//!   heat haze over the command) and cools in [`COOL_S`] once it is no longer armed.
//! - Quench: Deny on a destructive command sends a shockwave across the panel from the click.
//! - Discharge: a routine answer that goes out sweeps an accent ripple across its row.
//!
//! A frame with no live layer draws the plain UI and asks for no more frames.

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::render::{EffectPhase, EffectSite};
use rune::{Color, El, wgpu};
use rune_fx::*;

pub const FIRE: u32 = 1;
pub const GLOW: u32 = 2;
pub const HAZE: u32 = 3;
pub const SHOCK: u32 = 4;
pub const RIPPLE: u32 = 5;

/// The fire takes this long to catch, and this long to cool out once disarmed (at most 0.55 s).
pub const WARM_S: f64 = 0.22;
pub const COOL_S: f64 = 0.45;
pub const SHOCK_S: f64 = 0.5;
const _: () = assert!(COOL_S <= 0.55);
pub const RIPPLE_S: f64 = 0.42;

/// How tall the flames stand over the row's foot, in points.
pub const FLAME_H: f32 = 64.0;
/// How far in from its clip each effect fades to nothing, in points: left and right, top, bottom.
/// A flame or a ring that reaches a clip edge has already faded out, so nothing ends on a line.
const FIRE_FADE: [f32; 3] = [40.0, 40.0, 18.0];
const GLOW_FADE: [f32; 3] = [10.0, 10.0, 10.0];
/// How far the glow reaches past the burning card on each side, in points.
pub const GLOW_REACH: f32 = 12.0;
const RIPPLE_FADE: [f32; 3] = [28.0, 14.0, 14.0];
/// How far the shockwave and the ripple reach, in points.
pub const SHOCK_REACH: f32 = 220.0;
pub const RIPPLE_REACH: f32 = 340.0;

/// `data` of a fire, glow or haze slot: armed at `armed`, cooling since `cooled` (negative while
/// it still burns), on a `light` theme's card.
pub fn burn(armed: f64, cooled: Option<f64>, light: bool) -> [f32; 4] {
    [armed as f32, cooled.map_or(-1.0, |c| c as f32), if light { 1.0 } else { 0.0 }, 0.0]
}

/// `data` of a shockwave or a ripple: from `at` (window points) at `start`, in `color`.
pub fn shot(at: [f32; 2], start: f64, color: Color) -> [f32; 4] {
    let hex = u32::from_str_radix(&color.hex()[1..7], 16).unwrap_or(0xffffff);
    [at[0], at[1], start as f32, f32::from_bits(hex)]
}

/// A slot of `kind` with `data`. It enters and leaves with no fade, so a backdrop slot never
/// sits in a fade layer, whose backdrop would be empty.
pub fn slot(kind: u32, data: [f32; 4]) -> El {
    rune::effect(kind).effect_data(data).a11y_hidden().transition(rune::Transition::none())
}

/// The fire's heat at `t` for slot data `d`: 0 to 1 over [`WARM_S`] once armed, then from what
/// it reached down to exactly 0 over [`COOL_S`] once cooled.
pub fn heat(d: [f32; 4], t: f32) -> f32 {
    let warm = |at: f32| ((at - d[0]) / WARM_S as f32).clamp(0.0, 1.0);
    let ease = |k: f32| 1.0 - (1.0 - k).powi(3);
    if d[1] < 0.0 {
        return ease(warm(t));
    }
    let k = ((t - d[1]) / COOL_S as f32).clamp(0.0, 1.0);
    ease(warm(d[1])) * (1.0 - k) * (1.0 - k)
}

/// Where a slot of `kind` may paint, in window device pixels `[x0, y0, x1, y1]`, and how far in
/// from each edge (left, top, right, bottom) it fades from nothing to full. `rect` is the slot's
/// rect `[x, y, w, h]` and `clip` the clip its ancestors set (the list's scroll view), both in
/// device pixels; `k` is device pixels per point. The region never passes `clip`, so the fade
/// ends before any hard edge. The fire keeps to its row's width and to [`FLAME_H`] over its
/// foot, the glow and the ripple to their row. `None` for the haze and the shockwave, which keep the
/// clip they have: they bend what is already drawn there.
pub fn soft_clip(kind: u32, rect: [f32; 4], clip: [f32; 4], k: f32) -> Option<([f32; 4], [f32; 4])> {
    let [x, y, w, h] = rect;
    let (region, fade) = match kind {
        // The flames stand in the card and end at its foot, where their white base fades out.
        FIRE => ([x, y + h - FLAME_H * k, x + w, y + h], FIRE_FADE),
        RIPPLE => ([x, y, x + w, y + h], RIPPLE_FADE),
        // The glow rings the whole card evenly, so the card reads as hot, not as cut.
        GLOW => ([x - GLOW_REACH * k, y - GLOW_REACH * k, x + w + GLOW_REACH * k, y + h + GLOW_REACH * k], GLOW_FADE),
        _ => return None,
    };
    let region = [region[0].max(clip[0]), region[1].max(clip[1]), region[2].min(clip[2]), region[3].min(clip[3])];
    let [side, top, bottom] = fade.map(|f| f * k);
    Some((region, [side, top, side, bottom]))
}

/// The layer for one slot at `t`, or `None` when it draws nothing now.
fn layer(kind: u32, d: [f32; 4], shape: Shape, t: f32) -> Option<FxLayer> {
    let fx = match kind {
        FIRE | GLOW | HAZE => {
            let h = heat(d, t);
            if h <= 0.0 {
                return None;
            }
            match kind {
                // On a light card a flame is drawn over white, so it burns deeper and darker to
                // read as fire rather than as a pale wash.
                FIRE if d[2] > 0.0 => Fx::fire(FireParams {
                    style: FireStyle::Top, low: rgb(0x9a1a04), mid: rgb(0xe2470c), hot: rgb(0xff8a1a),
                    height: FLAME_H, intensity: 1.0 * h, embers: 10, scale: 20.0, base_glow: 0.0, ..FireParams::default()
                }),
                FIRE => Fx::fire(FireParams { style: FireStyle::Top, height: FLAME_H, intensity: 0.85 * h, embers: 10, scale: 20.0, base_glow: 0.0, ..FireParams::default() }),
                GLOW => Fx::glow(GlowParams { style: GlowStyle::Soft, color: rgb(0xff5a14), core: rgb(0xff9a4a), radius: 10.0, intensity: 0.16, heat: h, ..Default::default() }),
                _ => Fx::distort(DistortParams::HeatHaze { height: 0.0, scale: 14.0, speed: 1.4, amount: 1.4 * h, whole_shape: true }),
            }
        }
        SHOCK => Fx::distort(DistortParams::Shockwave { at: [d[0], d[1]], reach: SHOCK_REACH, width: 16.0, amount: 10.0, chroma: 0.35, t0: d[2], duration: SHOCK_S as f32 }),
        RIPPLE => {
            let color = rgb(d[3].to_bits());
            Fx::pulse(PulseParams { style: PulseStyle::Ripple { at: [d[0], d[1]] }, color, reach: RIPPLE_REACH, width: 3.0, intensity: 0.8, t0: d[2], duration: RIPPLE_S as f32, ..Default::default() })
        }
        _ => return None,
    };
    let l = fx.on(shape).at(t);
    // A one-shot past its end draws nothing; a fire with heat left is still drawn.
    (!matches!(kind, SHOCK | RIPPLE) || l.is_animating()).then_some(l)
}

struct FxCache {
    device_key: DeviceKey,
    format: wgpu::TextureFormat,
    fx: FxRenderer,
}

/// The compositor the live overlay and the headless preview both attach.
#[derive(Default)]
pub struct Gfx {
    fx: Option<FxCache>,
    /// The last frame drew a live layer, so another frame is due.
    live: bool,
}

impl<S: 'static> Compositor<S> for Gfx {
    fn animating(&self) -> bool {
        self.live
    }

    fn draws_own(&self) -> bool {
        self.live
    }

    fn release_gpu(&mut self) {
        self.fx = None;
    }

    fn render(&mut self, f: &mut Frame<'_, S>) {
        let t = f.rt.clock as f32;
        let mut at: Vec<u32> = Vec::new();
        let mut layers: Vec<FxLayer> = Vec::new();
        let mut placements: Vec<FxSlot> = Vec::new();
        for s in f.rt.effect_slots() {
            let k = s.scale;
            let [x, y, w, h] = s.rect.map(|v| v / k);
            let r = s.instance.radii.iter().fold(0.0f32, |a, v| a.max(v.abs())) / k;
            let Some(l) = layer(s.mark, s.data, Shape::rounded(x, y, w, h, r), t) else { continue };
            at.push(s.index);
            layers.push(l);
            let placed = FxSlot::default().scale(k);
            placements.push(match soft_clip(s.mark, s.rect, s.instance.clip, k) {
                Some((clip, widths)) => placed.clip(clip, rune::render::pack_fade(widths, clip, clip)),
                None => placed.clip(s.instance.clip, s.instance.fade),
            });
        }
        self.live = !layers.is_empty();
        if !self.live {
            f.draw_ui();
            return;
        }
        let (device, queue, size) = (f.device, f.queue, f.size);
        let device_key = f.device_key();
        if self.fx.as_ref().is_none_or(|c| c.device_key != device_key || c.format != f.format) {
            self.fx = None;
            let mut fx = FxRenderer::new(device, f.format, FxOptions { dither: true });
            fx.add_format(device, wgpu::TextureFormat::Rgba16Float);
            self.fx = Some(FxCache { device_key, format: f.format, fx });
        }
        let fx = &mut self.fx.as_mut().expect("made above").fx;
        fx.set_srgb_blend(f.srgb_blend());
        fx.prepare_with_encoder(device, queue, f.encoder, &FxFrame { viewport: [size.0, size.1], scale: 1.0, layers: &layers, backdrop: None, sources: &[] }, &placements);
        let clear = f.rt.clear_color();
        f.ui.set_fade_stops(f.rt.fade_stops());
        f.ui.prepare(device, queue, &mut f.rt.text.atlas, &f.rt.instances, size);
        f.ui.draw_with_backdrop(f.encoder, f.target, clear, &mut |phase, s: &EffectSite<'_>| {
            let Some(k) = at.iter().position(|n| *n == s.index) else { return };
            match phase {
                EffectPhase::Backdrop(enc) => {
                    if let Some(bd) = s.backdrop {
                        fx.blur_backdrop(device, queue, enc, bd, k);
                    }
                }
                EffectPhase::Draw(pass) => fx.draw_layer_in(pass, s.format, s.origin, k),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fire_catches_holds_and_cools_to_nothing_in_time() {
        let burning = burn(1.0, None, false);
        assert_eq!(heat(burning, 1.0), 0.0);
        assert!(heat(burning, 1.0 + WARM_S as f32 / 2.0) > 0.5);
        assert_eq!(heat(burning, 9.0), 1.0, "an armed row burns steadily");
        let cooled = burn(1.0, Some(3.0), false);
        assert_eq!(heat(cooled, 3.0), 1.0);
        assert_eq!(heat(cooled, 3.0 + COOL_S as f32), 0.0);
    }

    #[test]
    fn a_fire_disarmed_while_catching_cools_from_where_it_got() {
        let quick = burn(1.0, Some(1.0 + WARM_S / 2.0), false);
        let h = heat(quick, (1.0 + WARM_S / 2.0) as f32);
        assert!(h > 0.0 && h < 1.0);
    }

    #[test]
    fn layers_draw_only_while_their_event_is_live() {
        let shape = Shape::rounded(0.0, 0.0, 300.0, 100.0, 6.0);
        assert!(layer(FIRE, burn(0.0, None, false), shape, 5.0).is_some());
        assert!(layer(FIRE, burn(0.0, Some(1.0), false), shape, 1.0 + COOL_S as f32).is_none());
        let ripple = shot([10.0, 10.0], 2.0, Color::WHITE);
        assert!(layer(RIPPLE, ripple, shape, 2.1).is_some());
        assert!(layer(RIPPLE, ripple, shape, 2.0 + RIPPLE_S as f32 + 0.01).is_none());
        let shock = shot([10.0, 10.0], 2.0, Color::WHITE);
        assert!(layer(SHOCK, shock, shape, 2.2).is_some());
        assert!(layer(SHOCK, shock, shape, 2.0 + SHOCK_S as f32 + 0.01).is_none());
    }

    #[test]
    fn each_effect_fades_out_inside_its_clip_before_any_edge() {
        // A row 300 x 120 pt at 2x, under a scroll view that starts 20 pt above it.
        let (k, rect) = (2.0, [40.0, 200.0, 600.0, 240.0]);
        let view = [12.0, 160.0, 692.0, 1200.0];
        assert_eq!(soft_clip(HAZE, rect, view, k), None);
        assert_eq!(soft_clip(SHOCK, rect, view, k), None);
        for kind in [FIRE, GLOW, RIPPLE] {
            let (region, widths) = soft_clip(kind, rect, view, k).unwrap();
            assert!(region[0] >= view[0] && region[1] >= view[1] && region[2] <= view[2] && region[3] <= view[3], "{kind}: {region:?} inside {view:?}");
            assert!(widths.iter().all(|w| *w >= 8.0), "{kind}: every edge fades over 4 pt or more: {widths:?}");
        }
        let (fire, widths) = soft_clip(FIRE, [40.0, 280.0, 600.0, 4.0], view, k).unwrap();
        assert_eq!(fire[1], view[1], "a fire taller than the space above its foot stops at the view");
        assert!(widths[1] >= 80.0, "and fades over the top 40 pt, so no flame ends on the view's edge");
        let (fire, widths) = soft_clip(FIRE, rect, view, k).unwrap();
        assert_eq!(fire[3], rect[1] + rect[3], "the flames end at the card's foot, never below its edge");
        assert!(widths[3] >= 32.0, "where their base fades out over 16 pt or more");
        assert_eq!((fire[0], fire[2]), (40.0, 640.0), "the fire keeps to its row's width");
        let (ripple, _) = soft_clip(RIPPLE, rect, view, k).unwrap();
        assert_eq!(ripple, [40.0, 200.0, 640.0, 440.0], "the ripple keeps to its row");
    }

    #[test]
    fn a_ripple_keeps_its_colour_through_the_slot_data() {
        let d = shot([0.0, 0.0], 0.0, rune::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 });
        assert_eq!(d[3].to_bits(), 0xff0000);
    }
}
