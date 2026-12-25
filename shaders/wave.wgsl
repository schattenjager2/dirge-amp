// Multi-trace oscilloscope: upper lane L (or mid), lower lane R (or side);
// or three lanes (high / mid / low) for the band stack.
// Each lane's center line is zero; the outer lines are digital full scale.
// (common.wgsl is prepended: Theme + stroke / wash / beam.)

struct WaveU {
    rect: vec4<f32>, // panel in canvas px
    p: vec4<f32>,    // x: point count, y: gain, z: grid on, w: line width (px)
    q: vec4<f32>,    // x: headroom, y: envelope on, z: phosphor on, w: exposure
    m: vec4<f32>,    // x: mid/side lanes, y: lane count, z: bounded columns (0: none)
};
@group(0) @binding(0) var<uniform> u: WaveU;
// Per point and lane (index = point * lanes + lane): (trace, env low, env high, 0);
// then, from index points * lanes, each lane's per-column bounds (render.rs,
// scope_bounds): (trace low, trace high, envelope low, envelope high).
@group(0) @binding(1) var<storage, read> pts: array<vec4<f32>>;
// Phosphor accumulation, in canvas pixels.
@group(0) @binding(2) var phosphor: texture_2d<f32>;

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

fn data(i: i32, lane: i32) -> vec4<f32> {
    let n = i32(u.p.x);
    let lanes = i32(u.m.y);
    return pts[clamp(i, 0, n - 1) * lanes + lane];
}

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return vec4<f32>(0.0);
    }
    let lw = u.p.w;
    let lanes = max(i32(u.m.y), 1);
    let lane_h = r.w / f32(lanes);
    let ch = clamp(i32(floor((px.y - r.y) / lane_h)), 0, lanes - 1);
    let y0 = r.y + f32(ch) * lane_h;
    let yc = y0 + lane_h * 0.5;
    let fs_px = lane_h * 0.5 * u.q.x; // px from center to full scale
    var col = theme.panel.rgb;
    // Lane color: channel-coded themes (and Ice's and Plotter's channels) give
    // L/R their colors; mid stays neutral and side, carrying both channels'
    // difference, sits between.
    var tint = theme.trace.rgb;
    if (channel_hue() && lanes == 2) {
        if (u.m.x > 0.5) {
            tint = select(mix(theme.left.rgb, theme.right.rgb, 0.5), theme.trace.rgb, ch == 0);
        } else {
            tint = select(theme.right.rgb, theme.left.rgb, ch == 0);
        }
    }

    if (u.p.z > 0.5) {
        var g = 0.0;
        let lx = px.x - r.x;
        // Graticule in two weights, so the trace leads: structure (frame,
        // zero lines, full scale) at full grid weight; the divisions and
        // -6 dBFS lines, there to count by, about a third quieter.
        // 10 time divisions, center one brighter.
        let div = r.z / 10.0;
        let dn = round(lx / div);
        g = max(g, select(0.045, 0.09, dn == 5.0) * cov(lx - dn * div, lw * 0.5));
        // Zero line with fine ticks every 1/5 division.
        g = max(g, 0.22 * cov(px.y - yc, lw * 0.5));
        let tick = div / 5.0;
        let tn = round(lx / tick);
        if (abs(px.y - yc) < lw * 4.0) {
            g = max(g, 0.16 * cov(lx - tn * tick, lw * 0.4));
        }
        // Full scale (doubles as the lane boundary) and -6 dBFS.
        g = max(g, 0.20 * cov(abs(px.y - yc) - fs_px, lw * 0.5));
        g = max(g, 0.045 * cov(abs(px.y - yc) - fs_px * 0.5, lw * 0.5));
        // Side frame.
        g = max(g, 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)));
        col = wash(col, g, theme.grid.rgb);
    }

    let n = u.p.x;
    let envelope = u.q.y > 0.5;
    let beam = u.q.z > 0.5;
    if (n >= 2.0) {
        let dx = r.z / (n - 1.0);
        let amp = fs_px * u.p.y;
        let fi = (px.x - r.x) / dx;

        // Envelope band: everything recent sweeps passed through.
        if (envelope) {
            let i = clamp(i32(floor(fi)), 0, i32(n) - 2);
            let t = clamp(fi - f32(i), 0.0, 1.0);
            let e = mix(data(i, ch), data(i + 1, ch), t);
            let y_hi = yc - e.z * amp;
            let y_lo = yc - e.y * amp;
            if (px.y >= y_hi && px.y <= y_lo) {
                col = wash(col, 0.13, tint);
            }
        }

        // Exact distances to the trace and envelope edges near this pixel.
        let reach = min(i32(ceil((lw * 4.0 + 1.0) / dx)) + 1, 64);
        let i0 = i32(floor(fi));
        var d = 1e9;
        var de = 1e9;
        // Skip the loop where nothing it measures can reach this pixel: the
        // trace (drawn only as a vector stroke; the beam's is the phosphor's)
        // and the envelope's edges, against their range in this column.
        var near = true;
        let bcols = i32(u.m.z);
        if (bcols > 0) {
            let b = pts[i32(n) * lanes + ch * bcols + clamp(i32(floor(px.x - r.x)), 0, bcols - 1)];
            let gap = lw + 1.0;
            let trace = !beam && px.y >= yc - b.y * amp - gap && px.y <= yc - b.x * amp + gap;
            let env = envelope && px.y >= yc - b.w * amp - gap && px.y <= yc - b.z * amp + gap;
            near = trace || env;
        }
        for (var k = -reach; k <= reach && near; k++) {
            let i = i0 + k;
            if (i < 0 || i >= i32(n) - 1) {
                continue;
            }
            let xa = r.x + f32(i) * dx;
            let xb = xa + dx;
            let a = data(i, ch);
            let b = data(i + 1, ch);
            d = min(d, seg_dist(px, vec2<f32>(xa, yc - a.x * amp), vec2<f32>(xb, yc - b.x * amp)));
            if (envelope) {
                de = min(de, seg_dist(px, vec2<f32>(xa, yc - a.z * amp), vec2<f32>(xb, yc - b.z * amp)));
                de = min(de, seg_dist(px, vec2<f32>(xa, yc - a.y * amp), vec2<f32>(xb, yc - b.y * amp)));
            }
        }
        if (envelope) {
            col = stroke(col, cov(de, lw * 0.4) * 0.6, tint);
        }

        if (beam) {
            // Physical beam: brightness follows dwell time, with persistence.
            let e = textureLoad(phosphor, vec2<i32>(px), 0);
            col = beam(col, e.r, e.g, u.q.w, tint);
        } else {
            // Vector mode: a crisp antialiased stroke, nothing else.
            col = stroke(col, cov(d, lw), tint);
        }
    }
    return vec4<f32>(col, 1.0);
}
