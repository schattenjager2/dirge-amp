// Goniometer (vectorscope) panel + stereo correlation meter.
// Orientation: mono is vertical, left-only leans to the upper left, right-only
// to the upper right. The outer diamond is digital full scale (|L|,|R| <= 1).
// (common.wgsl is prepended: Theme + stroke / wash / beam / pan_color.)

struct GonioU {
    rect: vec4<f32>,   // scope square in canvas px (x, y, w, h)
    bar: vec4<f32>,    // correlation bar in canvas px
    p: vec4<f32>,      // x: correlation, y: zoom, z: scale, w: grid on
    q: vec4<f32>,      // x: exposure, y: line width (px)
};
@group(0) @binding(0) var<uniform> u: GonioU;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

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
    let grid = theme.grid.rgb;

    if (inside(px, r)) {
        var col = theme.panel.rgb;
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
            g = max(g, 0.40 * cov(dia - unit * s2, lw));           // 0 dBFS
            g = max(g, 0.14 * cov(dia - 0.5 * unit * s2, lw));     // -6 dBFS
            g = max(g, 0.20 * (cov(px.x - r.x, lw) + cov(px.x - r.x - r.z, lw)
                + cov(px.y - r.y, lw) + cov(px.y - r.y - r.w, lw)));
            col = wash(col, g, grid);
            // L and R axes; in channel-coded themes they wear their colors.
            let gl = in_fs * 0.26 * cov((c.x - c.y) * s2, lw);
            let gr = in_fs * 0.26 * cov((c.x + c.y) * s2, lw);
            if (stereo_hue()) {
                col = wash(col, gl * 1.6, theme.left.rgb);
                col = wash(col, gr * 1.6, theme.right.rgb);
            } else {
                col = wash(col, max(gl, gr), grid);
            }
        }
        let e = textureSampleLevel(tex, smp, (px - r.xy) / r.zw, 0.0);
        var tint = theme.trace.rgb;
        if (stereo_hue()) {
            tint = pan_color(e.b / max(e.r, 1e-6));
        }
        col = beam(col, e.r, e.g, u.q.x, tint);
        return vec4<f32>(col, 1.0);
    }

    let b = u.bar;
    if (inside(px, b)) {
        var col = theme.panel.rgb;
        let x = px.x - b.x;
        let center = b.z * 0.5;
        let cx = center + u.p.x * center;
        // Fill from 0 to the correlation value.
        let lo = min(center, cx);
        let hi = max(center, cx);
        let ymid = abs(px.y - (b.y + b.w * 0.5));
        if (x >= lo && x <= hi && ymid < b.w * 0.30) {
            col = stroke(col, 0.85, select(theme.neg.rgb, theme.trace.rgb, u.p.x >= 0.0));
        }
        // Ticks at -1, -0.5, 0, +0.5, +1.
        var t = 0.0;
        for (var k = 0; k <= 4; k++) {
            let tx = b.z * f32(k) * 0.25;
            t = max(t, select(0.18, 0.40, k == 2) * cov(x - tx, lw));
        }
        t = max(t, 0.20 * (cov(px.y - b.y, lw) + cov(px.y - b.y - b.w, lw)));
        col = wash(col, t, grid);
        return vec4<f32>(col, 1.0);
    }
    return vec4<f32>(0.0);
}
