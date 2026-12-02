// Log-frequency spectrum analyzer panel. Column data is (current dB, peak dB).
// (common.wgsl is prepended: Theme + stroke / wash.)

struct SpecU {
    rect: vec4<f32>, // panel in canvas px
    p: vec4<f32>,    // x: columns, y: dB top, z: dB bottom, w: grid on
    q: vec4<f32>,    // x: f min, y: f max, z: line width (px)
};
@group(0) @binding(0) var<uniform> u: SpecU;
@group(0) @binding(1) var<storage, read> spec: array<vec2<f32>>;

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

fn col_at(i: i32) -> vec2<f32> {
    return spec[clamp(i, 0, i32(u.p.x) - 1)];
}

// Linear interpolation between column centers; x in column units.
fn sample(x: f32) -> vec2<f32> {
    let f = x - 0.5;
    let i = floor(f);
    return mix(col_at(i32(i)), col_at(i32(i) + 1), f - i);
}

fn seg_dist(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let ab = b - a;
    let t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-6), 0.0, 1.0);
    return length(p - (a + ab * t));
}

fn db_y(db: f32) -> f32 {
    return u.rect.y + (u.p.y - db) / (u.p.y - u.p.z) * u.rect.w;
}

fn freq_x(f: f32) -> f32 {
    return u.rect.x + u.rect.z * log(f / u.q.x) / log(u.q.y / u.q.x);
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return out(vec4<f32>(0.0));
    }
    let lw = u.q.z;
    var col = theme.panel.rgb;

    if (u.p.w > 0.5) {
        var g = 0.0;
        // Frequency lines: 1-9 x 10^n; decades brighter.
        let f = u.q.x * pow(u.q.y / u.q.x, (px.x - r.x) / r.z);
        let dec = pow(10.0, floor(log(f) / log(10.0)));
        let m = f / dec;
        let k0 = floor(m);
        g = max(g, select(0.07, 0.22, k0 == 1.0) * cov(px.x - freq_x(k0 * dec), lw * 0.5));
        g = max(g, select(0.07, 0.22, k0 + 1.0 >= 10.0) * cov(px.x - freq_x((k0 + 1.0) * dec), lw * 0.5));
        // dB lines every 10 dB; every 30 dB brighter.
        let per10 = r.w * 10.0 / (u.p.y - u.p.z);
        let ly = (px.y - r.y) / per10;
        let n = round(ly);
        let major = (i32(n) % 3) == 0;
        g = max(g, select(0.07, 0.16, major) * cov((ly - n) * per10, lw * 0.5));
        // Frame.
        g = max(g, 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)
            + cov(px.y - r.y, lw * 0.5) + cov(px.y - r.y - r.w, lw * 0.5)));
        col = wash(col, g, theme.grid.rgb);
    }

    let colw = r.z / u.p.x;
    let cx = (px.x - r.x) / colw;
    let v = sample(cx);

    // Fill under the curve.
    let yc = db_y(v.x);
    if (px.y > yc) {
        let t = clamp((px.y - yc) / max(r.y + r.w - yc, 1.0), 0.0, 1.0);
        col = wash(col, mix(0.16, 0.025, t), theme.trace.rgb);
    }

    // Exact distance to the polyline through nearby column centers, so narrow
    // peaks are drawn at their true height (no overshoot on steep slopes).
    let i0 = i32(floor(cx - 0.5));
    var dc = 1e9;
    var dp = 1e9;
    for (var k = -3; k <= 3; k++) {
        let i = i0 + k;
        let xa = r.x + (f32(i) + 0.5) * colw;
        let xb = xa + colw;
        let a = col_at(i);
        let b = col_at(i + 1);
        dc = min(dc, seg_dist(px, vec2<f32>(xa, db_y(a.x)), vec2<f32>(xb, db_y(b.x))));
        dp = min(dp, seg_dist(px, vec2<f32>(xa, db_y(a.y)), vec2<f32>(xb, db_y(b.y))));
    }
    col = stroke(col, cov(dp, lw * 0.45), theme.peak.rgb);
    col = stroke(col, cov(dc, lw), theme.trace.rgb);

    if (u.p.w > 0.5) {
        col = labels_over(col, px, r.xy, 0.5);
    }
    return out(vec4<f32>(col, 1.0));
}
