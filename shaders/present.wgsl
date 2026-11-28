// Final output: filter the fixed-resolution canvas down to the window,
// encode to sRGB, and add sub-LSB triangular dither to prevent banding in
// dark gradients (which video compression would otherwise amplify).

struct PresentU {
    view: vec4<f32>, // letterboxed viewport in window px
    p: vec4<f32>,    // x: frame number, y: manual sRGB encode, z/w: canvas size
};
@group(0) @binding(0) var<uniform> u: PresentU;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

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

fn hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1030));
    let r = q + dot(q, q.yx + 33.33);
    return fract((r.x + r.y) * r.x);
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = (fp.xy - u.view.xy) / u.view.zw;
    // Four bilinear taps spread over the pixel's footprint on the canvas: a
    // proper low-pass when downscaling (e.g. a 4K canvas into a 1080p window).
    let texel = 1.0 / u.p.zw;
    let foot = u.p.zw / u.view.zw;
    let o = 0.25 * foot * texel;
    var c = textureSampleLevel(tex, smp, uv + vec2<f32>(-o.x, -o.y), 0.0).rgb
        + textureSampleLevel(tex, smp, uv + vec2<f32>(o.x, -o.y), 0.0).rgb
        + textureSampleLevel(tex, smp, uv + vec2<f32>(-o.x, o.y), 0.0).rgb
        + textureSampleLevel(tex, smp, uv + vec2<f32>(o.x, o.y), 0.0).rgb;
    c = clamp(c * 0.25, vec3<f32>(0.0), vec3<f32>(1.0));
    if (u.p.y > 0.5) {
        c = srgb(c);
        let seed = fp.xy + vec2<f32>(u.p.x * 7.13, u.p.x * 3.71);
        let n = hash(seed) + hash(seed + 17.0) - 1.0;
        c = c + n / 255.0;
    }
    return vec4<f32>(c, 1.0);
}
