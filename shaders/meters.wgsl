// Meter strip: true-peak / RMS bars for L and R, momentary / short-term
// loudness bars, over lamps, scale ticks, and a pre-rasterized text layer
// (labels in G, values in R). Geometry comes from src/strip.rs.
// (common.wgsl is prepended: Theme + stroke / wash.)

struct MeterU {
    rect: vec4<f32>,
    bar_l: vec4<f32>,
    bar_r: vec4<f32>,
    bar_m: vec4<f32>,
    bar_s: vec4<f32>,
    v0: vec4<f32>,   // L peak, R peak, L rms, R rms (dB)
    v1: vec4<f32>,   // L hold, R hold, momentary, short-term
    v2: vec4<f32>,   // momentary max, over L (s), over R (s), line width
    sc: vec4<f32>,   // y top, y bottom, knee dB, knee fraction
    misc: vec4<f32>, // bottom dB, lamp height, lamp gap, grid on
};
@group(0) @binding(0) var<uniform> u: MeterU;
@group(0) @binding(1) var text: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

fn inside(px: vec2<f32>, r: vec4<f32>) -> bool {
    return px.x >= r.x && px.y >= r.y && px.x < r.x + r.z && px.y < r.y + r.w;
}

// Must match strip::y_of.
fn y_of(db: f32) -> f32 {
    let top = 0.0;
    let knee = u.sc.z;
    let kf = u.sc.w;
    let bottom = u.misc.x;
    let d = clamp(db, bottom, top);
    var f: f32;
    if (d >= knee) {
        f = (top - d) / (top - knee) * kf;
    } else {
        f = kf + (knee - d) / (knee - bottom) * (1.0 - kf);
    }
    return u.sc.x + f * (u.sc.y - u.sc.x);
}

// Scale ticks across a bar slot: every 3 dB above the knee, 6 dB below;
// labeled values brighter.
fn ticks(py: f32, lw: f32) -> f32 {
    var g = 0.0;
    for (var k = 0; k <= 8; k++) {
        let db = -3.0 * f32(k);
        g = max(g, select(0.07, 0.16, k % 2 == 0) * cov(py - y_of(db), lw * 0.5));
    }
    for (var k = 1; k <= 6; k++) {
        let db = u.sc.z - 6.0 * f32(k);
        g = max(g, select(0.07, 0.16, k % 2 == 0) * cov(py - y_of(db), lw * 0.5));
    }
    return g;
}

// One bar column: `fill` is the bright body, `ghost` a dim extension above it
// (the peak above RMS), `hold` a thin marker line. Values in dB.
fn bar(col_in: vec3<f32>, py: f32, lw: f32, fill: f32, ghost: f32, hold: f32, tint: vec3<f32>, warn: bool) -> vec3<f32> {
    var col = wash(col_in, 0.035, theme.grid.rgb);
    col = wash(col, ticks(py, lw), theme.grid.rgb);
    // Above -1 dBTP (the usual streaming ceiling) the peak shows in the warning color.
    var c = tint;
    if (warn && py < y_of(-1.0)) {
        c = theme.neg.rgb;
    }
    if (py >= y_of(ghost)) {
        col = wash(col, 0.22, c);
    }
    if (py >= y_of(fill)) {
        col = stroke(col, 0.9, c);
    }
    if (hold > u.misc.x) {
        col = stroke(col, cov(py - y_of(hold), lw), c);
    }
    return col;
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    if (!inside(px, r)) {
        return out(vec4<f32>(0.0));
    }
    let lw = u.v2.w;
    var col = theme.panel.rgb;
    if (u.misc.w > 0.5) {
        let g = 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)
            + cov(px.y - r.y, lw * 0.5) + cov(px.y - r.y - r.w, lw * 0.5));
        col = wash(col, g, theme.grid.rgb);
    }

    // L and R in their channels' colours where the theme has them; the
    // loudness bars (momentary, short-term) are the sum, so stay neutral.
    var tint_l = theme.trace.rgb;
    var tint_r = theme.trace.rgb;
    if (channel_hue()) {
        tint_l = theme.left.rgb;
        tint_r = theme.right.rgb;
    }
    let py = px.y;
    let in_y = py >= u.sc.x && py < u.sc.y;
    if (in_y && px.x >= u.bar_l.x && px.x < u.bar_l.x + u.bar_l.z) {
        col = bar(col, py, lw, u.v0.z, u.v0.x, u.v1.x, tint_l, true);
    }
    if (in_y && px.x >= u.bar_r.x && px.x < u.bar_r.x + u.bar_r.z) {
        col = bar(col, py, lw, u.v0.w, u.v0.y, u.v1.y, tint_r, true);
    }
    if (in_y && px.x >= u.bar_m.x && px.x < u.bar_m.x + u.bar_m.z) {
        col = bar(col, py, lw, u.v1.z, u.v1.z, u.v2.x, theme.trace.rgb, false);
    }
    if (in_y && px.x >= u.bar_s.x && px.x < u.bar_s.x + u.bar_s.z) {
        col = bar(col, py, lw, u.v1.w, u.v1.w, -200.0, theme.trace.rgb, false);
    }

    // Over lamps above L and R: lit for a few seconds after a sample > 0 dBTP.
    let lamp_y = u.sc.x - u.misc.z - u.misc.y;
    var lamps = array<vec4<f32>, 2>(
        vec4<f32>(u.bar_l.x, lamp_y, u.bar_l.z, u.misc.y),
        vec4<f32>(u.bar_r.x, lamp_y, u.bar_r.z, u.misc.y),
    );
    var overs = array<f32, 2>(u.v2.y, u.v2.z);
    for (var i = 0; i < 2; i++) {
        if (inside(px, lamps[i])) {
            if (overs[i] > 0.0) {
                col = stroke(col, 0.95, theme.neg.rgb);
            } else {
                col = wash(col, 0.06, theme.grid.rgb);
            }
        }
    }

    let size = vec2<i32>(textureDimensions(text));
    let tp = vec2<i32>(floor(px - r.xy));
    if (tp.x >= 0 && tp.y >= 0 && tp.x < size.x && tp.y < size.y) {
        let t = textureLoad(text, tp, 0).rg;
        smooth_cov = max(t.x, t.y);
        col = stroke(col, t.y, theme.grid.rgb * 0.9);
        col = stroke(col, t.x, theme.trace.rgb);
    }
    return out(vec4<f32>(col, 1.0));
}
