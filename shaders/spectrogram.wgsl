// Scrolling spectrogram: time runs right to left with "now" at the right
// edge, frequency is logarithmic with 20 Hz at the bottom. Cells hold (mid
// level in dB, stereo position); see src/spectrogram.rs.
// (common.wgsl is prepended: Theme + wash / level / pan_color.)

struct SgU {
    rect: vec4<f32>,
    p: vec4<f32>, // x: columns, y: rows, z: newest column's ring slot, w: fraction past it
    q: vec4<f32>, // x: span (s), y: dB top, z: dB floor, w: grid on
    r: vec4<f32>, // x: line width, y: brightness, z: time at right edge (s), w: time grid step (s)
    s: vec4<f32>, // x: f min, y: f max, z: flash time (s) for two-layer phosphors
};
@group(0) @binding(0) var<uniform> u: SgU;
// x = frequency row, y = ring slot (time).
@group(0) @binding(1) var cells: texture_2d<f32>;

// Axis labels (src/labels.rs): R = text, G = halo (text dilated a few px).
@group(2) @binding(0) var labels: texture_2d<f32>;

fn labels_over(col: vec3<f32>, px: vec2<f32>, origin: vec2<f32>, halo: f32) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(labels));
    let p = vec2<i32>(floor(px - origin));
    if (p.x < 0 || p.y < 0 || p.x >= size.x || p.y >= size.y) {
        return col;
    }
    let t = textureLoad(labels, p, 0).rg;
    smooth_cov = max(smooth_cov, t.x);
    // 1-bit: the label knocked clean out of whatever is under it.
    let c = mix(col, theme.panel.rgb, t.y * select(halo, 1.0, theme.mode.z > 0.5));
    return stroke(c, t.x * 0.8, theme.grid.rgb);
}

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

fn cell(row: i32, slot: i32) -> vec2<f32> {
    let rows = i32(u.p.y);
    let cols = i32(u.p.x);
    let s = ((slot % cols) + cols) % cols;
    return textureLoad(cells, vec2<i32>(clamp(row, 0, rows - 1), s), 0).rg;
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return out(vec4<f32>(0.0));
    }
    let lw = u.r.x;
    var col = theme.panel.rgb;

    // Time: columns back from the newest (fractional, for smooth scrolling).
    let from_right = (r.x + r.z - px.x) / r.z; // 0 at "now", 1 at the far left
    let j = min(u.p.w - from_right * u.p.x, 0.0);
    let j0 = floor(j);
    let tj = j - j0;
    let slot = i32(u.p.z) + i32(j0);
    // Frequency: row 0 is the lowest.
    let rf = (1.0 - (px.y - r.y) / r.w) * u.p.y - 0.5;
    let r0 = i32(floor(rf));
    let tr = clamp(rf - f32(r0), 0.0, 1.0);
    let a = mix(cell(r0, slot), cell(r0 + 1, slot), tr);
    let b = mix(cell(r0, slot + 1), cell(r0 + 1, slot + 1), tr);
    let c = mix(a, b, select(tj, 0.0, j0 >= 0.0));

    if (c.x > -150.0) {
        var v = clamp((c.x - u.q.z) / (u.q.y - u.q.z), 0.0, 1.0);
        v = clamp(pow(v, 2.2) * u.r.y, 0.0, 1.0);
        var tint = theme.trace.rgb;
        if (stereo_hue()) {
            tint = pan_color(c.y);
        }
        if (theme.after.w > 0.0) {
            // Two-layer phosphor: fresh signal flashes, history settles into
            // the afterglow color.
            let age = from_right * u.q.x;
            tint = mix(theme.after.rgb, tint, exp(-age / u.s.z));
        }
        col = level(col, v, tint);
    }

    if (u.q.w > 0.5) {
        var g = 0.0;
        // Frequency lines: 1-9 x 10^n faint, decades brighter.
        let ratio = u.s.y / u.s.x;
        let f = u.s.x * pow(ratio, 1.0 - (px.y - r.y) / r.w);
        let dec = pow(10.0, floor(log(f) / log(10.0)));
        let k0 = floor(f / dec);
        for (var k = 0; k < 2; k++) {
            let fk = (k0 + f32(k)) * dec;
            let y = r.y + r.w * (1.0 - log(fk / u.s.x) / log(ratio));
            let major = abs(fk / dec - 1.0) < 0.01 || fk / dec > 9.99;
            g = max(g, select(0.05, 0.16, major) * cov(px.y - y, lw * 0.5));
        }
        // Time lines, fixed to the music so they scroll with it.
        let t = u.r.z - from_right * u.q.x;
        let n = round(t / u.r.w);
        g = max(g, 0.09 * cov((t - n * u.r.w) / u.q.x * r.z, lw * 0.5));
        g = max(g, 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)
            + cov(px.y - r.y, lw * 0.5) + cov(px.y - r.y - r.w, lw * 0.5)));
        col = wash(col, g, theme.grid.rgb);
    }
    if (u.q.w > 0.5) {
        col = labels_over(col, px, r.xy, 0.75);
    }
    return out(vec4<f32>(col, 1.0));
}
