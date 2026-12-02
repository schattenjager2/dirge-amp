// Album art pane (left panel): the picture as src/art.rs drew it, one
// texel per canvas pixel, on the panel, with the panel's frame. Its caption
// is a text layer drawn after (card.wgsl).
// (common.wgsl is prepended: Theme + stroke / wash.)

struct ArtU {
    rect: vec4<f32>, // the pane in canvas px
    img: vec4<f32>,  // the picture in canvas px (x, y, w, h), its texture's size
    q: vec4<f32>,    // x: has a picture, y: line width
    gimg: vec4<f32>, // the picture it replaced, in canvas px (its ghost)
    g: vec4<f32>,    // x: afterglow built up under the picture (0-1); y: left on the ghost
};
@group(0) @binding(0) var<uniform> u: ArtU;
@group(0) @binding(1) var pic: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var ghost: texture_2d<f32>;

const LUMA = vec3<f32>(0.2126, 0.7152, 0.0722);

// A monochrome display: only a picture's brightness `y`, in the phosphor's
// light: the trace color up to its own luminance, then whitening toward the
// hot color, as a bright beam does.
fn phosphor(y: f32) -> vec3<f32> {
    let ty = dot(theme.trace.rgb, LUMA);
    return select(
        mix(theme.trace.rgb, theme.hot.rgb, (y - ty) / (1.0 - ty)),
        theme.trace.rgb * (y / ty),
        y <= ty,
    );
}

fn inside(px: vec2<f32>, m: vec4<f32>) -> bool {
    return px.x >= m.x && px.y >= m.y && px.x < m.x + m.z && px.y < m.y + m.w;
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
fn fs(@builtin(position) fp: vec4<f32>) -> @location(0) vec4<f32> {
    let px = fp.xy;
    let r = u.rect;
    if (px.x < r.x || px.y < r.y || px.x >= r.x + r.z || px.y >= r.y + r.w) {
        return vec4<f32>(0.0);
    }
    var col = theme.panel.rgb;
    let lw = u.q.y * 0.5;
    let frame = 0.20 * (cov(px.x - r.x, lw) + cov(px.x - r.x - r.z, lw) + cov(px.y - r.y, lw) + cov(px.y - r.y - r.w, lw));
    col = wash(col, frame, theme.grid.rgb);
    let mono = theme.mode.w > 0.5;
    // A two-layer phosphor (P7): the slow layer's afterglow, lit by the
    // fast layer's flash: building up under the picture shown and dying
    // away on the one it replaced, which lingers as a ghost in its color.
    let glow = theme.after.rgb * theme.after.w;
    let p = u.img;
    if (u.q.x > 0.5 && inside(px, p)) {
        // One texel per canvas pixel: exactly the pixels art.rs drew.
        let t = textureLoad(pic, vec2<i32>(floor(px - p.xy)), 0);
        var c = t.rgb;
        if (mono) {
            let y = dot(c, LUMA);
            c = phosphor(y) + glow * y * u.g.x;
        }
        col = mix(col, c, t.a);
    }
    // (One screen: the ghost's light adds to the picture's.)
    let m = u.gimg;
    if (mono && u.g.y > 0.0 && inside(px, m)) {
        let t = textureLoad(ghost, vec2<i32>(floor(px - m.xy)), 0);
        col += glow * dot(t.rgb, LUMA) * t.a * u.g.y;
    }
    return vec4<f32>(col, 1.0);
}
