// Left panel: goniometer, polar sample, or phase portrait, plus the stereo
// correlation meter. The beam image is drawn by beam.wgsl; this file adds the
// graticule for each mode and shades the beam with the theme.
//
// Goniometer: mono vertical, left-only upper left, right-only upper right;
//   outer diamond = digital full scale (|L|,|R| <= 1).
// Polar: angle = stereo position (mono up, L/R at 45 degrees, out-of-phase
//   flat), radius = max(|L|,|R|); outer semicircle = digital full scale.
// Phase: x = signal now, y = signal a fixed delay earlier; box = full scale,
//   diagonal = where slow-moving signal lies.
// (common.wgsl is prepended: Theme + stroke / wash / beam / pan_color.)

struct GonioU {
    rect: vec4<f32>,   // scope square in canvas px (x, y, w, h)
    bar: vec4<f32>,    // correlation bar in canvas px
    p: vec4<f32>,      // x: correlation, y: zoom, z: scale, w: grid on
    q: vec4<f32>,      // x: exposure, y: line width (px)
    m: vec4<f32>,      // x: mode (0 gonio, 1 polar, 2 phase, 3 histogram, 4 return map), y: polar origin, z: polar radius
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
        let mode = i32(u.m.x + 0.5);
        if (u.p.w > 0.5) {
            let s2 = 0.70710678;
            var g = 0.0;
            var gl = 0.0; // left-channel axis
            var gr = 0.0; // right-channel axis
            if (mode == 0) {
                let dia = (abs(c.x) + abs(c.y)) * s2;
                // Axes only inside the full-scale diamond (or the panel when zoomed).
                let in_fs = select(0.0, 1.0, dia <= unit * s2 + lw);
                g = max(g, in_fs * 0.18 * cov(c.x, lw));               // M axis
                g = max(g, in_fs * 0.10 * cov(c.y, lw));               // S axis
                g = max(g, 0.40 * cov(dia - unit * s2, lw));           // 0 dBFS
                g = max(g, 0.14 * cov(dia - 0.5 * unit * s2, lw));     // -6 dBFS
                gl = in_fs * 0.26 * cov((c.x - c.y) * s2, lw);
                gr = in_fs * 0.26 * cov((c.x + c.y) * s2, lw);
            } else if (mode == 1) {
                let o = vec2<f32>(r.x + r.z * 0.5, r.y + r.w * u.m.y);
                let d = px - o;
                let rad = u.m.z * r.z * u.p.y; // px at full scale
                let dist = length(d);
                let up = select(0.0, 1.0, d.y <= lw);
                let reach = select(0.0, 1.0, dist <= max(rad, u.m.z * r.z) + lw);
                g = max(g, up * 0.40 * cov(dist - rad, lw));           // 0 dBFS
                g = max(g, up * 0.14 * cov(dist - rad * 0.5, lw));     // -6 dBFS
                g = max(g, up * 0.09 * cov(dist - rad * 0.25, lw));    // -12 dBFS
                g = max(g, reach * 0.20 * cov(d.y, lw));               // out of phase
                g = max(g, up * reach * 0.18 * cov(d.x, lw));          // mono
                // L and R spokes at 45 degrees.
                gl = up * reach * 0.26 * cov((d.x - d.y) * s2, lw) * select(0.0, 1.0, d.x <= 0.0);
                gr = up * reach * 0.26 * cov((d.x + d.y) * s2, lw) * select(0.0, 1.0, d.x >= 0.0);
            } else if (mode == 4) {
                // Cycle return map: log frequency on both axes (RMAP_* in
                // render.rs), 1-2-5 lines, decades brighter; the diagonal is
                // where a cycle is as long as the one before it.
                let lo = 0.11;
                let hi = 0.97;
                let q = (px - r.xy) / r.zw;
                let ux = (q.x - lo) / (hi - lo);
                let uy = ((1.0 - q.y) - lo) / (hi - lo);
                let span = r.z * (hi - lo);
                let inside_x = ux >= 0.0 && ux <= 1.0;
                let inside_y = uy >= 0.0 && uy <= 1.0;
                if (inside_x && inside_y) {
                    let decades = 3.0; // 20 Hz to 20 kHz
                    for (var k = 0; k < 3; k++) {
                        let m = array<f32, 3>(1.0, 2.0, 5.0)[k];
                        let w = select(0.06, 0.13, k == 0);
                        // Lines at m * 10^n Hz, in chart units.
                        let off = log(m / 2.0) / log(10.0) / decades;
                        let gx = fract(ux - off + 1.0) * decades;
                        let gy = fract(uy - off + 1.0) * decades;
                        let dx = (gx - round(gx)) / decades * span;
                        let dy = (gy - round(gy)) / decades * span;
                        g = max(g, w * max(cov(dx, lw), cov(dy, lw)));
                    }
                    g = max(g, 0.26 * cov((ux - uy) * span * s2, lw));      // f(n+1) = f(n)
                }
                let fx = select(0.0, 1.0, inside_y);
                let fy = select(0.0, 1.0, inside_x);
                g = max(g, 0.30 * fx * (cov(ux * span, lw) + cov((ux - 1.0) * span, lw)));
                g = max(g, 0.30 * fy * (cov(uy * span, lw) + cov((uy - 1.0) * span, lw)));
            } else {
                let box_d = max(abs(c.x), abs(c.y));
                let in_fs = select(0.0, 1.0, box_d <= unit + lw);
                g = max(g, 0.40 * cov(box_d - unit, lw));              // 0 dBFS
                g = max(g, 0.14 * cov(box_d - unit * 0.5, lw));        // -6 dBFS
                g = max(g, in_fs * 0.12 * cov(c.x, lw));
                g = max(g, in_fs * 0.12 * cov(c.y, lw));
                g = max(g, in_fs * 0.24 * cov((c.x + c.y) * s2, lw));  // y = x
            }
            g = max(g, 0.20 * (cov(px.x - r.x, lw) + cov(px.x - r.x - r.z, lw)
                + cov(px.y - r.y, lw) + cov(px.y - r.y - r.w, lw)));
            col = wash(col, g, grid);
            // L and R axes; in channel-coded themes they wear their colors.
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
