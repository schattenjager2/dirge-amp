// Overview waveform in the top margin: a dot-matrix amplitude envelope that
// scrolls past a fixed center playhead, like a DJ deck's waveform. Each
// column covers a fixed slice of track time; dots grow outward from the
// center line: dim out to the slice's peak level, bright out to its RMS level
// (as on the meter strip). The outermost dot of each is partially lit, so
// levels aren't rounded to whole dots. Played columns are fully lit,
// upcoming ones dimmer.
// (common.wgsl is prepended: Theme + stroke / wash / pan_color.)

struct OvU {
    rect: vec4<f32>,
    p: vec4<f32>, // x: visible columns, y: fraction past the current column, z: dot pitch, w: rows (odd)
    q: vec4<f32>, // x: line width, y: grid on, z: upcoming intensity
};
@group(0) @binding(0) var<uniform> u: OvU;
// Columns from (current - visible/2 - 1): (RMS, peak, stereo position, has audio).
@group(0) @binding(1) var<storage, read> cols: array<vec4<f32>>;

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
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return vec4<f32>(0.0);
    }
    let pitch = u.p.z;
    let n = i32(u.p.x);
    let half = i32(u.p.w) / 2;
    let xc = r.x + r.z * 0.5;
    let yc = r.y + r.w * 0.5;

    // Which dot this pixel belongs to.
    let rel = floor((px.x - xc) / pitch + u.p.y);
    let dot_x = xc + (rel + 0.5 - u.p.y) * pitch;
    let j = i32(round((px.y - yc) / pitch));
    let dot_y = yc + f32(j) * pitch;
    let d = length(px - vec2<f32>(dot_x, dot_y));
    let c = select(0.0, clamp(pitch * 0.34 + 0.5 - d, 0.0, 1.0), abs(j) <= half);

    var col = theme.bg.rgb;
    var drawn = false;
    if (c > 0.0) {
        if (u.q.y > 0.5) {
            // Unlit dots stay faintly visible, as on a real dot display.
            col = stroke(col, c * 0.07, theme.grid.rgb);
            drawn = true;
        }
        let i = i32(rel) + n / 2 + 1;
        if (i >= 0 && i < n + 3) {
            let v = cols[i];
            if (v.w > 0.5) {
                let steps = f32(half + 1);
                let aj = f32(abs(j));
                let body = clamp(v.x * steps - aj, 0.0, 1.0);
                let extent = clamp(v.y * steps - aj, 0.0, 1.0);
                let lit = max(body, extent * 0.38);
                if (lit > 0.0) {
                    let played = dot_x < xc;
                    var tint = theme.trace.rgb;
                    if (stereo_hue()) {
                        tint = pan_color(v.z);
                    }
                    col = stroke(col, c * lit * select(u.q.z, 1.0, played), tint);
                    drawn = true;
                }
            }
        }
    }

    // Playhead.
    let ph = cov(px.x - xc, u.q.x * 0.5) * 0.45;
    if (ph > 0.0) {
        col = stroke(col, ph, theme.grid.rgb);
        drawn = true;
    }
    if (!drawn) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(col, 1.0);
}
