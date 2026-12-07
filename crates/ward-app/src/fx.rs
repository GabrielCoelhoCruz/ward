//! The rail's three shaders. `dots`: a faint dot grid for the empty state, with `clock(false)`, so
//! it changes only when the view rebuilds and costs nothing while the rail is idle. `dissolve`:
//! an answered ask's glyph breaking into dots that settle on that grid, on the Rune clock for
//! [`crate::ui::DISSOLVE_S`] and then removed. `hearth`: the dark ember bed under a burning card
//! on a light theme, only while it burns. Other motion belongs to Rune's transitions.

use std::sync::LazyLock;

use rune::{Color, ElementShader, ShaderSpec};

/// A faint dot grid. Dots sit on a window-wide grid on a 6 pt pitch and fade out near the
/// element's edges.
///
/// Params: 0 dot colour (rgb) and strength (a).
static DOTS: LazyLock<ShaderSpec> = LazyLock::new(|| {
    ShaderSpec::new(
        r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let base = rune_sample(in.uv);
    let tint = u_rune.params[0].rgb;
    let strength = u_rune.params[0].a;
    let w = in.pos.xy / max(u_rune.scale, 1.0);
    let cell = 6.0;
    let gp = (fract(w / cell) - vec2<f32>(0.5)) * cell;
    let on = clamp((0.6 - length(gp)) * u_rune.scale + 0.5, 0.0, 1.0);
    let p = in.uv * u_rune.size;
    let edge = min(min(p.x, u_rune.size.x - p.x), min(p.y, u_rune.size.y - p.y));
    let fade = smoothstep(0.0, 8.0, edge);
    return vec4<f32>(mix(base.rgb, tint * base.a, on * strength * fade), base.a);
}
"#,
    )
});

pub fn dots(tint: Color, strength: f32) -> ElementShader {
    ElementShader::new(&*DOTS)
        .uniform_vec4([tint.r, tint.g, tint.b, strength])
        .clock(false)
}

/// The hearth under a burning card on a light theme: a dark ember bed that rises from the card's
/// foot and fades out upward, so the flames (drawn over it) read as fire, not as a pale wash. It
/// follows the fire's heat: up over `gfx::WARM_S` once armed, down over `gfx::COOL_S` once cooled.
///
/// Params: 0 ember colour (rgb) and strength (a); 1 armed at (x), cooled at (y, negative while it
/// burns), warm (z) and cool (w) seconds.
static HEARTH: LazyLock<ShaderSpec> = LazyLock::new(|| {
    ShaderSpec::new(
        r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let p = u_rune.params[1];
    let t = u_rune.time;
    var heat = 1.0 - pow(1.0 - clamp((t - p.x) / p.z, 0.0, 1.0), 3.0);
    if p.y >= 0.0 {
        let warm = 1.0 - pow(1.0 - clamp((p.y - p.x) / p.z, 0.0, 1.0), 3.0);
        let k = clamp((t - p.y) / p.w, 0.0, 1.0);
        heat = warm * (1.0 - k) * (1.0 - k);
    }
    let a = u_rune.params[0].a * heat * smoothstep(0.0, 1.0, in.uv.y) * smoothstep(0.0, 1.0, in.uv.y);
    let ink = rune_linear_to_srgb(u_rune.params[0].rgb);
    return vec4<f32>(ink * a, a);
}
"#,
    )
});

pub fn hearth(color: Color, strength: f32, burn: [f32; 4]) -> ElementShader {
    ElementShader::new(&*HEARTH)
        .uniform_vec4([color.r, color.g, color.b, strength])
        .uniform_vec4([burn[0], burn[1], crate::gfx::WARM_S as f32, crate::gfx::COOL_S as f32])
        .with_clock()
}

