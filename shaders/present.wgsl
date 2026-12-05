// Final output: filter the fixed-resolution canvas down to the window,
// encode to sRGB, and add sub-LSB triangular dither to prevent banding in
// dark gradients (which video compression would otherwise amplify).

struct PresentU {
    view: vec4<f32>, // letterboxed viewport in window px
    p: vec4<f32>,    // x: frame number, y: manual sRGB encode, z/w: canvas size
    b: vec4<f32>,    // x: 1-bit (on/off pixels, ordered dither), y: its block size (px),
                     // z: the case's edge, each line's width (px; 0: none)
    edge_out: vec4<f32>, // the case's outer line (linear)
    edge_in: vec4<f32>,  // its hairline inside
};
@group(0) @binding(0) var<uniform> u: PresentU;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
// What the 1-bit theme leaves smooth: text and the dot displays (the
// panels that draw them mark it).
@group(0) @binding(3) var smooth_mask: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

fn linear(v: f32) -> f32 {
    return select(pow((v + 0.055) / 1.055, 2.4), v / 12.92, v <= 0.04045);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Four bilinear taps spread over a pixel's footprint on the canvas (offset
// `o` in uv): a proper low-pass when downscaling (e.g. a 4K canvas into a
// 1080p window).
fn canvas(uv: vec2<f32>, o: vec2<f32>) -> vec3<f32> {
    let c = textureSampleLevel(tex, smp, uv + vec2<f32>(-o.x, -o.y), 0.0).rgb
        + textureSampleLevel(tex, smp, uv + vec2<f32>(o.x, -o.y), 0.0).rgb
        + textureSampleLevel(tex, smp, uv + vec2<f32>(-o.x, o.y), 0.0).rgb
        + textureSampleLevel(tex, smp, uv + vec2<f32>(o.x, o.y), 0.0).rgb;
    return clamp(c * 0.25, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn smooth_at(uv: vec2<f32>, o: vec2<f32>) -> f32 {
    return 0.25 * (textureSampleLevel(smooth_mask, smp, uv + vec2<f32>(-o.x, -o.y), 0.0).r
        + textureSampleLevel(smooth_mask, smp, uv + vec2<f32>(o.x, -o.y), 0.0).r
        + textureSampleLevel(smooth_mask, smp, uv + vec2<f32>(-o.x, o.y), 0.0).r
        + textureSampleLevel(smooth_mask, smp, uv + vec2<f32>(o.x, o.y), 0.0).r);
}

fn hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1030));
    let r = q + dot(q, q.yx + 33.33);
    return fract((r.x + r.y) * r.x);
}

// 8x8 Bayer ordered-dither threshold (0-1) for cell `c`: spreads any level's
// lit share evenly, the same every frame.
fn bayer(c: vec2<u32>) -> f32 {
    var v = 0u;
    var x = c.x;
    var y = c.y;
    for (var k = 0u; k < 3u; k++) {
        v = (v << 2u) | ((((x ^ y) & 1u) << 1u) | (y & 1u));
        x = x >> 1u;
        y = y >> 1u;
    }
    // (The finest level ends up most significant, as in the recursive
    // definition: neighbours differ most.)
    return (f32(v) + 0.5) / 64.0;
}

// Which line of the case's edge this pixel is on: 0 none, 1 outer, 2 the
// hairline inside (Theme::case_edge). Measured from the canvas's own edges,
// so it frames the canvas wherever it sits.
fn edge_line(fp: vec2<f32>) -> u32 {
    let w = u.b.z;
    if (w <= 0.0) {
        return 0u;
    }
    let q = fp - u.view.xy;
    let d = min(min(q.x, q.y), min(u.view.z - q.x, u.view.w - q.y));
    return select(select(0u, 2u, d < 2.0 * w), 1u, d < w);
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let line = edge_line(fp.xy);
    if (line > 0u) {
        var e = select(u.edge_in.rgb, u.edge_out.rgb, line == 1u);
        if (u.b.x > 0.5) {
            // 1-bit: the outer line off; the hairline's grey as half its
            // pixels on, alternating, as a 1-bit screen drew a grey rule.
            let p = vec2<u32>(fp.xy);
            e = vec3<f32>(select(0.0, f32((p.x + p.y) & 1u), line == 2u));
        }
        return vec4<f32>(select(e, srgb(e), u.p.y > 0.5), 1.0);
    }
    let uv = (fp.xy - u.view.xy) / u.view.zw;
    let o = 0.25 / u.view.zw; // a quarter of a screen pixel, in uv
    var c = canvas(uv, o);
    if (u.b.x > 0.5) {
        // 1-bit: a block of screen pixels shares one sample, at its center,
        // and is on or off: the share of blocks lit follows the level as the
        // eye sees it (luminance on the display's sRGB scale, as classic
        // dithering worked on gamma-encoded grey), so faint lines keep their
        // weight against each other as on any theme.
        let blk = max(u.b.y, 1.0);
        let cell = floor((fp.xy - u.view.xy) / blk);
        let at = (cell + 0.5) * blk / u.view.zw;
        let y = srgb(vec3<f32>(luma(canvas(at, o * blk)))).x;
        let bit = select(0.0, 1.0, y > bayer(vec2<u32>(vec2<i32>(cell)) & vec2<u32>(7u)));
        // The cheat: text in its grey, smooth, at the screen's own
        // resolution, so the small type stays as legible as on any theme
        // (its anti-aliased edge counts too, not speckle); and the dot
        // displays, whose moving dots a dither would make shimmer.
        let m = clamp(3.0 * smooth_at(uv, o), 0.0, 1.0);
        let v = mix(bit, srgb(vec3<f32>(luma(c))).x, m);
        return vec4<f32>(vec3<f32>(select(linear(v), v, u.p.y > 0.5)), 1.0);
    }
    if (u.p.y > 0.5) {
        c = srgb(c);
        let seed = fp.xy + vec2<f32>(u.p.x * 7.13, u.p.x * 3.71);
        let n = hash(seed) + hash(seed + 17.0) - 1.0;
        c = c + n / 255.0;
    }
    return vec4<f32>(c, 1.0);
}
