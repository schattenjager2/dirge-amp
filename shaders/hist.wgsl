// Sample histogram (src/hist.rs): how often each sample value occurs. Rows run
// from +1 (top) to -1 (bottom), linear in value or in dBFS (center = exact
// zero). Left channel grows leftward from the center line, right channel
// rightward, on a log density axis (decades of fraction-of-samples per row).
// Drawn as a filled profile with a crisp edge, like the spectrum.
// (common.wgsl is prepended: Theme + stroke / wash / pan_color.)

struct HistU {
    rect: vec4<f32>,  // left panel in canvas px
    field: vec4<f32>, // plot area in canvas px
    p: vec4<f32>,     // x: rows, y: decade lo, z: decade hi, w: grid on
    q: vec4<f32>,     // x: line width, y: log scale (1) / linear (0)
};
@group(0) @binding(0) var<uniform> u: HistU;
// Per row: (L, R) fraction of samples.
@group(0) @binding(1) var<storage, read> rows: array<vec2<f32>>;

@group(2) @binding(0) var labels: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

// Distance from the center line for a density (0 = empty row).
fn extent(d: f32) -> f32 {
    if (d <= 0.0) {
        return 0.0;
    }
    let t = (log(d) / log(10.0) - u.p.y) / (u.p.z - u.p.y);
    return clamp(t, 0.0, 1.0) * u.field.z * 0.5;
}

fn row_at(i: i32) -> vec2<f32> {
    return rows[clamp(i, 0, i32(u.p.x) - 1)];
}

fn seg_dist(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let ab = b - a;
    let t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-6), 0.0, 1.0);
    return length(p - (a + ab * t));
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return out(vec4<f32>(0.0));
    }
    let lw = u.q.x;
    let grid = u.p.w > 0.5;
    let f = u.field;
    let cx = f.x + f.z * 0.5;
    let n = u.p.x;
    let rowh = f.w / n;
    var col = theme.panel.rgb;

    if (grid) {
        var g = 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)
            + cov(px.y - r.y, lw * 0.5) + cov(px.y - r.y - r.w, lw * 0.5));
        let in_f = px.y >= f.y && px.y <= f.y + f.w;
        let in_x = px.x >= f.x && px.x <= f.x + f.z;
        if (in_f) {
            // Center line (zero density) and decade lines on both sides.
            g = max(g, 0.22 * cov(px.x - cx, lw * 0.5));
            let per = f.z * 0.5 / (u.p.z - u.p.y);
            let k = round(abs(px.x - cx) / per);
            if (k >= 1.0 && k <= u.p.z - u.p.y) {
                g = max(g, 0.07 * cov(abs(px.x - cx) - k * per, lw * 0.5));
            }
        }
        if (in_x) {
            // Value lines: full scale and center; linear: ±0.5; log: every 24 dB.
            var lines = array<f32, 9>(0.0, 0.25, 0.5, 0.75, 1.0, -1.0, -1.0, -1.0, -1.0);
            var count = 5;
            if (u.q.y > 0.5) {
                let half = floor(n * 0.5) / n; // center row's top edge
                for (var i = 0; i < 4; i++) {
                    let t = f32(i + 1) * 24.0 / 120.0;
                    lines[i] = t * half;
                    lines[4 + i] = 1.0 - t * half;
                }
                lines[8] = 0.5;
                count = 9;
            }
            for (var i = 0; i < count; i++) {
                let ly = f.y + lines[i] * f.w;
                let major = lines[i] == 0.0 || lines[i] == 1.0 || lines[i] == 0.5;
                g = max(g, select(0.06, 0.16, major) * cov(px.y - ly, lw * 0.5));
            }
            g = max(g, 0.16 * (cov(px.y - f.y, lw * 0.5) + cov(px.y - f.y - f.w, lw * 0.5)));
        }
        col = wash(col, g, theme.grid.rgb);
    }

    if (px.x >= f.x && px.x <= f.x + f.z && px.y >= f.y && px.y < f.y + f.w) {
        let side = select(1, 0, px.x < cx); // 0 = L (left), 1 = R (right)
        var tint = theme.trace.rgb;
        if (stereo_hue()) {
            tint = pan_color(select(1.0, -1.0, side == 0));
        }
        let dx = abs(px.x - cx);
        let fi = (px.y - f.y) / rowh;
        let i = i32(floor(fi));
        let e = extent(row_at(i)[side]);
        // Filled profile, brighter toward the edge so the shape reads.
        if (dx < e) {
            col = wash(col, mix(0.03, 0.13, dx / max(e, 1.0)), tint);
        }
        // Edge: polyline through row centers, so isolated rows (e.g. single
        // quantization steps) still draw as crisp horizontal spikes.
        var dmin = 1e9;
        let sx = select(1.0, -1.0, side == 0);
        for (var k = -2; k <= 2; k++) {
            let j = i + k;
            let ya = f.y + (f32(j) + 0.5) * rowh;
            let ea = extent(row_at(j)[side]);
            let eb = extent(row_at(j + 1)[side]);
            if (ea + eb > 0.0 && j >= 0 && j + 1 < i32(n)) {
                let a = vec2<f32>(cx + sx * ea, ya);
                let b = vec2<f32>(cx + sx * eb, ya + rowh);
                dmin = min(dmin, seg_dist(px, a, b));
            }
        }
        col = stroke(col, cov(dmin, lw * 0.6), tint);
    }

    if (grid) {
        let size = vec2<i32>(textureDimensions(labels));
        let p = vec2<i32>(floor(px - r.xy));
        if (p.x >= 0 && p.y >= 0 && p.x < size.x && p.y < size.y) {
            let t = textureLoad(labels, p, 0).r;
            smooth_cov = t;
            col = stroke(col, t * 0.8, theme.grid.rgb);
        }
    }
    return out(vec4<f32>(col, 1.0));
}
