// Dual-trace oscilloscope: left channel in the upper lane, right in the lower.
// Each lane's center line is zero; the outer lines are digital full scale.

struct WaveU {
    rect: vec4<f32>, // panel in canvas px
    p: vec4<f32>,    // x: point count, y: gain, z: grid on, w: line width (px)
    q: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: WaveU;
@group(0) @binding(1) var<storage, read> pts: array<vec2<f32>>;

const TINT = vec3<f32>(0.55, 0.85, 1.0);
const GRID = vec3<f32>(0.60, 0.67, 0.75);
const PANEL = vec3<f32>(0.006, 0.0075, 0.010);
const HEADROOM = 0.88; // full scale as a fraction of the lane half-height

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn cov(d: f32, hw: f32) -> f32 {
    return clamp(hw + 0.5 - abs(d), 0.0, 1.0);
}

fn seg_dist(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let ab = b - a;
    let t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-6), 0.0, 1.0);
    return length(p - (a + ab * t));
}

fn point(i: i32, ch: i32, x0: f32, dx: f32, yc: f32, amp: f32) -> vec2<f32> {
    let n = i32(u.p.x);
    let v = pts[clamp(i, 0, n - 1)];
    let s = select(v.y, v.x, ch == 0);
    return vec2<f32>(x0 + f32(i) * dx, yc - s * amp);
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return vec4<f32>(0.0);
    }
    let lw = u.p.w;
    let lane_h = r.w * 0.5;
    let ch = select(1, 0, px.y < r.y + lane_h);
    let y0 = r.y + f32(ch) * lane_h;
    let yc = y0 + lane_h * 0.5;
    let fs_px = lane_h * 0.5 * HEADROOM; // px from center to full scale
    var col = PANEL;

    if (u.p.z > 0.5) {
        var g = 0.0;
        let lx = px.x - r.x;
        // 10 time divisions, center one brighter.
        let div = r.z / 10.0;
        let dn = round(lx / div);
        g = max(g, select(0.07, 0.14, dn == 5.0) * cov(lx - dn * div, lw * 0.5));
        // Zero line with fine ticks every 1/5 division.
        g = max(g, 0.22 * cov(px.y - yc, lw * 0.5));
        let tick = div / 5.0;
        let tn = round(lx / tick);
        if (abs(px.y - yc) < lw * 4.0) {
            g = max(g, 0.16 * cov(lx - tn * tick, lw * 0.4));
        }
        // Full scale (doubles as the lane boundary) and -6 dBFS.
        g = max(g, 0.20 * cov(abs(px.y - yc) - fs_px, lw * 0.5));
        g = max(g, 0.07 * cov(abs(px.y - yc) - fs_px * 0.5, lw * 0.5));
        // Side frame.
        g = max(g, 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)));
        col += GRID * g;
    }

    // Exact distance to the trace polyline near this pixel.
    let n = u.p.x;
    if (n >= 2.0) {
        let dx = r.z / (n - 1.0);
        let amp = fs_px * u.p.y;
        let fi = (px.x - r.x) / dx;
        let reach = min(i32(ceil((lw * 4.0 + 1.0) / dx)) + 1, 64);
        let i0 = i32(floor(fi));
        var d = 1e9;
        for (var k = -reach; k <= reach; k++) {
            let i = i0 + k;
            if (i < 0 || i >= i32(n) - 1) {
                continue;
            }
            let a = point(i, ch, r.x, dx, yc, amp);
            let b = point(i + 1, ch, r.x, dx, yc, amp);
            d = min(d, seg_dist(px, a, b));
        }
        // Soft phosphor halo under a crisp core.
        col += TINT * 0.16 * exp(-d / (lw * 3.0));
        col = mix(col, TINT, cov(d, lw));
    }
    return vec4<f32>(col, 1.0);
}
