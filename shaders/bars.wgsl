// Bars: a real-time analyzer drawn as a segmented display. One column per
// IEC 61260 band; each segment is DB_STEP dB. The topmost lit segment is lit
// in proportion to how far the level reaches into it, so heights are never
// rounded. Peak hold is a single segment in the theme's peak color. Unlit
// segments stay faintly visible, as on a real VFD. Data: src/rta.rs.
// (common.wgsl is prepended: Theme + stroke / wash / pan_color.)

struct BarsU {
    rect: vec4<f32>,  // panel in canvas px
    field: vec4<f32>, // segment field in canvas px
    p: vec4<f32>,     // x: bands, y: dB top, z: dB bottom, w: dB per segment
    q: vec4<f32>,     // x: grid on, y: line width
};
@group(0) @binding(0) var<uniform> u: BarsU;
// Per band: (level dB, peak dB, stereo position, -).
@group(0) @binding(1) var<storage, read> bands: array<vec4<f32>>;

@group(2) @binding(0) var labels: texture_2d<f32>;

fn labels_over(col: vec3<f32>, px: vec2<f32>, origin: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(labels));
    let p = vec2<i32>(floor(px - origin));
    if (p.x < 0 || p.y < 0 || p.x >= size.x || p.y >= size.y) {
        return col;
    }
    let t = textureLoad(labels, p, 0).r;
    smooth_cov = max(smooth_cov, t);
    return stroke(col, t * 0.8, theme.grid.rgb);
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

@fragment
fn fs(@builtin(position) fp: vec4<f32>) -> Out {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return out(vec4<f32>(0.0));
    }
    let lw = u.q.y;
    let grid = u.q.x > 0.5;
    var col = theme.panel.rgb;
    if (grid) {
        let frame = 0.20 * (cov(px.x - r.x, lw * 0.5) + cov(px.x - r.x - r.z, lw * 0.5)
            + cov(px.y - r.y, lw * 0.5) + cov(px.y - r.y - r.w, lw * 0.5));
        col = wash(col, frame, theme.grid.rgb);
    }

    let f = u.field;
    let n = u.p.x;
    let segs = round((u.p.y - u.p.z) / u.p.w);
    let colw = f.z / n;
    let segh = f.w / segs;
    let ci = floor((px.x - f.x) / colw);
    let sj = floor((f.y + f.w - px.y) / segh); // 0 = bottom segment
    if (ci >= 0.0 && ci < n && sj >= 0.0 && sj < segs) {
        // Segment body: a crisp dash with a fixed gap, anti-aliased.
        let gap_x = max(colw * 0.3, 6.0 * lw);
        let half_w = (colw - gap_x) * 0.5;
        let half_h = segh * 0.24;
        let cx = f.x + (ci + 0.5) * colw;
        let cy = f.y + f.w - (sj + 0.5) * segh;
        let c = clamp(half_w + 0.5 - abs(px.x - cx), 0.0, 1.0) * clamp(half_h + 0.5 - abs(px.y - cy), 0.0, 1.0);
        if (c > 0.0) {
            let b = bands[i32(ci)];
            if (grid) {
                col = stroke(col, c * 0.04, theme.grid.rgb);
            }
            var tint = theme.trace.rgb;
            if (stereo_hue()) {
                tint = pan_color(b.z);
            }
            let seg_lo = u.p.z + sj * u.p.w;
            let lit = clamp((b.x - seg_lo) / u.p.w, 0.0, 1.0);
            if (lit > 0.0) {
                col = stroke(col, c * lit, tint);
            }
            // Peak hold: the segment containing the held level, above the bar.
            let pj = floor((b.y - u.p.z) / u.p.w);
            let lj = floor((b.x - u.p.z) / u.p.w);
            if (b.y > u.p.z && sj == min(pj, segs - 1.0) && pj > lj) {
                col = stroke(col, c * 0.9, theme.peak.rgb);
            }
        }
    }

    if (grid) {
        col = labels_over(col, px, r.xy);
    }
    return out(vec4<f32>(col, 1.0));
}