/// Breaks a 5×5 glyph into its cells. Each cell drifts down to the nearest point of a 6 pt dot
/// grid (the `dots` pitch and dot size) anchored on the glyph's centre, shrinks from a square to
/// a grid dot (0.6 pt radius), turns the grid's colour and fades, ease-out. Bottom rows go first,
/// with a little jitter, so the glyph crumbles rather than drops. A patch of the grid around the
/// glyph shows and goes with it, so the dots land on something. The first frame draws the glyph
/// as it was; from 0.56 s on, nothing.
///
/// Params: 0 glyph colour; 1 grid colour; 2 the glyph's top-left in the element (xy), cell pitch
/// (z) and cell size (w); 3 rows 0–3 as bit masks (bit x set for a lit cell in column x); 4 row
/// 4 (x) and the start time (y).
static DISSOLVE: LazyLock<ShaderSpec> = LazyLock::new(|| {
    ShaderSpec::new(
        r#"
fn rail_row(y: i32) -> u32 {
    if y < 4 { return u32(u_rune.params[3][y]); }
    return u32(u_rune.params[4].x);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    // Rune blends in sRGB (the default, and the rail's overlay), so a layer holds encoded values.
    let ink = vec4<f32>(rune_linear_to_srgb(u_rune.params[0].rgb), u_rune.params[0].a);
    let grid = vec4<f32>(rune_linear_to_srgb(u_rune.params[1].rgb), u_rune.params[1].a);
    let corner = u_rune.params[2].xy;
    let pitch = u_rune.params[2].z;
    let cell = u_rune.params[2].w;
    let t = u_rune.time - u_rune.params[4].y;
    let s = max(u_rune.scale, 1.0);
    let p = in.uv * u_rune.size;
    let pitch_grid = 6.0;
    // The grid runs through the glyph's centre.
    let center = corner + vec2<f32>(2.0 * pitch + cell * 0.5);

    // The grid patch: the empty state's dots around the glyph, up and down over the effect.
    let gp = (fract((p - center) / pitch_grid + vec2<f32>(0.5)) - vec2<f32>(0.5)) * pitch_grid;
    let dot_on = clamp((0.6 - length(gp)) * s + 0.5, 0.0, 1.0);
    let envelope = sin(clamp(t / 0.56, 0.0, 1.0) * 3.14159265) * 0.5;
    let falloff = 1.0 - smoothstep(5.0, 13.0, length(p - center - vec2<f32>(0.0, 3.0)));
    var acc = grid * (dot_on * envelope * falloff);

    for (var y = 0; y < 5; y = y + 1) {
        let bits = rail_row(y);
        for (var x = 0; x < 5; x = x + 1) {
            if ((bits >> u32(x)) & 1u) == 0u { continue; }
            let start = corner + vec2<f32>(f32(x), f32(y)) * pitch + vec2<f32>(cell * 0.5);
            // The nearest grid column, and the first grid row at least 2 pt lower.
            let rel = start - center;
            let goal = center + vec2<f32>(floor(rel.x / pitch_grid + 0.5), ceil((rel.y + 2.0) / pitch_grid)) * pitch_grid;
            let jitter = fract(sin(f32(x) * 12.9898 + f32(y) * 78.233) * 43758.5453);
            let delay = f32(4 - y) * 0.02 + jitter * 0.08;
            let k = clamp((t - delay) / 0.4, 0.0, 1.0);
            let e = 1.0 - (1.0 - k) * (1.0 - k) * (1.0 - k);
            let pos = mix(start, goal, e);
            let rad = mix(cell * 0.5, 0.6, e);
            let d = p - pos;
            let square = max(abs(d.x), abs(d.y));
            let dist = mix(square, length(d), smoothstep(0.0, 0.35, k));
            let cover = clamp((rad - dist) * s + 0.5, 0.0, 1.0);
            let a = cover * (1.0 - smoothstep(0.45, 1.0, k));
            let c = mix(ink, grid, smoothstep(0.15, 0.7, k)) * a;
            acc = c + acc * (1.0 - c.a);
        }
    }
    return acc;
}
"#,
    )
});

/// What [`dissolve`] draws.
pub struct DissolveSpec {
    pub glyph: &'static [&'static str; 5],
    /// The glyph's top-left inside the element, in points.
    pub at: [f32; 2],
    pub pitch: f32,
    pub cell: f32,
    pub color: Color,
    /// The dot grid's colour, which the dots turn into.
    pub grid: Color,
    /// When the answer went through, on the Rune clock.
    pub start: f64,
}

pub fn dissolve(spec: DissolveSpec) -> ElementShader {
    let rows: Vec<f32> = spec
        .glyph
        .iter()
        .map(|line| line.bytes().enumerate().filter(|(_, c)| *c == b'#').map(|(x, _)| 1u32 << x).sum::<u32>() as f32)
        .collect();
    ElementShader::new(&*DISSOLVE)
        .uniform_color(spec.color)
        .uniform_color(spec.grid)
        .uniform_vec4([spec.at[0], spec.at[1], spec.pitch, spec.cell])
        .uniform_vec4([rows[0], rows[1], rows[2], rows[3]])
        .uniform_vec4([rows[4], spec.start as f32, 0.0, 0.0])
        .with_clock()
}
