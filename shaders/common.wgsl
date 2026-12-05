// Shared display "material", prepended to the panel shaders. Panels say how
// much signal lands on a pixel; the theme decides what that physically looks
// like: emitted light (phosphor, gas discharge) or absorbed light (ink).

struct Theme {
    bg: vec4<f32>,
    panel: vec4<f32>,
    grid: vec4<f32>,
    trace: vec4<f32>,
    hot: vec4<f32>,   // w: tone-mapped level where the hot color takes over
    after: vec4<f32>, // slow phosphor layer color; w: weight (0 = none)
    left: vec4<f32>,  // w: the channels wear left / right (channel_hue)
    right: vec4<f32>,
    peak: vec4<f32>,
    neg: vec4<f32>,
    mode: vec4<f32>,  // x: ink (1) or emissive (0); y: stereo hue; z: 1-bit; w: monochrome art
    band_lo: vec4<f32>, // band overview lane colors
    band_mid: vec4<f32>,
    band_hi: vec4<f32>,
};
@group(1) @binding(0) var<uniform> theme: Theme;

fn is_ink() -> bool {
    return theme.mode.x > 0.5;
}

fn stereo_hue() -> bool {
    return theme.mode.y > 0.5;
}

// The channels themselves (the scope's two lanes, the L / R meter bars) in
// the left / right colours: every channel-coded theme, and the ones where
// only the channels are (Theme::channel_hue).
fn channel_hue() -> bool {
    return stereo_hue() || theme.left.w > 0.5;
}

// A crisp stroke with anti-aliased coverage `c`. Emissive: the stroke's light
// replaces what's under it. Ink: the stroke filters what's under it, so
// crossings darken.
fn stroke(col: vec3<f32>, c: f32, color: vec3<f32>) -> vec3<f32> {
    if (is_ink()) {
        return col * mix(vec3<f32>(1.0), color, c);
    }
    return mix(col, color, c);
}

// Diffuse light (fills, grid). Emissive: adds light. Ink: a wash
// whose density grows with `amount`.
fn wash(col: vec3<f32>, amount: f32, color: vec3<f32>) -> vec3<f32> {
    if (is_ink()) {
        return col * mix(vec3<f32>(1.0), color, clamp(amount * 2.0, 0.0, 1.0));
    }
    return col + color * amount;
}

// Beam energy from a persistence buffer. Emissive: tone-mapped glow that
// turns toward the theme's hot color when intense, plus the slow afterglow
// layer if the phosphor has one. Ink: Beer-Lambert absorption, density
// proportional to how long the pen dwelt there.
fn beam(col: vec3<f32>, fast: f32, slow: f32, exposure: f32, tint: vec3<f32>) -> vec3<f32> {
    if (is_ink()) {
        return col * pow(tint, vec3<f32>(max(fast, 0.0) * exposure * 0.35));
    }
    let v = 1.0 - exp(-max(fast, 0.0) * exposure);
    var c = col + mix(tint * v, theme.hot.rgb * v, smoothstep(theme.hot.w, 1.0, v));
    if (theme.after.w > 0.0) {
        let a = 1.0 - exp(-max(slow, 0.0) * exposure * theme.after.w);
        c += theme.after.rgb * a;
    }
    return c;
}

// Color for a stereo position: -1 = hard left, 0 = center, +1 = hard right.
fn pan_color(pan: f32) -> vec3<f32> {
    let p = clamp(pan, -1.0, 1.0);
    return select(mix(theme.trace.rgb, theme.right.rgb, p), mix(theme.trace.rgb, theme.left.rgb, -p), p < 0.0);
}

// A signal level already mapped to 0-1. Emissive: glows toward the theme's
// hot color as it rises. Ink: Beer-Lambert density proportional to level.
fn level(col: vec3<f32>, v: f32, tint: vec3<f32>) -> vec3<f32> {
    if (is_ink()) {
        return col * pow(tint, vec3<f32>(v * 1.6));
    }
    return col + mix(tint * v, theme.hot.rgb * v, smoothstep(theme.hot.w, 1.0, v));
}

// Canvas output: color, and how much of it the 1-bit theme leaves smooth,
// undithered (text, and the dot displays: see present.wgsl). Shaders that
// draw those set `smooth_cov` and return out(color).
var<private> smooth_cov: f32 = 0.0;
struct Out {
    @location(0) color: vec4<f32>,
    @location(1) smooth_cov: f32,
};
fn out(c: vec4<f32>) -> Out {
    return Out(c, smooth_cov);
}
