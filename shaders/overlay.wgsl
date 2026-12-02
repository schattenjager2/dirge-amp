// Help overlay: a small translucent panel with pre-rasterized text, drawn in
// window pixels (not on the canvas) so text stays crisp at any window size.

struct OverlayU {
    rect: vec4<f32>, // panel in window px (x, y, w, h)
    p: vec4<f32>,    // x: surface needs manual sRGB (colors here are display values); y: 1-bit theme
};
@group(0) @binding(0) var<uniform> u: OverlayU;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

const KEY = vec3<f32>(0.70, 0.90, 1.00);
const DESC = vec3<f32>(0.60, 0.64, 0.69);
const BG = vec3<f32>(0.035, 0.042, 0.052);
const EDGE = vec3<f32>(0.20, 0.24, 0.29);

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn rounded_box(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let r = u.rect;
    let local = fp.xy - r.xy;
    let d = rounded_box(local - r.zw * 0.5, r.zw * 0.5, 6.0);
    if (d > 0.5) {
        return vec4<f32>(0.0);
    }
    let shape = clamp(0.5 - d, 0.0, 1.0);
    let border = clamp(1.0 - abs(d + 0.5), 0.0, 1.0);
    var col = mix(BG, EDGE, border);
    var a = 0.82 * shape;

    let size = vec2<i32>(textureDimensions(tex));
    let ip = vec2<i32>(floor(local));
    if (ip.x >= 0 && ip.y >= 0 && ip.x < size.x && ip.y < size.y) {
        let t = textureLoad(tex, ip, 0).rg;
        col = mix(col, DESC, t.g);
        col = mix(col, KEY, t.r);
        a = max(a, max(t.r, t.g));
    }
    if (u.p.y > 0.5) {
        // The 1-bit theme: no hue, just grey.
        col = vec3<f32>(dot(col, vec3<f32>(0.2126, 0.7152, 0.0722)));
    }
    if (u.p.x < 0.5) {
        col = pow(col, vec3<f32>(2.2)); // surface will encode to sRGB for us
    }
    return vec4<f32>(col, a);
}
