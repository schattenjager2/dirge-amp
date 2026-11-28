// Goniometer (vectorscope) panel + stereo correlation meter.
// Orientation: mono is vertical, left-only leans to the upper left, right-only
// to the upper right. The outer diamond is digital full scale (|L|,|R| <= 1).

struct GonioU {
    rect: vec4<f32>,   // scope square in canvas px (x, y, w, h)
    bar: vec4<f32>,    // correlation bar in canvas px
    p: vec4<f32>,      // x: correlation, y: zoom, z: scale, w: grid on
    q: vec4<f32>,      // x: exposure, y: line width (px)
};
@group(0) @binding(0) var<uniform> u: GonioU;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

const TINT = vec3<f32>(0.55, 0.85, 1.0);
const NEG = vec3<f32>(1.0, 0.45, 0.30);
const GRID = vec3<f32>(0.60, 0.67, 0.75);
const PANEL = vec3<f32>(0.006, 0.0075, 0.010);

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

// Anti-aliased coverage of a line of half-width `hw` at distance `d` (px).
fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

fn inside(px: vec2<f32>, r: vec4<f32>) -> bool {
    return px.x >= r.x && px.y >= r.y && px.x < r.x + r.z && px.y < r.y + r.w;
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let px = fp.xy;
    let lw = u.q.y * 0.5;
    let r = u.rect;

    if (inside(px, r)) {
        var col = PANEL;
        let c = px - (r.xy + r.zw * 0.5);
        let unit = u.p.z * r.z * u.p.y; // px per full-scale unit at this zoom
        if (u.p.w > 0.5) {
            let s2 = 0.70710678;
            var g = 0.0;
            let dia = (abs(c.x) + abs(c.y)) * s2;
            // Axes only inside the full-scale diamond (or the panel when zoomed).
            let in_fs = select(0.0, 1.0, dia <= unit * s2 + lw);
            g = max(g, in_fs * 0.18 * cov(c.x, lw));               // M axis
            g = max(g, in_fs * 0.10 * cov(c.y, lw));               // S axis
            g = max(g, in_fs * 0.26 * cov((c.x - c.y) * s2, lw));  // L/R axes
            g = max(g, in_fs * 0.26 * cov((c.x + c.y) * s2, lw));
            g = max(g, 0.40 * cov(dia - unit * s2, lw));           // 0 dBFS
            g = max(g, 0.14 * cov(dia - 0.5 * unit * s2, lw));     // -6 dBFS
            g = max(g, 0.20 * (cov(px.x - r.x, lw) + cov(px.x - r.x - r.z, lw)
                + cov(px.y - r.y, lw) + cov(px.y - r.y - r.w, lw)));
            col += GRID * g;
        }
        let e = textureSampleLevel(tex, smp, (px - r.xy) / r.zw, 0.0).r;
        let v = 1.0 - exp(-max(e, 0.0) * u.q.x);
        col += mix(TINT * v, vec3<f32>(v), smoothstep(0.55, 1.0, v));
        return vec4<f32>(col, 1.0);
    }

    let b = u.bar;
    if (inside(px, b)) {
        var col = PANEL;
        let x = px.x - b.x;
        let center = b.z * 0.5;
        let cx = center + u.p.x * center;
        // Fill from 0 to the correlation value.
        let lo = min(center, cx);
        let hi = max(center, cx);
        let ymid = abs(px.y - (b.y + b.w * 0.5));
        if (x >= lo && x <= hi && ymid < b.w * 0.30) {
            col = mix(col, select(NEG, TINT, u.p.x >= 0.0), 0.85);
        }
        // Ticks at -1, -0.5, 0, +0.5, +1.
        var t = 0.0;
        for (var k = 0; k <= 4; k++) {
            let tx = b.z * f32(k) * 0.25;
            t = max(t, select(0.18, 0.40, k == 2) * cov(x - tx, lw));
        }
        t = max(t, 0.20 * (cov(px.y - b.y, lw) + cov(px.y - b.y - b.w, lw)));
        col += GRID * t;
        return vec4<f32>(col, 1.0);
    }
    return vec4<f32>(0.0);
}
